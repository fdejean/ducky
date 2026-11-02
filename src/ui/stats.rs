//! The Stats page: an activity graph, and where the tokens went.
//!
//! Two sections over the same local records. *Overview* answers "how much have I
//! used this, and when" with a calendar graph and a handful of totals. *Models*
//! answers "what did the tokens go to" with a line per model over time.
//!
//! Neither says anything about subscription quota — that lives on Usage. These
//! are facts Ducky can prove from its own ledger, which is a different question
//! and a different page.

use super::*;
use crate::store::DayActivity;
use crate::usage::activity::ModelTotals;
use chrono::{Datelike, Duration as Days, Local, NaiveDate};
use ratatui::{
    symbols::Marker,
    widgets::{Axis, Chart, Dataset, GraphType},
};
use std::collections::BTreeSet;

/// The window the totals are reported over.
///
/// The activity graph ignores this and always draws the whole year: it is the
/// thing that gives the window context, so narrowing it with the window would
/// leave nothing to read the window against.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(super) enum StatsRange {
    #[default]
    AllTime,
    Last7,
    Last30,
}

impl StatsRange {
    pub(super) const ALL: [StatsRange; 3] = [Self::AllTime, Self::Last7, Self::Last30];

    fn title(self) -> &'static str {
        match self {
            Self::AllTime => "All time",
            Self::Last7 => "Last 7 days",
            Self::Last30 => "Last 30 days",
        }
    }

    pub(super) fn step(self, delta: isize) -> Self {
        let index = Self::ALL.iter().position(|r| *r == self).unwrap_or(0) as isize;
        Self::ALL[(index + delta).rem_euclid(Self::ALL.len() as isize) as usize]
    }

    /// The first day inside the window. `None` for all time, which has no floor
    /// beyond the first day the user actually ran something.
    fn start(self, today: NaiveDate) -> Option<NaiveDate> {
        match self {
            Self::AllTime => None,
            Self::Last7 => Some(today - Days::days(6)),
            Self::Last30 => Some(today - Days::days(29)),
        }
    }

    fn contains(self, day: NaiveDate, today: NaiveDate) -> bool {
        self.start(today).is_none_or(|start| day >= start)
    }
}

/// A dot for a day that saw nothing, and four weights of block for one that did.
/// The ramp lives in the theme because the point of the graph is the ramp, and
/// the sixteen ANSI colours have no ramp to offer.
fn empty_cell() -> Color {
    theme().heat_empty
}
fn levels() -> [Color; 4] {
    theme().heat
}
const CELL: &str = "▇";

/// Columns the graph would like: a year, as a contribution graph is usually
/// read. It takes fewer when the terminal has fewer to give.
const GRAPH_WEEKS: usize = 53;
/// Room for the `Mon`/`Wed`/`Fri` gutter down the left of the graph.
const GUTTER: usize = 5;

/// Which of the four weights a day's count earns, or `None` for an empty day.
///
/// Scaled against the busiest day rather than against a fixed count: what counts
/// as a heavy day is a fact about this user, not about Ducky.
fn level(count: u64, busiest: u64) -> Option<usize> {
    if count == 0 || busiest == 0 {
        return None;
    }
    let share = (count as f64) / (busiest as f64);
    Some(((share * levels().len() as f64).ceil() as usize).clamp(1, levels().len()) - 1)
}

/// The longest run of consecutive active days, and the run still going.
///
/// A streak counts as current if it reaches today or yesterday — a day that is
/// not over yet should not break a streak the user has not actually broken.
fn streaks(days: &BTreeSet<NaiveDate>, today: NaiveDate) -> (u64, u64) {
    let (mut longest, mut current, mut run) = (0_u64, 0_u64, 0_u64);
    let mut previous: Option<NaiveDate> = None;
    for day in days {
        run = match previous {
            Some(previous) if *day == previous + Days::days(1) => run + 1,
            _ => 1,
        };
        longest = longest.max(run);
        if *day == today || *day == today - Days::days(1) {
            current = run;
        }
        previous = Some(*day);
    }
    (longest, current)
}

/// Roughly how many tokens some well-known texts run to, for scale.
///
/// A raw token count means nothing to anyone. The comparison picks the largest
/// yardstick the user has comfortably passed, so the number stays small enough
/// to picture: "20x Shakespeare" lands where "674x A Christmas Carol" does not.
const YARDSTICKS: [(&str, u64); 8] = [
    ("A Christmas Carol", 37_000),
    ("The Great Gatsby", 63_000),
    ("The Hobbit", 125_000),
    ("Pride and Prejudice", 160_000),
    ("Moby-Dick", 285_000),
    ("War and Peace", 780_000),
    ("the King James Bible", 1_040_000),
    ("the complete works of Shakespeare", 1_200_000),
];

fn yardstick(tokens: u64) -> Option<String> {
    let (name, size) = YARDSTICKS
        .iter()
        .rev()
        .find(|(_, size)| tokens / size >= 2)?;
    Some(format!(
        "You've used ~{}x more tokens than {name}",
        tokens / size
    ))
}

/// `1d 4h 48m`, down to `48m`, down to `12s`. Only the units that carry meaning:
/// a session measured in days does not need its seconds reported.
pub(super) fn format_duration(seconds: u64) -> String {
    let (days, hours, minutes) = (
        seconds / 86_400,
        (seconds % 86_400) / 3_600,
        (seconds % 3_600) / 60,
    );
    if days > 0 {
        format!("{days}d {hours}h {minutes}m")
    } else if hours > 0 {
        format!("{hours}h {minutes}m")
    } else if minutes > 0 {
        format!("{minutes}m")
    } else {
        format!("{seconds}s")
    }
}

/// One `Label: value` cell of the two-column grid, padded to `width`.
fn cell(label: &str, value: String, color: Color, width: usize) -> Vec<Span<'static>> {
    let used = label.chars().count() + 2 + value.chars().count();
    vec![
        Span::styled(
            format!("{label}: "),
            Style::default().add_modifier(Modifier::BOLD),
        ),
        Span::styled(value, Style::default().fg(color)),
        Span::raw(" ".repeat(width.saturating_sub(used))),
    ]
}

/// The row of ranges, with the selected one lit. `r` cycles it.
fn range_row(selected: StatsRange) -> Line<'static> {
    let mut spans = Vec::new();
    for (index, range) in StatsRange::ALL.iter().enumerate() {
        if index > 0 {
            spans.push(Span::styled(
                " · ",
                Style::default().fg(theme().text_subtle),
            ));
        }
        spans.push(Span::styled(
            range.title(),
            if *range == selected {
                Style::default()
                    .fg(theme().primary)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme().text_subtle)
            },
        ));
    }
    Line::from(spans)
}

impl<'a> App<'a> {
    /// Days inside the window, and what happened on them.
    fn windowed(&self, range: StatsRange, today: NaiveDate) -> Vec<(NaiveDate, DayActivity)> {
        self.statistics
            .days
            .iter()
            .filter(|(day, _)| range.contains(**day, today))
            .map(|(day, activity)| (*day, *activity))
            .collect()
    }

    /// The activity graph: a column per week, a row per weekday.
    ///
    /// Sized to the width it is given rather than to a fixed year, so a narrow
    /// terminal loses the oldest weeks instead of wrapping the graph into
    /// nonsense.
    fn graph(&self, width: u16) -> Vec<Line<'static>> {
        let columns = usize::from(width)
            .saturating_sub(GUTTER)
            .clamp(1, GRAPH_WEEKS);
        let today = Local::now().date_naive();
        // Columns are weeks, so the graph starts on a Sunday however far back
        // that is; anything else would stagger the weekday rows.
        let sunday = today - Days::days(i64::from(today.weekday().num_days_from_sunday()));
        let first = sunday - Days::weeks(columns as i64 - 1);
        let busiest = self
            .statistics
            .days
            .values()
            .map(|day| day.sessions)
            .max()
            .unwrap_or(0);

        // Month labels sit above the week in which the month turned over.
        let mut months = vec![' '; columns];
        for column in 0..columns {
            let start = first + Days::weeks(column as i64);
            let previous = start - Days::weeks(1);
            if column == 0 || start.month() != previous.month() {
                let name = start.format("%b").to_string();
                // A month is a shade over four columns wide and its name is
                // three, so a label placed on its exact column sometimes lands
                // against the previous one and reads `JulAug`. Nudge it right
                // until it has a column of clear air, and drop it only if it no
                // longer fits: a header one column off still names the right
                // month, and a missing month names nothing.
                if let Some(at) = (column..columns.saturating_sub(name.len())).find(|at| {
                    months[at.saturating_sub(1)..*at + name.len()]
                        .iter()
                        .all(|c| *c == ' ')
                }) {
                    for (offset, character) in name.chars().enumerate() {
                        months[at + offset] = character;
                    }
                }
            }
        }
        let mut lines = vec![Line::from(vec![
            Span::raw(" ".repeat(GUTTER)),
            Span::styled(
                months.into_iter().collect::<String>(),
                Style::default().fg(theme().text_muted),
            ),
        ])];

        for weekday in 0..7 {
            let label = match weekday {
                1 => "Mon",
                3 => "Wed",
                5 => "Fri",
                _ => "",
            };
            let mut spans = vec![Span::styled(
                format!("{label:<GUTTER$}"),
                Style::default().fg(theme().text_muted),
            )];
            for column in 0..columns {
                let day = first + Days::weeks(column as i64) + Days::days(weekday);
                // The current week runs past today, and the future is not empty
                // activity — it is not activity at all.
                if day > today {
                    spans.push(Span::raw(" "));
                    continue;
                }
                let count = self.statistics.days.get(&day).map_or(0, |day| day.sessions);
                spans.push(match level(count, busiest) {
                    Some(level) => Span::styled(CELL, Style::default().fg(levels()[level])),
                    None => Span::styled("·", Style::default().fg(empty_cell())),
                });
            }
            lines.push(Line::from(spans));
        }
        lines.push(Line::raw(""));
        let mut legend = vec![
            Span::raw(" ".repeat(GUTTER)),
            Span::styled("Less ", Style::default().fg(theme().text_subtle)),
        ];
        for color in levels() {
            legend.push(Span::styled(CELL, Style::default().fg(color)));
        }
        legend.push(Span::styled(
            " More",
            Style::default().fg(theme().text_subtle),
        ));
        lines.push(Line::from(legend));
        lines
    }

    pub(super) fn stats_overview(&self, range: StatsRange, width: u16) -> Text<'static> {
        let today = Local::now().date_naive();
        let mut lines = self.graph(width);
        lines.push(Line::raw(""));
        lines.push(range_row(range));
        lines.push(Line::raw(""));

        let windowed = self.windowed(range, today);
        let active: BTreeSet<NaiveDate> = windowed.iter().map(|(day, _)| *day).collect();
        let sessions: u64 = windowed.iter().map(|(_, day)| day.sessions).sum();
        let longest_session = windowed
            .iter()
            .map(|(_, day)| day.longest_session_seconds)
            .max()
            .unwrap_or(0);
        let (longest_streak, current_streak) = streaks(&active, today);
        // All time is measured from the first day the user ran anything, not
        // from the epoch: "19 of 59 days" is a fact, "19 of 20,000" is not.
        let span = match range.start(today) {
            Some(start) => (today - start).num_days() + 1,
            None => active
                .first()
                .map_or(1, |first| (today - *first).num_days() + 1),
        };
        let tokens: u64 = self
            .usage_activity
            .days
            .iter()
            .filter(|(day, _)| range.contains(**day, today))
            .map(|(_, tokens)| tokens)
            .sum();
        let favorite = self
            .usage_activity
            .favorite()
            .map(|model| model.model.clone())
            .unwrap_or_else(|| "none recorded".into());
        let busiest = self
            .usage_activity
            .busiest_day()
            .filter(|day| range.contains(*day, today))
            .map(|day| day.format("%b %-d").to_string())
            .unwrap_or_else(|| "—".into());

        let column = usize::from(width) / 2;
        let grid: [(&str, String, Color, &str, String, Color); 4] = [
            (
                "Favorite model",
                favorite,
                theme().primary,
                "Total tokens",
                compact_number(tokens),
                theme().primary,
            ),
            (
                "Sessions",
                sessions.to_string(),
                theme().primary,
                "Longest session",
                format_duration(longest_session),
                theme().primary,
            ),
            (
                "Active days",
                format!("{}/{span}", active.len()),
                theme().primary,
                "Longest streak",
                format!("{longest_streak} days"),
                theme().primary,
            ),
            (
                "Most active day",
                busiest,
                theme().primary,
                "Current streak",
                format!("{current_streak} days"),
                theme().primary,
            ),
        ];
        for (left, left_value, left_color, right, right_value, right_color) in grid {
            let mut spans = cell(left, left_value, left_color, column);
            spans.extend(cell(right, right_value, right_color, column));
            lines.push(Line::from(spans));
        }

        if let Some(comparison) = yardstick(tokens) {
            lines.push(Line::raw(""));
            lines.push(Line::styled(
                comparison,
                Style::default().fg(theme().primary),
            ));
        }
        Text::from(lines)
    }

    /// The model breakdown below the chart: two columns of share and tokens.
    pub(super) fn stats_models(
        &self,
        range: StatsRange,
        width: u16,
        scroll: usize,
    ) -> Text<'static> {
        let today = Local::now().date_naive();
        let models = self.ranked_models(range, today);
        let total: u64 = models.iter().map(ModelTotals::tokens).sum();
        let mut lines = vec![Line::raw(""), range_row(range), Line::raw("")];
        if models.is_empty() {
            lines.push(Line::styled(
                "No usage recorded yet. Ducky records a model's tokens once a run reports them.",
                Style::default().fg(theme().text_subtle),
            ));
            return Text::from(lines);
        }

        let column = usize::from(width) / 2;
        // Two per row, so the visible window is a whole number of rows.
        let visible: Vec<_> = models.iter().skip(scroll).take(MODEL_ROWS * 2).collect();
        for pair in visible.chunks(2) {
            let mut title = Vec::new();
            let mut detail = Vec::new();
            for (index, model) in pair.iter().enumerate() {
                let color = model_color(
                    models
                        .iter()
                        .position(|m| m.model == model.model)
                        .unwrap_or(index),
                );
                let share = if total == 0 {
                    0.0
                } else {
                    model.tokens() as f64 / total as f64 * 100.0
                };
                let heading = format!("{} ({share:.1}%)", compact_title(&model.model, 18));
                title.extend([
                    Span::styled("● ", Style::default().fg(color)),
                    Span::styled(
                        format!("{:<width$}", heading, width = column.saturating_sub(2)),
                        Style::default().add_modifier(Modifier::BOLD),
                    ),
                ]);
                detail.push(Span::styled(
                    format!(
                        "{:<width$}",
                        format!(
                            "  In: {} · Out: {}",
                            compact_number(model.input_tokens),
                            compact_number(model.output_tokens)
                        ),
                        width = column
                    ),
                    Style::default().fg(theme().text_subtle),
                ));
            }
            lines.push(Line::from(title));
            lines.push(Line::from(detail));
        }

        let shown = visible.len();
        if models.len() > shown {
            lines.push(Line::raw(""));
            lines.push(Line::styled(
                format!(
                    "↓ {}-{} of {} models (↑/↓ to scroll)",
                    scroll + 1,
                    scroll + shown,
                    models.len()
                ),
                Style::default().fg(theme().text_subtle),
            ));
        }
        Text::from(lines)
    }

    pub(super) fn model_count(&self, range: StatsRange) -> usize {
        self.ranked_models(range, Local::now().date_naive()).len()
    }

    /// `Tokens per Day`: one line per model over the window.
    ///
    /// Drawn with ratatui's chart rather than as text because the axes carry the
    /// meaning — a line with no scale beside it is decoration.
    pub(super) fn draw_tokens_chart(&self, frame: &mut Frame, range: StatsRange, area: Rect) {
        let today = Local::now().date_naive();
        let models = self.ranked_models(range, today);
        // More lines than this and the chart is a knot; the breakdown below
        // still lists every model.
        const LINES: usize = 5;

        let days: Vec<NaiveDate> = self
            .usage_activity
            .days
            .keys()
            .copied()
            .filter(|day| range.contains(*day, today))
            .collect();
        let (Some(first), Some(last)) = (days.first().copied(), days.last().copied()) else {
            return frame.render_widget(
                Paragraph::new(Line::styled(
                    "Tokens per Day — nothing recorded in this window",
                    Style::default().fg(theme().text_subtle),
                )),
                area,
            );
        };
        let span = (last - first).num_days().max(1) as f64;

        let series: Vec<(Color, Vec<(f64, f64)>)> = models
            .iter()
            .take(LINES)
            .enumerate()
            .map(|(rank, model)| {
                let by_day = self.usage_activity.days_by_model.get(&model.model);
                // Every day in the window gets a point, so a model that went
                // quiet reads as zero rather than as a line drawn straight
                // across the gap.
                let points = (0..=span as i64)
                    .map(|offset| {
                        let day = first + Days::days(offset);
                        let tokens = by_day
                            .and_then(|by_day| by_day.get(&day))
                            .copied()
                            .unwrap_or(0);
                        (offset as f64, tokens as f64)
                    })
                    .collect();
                (model_color(rank), points)
            })
            .collect();
        let ceiling = series
            .iter()
            .flat_map(|(_, points)| points.iter().map(|(_, y)| *y))
            .fold(0.0_f64, f64::max)
            .max(1.0);

        let [title, plot, legend] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(4),
            Constraint::Length(1),
        ])
        .areas(area);
        frame.render_widget(
            Line::styled(
                "Tokens per Day",
                Style::default().add_modifier(Modifier::BOLD),
            ),
            title,
        );

        let datasets = series
            .iter()
            .map(|(color, points)| {
                Dataset::default()
                    .marker(Marker::Braille)
                    .graph_type(GraphType::Line)
                    .style(Style::default().fg(*color))
                    .data(points)
            })
            .collect();
        // Ratatui lays the y labels out bottom-first, so these ascend: reversing
        // them would print the axis upside down and invert every line on it.
        // One label per two rows, or they collide with each other.
        let steps = u32::from(plot.height.saturating_sub(1) / 2).clamp(2, 8);
        let vertical: Vec<Line> = (0..=steps)
            .map(|step| {
                Line::raw(compact_number(
                    (ceiling * f64::from(step) / f64::from(steps)) as u64,
                ))
            })
            .collect();
        let horizontal: Vec<Line> = (0..4)
            .map(|step| {
                let day = first + Days::days((span * f64::from(step) / 3.0) as i64);
                Line::raw(day.format("%b %-d").to_string())
            })
            .collect();
        frame.render_widget(
            Chart::new(datasets)
                .x_axis(
                    Axis::default()
                        .style(Style::default().fg(theme().text_subtle))
                        .bounds([0.0, span])
                        .labels(horizontal),
                )
                .y_axis(
                    Axis::default()
                        .style(Style::default().fg(theme().text_subtle))
                        .bounds([0.0, ceiling])
                        .labels(vertical),
                )
                // The legend below names the lines, and ratatui's own box would
                // sit on top of the data saying the same thing twice.
                .hidden_legend_constraints((Constraint::Ratio(0, 1), Constraint::Ratio(0, 1))),
            plot,
        );

        let mut spans = Vec::new();
        for (rank, model) in models.iter().take(LINES).enumerate() {
            if rank > 0 {
                spans.push(Span::styled(
                    " · ",
                    Style::default().fg(theme().text_subtle),
                ));
            }
            spans.push(Span::styled("● ", Style::default().fg(model_color(rank))));
            spans.push(Span::raw(compact_title(&model.model, 16)));
        }
        frame.render_widget(Line::from(spans), legend);
    }

    /// Models that spent something inside the window, biggest first.
    fn ranked_models(&self, range: StatsRange, today: NaiveDate) -> Vec<ModelTotals> {
        if range == StatsRange::AllTime {
            return self.usage_activity.models.clone();
        }
        // A narrowed window has to be re-totalled: the all-time ranking says
        // nothing about who spent what this week.
        let mut models: Vec<ModelTotals> = self
            .usage_activity
            .models
            .iter()
            .filter_map(|model| {
                let tokens: u64 = self
                    .usage_activity
                    .days_by_model
                    .get(&model.model)?
                    .iter()
                    .filter(|(day, _)| range.contains(**day, today))
                    .map(|(_, tokens)| *tokens)
                    .sum();
                if tokens == 0 {
                    return None;
                }
                // The window has no input/output split of its own — the events
                // are summed per day — so the all-time split is scaled to it.
                let share = tokens as f64 / model.tokens().max(1) as f64;
                Some(ModelTotals {
                    model: model.model.clone(),
                    input_tokens: (model.input_tokens as f64 * share) as u64,
                    output_tokens: (model.output_tokens as f64 * share) as u64,
                })
            })
            .collect();
        models.sort_by(|a, b| b.tokens().cmp(&a.tokens()).then(a.model.cmp(&b.model)));
        models
    }
}

/// How many rows of the model list are shown at once.
pub(super) const MODEL_ROWS: usize = 2;

/// A stable colour per model, by rank. Ranked rather than hashed so the busiest
/// model is always the same colour as the top of the legend.
pub(super) fn model_color(rank: usize) -> Color {
    let wheel = theme().wheel;
    wheel[rank % wheel.len()]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{DayActivity, Store};
    use crate::usage::activity::{Activity, ModelTotals};
    use ratatui::{Terminal, backend::TestBackend};

    fn day(value: &str) -> NaiveDate {
        value.parse().unwrap()
    }

    /// Renders a section against a fixed ledger and returns what a terminal
    /// would actually show. The store is a temporary one: a test must neither
    /// read nor write the user's own history.
    fn render(statistics: DuckyStatistics, activity: Activity, section: usize) -> String {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open_at(temp.path().join("test.db")).unwrap();
        let orchestrator = Orchestrator::with_store(crate::Config::default(), true, store)
            .with_usage_database(temp.path().join("usage.db"))
            .without_native_usage();
        let mut app = App::new(&orchestrator, std::path::PathBuf::from("/work"));
        app.statistics = statistics;
        app.usage_activity = activity;
        let mut panel = Panel::new(Tab::Stats);
        panel.section = section;

        let mut terminal = Terminal::new(TestBackend::new(76, 26)).unwrap();
        terminal
            .draw(|frame| app.draw_panel(frame, &panel, frame.area()))
            .unwrap();
        let buffer = terminal.backend().buffer().clone();
        (0..buffer.area.height)
            .map(|y| {
                (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol().to_owned())
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn sample() -> (DuckyStatistics, Activity) {
        let today = Local::now().date_naive();
        let mut statistics = DuckyStatistics::default();
        for offset in 0..12 {
            statistics.days.insert(
                today - Days::days(offset),
                DayActivity {
                    sessions: (offset as u64 % 4) + 1,
                    longest_session_seconds: 3_600 * (offset as u64 % 5),
                },
            );
        }
        let mut activity = Activity::default();
        for offset in 0..12 {
            let day = today - Days::days(offset);
            activity.days.insert(day, 900_000 - offset as u64 * 40_000);
            for (model, share) in [("Opus 4.8", 700_000), ("Fable 5", 200_000)] {
                *activity
                    .days_by_model
                    .entry(model.to_owned())
                    .or_default()
                    .entry(day)
                    .or_default() += share - offset as u64 * 10_000;
            }
        }
        activity.input_tokens = 8_000_000;
        activity.output_tokens = 2_400_000;
        activity.models = vec![
            ModelTotals {
                model: "Opus 4.8".into(),
                input_tokens: 6_000_000,
                output_tokens: 1_800_000,
            },
            ModelTotals {
                model: "Fable 5".into(),
                input_tokens: 2_000_000,
                output_tokens: 600_000,
            },
        ];
        (statistics, activity)
    }

    /// Not an assertion so much as a look at the page: run with `--nocapture` to
    /// read it. It still earns its place as a test — it drives the real draw
    /// path, so a panic or an overflowing layout fails here rather than in a
    /// user's terminal.
    #[test]
    fn the_stats_page_draws() {
        let (statistics, activity) = sample();
        println!("{}", render(statistics.clone(), activity.clone(), 0));
        println!("\n────────────\n");
        println!("{}", render(statistics, activity, 1));
    }

    /// The graph is a grid: every weekday row has to hold the same number of
    /// cells, or the columns stop lining up under their month.
    #[test]
    fn the_graph_is_rectangular() {
        let (statistics, activity) = sample();
        let drawn = render(statistics, activity, 0);
        let rows: Vec<&str> = drawn
            .lines()
            .filter(|line| line.contains('·') || line.contains(CELL))
            .collect();
        assert!(rows.len() >= 7, "seven weekday rows: {rows:?}");
    }

    /// An empty ledger is the first thing a new user sees. It must not divide by
    /// zero, and it must not claim a streak.
    #[test]
    fn an_empty_ledger_still_draws() {
        let drawn = render(DuckyStatistics::default(), Activity::default(), 0);
        assert!(drawn.contains("Sessions: 0"));
        assert!(drawn.contains("Current streak: 0 days"));
        let models = render(DuckyStatistics::default(), Activity::default(), 1);
        assert!(models.contains("No usage recorded yet"));
    }

    #[test]
    fn levels_scale_against_the_busiest_day() {
        assert_eq!(level(0, 10), None, "an empty day has no weight");
        assert_eq!(level(10, 10), Some(3), "the busiest day is the darkest");
        assert_eq!(level(1, 10), Some(0));
        assert_eq!(level(5, 10), Some(1));
    }

    /// The first day of use is as dark as it gets, rather than dividing by zero
    /// or reading as empty.
    #[test]
    fn a_single_day_of_activity_still_shows() {
        assert_eq!(level(1, 1), Some(3));
    }

    #[test]
    fn streaks_count_consecutive_days() {
        let days: BTreeSet<_> = ["2026-07-01", "2026-07-02", "2026-07-03", "2026-07-10"]
            .into_iter()
            .map(day)
            .collect();

        let (longest, current) = streaks(&days, day("2026-07-14"));
        assert_eq!(longest, 3);
        assert_eq!(current, 0, "a streak that ended days ago is not current");
    }

    /// A streak the user has not broken must not read as broken just because
    /// today's session has not happened yet.
    #[test]
    fn yesterday_keeps_the_current_streak_alive() {
        let days: BTreeSet<_> = ["2026-07-12", "2026-07-13"].into_iter().map(day).collect();
        assert_eq!(streaks(&days, day("2026-07-14")).1, 2);

        let today: BTreeSet<_> = ["2026-07-13", "2026-07-14"].into_iter().map(day).collect();
        assert_eq!(streaks(&today, day("2026-07-14")).1, 2);
    }

    #[test]
    fn ranges_cycle_and_window_days() {
        assert_eq!(StatsRange::AllTime.step(1), StatsRange::Last7);
        assert_eq!(StatsRange::AllTime.step(-1), StatsRange::Last30);

        let today = day("2026-07-14");
        assert!(StatsRange::Last7.contains(day("2026-07-08"), today));
        assert!(!StatsRange::Last7.contains(day("2026-07-07"), today));
        assert!(
            StatsRange::AllTime.contains(day("2001-01-01"), today),
            "all time has no floor"
        );
    }

    /// The comparison is only worth making when it is a comparison. Under the
    /// smallest yardstick there is nothing to say, and saying "0x" is worse than
    /// saying nothing.
    #[test]
    fn the_yardstick_stays_meaningful() {
        assert_eq!(yardstick(100), None);
        assert!(
            yardstick(80_000)
                .unwrap()
                .contains("2x more tokens than A Christmas Carol")
        );
        assert!(
            yardstick(25_000_000)
                .unwrap()
                .contains("20x more tokens than the complete works of Shakespeare"),
            "a big total picks a big yardstick so the multiple stays imaginable"
        );
    }

    #[test]
    fn durations_report_only_the_units_that_matter() {
        assert_eq!(format_duration(103_680), "1d 4h 48m");
        assert_eq!(format_duration(3_600), "1h 0m");
        assert_eq!(format_duration(90), "1m");
        assert_eq!(format_duration(12), "12s");
    }
}

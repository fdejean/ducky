//! Drawing the diff viewer, and the keys that drive it.

use super::model::{DiffFile, LineKind};
use super::state::{Diff, Pane, Row, View};
use crate::ui::*;

/// The viewer's own keys, listed where they are used. A mode with this many of
/// them has to be able to explain itself without sending anyone to `/help`.
const DIFF_KEYS: &[(&str, &str)] = &[
    ("n / p", "Next / previous file"),
    ("] / [", "Next / previous change"),
    ("↑ / ↓", "Move through the tree"),
    ("← / →", "Collapse / expand"),
    ("⏎ or space", "Fold or unfold what is selected"),
    ("E", "Expand everything"),
    ("tab", "Switch between the tree and the diff"),
    ("b", "Show or hide the file tree"),
    ("v", "Unified or side-by-side"),
    ("w", "Wrap long lines"),
    ("s", "Every file as one patch"),
    ("?", "This list"),
    ("esc / q", "Close"),
];

impl<'a> App<'a> {
    /// Every file this conversation's turns have changed.
    ///
    /// Gathered from the transcript rather than kept alongside it, for the same
    /// reason prompt history is: the runs already hold their edits, a restored
    /// conversation rebuilds them, and a second list is a second thing to keep
    /// true.
    pub(crate) fn conversation_edits(&self) -> Vec<DiffFile> {
        let edits = self
            .entries
            .iter()
            .filter_map(|entry| match entry {
                Entry::Run(run) => Some(run),
                _ => None,
            })
            .flat_map(|run| run.root.descendants())
            .flat_map(|agent| agent.edits())
            .collect::<Vec<_>>();
        super::model::collect(&edits)
    }

    pub(crate) fn open_diff(&mut self) {
        let files = self.conversation_edits();
        if files.is_empty() {
            self.status_card(
                "No changes to show",
                "Nothing in this conversation has reported a file change yet. Codex and \
                 Claude report theirs; Vibe does not yet — see docs/ui-gaps.md.",
            );
            return;
        }
        self.diff = Some(Diff::new(files));
    }

    pub(crate) fn diff_key(&mut self, key: KeyEvent) {
        let Some(diff) = &mut self.diff else {
            return;
        };
        // The help overlay is modal over the viewer: any key puts it away, so
        // nobody has to guess which one does.
        if diff.help {
            diff.help = false;
            return;
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => self.diff = None,
            KeyCode::Char('?') => diff.help = true,
            KeyCode::Tab => diff.toggle_pane(),
            KeyCode::Char('b') => diff.tree = !diff.tree,
            KeyCode::Char('v') => diff.toggle_view(),
            KeyCode::Char('w') => diff.wrap = !diff.wrap,
            KeyCode::Char('s') => diff.single = !diff.single,
            KeyCode::Char('E') => diff.expand_all(),
            KeyCode::Char('n') => diff.step_file(1),
            KeyCode::Char('p') => diff.step_file(-1),
            KeyCode::Char(']') => diff.step_hunk(1),
            KeyCode::Char('[') => diff.step_hunk(-1),
            KeyCode::Enter | KeyCode::Char(' ') => diff.toggle_row(),
            KeyCode::Right => diff.expand(true),
            KeyCode::Left => diff.expand(false),
            // Up and Down mean the tree when the tree has focus, and the diff's
            // scroll when it does not.
            KeyCode::Up if diff.pane == Pane::Tree => diff.step_row(-1),
            KeyCode::Down if diff.pane == Pane::Tree => diff.step_row(1),
            KeyCode::Up => diff.scroll = diff.scroll.saturating_sub(1),
            KeyCode::Down => diff.scroll = diff.scroll.saturating_add(1),
            KeyCode::PageUp => diff.scroll = diff.scroll.saturating_sub(12),
            KeyCode::PageDown => diff.scroll = diff.scroll.saturating_add(12),
            _ => {}
        }
    }

    pub(crate) fn draw_diff(&self, frame: &mut Frame) {
        let Some(diff) = &self.diff else {
            return;
        };
        let area = frame.area();
        frame.render_widget(Clear, area);
        frame.render_widget(
            Block::default().style(Style::default().fg(theme().text).bg(theme().background)),
            area,
        );

        let [body, footer] =
            Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(area);

        // One patch, or a tree beside the file that is selected.
        if diff.single || !diff.tree {
            self.draw_patch(frame, diff, body);
        } else {
            let [tree, patch] =
                Layout::horizontal([Constraint::Length(32), Constraint::Min(20)]).areas(body);
            self.draw_tree(frame, diff, tree);
            self.draw_patch(frame, diff, patch);
        }
        frame.render_widget(Paragraph::new(diff_footer(diff)), footer);
        if diff.help {
            draw_diff_help(frame, area);
        }
    }

    fn draw_tree(&self, frame: &mut Frame, diff: &Diff, area: Rect) {
        let focused = diff.pane == Pane::Tree;
        let rows = diff.rows();
        let items = rows
            .iter()
            .enumerate()
            .map(|(index, row)| {
                let selected = index == diff.row;
                let line = match row {
                    Row::Folder {
                        label,
                        depth,
                        collapsed,
                        ..
                    } => Line::from(vec![
                        Span::raw("  ".repeat(*depth)),
                        Span::styled(
                            format!("{} {label}/", if *collapsed { "▸" } else { "▾" }),
                            Style::default().fg(theme().text_muted),
                        ),
                    ]),
                    Row::File {
                        index: file,
                        label,
                        depth,
                    } => {
                        let file = &diff.files[*file];
                        Line::from(vec![
                            Span::raw("  ".repeat(*depth)),
                            Span::styled(label.clone(), Style::default().fg(theme().text)),
                            Span::raw(" "),
                            Span::styled(
                                format!("+{}", file.added()),
                                Style::default().fg(theme().diff_added),
                            ),
                            Span::raw(" "),
                            Span::styled(
                                format!("-{}", file.removed()),
                                Style::default().fg(theme().diff_removed),
                            ),
                        ])
                    }
                };
                let line = if selected && focused {
                    line.style(Style::default().bg(theme().background_element))
                } else {
                    line
                };
                ListItem::new(line)
            })
            .collect::<Vec<_>>();
        frame.render_widget(List::new(items).block(pane_block("Files", focused)), area);
    }

    fn draw_patch(&self, frame: &mut Frame, diff: &Diff, area: Rect) {
        let focused = diff.pane == Pane::Diff || diff.single;
        // Inside the borders and the padding, less the divider column the two
        // sides share.
        let half = usize::from(area.width.saturating_sub(3)) / 2;
        let (title, lines) = if diff.single {
            (
                "Every change".to_owned(),
                diff.files
                    .iter()
                    .flat_map(|file| {
                        std::iter::once(file_heading(file))
                            .chain(file_lines(diff, file, None, half))
                    })
                    .collect::<Vec<_>>(),
            )
        } else {
            match diff.selected() {
                Some(file) => (
                    file.path.clone(),
                    file_lines(diff, file, Some(diff.hunk), half).collect(),
                ),
                None => (
                    "Files".to_owned(),
                    vec![Line::styled(
                        "  Select a file",
                        Style::default().fg(theme().text_subtle),
                    )],
                ),
            }
        };
        let paragraph = Paragraph::new(lines)
            .block(pane_block(&title, focused))
            .scroll((diff.scroll, 0));
        let paragraph = if diff.wrap {
            paragraph.wrap(Wrap { trim: false })
        } else {
            paragraph
        };
        frame.render_widget(paragraph, area);
    }
}

fn pane_block(title: &str, focused: bool) -> Block<'static> {
    Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(if focused {
            theme().border_active
        } else {
            theme().border_subtle
        }))
        .title(Span::styled(
            format!(" {} ", compact_title(title, 60)),
            Style::default().fg(if focused {
                theme().primary
            } else {
                theme().text_muted
            }),
        ))
}

fn file_heading(file: &DiffFile) -> Line<'static> {
    Line::from(vec![
        Span::styled(
            file.path.clone(),
            Style::default()
                .fg(theme().text)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("  +{} -{}", file.added(), file.removed()),
            Style::default().fg(theme().text_subtle),
        ),
    ])
}

/// One file's hunks as drawn lines. `selected` marks the hunk `]`/`[` is on.
///
/// `half` is the width one side of the split view gets, and is what keeps the
/// divider in the same column on every row.
fn file_lines<'f>(
    diff: &'f Diff,
    file: &'f DiffFile,
    selected: Option<usize>,
    half: usize,
) -> Box<dyn Iterator<Item = Line<'static>> + 'f> {
    if file.deleted {
        return Box::new(std::iter::once(Line::styled(
            "  file deleted",
            Style::default().fg(theme().diff_removed),
        )));
    }
    if diff.folded(&file.path) {
        return Box::new(std::iter::once(Line::styled(
            format!("  ▸ {} hunks folded", file.hunks.len()),
            Style::default().fg(theme().text_subtle),
        )));
    }
    let split = diff.view == View::Split;
    let positioned = file.positioned;
    Box::new(
        file.hunks
            .iter()
            .enumerate()
            .flat_map(move |(index, hunk)| {
                let header = hunk.header.clone().unwrap_or_else(|| {
                    // Claude reports a fragment and never says where it landed,
                    // so the header says that rather than inventing an `@@`.
                    "@@ position not reported @@".to_owned()
                });
                let marker = if selected == Some(index) {
                    "▸ "
                } else {
                    "  "
                };
                let head = Line::from(vec![
                    Span::styled(marker, Style::default().fg(theme().primary)),
                    Span::styled(header, Style::default().fg(theme().diff_hunk_header)),
                ]);
                let body: Vec<Line<'static>> = if split {
                    super::model::split_rows(hunk)
                        .into_iter()
                        .map(|(old, new)| split_line(old, new, positioned, half))
                        .collect()
                } else {
                    hunk.lines
                        .iter()
                        .map(|line| draw_line(line, positioned))
                        .collect()
                };
                std::iter::once(head).chain(body)
            }),
    )
}

fn line_style(kind: LineKind) -> (&'static str, Style) {
    match kind {
        LineKind::Added => (
            "+",
            Style::default()
                .fg(theme().diff_added)
                .bg(theme().diff_added_bg),
        ),
        LineKind::Removed => (
            "-",
            Style::default()
                .fg(theme().diff_removed)
                .bg(theme().diff_removed_bg),
        ),
        LineKind::Context => (" ", Style::default().fg(theme().diff_context)),
    }
}

/// One line of a hunk, unified.
///
/// The gutter is drawn only where the provider said where the line sits — a
/// number Ducky made up would be read as a fact — and it numbers the new file,
/// which is the one the reader is about to open.
fn draw_line(line: &super::model::DiffLine, positioned: bool) -> Line<'static> {
    let (sign, style) = line_style(line.kind);
    let mut spans = Vec::new();
    if positioned {
        spans.push(Span::styled(
            match line.new.or(line.old) {
                Some(number) => format!("{number:>4} "),
                None => "     ".to_owned(),
            },
            Style::default().fg(theme().diff_line_number),
        ));
    }
    spans.push(Span::styled(format!("{sign}{}", line.text), style));
    Line::from(spans)
}

/// One row of the side-by-side view: what was there, and what is there now.
fn split_line(
    old: Option<&super::model::DiffLine>,
    new: Option<&super::model::DiffLine>,
    positioned: bool,
    half: usize,
) -> Line<'static> {
    let mut spans = side(old, positioned, half, true);
    spans.push(Span::styled(
        "│",
        Style::default().fg(theme().border_subtle),
    ));
    spans.extend(side(new, positioned, half, false));
    Line::from(spans)
}

/// One half of a side-by-side row, padded to `half` so the divider stays in the
/// same column on every row.
///
/// A half with no line is blank: there was nothing there, and filling it with a
/// `~` or the neighbouring line would be Ducky inventing content.
fn side(
    line: Option<&super::model::DiffLine>,
    positioned: bool,
    half: usize,
    left: bool,
) -> Vec<Span<'static>> {
    let Some(line) = line else {
        return vec![Span::raw(" ".repeat(half))];
    };
    let gutter = match (positioned, if left { line.old } else { line.new }) {
        (true, Some(number)) => format!("{number:>4} "),
        (true, None) => "     ".to_owned(),
        (false, _) => String::new(),
    };
    let room = half.saturating_sub(gutter.chars().count() + 1);
    let text = compact_title(&line.text, room);
    let padding = room.saturating_sub(text.chars().count());
    let (sign, style) = line_style(line.kind);
    vec![
        Span::styled(gutter, Style::default().fg(theme().diff_line_number)),
        Span::styled(format!("{sign}{text}"), style),
        Span::raw(" ".repeat(padding)),
    ]
}

fn diff_footer(diff: &Diff) -> Line<'static> {
    let files = diff.files.len();
    let added: usize = diff.files.iter().map(DiffFile::added).sum();
    let removed: usize = diff.files.iter().map(DiffFile::removed).sum();
    let view = match diff.view {
        View::Unified => "unified",
        View::Split => "split",
    };
    Line::from(vec![
        Span::styled(
            format!(" {files} file(s) "),
            Style::default().fg(theme().text_muted),
        ),
        Span::styled(format!("+{added}"), Style::default().fg(theme().diff_added)),
        Span::raw(" "),
        Span::styled(
            format!("-{removed}"),
            Style::default().fg(theme().diff_removed),
        ),
        Span::styled(
            format!("  ·  {view}  ·  n/p file · ][ change · ? keys · esc close"),
            Style::default().fg(theme().text_subtle),
        ),
    ])
}

fn draw_diff_help(frame: &mut Frame, area: Rect) {
    let width = 46u16.min(area.width.saturating_sub(4));
    let height = (DIFF_KEYS.len() as u16 + 2).min(area.height.saturating_sub(2));
    let rect = Rect {
        x: area.x + (area.width.saturating_sub(width)) / 2,
        y: area.y + (area.height.saturating_sub(height)) / 2,
        width,
        height,
    };
    let lines = DIFF_KEYS
        .iter()
        .map(|(key, description)| {
            Line::from(vec![
                Span::styled(format!("{key:<12}"), Style::default().fg(theme().primary)),
                Span::styled(*description, Style::default().fg(theme().text)),
            ])
        })
        .collect::<Vec<_>>();
    frame.render_widget(Clear, rect);
    frame.render_widget(
        Paragraph::new(lines).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(theme().border_active))
                .style(Style::default().bg(theme().background_panel))
                .padding(Padding::horizontal(1))
                .title(Span::styled(
                    " Diff keys ",
                    Style::default().fg(theme().primary),
                )),
        ),
        rect,
    );
}

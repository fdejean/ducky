//! The overlay panel: its tabs, its keys, and the five pages it draws.

use super::*;

/// Pages of the interactive panel that `/status` and its siblings open over the
/// transcript.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Tab {
    Status,
    Stats,
    Providers,
    Usage,
    Agents,
    Config,
}

/// The panel keeps its own scroll position. `draw` measures the rendered content
/// and owns the upper bound, so key handling never has to guess the height.
pub(super) struct Panel {
    pub(super) tab: Tab,
    pub(super) section: usize,
    pub(super) scroll: Cell<u16>,
    pub(super) maximum_scroll: Cell<u16>,
    /// The window Stats reports over. Kept on the panel rather than on the app
    /// because it is a way of looking at the numbers, not one of the numbers.
    pub(super) range: StatsRange,
}

/// What one round of probing the providers learned.
///
/// The health check and the account quota are asked for together and land
/// together, so they travel as one value rather than as a bare pair.
pub(super) struct StatusRefresh {
    pub(super) statuses: BTreeMap<ProviderId, crate::ProviderStatus>,
    pub(super) quota: BTreeMap<ProviderId, ProviderMetadata>,
}
pub(super) const MINIMUM_PANEL_WIDTH: u16 = 24;
pub(super) const MINIMUM_PANEL_HEIGHT: u16 = 8;

/// The panel tracks the terminal instead of assuming a size: it keeps a side
/// margin, leaves room above for the tail of the transcript when the terminal is
/// tall enough, and takes the whole area on a small one rather than clipping.
pub(super) fn panel_area(area: Rect) -> Rect {
    let horizontal = if area.width >= 60 { 2 } else { 0 };
    let top = if area.height >= 24 {
        (area.height / 6).min(6)
    } else {
        0
    };
    Rect {
        x: area.x + horizontal,
        y: area.y + top,
        width: area.width.saturating_sub(horizontal * 2),
        height: area.height.saturating_sub(top),
    }
}

/// One row of selectable titles; the active one is reversed out of the surface,
/// as in a tab strip.
pub(super) fn tab_row<'a>(titles: impl Iterator<Item = &'a str>, selected: usize) -> Line<'static> {
    let mut spans = Vec::new();
    for (index, title) in titles.enumerate() {
        let style = if index == selected {
            Style::default()
                .fg(theme().selected_text)
                .bg(theme().primary)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme().text_muted)
        };
        spans.push(Span::styled(format!(" {title} "), style));
        spans.push(Span::raw(" "));
    }
    Line::from(spans)
}

/// The key hints shorten with the terminal rather than being cut off mid-word.
///
/// They are per-tab because `r` is not one key: it refreshes provider status
/// everywhere except Stats, which has nothing live to refresh and spends it on
/// the date window instead.
pub(super) fn panel_hint(tab: Tab, width: u16) -> &'static str {
    let width = usize::from(width);
    let candidates: [&'static str; 3] = match tab {
        Tab::Stats => [
            "←/→/tab to switch · s for section · r to cycle dates · esc to close",
            "←/→ tabs · s section · r dates · esc",
            "←/→ · r · esc",
        ],
        _ if !tab.sections().is_empty() => [
            "←/→/tab to switch · s for section · ↑↓ to scroll · esc to close",
            "←/→ tabs · s section · ↑↓ scroll · esc",
            "←/→ · s · esc",
        ],
        _ => [
            "←/→/tab to switch · ↑↓ to scroll · r to refresh · esc to close",
            "←/→ tabs · ↑↓ scroll · r refresh · esc",
            "←/→ · r · esc",
        ],
    };
    candidates
        .into_iter()
        .find(|hint| hint.chars().count() <= width)
        .unwrap_or("")
}

pub(super) fn heading(title: &str) -> Line<'static> {
    Line::styled(
        title.to_owned(),
        Style::default()
            .fg(theme().primary)
            .add_modifier(Modifier::BOLD),
    )
}

/// Label column, wide enough for the longest field on any tab so values line up
/// across them.
pub(super) const LABEL_WIDTH: usize = 22;

/// `Label                 value`. A label at or past the column keeps a space of
/// its own instead of running into the value.
pub(super) fn row(label: &str, value: String, color: Color) -> Line<'static> {
    let mut label = format!("{label:<LABEL_WIDTH$}");
    if !label.ends_with(' ') {
        label.push(' ');
    }
    Line::from(vec![
        Span::styled(label, Style::default().add_modifier(Modifier::BOLD)),
        Span::styled(value, Style::default().fg(color)),
    ])
}
impl<'a> App<'a> {
    pub(super) fn panel_key(&mut self, key: KeyEvent) {
        let Some(panel) = self.panel.as_mut() else {
            return;
        };
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => self.panel = None,
            // Stats has no live figures to fetch, so `r` moves the date window.
            KeyCode::Char('r') if panel.tab == Tab::Stats => {
                panel.range = panel.range.step(1);
                panel.scroll.set(0);
            }
            KeyCode::Char('r') => self.refresh_status(),
            // Shift+arrows move within a tab's sections; plain arrows move tabs.
            KeyCode::Left if shift => panel.cycle_section(-1),
            KeyCode::Right if shift => panel.cycle_section(1),
            KeyCode::Char('s') => panel.cycle_section(1),
            KeyCode::Tab | KeyCode::Right => panel.cycle_tab(1),
            KeyCode::BackTab | KeyCode::Left => panel.cycle_tab(-1),
            KeyCode::Up | KeyCode::Char('k') => panel.scroll_by(-1),
            KeyCode::Down | KeyCode::Char('j') => panel.scroll_by(1),
            KeyCode::PageUp => panel.scroll_by(-10),
            KeyCode::PageDown => panel.scroll_by(10),
            KeyCode::Home => panel.scroll.set(0),
            KeyCode::End => panel.scroll_to_end(),
            KeyCode::Char(digit @ '1'..='6') => {
                let index = digit.to_digit(10).unwrap_or(1) as usize - 1;
                panel.select(Tab::ALL[index.min(Tab::ALL.len() - 1)]);
            }
            _ => {}
        }
    }
    pub(super) fn refresh_status(&mut self) {
        self.reload_usage();
        self.reload_statistics();
        if self.status_refresh.is_some() {
            self.status = "provider status refresh already running".into();
            return;
        }
        self.status = "refreshing provider status".into();
        let statuses = self.orchestrator.spawn_statuses();
        let commands = self.orchestrator.provider_commands();
        let cwd = self.cwd.clone();
        let native_usage_enabled = self.orchestrator.native_usage_enabled();
        self.status_refresh = Some(tokio::spawn(async move {
            let native_usage = async {
                if native_usage_enabled {
                    usage::native::probe_all(&commands, &cwd).await
                } else {
                    BTreeMap::new()
                }
            };
            let (statuses, quota) = tokio::join!(statuses, native_usage);
            StatusRefresh {
                statuses: statuses.unwrap_or_default(),
                quota,
            }
        }));
    }
    pub(super) async fn finish_status_refresh(&mut self) -> bool {
        let Some(refresh) = self.status_refresh.take_if(|refresh| refresh.is_finished()) else {
            return false;
        };
        match refresh.await {
            Ok(refreshed) => {
                self.provider_statuses = refreshed.statuses;
                for (provider, metadata) in refreshed.quota {
                    self.quota.insert(provider, metadata);
                }
                // Routing consumes the same observed quota the panel draws.
                self.orchestrator.update_quota(&self.quota);
                self.status_refreshed_at = Some(Instant::now());
                self.status = "status refreshed".into();
            }
            Err(error) => self.status = format!("status refresh failed: {error}"),
        }
        true
    }
    pub(super) fn reload_usage(&mut self) {
        // One connection for both: they read the same ledger, and which ledger
        // that is belongs to the orchestrator — so a test can be given its own
        // rather than folding in whoever ran it. See AGENTS.md.
        let ledger = match self.orchestrator.usage_database() {
            Ok(ledger) => ledger,
            Err(error) => {
                self.status = format!("usage unavailable: {error}");
                return;
            }
        };
        match usage::summaries_at(&ledger) {
            Ok(rows) => {
                self.observed_usage = rows.into_iter().map(|row| (row.provider, row)).collect();
            }
            Err(error) => self.status = format!("usage unavailable: {error}"),
        }
        // Stats reads the same events sliced by day and model. A failure here is
        // reported but not fatal: an empty graph beats no panel.
        match usage::activity::rows_at(&ledger) {
            Ok(rows) => self.usage_activity = usage::activity::fold(rows),
            Err(error) => self.status = format!("activity unavailable: {error}"),
        }
    }
    pub(super) fn reload_statistics(&mut self) {
        match self.orchestrator.statistics() {
            Ok(statistics) => self.statistics = statistics,
            Err(error) => self.status = format!("statistics unavailable: {error}"),
        }
    }

    pub(super) fn draw_panel(&self, frame: &mut Frame, panel: &Panel, area: Rect) {
        frame.render_widget(Clear, area);
        frame.render_widget(
            Block::default().style(
                Style::default()
                    .fg(theme().text)
                    .bg(theme().background_panel),
            ),
            area,
        );
        if area.width < MINIMUM_PANEL_WIDTH || area.height < MINIMUM_PANEL_HEIGHT {
            frame.render_widget(
                Paragraph::new("Terminal too small for the panel. Esc to close.")
                    .wrap(Wrap { trim: false })
                    .style(Style::default().fg(theme().warning)),
                area,
            );
            return;
        }
        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(self.surface_border(theme().border_active)))
            .title(Span::styled(
                format!(" Ducky v{} ", env!("CARGO_PKG_VERSION")),
                Style::default()
                    .fg(theme().primary)
                    .add_modifier(Modifier::BOLD),
            ))
            .padding(Padding::horizontal(1));
        let inner = block.inner(area);
        frame.render_widget(block, area);

        let sections = panel.tab.sections();
        let section_height = if sections.is_empty() { 0 } else { 2 };
        let [tabs, section_row, content, indicator, footer] = Layout::vertical([
            Constraint::Length(2),
            Constraint::Length(section_height),
            Constraint::Min(1),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .areas(inner);

        frame.render_widget(
            Paragraph::new(tab_row(
                Tab::ALL.iter().map(|tab| tab.title()),
                panel.tab.index(),
            )),
            tabs,
        );
        if !sections.is_empty() {
            frame.render_widget(
                Paragraph::new(tab_row(sections.iter().copied(), panel.section)),
                section_row,
            );
        }

        // Stats draws itself: its graph and chart are laid out against a Rect
        // and must not be word-wrapped like prose. Every other tab is prose.
        if panel.tab == Tab::Stats {
            self.draw_stats(frame, panel, content);
        } else {
            let text =
                Paragraph::new(self.panel_text(panel, content.width)).wrap(Wrap { trim: false });
            let maximum_scroll =
                wrapped_height(&text, content.width).saturating_sub(content.height);
            panel.maximum_scroll.set(maximum_scroll);
            let offset = panel.scroll.get().min(maximum_scroll);
            panel.scroll.set(offset);
            frame.render_widget(text.scroll((offset, 0)), content);
        }

        let offset = panel.scroll.get();
        let hidden_below = panel.maximum_scroll.get().saturating_sub(offset);
        let mut marks = Vec::new();
        if offset > 0 {
            marks.push(format!("↑ {offset} more above"));
        }
        if hidden_below > 0 {
            marks.push(format!("↓ {hidden_below} more below"));
        }
        frame.render_widget(
            Line::styled(marks.join(" · "), Style::default().fg(theme().text_subtle)),
            indicator,
        );
        frame.render_widget(
            Line::styled(
                panel_hint(panel.tab, footer.width),
                Style::default().fg(theme().text_subtle),
            ),
            footer,
        );
    }

    /// Stats' two sections. Overview is text the moment the graph is built, but
    /// Models needs a chart with real axes, so the two are laid out separately.
    fn draw_stats(&self, frame: &mut Frame, panel: &Panel, area: Rect) {
        if panel.section == 0 {
            // Not wrapped: the graph is a grid, and a wrapped grid is noise. A
            // short terminal scrolls the page instead of reflowing it.
            let text = self.stats_overview(panel.range, area.width);
            let height = u16::try_from(text.lines.len()).unwrap_or(u16::MAX);
            let maximum_scroll = height.saturating_sub(area.height);
            panel.maximum_scroll.set(maximum_scroll);
            let offset = panel.scroll.get().min(maximum_scroll);
            panel.scroll.set(offset);
            frame.render_widget(Paragraph::new(text).scroll((offset, 0)), area);
            return;
        }
        // The chart gets what is left once the breakdown has the rows it needs,
        // and is dropped entirely rather than drawn too short to read.
        let chart_height = area.height.saturating_sub(9).min(14);
        let [chart, breakdown] =
            Layout::vertical([Constraint::Length(chart_height), Constraint::Min(0)]).areas(area);
        if chart_height >= 6 {
            self.draw_tokens_chart(frame, panel.range, chart);
        }
        // The list scrolls a model at a time, and stops once the last one is on
        // screen rather than scrolling into empty rows.
        let models = self.model_count(panel.range);
        panel
            .maximum_scroll
            .set(u16::try_from(models.saturating_sub(MODEL_ROWS * 2)).unwrap_or(u16::MAX));
        let offset = panel.scroll.get().min(panel.maximum_scroll.get());
        panel.scroll.set(offset);
        frame.render_widget(
            Paragraph::new(self.stats_models(panel.range, breakdown.width, usize::from(offset))),
            breakdown,
        );
    }

    /// The text of every tab that is only text. Stats is not: see `draw_stats`.
    pub(super) fn panel_text(&self, panel: &Panel, width: u16) -> Text<'static> {
        match panel.tab {
            Tab::Status => self.status_text(),
            Tab::Stats => self.stats_overview(panel.range, width),
            Tab::Providers => self.providers_text(width),
            Tab::Usage => self.usage_text(width),
            Tab::Agents => self.agents_text(),
            Tab::Config => self.config_text(panel.section),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panel_tabs_cycle_in_both_directions() {
        let mut panel = Panel::new(Tab::Status);
        panel.cycle_tab(-1);
        assert_eq!(panel.tab, Tab::Config);
        panel.cycle_tab(1);
        assert_eq!(panel.tab, Tab::Status);
    }

    #[test]
    fn switching_tabs_resets_scroll_and_section() {
        let mut panel = Panel::new(Tab::Config);
        panel.cycle_section(1);
        panel.maximum_scroll.set(20);
        panel.scroll_by(5);
        assert_eq!(panel.section, 1);
        assert_eq!(panel.scroll.get(), 5);
        panel.select(Tab::Usage);
        assert_eq!(panel.section, 0);
        assert_eq!(panel.scroll.get(), 0);
    }

    #[test]
    fn sections_cycle_only_on_tabs_that_have_them() {
        let mut usage = Panel::new(Tab::Usage);
        usage.cycle_section(1);
        assert_eq!(usage.section, 0);

        let mut config = Panel::new(Tab::Config);
        config.cycle_section(-1);
        assert_eq!(config.section, Tab::Config.sections().len() - 1);
    }

    #[test]
    fn panel_scroll_stays_within_the_measured_content() {
        let panel = Panel::new(Tab::Providers);
        panel.maximum_scroll.set(7);
        panel.scroll_by(100);
        assert_eq!(panel.scroll.get(), 7);
        panel.scroll_by(-100);
        assert_eq!(panel.scroll.get(), 0);
        panel.scroll_to_end();
        assert_eq!(panel.scroll.get(), 7);
    }

    #[test]
    fn panel_fits_inside_the_terminal_at_every_size() {
        for width in [20_u16, 40, 80, 200] {
            for height in [6_u16, 10, 24, 60] {
                let area = Rect::new(0, 0, width, height);
                let panel = panel_area(area);
                assert!(panel.right() <= area.right(), "{width}x{height}");
                assert!(panel.bottom() <= area.bottom(), "{width}x{height}");
            }
        }
    }

    #[test]
    fn panel_lets_the_transcript_peek_above_on_a_tall_terminal() {
        let tall = panel_area(Rect::new(0, 0, 100, 40));
        assert!(tall.y > 0);
        // A short terminal spends every row on the panel instead.
        assert_eq!(panel_area(Rect::new(0, 0, 80, 12)).y, 0);
    }

    #[test]
    fn panel_hints_shorten_instead_of_being_clipped() {
        for width in [0_u16, 13, 38, 62, 200] {
            for tab in Tab::ALL {
                let hint = panel_hint(tab, width);
                assert!(
                    hint.chars().count() <= usize::from(width),
                    "{hint:?} overflows {width} columns"
                );
            }
        }
        assert!(panel_hint(Tab::Providers, 200).contains("r to refresh"));
        assert!(panel_hint(Tab::Config, 40).contains('s'));
    }

    /// `r` means two different things, and the hint has to say which. Stats has
    /// no live figures to refresh, so it spends the key on the date window.
    #[test]
    fn stats_offers_the_date_window_where_other_tabs_offer_a_refresh() {
        assert!(panel_hint(Tab::Stats, 200).contains("cycle dates"));
        assert!(!panel_hint(Tab::Stats, 200).contains("refresh"));
    }
}

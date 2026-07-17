//! Quota bars and the small numbers printed beside them.

use super::*;

/// Where the thresholds sit is this view's call; which colours say "fine",
/// "watch it" and "nearly gone" is the theme's.
pub(super) fn quota_color(percent: f64) -> Color {
    if percent >= 85.0 {
        theme().error
    } else if percent >= 60.0 {
        theme().warning
    } else {
        theme().success
    }
}

/// Windows worth a row: measured ones first, capped so a provider that reports
/// many buckets cannot push the others off screen.
pub(super) fn visible_windows(windows: &[QuotaWindow]) -> Vec<&QuotaWindow> {
    const MAXIMUM: usize = 4;
    let (measured, unmeasured): (Vec<_>, Vec<_>) = windows
        .iter()
        .partition(|window| window.used_percent.is_some());
    measured
        .into_iter()
        .chain(unmeasured)
        .take(MAXIMUM)
        .collect()
}

pub(super) const BAR_WIDTH: u16 = 12;

/// `  weekly Opus    ████░░░░░░░░  34%  resets in 2d 4h`
pub(super) fn quota_line(window: &QuotaWindow, width: u16) -> Line<'static> {
    let color = window
        .used_percent
        .map(quota_color)
        .unwrap_or(theme().text_subtle);
    let mut spans = vec![
        Span::raw("  "),
        Span::styled(
            format!("{:<16}", compact_title(&window.label, 16)),
            Style::default().fg(theme().text_muted),
        ),
    ];
    spans.extend(quota_bar(window.used_percent, BAR_WIDTH, color));
    let percent = window
        .used_percent
        .map(|percent| format!("{percent:.0}%"))
        .unwrap_or_else(|| "—".into());
    spans.push(Span::styled(
        format!(" {percent:>4} used"),
        Style::default().fg(color).add_modifier(Modifier::BOLD),
    ));
    let detail = quota_detail(window);
    // Only spend the remaining columns on the reset/window detail when they fit.
    if !detail.is_empty() && width >= 44 + detail.chars().count() as u16 {
        spans.push(Span::styled(
            format!("  {detail}"),
            Style::default().fg(theme().text_subtle),
        ));
    }
    Line::from(spans)
}

pub(super) fn quota_bar(percent: Option<f64>, width: u16, color: Color) -> Vec<Span<'static>> {
    let width = usize::from(width);
    let Some(percent) = percent else {
        return vec![Span::styled(
            "░".repeat(width),
            Style::default().fg(theme().text_subtle),
        )];
    };
    // Any measured usage keeps at least one cell, so a small percentage never
    // renders as the empty bar that means "unknown".
    let scaled = ((percent / 100.0) * width as f64).round() as usize;
    let filled = if percent > 0.0 {
        scaled.clamp(1, width)
    } else {
        0
    };
    vec![
        Span::styled("█".repeat(filled), Style::default().fg(color)),
        Span::styled(
            "░".repeat(width - filled),
            Style::default().fg(theme().text_subtle),
        ),
    ]
}

/// Reset time relative to now; provider-specific window length as a fallback.
pub(super) fn quota_detail(window: &QuotaWindow) -> String {
    if let Some(resets_at) = window.resets_at {
        let remaining = resets_at - chrono::Utc::now().timestamp();
        return if remaining <= 0 {
            "resets now".into()
        } else {
            format!("resets in {}", format_countdown(remaining))
        };
    }
    window
        .window_minutes
        .map(|minutes| format!("{} window", format_countdown(minutes as i64 * 60)))
        .unwrap_or_default()
}

pub(super) fn format_countdown(seconds: i64) -> String {
    let minutes = seconds / 60;
    let (days, hours, minutes) = (minutes / 1440, (minutes % 1440) / 60, minutes % 60);
    if days > 0 {
        format!("{days}d {hours}h")
    } else if hours > 0 {
        format!("{hours}h {minutes:02}m")
    } else {
        format!("{}m", minutes.max(1))
    }
}

pub(super) fn observed_usage_label(summary: &UsageSummary) -> String {
    let tokens = summary
        .input_tokens
        .saturating_add(summary.output_tokens)
        .saturating_add(summary.cache_tokens);
    format!(
        "local: {} req · {} tokens",
        summary.requests,
        compact_number(tokens)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(label: &str, used_percent: Option<f64>) -> QuotaWindow {
        QuotaWindow {
            label: label.into(),
            used_percent,
            window_minutes: None,
            resets_at: None,
            source: crate::usage::quota::QuotaSource::ProviderReported,
        }
    }

    #[test]
    fn quota_bar_fills_proportionally_and_stays_small() {
        let spans = quota_bar(Some(50.0), BAR_WIDTH, theme().success);
        let rendered = spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect::<String>();
        assert_eq!(rendered, "██████░░░░░░");
        assert_eq!(rendered.chars().count(), usize::from(BAR_WIDTH));
    }

    #[test]
    fn unknown_percentage_renders_an_empty_bar_not_zero_percent() {
        let line = quota_line(&window("current week", None), 80);
        let rendered = line.to_string();
        assert!(rendered.contains('░') && !rendered.contains('█'));
        assert!(rendered.contains("— used"));
        assert!(!rendered.contains("0%"));
    }

    #[test]
    fn measured_windows_are_shown_first_and_capped() {
        let windows = vec![
            window("a", None),
            window("b", Some(10.0)),
            window("c", Some(20.0)),
            window("d", Some(30.0)),
            window("e", Some(40.0)),
            window("f", Some(50.0)),
        ];
        let visible = visible_windows(&windows);
        assert_eq!(visible.len(), 4);
        assert_eq!(
            visible.iter().map(|w| w.label.as_str()).collect::<Vec<_>>(),
            ["b", "c", "d", "e"]
        );
    }

    #[test]
    fn narrow_terminals_drop_the_reset_detail_instead_of_overflowing() {
        let mut window = window("current session", Some(48.0));
        window.resets_at = Some(chrono::Utc::now().timestamp() + 3 * 3600);
        assert!(quota_line(&window, 80).to_string().contains("resets in 3h"));
        let narrow = quota_line(&window, 40);
        assert!(!narrow.to_string().contains("resets"));
        assert!(narrow.width() <= 40);
    }

    #[test]
    fn countdown_is_compact() {
        assert_eq!(format_countdown(30), "1m");
        assert_eq!(format_countdown(3 * 3600 + 300), "3h 05m");
        assert_eq!(format_countdown(50 * 3600), "2d 2h");
    }

    #[test]
    fn status_usage_label_combines_persisted_tokens() {
        let summary = UsageSummary {
            provider: ProviderId::Claude,
            requests: 3,
            input_tokens: 600,
            output_tokens: 400,
            cache_tokens: 2_000,
            cost_usd: 0.0,
            last_used: chrono::Utc::now(),
            reset_at: None,
            limit_status: None,
        };
        assert_eq!(observed_usage_label(&summary), "local: 3 req · 3.0k tokens");
    }
}

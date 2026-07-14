//! Formatting primitives shared by every view: names, colours, durations, sizes.

use super::*;

pub(super) fn format_elapsed(duration: Duration) -> String {
    let seconds = duration.as_secs();
    if seconds >= 60 {
        format!("{}m {:02}s", seconds / 60, seconds % 60)
    } else {
        format!("{seconds}s")
    }
}

pub(super) fn provider_title(provider: ProviderId) -> &'static str {
    match provider {
        ProviderId::Claude => "Claude",
        ProviderId::Codex => "Codex",
        ProviderId::Gemini => "Gemini",
        ProviderId::Mistral => "Vibe",
    }
}

pub(super) fn compact_title(value: &str, maximum: usize) -> String {
    let value = value.split_whitespace().collect::<Vec<_>>().join(" ");
    if value.chars().count() <= maximum {
        return value;
    }
    value
        .chars()
        .take(maximum.saturating_sub(1))
        .chain(std::iter::once('…'))
        .collect()
}

pub(super) fn provider_color(provider: ProviderId) -> Color {
    match provider {
        ProviderId::Claude => Color::Magenta,
        ProviderId::Codex => Color::Green,
        ProviderId::Gemini => Color::Blue,
        ProviderId::Mistral => Color::Yellow,
    }
}

/// The visual height a wrapped paragraph will occupy, measured with the same
/// word wrapping it renders with. Dividing each line's width by the available
/// columns undercounts, because a word too long for the remaining columns moves
/// to the next row rather than being split there; an undercounted maximum leaves
/// the end of a long transcript unreachable by scrolling.
pub(super) fn wrapped_height(paragraph: &Paragraph<'_>, width: u16) -> u16 {
    u16::try_from(paragraph.line_count(width.max(1))).unwrap_or(u16::MAX)
}

pub(super) fn compact_number(value: u64) -> String {
    if value >= 1_000_000 {
        format!("{:.1}m", value as f64 / 1_000_000.0)
    } else if value >= 1_000 {
        format!("{:.1}k", value as f64 / 1_000.0)
    } else {
        value.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn elapsed_time_is_human_readable() {
        assert_eq!(format_elapsed(Duration::from_secs(9)), "9s");
        assert_eq!(format_elapsed(Duration::from_secs(65)), "1m 05s");
    }
    #[test]
    fn session_titles_are_compact_and_single_line() {
        assert_eq!(compact_title("fix\n  the parser", 20), "fix the parser");
        assert_eq!(
            compact_title("a very long provider session title", 12),
            "a very long…"
        );
    }

    #[test]
    fn wrapped_height_fits_render_areas() {
        let text = Text::from(vec![Line::raw("123456789"), Line::raw("")]);
        let paragraph = Paragraph::new(text).wrap(Wrap { trim: false });
        assert_eq!(wrapped_height(&paragraph, 4), 4);
    }

    #[test]
    fn wrapped_height_counts_the_rows_word_wrapping_actually_uses() {
        // Four words of three columns each fit two per row, so the line occupies
        // two rows even though its 15 columns divide into a single row of 16.
        let paragraph =
            Paragraph::new(Text::from(Line::raw("aaa bbb ccc ddd"))).wrap(Wrap { trim: false });

        assert_eq!(wrapped_height(&paragraph, 8), 2);
        assert_eq!(
            wrapped_height(&paragraph, 16),
            1,
            "a line that fits stays on one row"
        );
    }
}

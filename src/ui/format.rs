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

/// When something happened, as short as it can be and still be unambiguous.
///
/// The time alone for today, the date as well for anything older. This is the
/// whole reason timestamps are worth showing: the case they are for is coming
/// back to a conversation hours or days later, and a transcript from last week
/// whose every message reads `14:32` answers the question wrongly rather than
/// not at all.
///
/// In the user's own timezone. The store keeps UTC, which is right for a record
/// and useless to read.
pub(super) fn format_moment(at: DateTime<Utc>) -> String {
    let local = at.with_timezone(&chrono::Local);
    if local.date_naive() == chrono::Local::now().date_naive() {
        local.format("%H:%M").to_string()
    } else {
        local.format("%-d %b %H:%M").to_string()
    }
}

pub(super) fn provider_title(provider: ProviderId) -> &'static str {
    match provider {
        ProviderId::Claude => "Claude",
        ProviderId::Codex => "Codex",
        ProviderId::Mistral => "Vibe",
        ProviderId::OpenCode => "OpenCode",
        ProviderId::Cursor => "Cursor",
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
    theme().provider(provider)
}

/// The visual height a wrapped paragraph will occupy, measured with the same
/// word wrapping it renders with. Dividing each line's width by the available
/// columns undercounts, because a word too long for the remaining columns moves
/// to the next row rather than being split there; an undercounted maximum leaves
/// the end of a long transcript unreachable by scrolling.
pub(super) fn wrapped_height(paragraph: &Paragraph<'_>, width: u16) -> u16 {
    u16::try_from(paragraph.line_count(width.max(1))).unwrap_or(u16::MAX)
}

/// Wrap one transcript line so a row that continues it stays under the text.
///
/// The paragraph widget starts every wrapped row at the left edge. A bullet's
/// second line then reads as a new paragraph, and a line inside a nested card
/// loses the gutter it opened with. The continuation keeps the leading indent
/// and that gutter, and lines up under the words rather than under the marker.
pub(super) fn reflow_line(line: Line<'static>, width: u16) -> Vec<Line<'static>> {
    let width = usize::from(width.max(1));
    let atoms = atoms_of(&line);
    if atoms.is_empty() {
        return vec![line];
    }
    let total: usize = atoms.iter().map(|atom| atom.width).sum();
    if total <= width {
        return vec![line];
    }

    let prefix = prefix_len(&atoms);
    let prefix_columns: usize = atoms[..prefix].iter().map(|atom| atom.width).sum();
    if prefix_columns >= width {
        return wrap_atoms(&atoms, width, &[]);
    }
    let continuation = continuation(&atoms[..prefix]);
    wrap_atoms(&atoms, width, &continuation)
}

#[derive(Clone, Copy)]
struct Atom {
    ch: char,
    style: Style,
    width: usize,
}

fn atoms_of(line: &Line<'_>) -> Vec<Atom> {
    line.spans
        .iter()
        .flat_map(|span| {
            span.content.chars().map(|ch| Atom {
                ch,
                style: span.style,
                width: Span::raw(ch.to_string()).width(),
            })
        })
        .collect()
}

/// Leading indent, a card gutter, and one marker such as `•` or `✓`.
fn prefix_len(atoms: &[Atom]) -> usize {
    let mut index = 0;
    while index < atoms.len() && (atoms[index].ch.is_whitespace() || atoms[index].ch == '│') {
        index += 1;
    }
    let marker = atoms.get(index).is_some_and(|atom| {
        !atom.ch.is_whitespace() && !atom.ch.is_alphanumeric() && atom.ch != '│'
    });
    if marker && atoms.get(index + 1).is_some_and(|atom| atom.ch == ' ') {
        index + 2
    } else {
        index
    }
}

/// The same indent and gutter, with the marker turned into spaces so a
/// continued bullet does not grow a second dot.
fn continuation(prefix: &[Atom]) -> Vec<Atom> {
    let mut kept = 0;
    while kept < prefix.len() && (prefix[kept].ch.is_whitespace() || prefix[kept].ch == '│') {
        kept += 1;
    }
    let mut row = prefix[..kept].to_vec();
    let columns: usize = prefix[kept..].iter().map(|atom| atom.width).sum();
    row.extend((0..columns).map(|_| Atom {
        ch: ' ',
        style: Style::default(),
        width: 1,
    }));
    row
}

fn wrap_atoms(atoms: &[Atom], width: usize, continuation: &[Atom]) -> Vec<Line<'static>> {
    let prefix_columns: usize = continuation.iter().map(|atom| atom.width).sum();
    let next_budget = width.saturating_sub(prefix_columns).max(1);
    let mut rows = Vec::new();
    let mut cursor = 0;
    let mut first = true;
    while cursor < atoms.len() {
        let budget = if first { width } else { next_budget };
        let (end, next) = fit_row(atoms, cursor, budget, next_budget);
        let end = end.max(cursor + 1).min(atoms.len());
        let mut row = if first {
            Vec::new()
        } else {
            continuation.to_vec()
        };
        row.extend_from_slice(&atoms[cursor..end]);
        rows.push(line_from(&row));
        cursor = next.max(end);
        first = false;
        if rows.len() > atoms.len() {
            break;
        }
    }
    rows
}

/// The end of the row and the start of the next one. A word that fits on the
/// following row moves there whole; one that fits nowhere is split, so a long
/// URL still uses the columns after the bullet.
fn fit_row(atoms: &[Atom], start: usize, budget: usize, next_budget: usize) -> (usize, usize) {
    let mut columns = 0;
    let mut index = start;
    let mut last_space = None;
    while index < atoms.len() {
        let atom_width = atoms[index].width;
        if atom_width > budget && index == start {
            return (start + 1, start + 1);
        }
        if columns + atom_width > budget {
            break;
        }
        if atoms[index].ch.is_whitespace() {
            last_space = Some(index);
        }
        columns += atom_width;
        index += 1;
    }
    if index >= atoms.len() {
        return (atoms.len(), atoms.len());
    }
    if let Some(space) = last_space.filter(|space| *space > start) {
        let mut word = space;
        while word < atoms.len() && atoms[word].ch.is_whitespace() {
            word += 1;
        }
        let word_width: usize = atoms[word..]
            .iter()
            .take_while(|atom| !atom.ch.is_whitespace())
            .map(|atom| atom.width)
            .sum();
        if word < atoms.len() && word_width <= next_budget {
            let mut end = space;
            while end > start && atoms[end - 1].ch.is_whitespace() {
                end -= 1;
            }
            return (end.max(start + 1), word);
        }
    }
    let end = index.max(start + 1);
    (end, end)
}

fn line_from(atoms: &[Atom]) -> Line<'static> {
    let mut spans = Vec::new();
    let mut text = String::new();
    let mut style = Style::default();
    let mut open = false;
    for atom in atoms {
        if open && atom.style != style {
            spans.push(Span::styled(std::mem::take(&mut text), style));
        }
        style = atom.style;
        text.push(atom.ch);
        open = true;
    }
    if open {
        spans.push(Span::styled(text, style));
    }
    Line::from(spans)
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

    fn reflowed(line: &str, width: u16) -> Vec<String> {
        reflow_line(Line::raw(line.to_owned()), width)
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect()
            })
            .collect()
    }

    #[test]
    fn a_line_that_fits_is_left_alone() {
        assert_eq!(reflowed("  • short", 20), vec!["  • short"]);
    }

    #[test]
    fn a_wrapped_bullet_continues_under_its_text() {
        assert_eq!(
            reflowed("  • Client: alpha beta", 16),
            vec!["  • Client:", "    alpha beta"]
        );
    }

    #[test]
    fn wrapped_prose_keeps_its_indent() {
        assert_eq!(
            reflowed("  hello there friend", 12),
            vec!["  hello", "  there", "  friend"]
        );
    }

    #[test]
    fn a_wrapped_card_keeps_its_gutter_and_hangs_the_bullet() {
        assert_eq!(
            reflowed("  │  • alpha beta gamma", 16),
            vec!["  │  • alpha", "  │    beta", "  │    gamma"]
        );
    }

    #[test]
    fn a_url_that_fits_nowhere_still_starts_on_the_bullet_row() {
        let url = format!("  • {}", "https://example.com/very/long");
        let rows = reflowed(&url, 20);
        assert!(
            rows[0].starts_with("  • https://"),
            "the address uses the columns after the bullet: {rows:?}"
        );
        assert!(
            rows[1].starts_with("    "),
            "the rest stays indented with the text: {rows:?}"
        );
        assert!(
            rows.iter().all(|row| {
                row.chars()
                    .map(|ch| Span::raw(ch.to_string()).width())
                    .sum::<usize>()
                    <= 20
            }),
            "no row is wider than the terminal: {rows:?}"
        );
    }

    #[test]
    fn a_split_span_keeps_its_colour() {
        let line = Line::from(vec![
            Span::raw("  • "),
            Span::styled("alpha beta", Style::default().fg(Color::Green)),
        ]);
        let rows = reflow_line(line, 12);
        let coloured = rows[1]
            .spans
            .iter()
            .find(|span| span.content.contains("beta"))
            .expect("beta moved to the next row");
        assert_eq!(coloured.style.fg, Some(Color::Green));
    }
}

//! Markdown styling for assistant prose in the transcript.

use super::*;

fn code_style() -> Color {
    theme().markdown_code
}

/// A fenced code block longer than this folds to one line.
///
/// Generous on purpose. A short block is usually the answer — the six lines you
/// asked for — and folding it would hide the thing you were reading. A fifty-line
/// one buries the conversation it is supposed to be part of, and what it did to
/// your files is `/diff`'s job to show properly anyway.
const FOLD_OVER: usize = 12;

/// Turn assistant prose into styled terminal lines while preserving explicit
/// newlines.
///
/// Fenced code is the one thing here that is *not* prose: everything between the
/// fences is drawn literally. This used to be parsed as markdown like the rest,
/// which meant a `*` in a shell glob turned the rest of the snippet italic and
/// the fence itself rendered as a stray backtick.
pub(super) fn markdown_lines(text: &str, code: bool) -> Vec<Line<'static>> {
    let mut out = Vec::new();
    let mut lines = text.split('\n');
    while let Some(line) = lines.next() {
        let Some(language) = fence(line) else {
            out.push(block(line));
            continue;
        };
        let language = language.to_owned();
        // Everything to the closing fence, or to the end: a block still being
        // streamed has not got its fence yet, and its lines are still code.
        let body = lines
            .by_ref()
            .take_while(|line| fence(line).is_none())
            .collect::<Vec<_>>();
        out.extend(code_block(&language, &body, code));
    }
    out
}

/// The language named on a fence line, or `None` if the line is not one. A bare
/// ``` opens a block without naming its language, and closes one.
fn fence(line: &str) -> Option<&str> {
    line.trim().strip_prefix("```").map(str::trim)
}

fn code_block(language: &str, body: &[&str], code: bool) -> Vec<Line<'static>> {
    if code || body.len() <= FOLD_OVER {
        return body
            .iter()
            .map(|line| Line::styled((*line).to_owned(), Style::default().fg(code_style())))
            .collect();
    }
    // Counted and named, like every other fold here: what is hidden should be
    // known to be there, and worth deciding about.
    let language = if language.is_empty() {
        "code".to_owned()
    } else {
        language.to_owned()
    };
    vec![Line::styled(
        format!("▸ {} lines of {language}", body.len()),
        Style::default().fg(theme().text_subtle),
    )]
}

/// One source line, resolved to block level before its inline styling: a
/// heading loses its `#`s and turns bold, a bullet gets a real `•`, everything
/// else is plain prose.
fn block(line: &str) -> Line<'static> {
    let trimmed = line.trim_start();
    let indent = &line[..line.len() - trimmed.len()];
    if let Some(rest) = heading(trimmed) {
        return Line::from(inline(rest, Style::default().add_modifier(Modifier::BOLD)));
    }
    if let Some(rest) = bullet(trimmed) {
        let mut spans = vec![Span::styled(
            format!("{indent}• "),
            Style::default().fg(theme().text_subtle),
        )];
        spans.extend(inline(rest, Style::default()));
        return Line::from(spans);
    }
    Line::from(inline(line, Style::default()))
}

/// The text of an ATX heading (`#`..`######` then a space), or `None`.
fn heading(trimmed: &str) -> Option<&str> {
    let rest = trimmed.trim_start_matches('#');
    let level = trimmed.len() - rest.len();
    (1..=6).contains(&level).then(|| rest.strip_prefix(' '))?
}

/// The text of an unordered-list item (`-`, `*`, or `+` then a space), or
/// `None`. The trailing space is what keeps `**bold**` from reading as a bullet.
fn bullet(trimmed: &str) -> Option<&str> {
    ["- ", "* ", "+ "]
        .into_iter()
        .find_map(|marker| trimmed.strip_prefix(marker))
}

fn inline(value: &str, style: Style) -> Vec<Span<'static>> {
    let characters = value.chars().collect::<Vec<_>>();
    parse(&characters, 0, characters.len(), style)
}

fn parse(characters: &[char], start: usize, end: usize, style: Style) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let mut plain = String::new();
    let mut index = start;

    while index < end {
        if characters[index] == '\\'
            && index + 1 < end
            && matches!(characters[index + 1], '\\' | '`' | '*')
        {
            plain.push(characters[index + 1]);
            index += 2;
            continue;
        }
        if characters[index] == '`'
            && let Some(close) = closing(characters, index + 1, end, &['`'])
        {
            push_plain(&mut spans, &mut plain, style);
            spans.push(Span::styled(
                characters[index + 1..close].iter().collect::<String>(),
                style.fg(code_style()),
            ));
            index = close + 1;
            continue;
        }
        if characters[index..].starts_with(&['*', '*'])
            && let Some(close) = closing(characters, index + 2, end, &['*', '*'])
        {
            push_plain(&mut spans, &mut plain, style);
            spans.extend(parse(
                characters,
                index + 2,
                close,
                style.add_modifier(Modifier::BOLD),
            ));
            index = close + 2;
            continue;
        }
        // Single-star italic. Checked after `**` so bold always wins the pair.
        if characters[index] == '*'
            && let Some(close) = closing(characters, index + 1, end, &['*'])
        {
            push_plain(&mut spans, &mut plain, style);
            spans.extend(parse(
                characters,
                index + 1,
                close,
                style.add_modifier(Modifier::ITALIC),
            ));
            index = close + 1;
            continue;
        }
        plain.push(characters[index]);
        index += 1;
    }
    push_plain(&mut spans, &mut plain, style);
    spans
}

fn closing(characters: &[char], start: usize, end: usize, marker: &[char]) -> Option<usize> {
    // When hunting for a bold/italic close, markers that fall inside an inline
    // `code` span are literal, so we jump over the span. Not so when the marker
    // *is* the backtick — then we are looking for the span's own close.
    let skip_code = marker.first() != Some(&'`');
    let mut index = start;
    while index + marker.len() <= end {
        if skip_code
            && characters[index] == '`'
            && let Some(close) = (index + 1..end).find(|&i| characters[i] == '`')
        {
            index = close + 1;
            continue;
        }
        if characters[index..].starts_with(marker) && !escaped(characters, index) {
            return Some(index);
        }
        index += 1;
    }
    None
}

fn escaped(characters: &[char], index: usize) -> bool {
    characters[..index]
        .iter()
        .rev()
        .take_while(|character| **character == '\\')
        .count()
        % 2
        == 1
}

fn push_plain(spans: &mut Vec<Span<'static>>, plain: &mut String, style: Style) {
    if !plain.is_empty() {
        spans.push(Span::styled(std::mem::take(plain), style));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rendered(value: &str) -> Vec<(String, Style)> {
        inline(value, Style::default())
            .into_iter()
            .map(|span| (span.content.into_owned(), span.style))
            .collect()
    }

    #[test]
    fn bold_hides_its_delimiters_and_sets_the_style() {
        let spans = rendered("a **clear** answer");
        assert_eq!(
            spans
                .iter()
                .map(|(text, _)| text.as_str())
                .collect::<String>(),
            "a clear answer"
        );
        assert!(spans[1].1.add_modifier.contains(Modifier::BOLD));
    }

    #[test]
    fn inline_code_hides_its_delimiters_and_has_its_own_colour() {
        let spans = rendered("run `cargo test`");
        assert_eq!(spans[1].0, "cargo test");
        assert_eq!(spans[1].1.fg, Some(code_style()));
    }

    #[test]
    fn code_is_literal_even_inside_bold() {
        let spans = rendered("**use `a**b`**");
        assert_eq!(
            spans
                .iter()
                .map(|(text, _)| text.as_str())
                .collect::<String>(),
            "use a**b"
        );
        assert!(spans[1].1.add_modifier.contains(Modifier::BOLD));
        assert_eq!(spans[1].1.fg, Some(code_style()));
    }

    fn text_of(line: &Line<'static>) -> String {
        line.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    }

    #[test]
    fn italic_hides_its_delimiters_without_being_confused_for_bold() {
        let spans = rendered("it *can* work");
        assert_eq!(
            spans
                .iter()
                .map(|(text, _)| text.as_str())
                .collect::<String>(),
            "it can work"
        );
        assert!(spans[1].1.add_modifier.contains(Modifier::ITALIC));
        assert!(!spans[1].1.add_modifier.contains(Modifier::BOLD));
    }

    #[test]
    fn a_heading_drops_its_hashes_and_turns_bold() {
        let line = block("## Proposed plan");
        assert_eq!(text_of(&line), "Proposed plan");
        assert!(line.spans[0].style.add_modifier.contains(Modifier::BOLD));
    }

    #[test]
    fn a_bullet_becomes_a_glyph_and_keeps_its_inline_styling() {
        let line = block("- run `cargo test` first");
        assert_eq!(text_of(&line), "• run cargo test first");
        let code = line
            .spans
            .iter()
            .find(|span| span.content == "cargo test")
            .unwrap();
        assert_eq!(code.style.fg, Some(code_style()));
    }

    #[test]
    fn a_double_star_is_still_bold_not_two_bullets() {
        let line = block("**bold** lead");
        assert_eq!(text_of(&line), "bold lead");
        assert!(line.spans[0].style.add_modifier.contains(Modifier::BOLD));
    }

    fn lines_of(text: &str, code: bool) -> Vec<String> {
        markdown_lines(text, code).iter().map(text_of).collect()
    }

    /// The bug the block concept fixes. Everything inside a fence is literal:
    /// prose rules do not apply to a shell glob.
    #[test]
    fn code_inside_a_fence_is_not_read_as_prose() {
        let block = "here:\n```sh\nrm *.tmp *.log\n# a **heading**? no\n- not a bullet\n```\ndone";
        assert_eq!(
            lines_of(block, false),
            vec![
                "here:",
                "rm *.tmp *.log",
                "# a **heading**? no",
                "- not a bullet",
                "done"
            ],
            "the fences are gone and everything between them is untouched"
        );
    }

    /// The fold is what keeps a fifty-line block from burying the conversation.
    #[test]
    fn a_long_block_folds_to_a_counted_line_and_unfolds_on_demand() {
        let body = (0..30)
            .map(|index| format!("let x{index} = {index};"))
            .collect::<Vec<_>>()
            .join("\n");
        let text = format!("try:\n```rust\n{body}\n```");

        assert_eq!(
            lines_of(&text, false),
            vec!["try:", "▸ 30 lines of rust"],
            "counted and named, so what is hidden is known to be there"
        );
        assert_eq!(
            lines_of(&text, true).len(),
            31,
            "and `/details code` gives all thirty back"
        );
    }

    /// A short block is usually the answer. Folding it would hide the thing
    /// being read.
    #[test]
    fn a_short_block_is_never_folded() {
        let text = "```rust\nfn main() {}\n```";
        assert_eq!(lines_of(text, false), vec!["fn main() {}"]);
    }

    /// A block still streaming has no closing fence yet, and its lines are still
    /// code — not prose to be parsed.
    #[test]
    fn a_block_still_being_written_is_still_a_block() {
        assert_eq!(
            lines_of("```rust\nlet a = *b;", false),
            vec!["let a = *b;"],
            "the dereference is not italic"
        );
    }

    #[test]
    fn a_fence_without_a_language_still_folds_and_says_so() {
        let text = format!("```\n{}\n```", vec!["x"; 20].join("\n"));
        assert_eq!(lines_of(&text, false), vec!["▸ 20 lines of code"]);
    }

    #[test]
    fn unmatched_and_escaped_delimiters_stay_readable() {
        assert_eq!(
            rendered(r"\*\*literal\*\* and `unfinished")
                .iter()
                .map(|(text, _)| text.as_str())
                .collect::<String>(),
            "**literal** and `unfinished"
        );
    }
}

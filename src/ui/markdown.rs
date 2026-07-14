//! Markdown styling for assistant prose in the transcript.

use super::*;

const CODE_STYLE: Color = Color::Cyan;

/// Turn assistant prose into styled terminal lines while preserving explicit newlines.
pub(super) fn markdown_lines(text: &str) -> Vec<Line<'static>> {
    text.split('\n')
        .map(|line| Line::from(inline(line, Style::default())))
        .collect()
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
                style.fg(CODE_STYLE),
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
        plain.push(characters[index]);
        index += 1;
    }
    push_plain(&mut spans, &mut plain, style);
    spans
}

fn closing(characters: &[char], start: usize, end: usize, marker: &[char]) -> Option<usize> {
    (start..end.saturating_sub(marker.len()).saturating_add(1))
        .find(|&index| characters[index..].starts_with(marker) && !escaped(characters, index))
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
        assert_eq!(spans.iter().map(|(text, _)| text.as_str()).collect::<String>(), "a clear answer");
        assert!(spans[1].1.add_modifier.contains(Modifier::BOLD));
    }

    #[test]
    fn inline_code_hides_its_delimiters_and_has_its_own_colour() {
        let spans = rendered("run `cargo test`");
        assert_eq!(spans[1].0, "cargo test");
        assert_eq!(spans[1].1.fg, Some(CODE_STYLE));
    }

    #[test]
    fn code_is_literal_even_inside_bold() {
        let spans = rendered("**use `a**b`**");
        assert_eq!(spans.iter().map(|(text, _)| text.as_str()).collect::<String>(), "use a**b");
        assert!(spans[1].1.add_modifier.contains(Modifier::BOLD));
        assert_eq!(spans[1].1.fg, Some(CODE_STYLE));
    }

    #[test]
    fn unmatched_and_escaped_delimiters_stay_readable() {
        assert_eq!(
            rendered(r"\*\*literal\*\* and `unfinished").iter().map(|(text, _)| text.as_str()).collect::<String>(),
            "**literal** and `unfinished"
        );
    }
}

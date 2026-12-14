//! Bold, italic, strikethrough and spoiler styles of message text
//!
//! The styles of a message are body ranges, which are positions in the original text. The text is
//! changed before it is displayed: escape sequences are stripped and mentions are replaced by names.
//! So the style changes are first marked in the original text with private use characters, which
//! these changes leave alone. Before wrapping, the markers are converted to ANSI escape sequences,
//! which `textwrap` does not count in the width of a line. After wrapping, the escape sequences are
//! converted to the styles of the spans of each line.

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Span;

use crate::data::{AssociatedValue, BodyRange, Style as TextStyle};

const BOLD: u8 = 1;
const ITALIC: u8 = 2;
const STRIKETHROUGH: u8 = 4;
const SPOILER: u8 = 8;
const ALL_STYLES: u8 = BOLD | ITALIC | STRIKETHROUGH | SPOILER;

/// First of the private use characters that mark a change of style
///
/// The character `MARKER_BASE + styles` marks the start of text with the given styles.
const MARKER_BASE: u32 = 0xF0000;

fn marker(styles: u8) -> char {
    char::from_u32(MARKER_BASE + u32::from(styles)).expect("valid private use character")
}

fn marker_styles(c: char) -> Option<u8> {
    let styles = u32::from(c).checked_sub(MARKER_BASE)?;
    u8::try_from(styles)
        .ok()
        .filter(|styles| styles & !ALL_STYLES == 0)
}

fn text_style_bit(style: &TextStyle) -> u8 {
    match style {
        TextStyle::Bold => BOLD,
        TextStyle::Italic => ITALIC,
        TextStyle::Strikethrough => STRIKETHROUGH,
        TextStyle::Spoiler => SPOILER,
        // all text in a terminal is monospace
        TextStyle::None | TextStyle::Monospace => 0,
    }
}

/// Inserts a marker at each change of style in `text`, as given by the style body ranges.
///
/// Positions in body ranges are counted in UTF-16 code units, as in the Signal protocol. Marker
/// characters in `text` itself are dropped.
pub(super) fn add_style_markers(text: &str, body_ranges: &[BodyRange]) -> String {
    let styles: Vec<(usize, usize, u8)> = body_ranges
        .iter()
        .filter_map(|range| match &range.value {
            AssociatedValue::Style(style) => Some((
                usize::from(range.start),
                usize::from(range.end),
                text_style_bit(style),
            )),
            AssociatedValue::MentionUuid(_) => None,
        })
        .filter(|&(start, end, bit)| start < end && bit != 0)
        .collect();
    if styles.is_empty() {
        return text.to_owned();
    }

    let mut out = String::with_capacity(text.len() + 8);
    let mut current = 0;
    let mut pos = 0;
    for c in text.chars() {
        let styles_at = styles
            .iter()
            .filter(|&&(start, end, _)| start <= pos && pos < end)
            .fold(0, |acc, &(_, _, bit)| acc | bit);
        pos += c.len_utf16();
        if marker_styles(c).is_some() {
            continue;
        }
        if styles_at != current {
            out.push(marker(styles_at));
            current = styles_at;
        }
        out.push(c);
    }
    if current != 0 {
        out.push(marker(0));
    }
    out
}

/// Replaces each style marker by an ANSI escape sequence, so that wrapping ignores it.
pub(super) fn markers_to_escapes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match marker_styles(c) {
            Some(styles) => {
                out.push_str("\x1b[");
                out.push_str(&styles.to_string());
                out.push('m');
            }
            None => out.push(c),
        }
    }
    out
}

fn apply(base: Style, styles: u8) -> Style {
    let mut style = base;
    if styles & BOLD != 0 {
        style = style.add_modifier(Modifier::BOLD);
    }
    if styles & ITALIC != 0 {
        style = style.add_modifier(Modifier::ITALIC);
    }
    if styles & STRIKETHROUGH != 0 {
        style = style.add_modifier(Modifier::CROSSED_OUT);
    }
    if styles & SPOILER != 0 {
        style = style.fg(Color::DarkGray).bg(Color::DarkGray);
    }
    style
}

/// Splits a wrapped line into spans, styled by the escape sequences in it.
///
/// `styles` holds the styles at the end of the previous line, because a style can continue over a
/// wrap. The leading `indent` of the line is never styled.
pub(super) fn styled_spans(
    line: &str,
    indent: &str,
    styles: &mut u8,
    base: Style,
) -> Vec<Span<'static>> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut push = |text: &str, style: Style| {
        if text.is_empty() {
            return;
        }
        match spans.last_mut() {
            Some(last) if last.style == style => last.content.to_mut().push_str(text),
            _ => spans.push(Span::styled(text.to_owned(), style)),
        }
    };

    let mut rest = match line.strip_prefix(indent) {
        Some(rest) if !indent.is_empty() => {
            push(indent, base);
            rest
        }
        _ => line,
    };
    while let Some(pos) = rest.find("\x1b[") {
        let after = &rest[pos + 2..];
        let parsed = after.find('m').and_then(|end| {
            let value = after[..end].parse::<u8>().ok()?;
            (value & !ALL_STYLES == 0).then_some((value, end))
        });
        match parsed {
            Some((value, end)) => {
                push(&rest[..pos], apply(base, *styles));
                *styles = value;
                rest = &after[end + 1..];
            }
            None => {
                push(&rest[..pos + 2], apply(base, *styles));
                rest = after;
            }
        }
    }
    push(rest, apply(base, *styles));

    if spans.is_empty() {
        spans.push(Span::styled(String::new(), base));
    }
    spans
}

#[cfg(test)]
mod tests {
    use super::*;

    fn style_range(start: u16, end: u16, style: TextStyle) -> BodyRange {
        BodyRange {
            start,
            end,
            value: AssociatedValue::Style(style),
        }
    }

    #[test]
    fn test_add_style_markers() {
        // The emoji is two UTF-16 code units long.
        let text = "\u{1F436} bold and both";
        let ranges = [
            style_range(3, 7, TextStyle::Bold),
            style_range(12, 16, TextStyle::Bold),
            style_range(12, 16, TextStyle::Italic),
        ];
        let marked = add_style_markers(text, &ranges);
        let expected = format!(
            "\u{1F436} {}bold{} and {}both{}",
            marker(BOLD),
            marker(0),
            marker(BOLD | ITALIC),
            marker(0)
        );
        assert_eq!(marked, expected);
    }

    #[test]
    fn test_add_style_markers_ignores_other_ranges() {
        let text = "a \u{FFFC} b";
        let ranges = [
            BodyRange {
                start: 2,
                end: 3,
                value: AssociatedValue::MentionUuid(uuid::Uuid::nil()),
            },
            style_range(0, 1, TextStyle::Monospace),
            style_range(5, 2, TextStyle::Bold),
        ];
        assert_eq!(add_style_markers(text, &ranges), text);
    }

    #[test]
    fn test_add_style_markers_drops_markers_in_text() {
        let text = format!("a{}b", marker(BOLD));
        let ranges = [style_range(0, 1, TextStyle::Italic)];
        assert_eq!(
            add_style_markers(&text, &ranges),
            format!("{}a{}b", marker(ITALIC), marker(0))
        );
    }

    #[test]
    fn test_markers_survive_stripping_escape_sequences() {
        let text = format!("\x1b[31m{}red{}", marker(BOLD), marker(0));
        let stripped = strip_ansi_escapes::strip_str(&text);
        assert_eq!(stripped, format!("{}red{}", marker(BOLD), marker(0)));
    }

    #[test]
    fn test_markers_to_escapes() {
        let text = format!("{}bold{}", marker(BOLD | SPOILER), marker(0));
        assert_eq!(markers_to_escapes(&text), "\x1b[9mbold\x1b[0m");
    }

    #[test]
    fn test_escapes_do_not_count_in_wrapping() {
        let text = markers_to_escapes(&format!("aaaa {}bbbb{} cccc", marker(BOLD), marker(0)));
        let lines = textwrap::wrap(&text, textwrap::Options::new(9));
        assert_eq!(lines, vec!["aaaa \x1b[1mbbbb\x1b[0m", "cccc"]);
    }

    #[test]
    fn test_styled_spans() {
        let base = Style::default().fg(Color::Green);
        let bold = base.add_modifier(Modifier::BOLD);
        let mut styles = 0;
        assert_eq!(
            styled_spans("a \x1b[1mbold\x1b[0m b", "", &mut styles, base),
            vec![
                Span::styled("a ", base),
                Span::styled("bold", bold),
                Span::styled(" b", base),
            ]
        );
        assert_eq!(styles, 0);
    }

    #[test]
    fn test_styled_spans_continue_over_lines() {
        let base = Style::default();
        let strike = base.add_modifier(Modifier::CROSSED_OUT);
        let mut styles = 0;
        assert_eq!(
            styled_spans("a \x1b[4mstruck", "", &mut styles, base),
            vec![Span::styled("a ", base), Span::styled("struck", strike)]
        );
        // the indent of the next line is not styled
        assert_eq!(
            styled_spans("  through\x1b[0m end", "  ", &mut styles, base),
            vec![
                Span::styled("  ", base),
                Span::styled("through", strike),
                Span::styled(" end", base),
            ]
        );
    }

    #[test]
    fn test_styled_spans_merge_unstyled_indent() {
        let mut styles = 0;
        assert_eq!(
            styled_spans("  text", "  ", &mut styles, Style::default()),
            vec![Span::raw("  text")]
        );
        assert_eq!(
            styled_spans("", "", &mut styles, Style::default()),
            vec![Span::raw("")]
        );
    }

    #[test]
    fn test_styled_spans_keep_unknown_sequences() {
        let mut styles = 0;
        assert_eq!(
            styled_spans("a\x1b[99mb\x1b[x", "", &mut styles, Style::default()),
            vec![Span::raw("a\x1b[99mb\x1b[x")]
        );
    }
}

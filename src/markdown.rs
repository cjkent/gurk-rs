//! Markdown formatting of composed messages
//!
//! The inline syntax follows CommonMark 0.31.2 (<https://spec.commonmark.org/0.31.2/>):
//!
//! * `*italic*` and `_italic_`, `**bold**` and `__bold__` (section 6.2, emphasis)
//! * `` `monospace` `` (section 6.1, code spans)
//! * `~~strikethrough~~`, as in GitHub Flavored Markdown, but with exactly two tildes
//! * `||spoiler||`, which is not Markdown but is used by other chat apps
//!
//! Deviations from CommonMark, so that chat messages are not mangled:
//!
//! * Block syntax (lists, headings, quotes, fenced code) is not parsed. A blank line still ends a
//!   paragraph, so emphasis does not continue over it.
//! * Backslash escapes (section 2.4) apply only to the characters of the syntax above and to the
//!   backslash itself.
//! * URLs are left alone, as with autolinks in GitHub Flavored Markdown.
//! * Line endings in a code span are kept, and one leading and trailing line ending is stripped
//!   like a space, so that a multi-line code span works like a fenced code block.
//!
//! A composed message is sent in two steps. First, [`to_markers`] replaces the syntax by marker
//! characters. Then, once emoji shortcodes are replaced, [`take_markers`] removes the markers and
//! returns the body ranges, whose positions are counted in UTF-16 code units of the final text.

use std::collections::HashMap;
use std::ops::Range;

use crate::data::{AssociatedValue, BodyRange, Style};
use crate::util::URL_REGEX;

/// Characters that can be escaped with a backslash
const ESCAPABLE: &[char] = &['\\', '*', '_', '~', '`', '|'];

/// Trailing characters which are not part of a URL, as in GitHub Flavored Markdown
const URL_TRAILING: &[char] = &['?', '!', '.', ',', ':', '*', '_', '~'];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Spoiler,
    Strikethrough,
    Bold,
    Italic,
    Monospace,
}

/// Kinds in the order in which they are nested when converting back to Markdown, outermost first
const KINDS: [Kind; 5] = [
    Kind::Spoiler,
    Kind::Strikethrough,
    Kind::Bold,
    Kind::Italic,
    Kind::Monospace,
];

impl Kind {
    fn bit(self) -> u8 {
        1 << self as u8
    }

    fn style(self) -> Style {
        match self {
            Kind::Spoiler => Style::Spoiler,
            Kind::Strikethrough => Style::Strikethrough,
            Kind::Bold => Style::Bold,
            Kind::Italic => Style::Italic,
            Kind::Monospace => Style::Monospace,
        }
    }

    fn from_style(style: &Style) -> Option<Self> {
        match style {
            Style::Spoiler => Some(Kind::Spoiler),
            Style::Strikethrough => Some(Kind::Strikethrough),
            Style::Bold => Some(Kind::Bold),
            Style::Italic => Some(Kind::Italic),
            Style::Monospace => Some(Kind::Monospace),
            Style::None => None,
        }
    }
}

/// Text with the Markdown syntax removed, and the byte ranges of its styles
#[derive(Debug, Default, PartialEq, Eq)]
struct Formatted {
    text: String,
    ranges: Vec<(Range<usize>, Kind)>,
}

/// Parses the Markdown in `text`.
fn parse(text: &str) -> Formatted {
    let mut formatted = Formatted::default();
    let mut paragraph_start = 0;
    let mut pos = 0;
    for line in text.split_inclusive('\n') {
        if line.trim().is_empty() {
            parse_inline(&text[paragraph_start..pos], &mut formatted);
            formatted.text.push_str(line);
            paragraph_start = pos + line.len();
        }
        pos += line.len();
    }
    parse_inline(&text[paragraph_start..], &mut formatted);
    formatted
}

#[derive(Debug)]
enum Node {
    Text(String),
    Code(String),
    Delim(Delim),
}

#[derive(Debug, Clone, Copy)]
struct Delim {
    ch: char,
    /// Number of delimiter characters which are not used yet
    len: usize,
    /// Length of the delimiter run
    orig_len: usize,
    can_open: bool,
    can_close: bool,
}

/// Unicode punctuation as defined in CommonMark: the P and S general categories
///
/// Without the Unicode tables, any other character which is neither alphanumeric nor whitespace
/// is treated as punctuation.
fn is_punctuation(c: char) -> bool {
    c.is_ascii_punctuation() || (!c.is_ascii() && !c.is_alphanumeric() && !c.is_whitespace())
}

/// Byte ranges of the URLs in `text`, without trailing punctuation
fn url_ranges(text: &str) -> Vec<Range<usize>> {
    URL_REGEX
        .find_iter(text)
        .map(|m| {
            let url = m.as_str().trim_end_matches(URL_TRAILING);
            m.start()..m.start() + url.len()
        })
        .filter(|range| !range.is_empty())
        .collect()
}

fn parse_inline(src: &str, formatted: &mut Formatted) {
    let nodes = tokenize(src);
    let (nodes, opens, closes) = process_emphasis(nodes);

    let mut starts: HashMap<usize, (usize, Kind)> = HashMap::new();
    for (idx, node) in nodes.iter().enumerate() {
        match node {
            Node::Text(text) => formatted.text.push_str(text),
            Node::Code(code) => {
                let start = formatted.text.len();
                formatted.text.push_str(code);
                if !code.is_empty() {
                    formatted
                        .ranges
                        .push((start..formatted.text.len(), Kind::Monospace));
                }
            }
            Node::Delim(delim) => {
                for id in &closes[idx] {
                    if let Some((start, kind)) = starts.remove(id) {
                        let end = formatted.text.len();
                        if start < end {
                            formatted.ranges.push((start..end, kind));
                        }
                    }
                }
                formatted
                    .text
                    .extend(std::iter::repeat_n(delim.ch, delim.len));
                for &(id, kind) in &opens[idx] {
                    starts.insert(id, (formatted.text.len(), kind));
                }
            }
        }
    }
}

fn tokenize(src: &str) -> Vec<Node> {
    let chars: Vec<(usize, char)> = src.char_indices().collect();
    let urls = url_ranges(src);
    let char_at = |i: usize| chars.get(i).map(|&(_, c)| c);
    let run_len = |i: usize, ch: char| chars[i..].iter().take_while(|&&(_, c)| c == ch).count();

    let mut nodes = Vec::new();
    let mut text = String::new();
    let mut i = 0;
    while i < chars.len() {
        let (pos, c) = chars[i];
        if let Some(url) = urls.iter().find(|url| url.start == pos) {
            text.push_str(&src[url.clone()]);
            while i < chars.len() && chars[i].0 < url.end {
                i += 1;
            }
            continue;
        }
        match c {
            '\\' if char_at(i + 1).is_some_and(|next| ESCAPABLE.contains(&next)) => {
                text.push(chars[i + 1].1);
                i += 2;
            }
            '`' => {
                let len = run_len(i, '`');
                // look for a closing backtick string of the same length
                let mut j = i + len;
                let mut closing = None;
                while j < chars.len() {
                    if chars[j].1 == '`' {
                        let other_len = run_len(j, '`');
                        if other_len == len {
                            closing = Some(j);
                            break;
                        }
                        j += other_len;
                    } else {
                        j += 1;
                    }
                }
                match closing {
                    Some(j) => {
                        let content: String = chars[i + len..j].iter().map(|&(_, c)| c).collect();
                        nodes.push(Node::Text(std::mem::take(&mut text)));
                        nodes.push(Node::Code(code_content(content)));
                        i = j + len;
                    }
                    None => {
                        text.extend(std::iter::repeat_n('`', len));
                        i += len;
                    }
                }
            }
            '*' | '_' | '~' | '|' => {
                let len = run_len(i, c);
                if matches!(c, '~' | '|') && len != 2 {
                    text.extend(std::iter::repeat_n(c, len));
                    i += len;
                    continue;
                }
                let prev = i.checked_sub(1).and_then(char_at);
                let next = char_at(i + len);
                let prev_whitespace = prev.is_none_or(char::is_whitespace);
                let next_whitespace = next.is_none_or(char::is_whitespace);
                let prev_punctuation = prev.is_some_and(is_punctuation);
                let next_punctuation = next.is_some_and(is_punctuation);
                let left_flanking =
                    !next_whitespace && (!next_punctuation || prev_whitespace || prev_punctuation);
                let right_flanking =
                    !prev_whitespace && (!prev_punctuation || next_whitespace || next_punctuation);
                let (can_open, can_close) = if c == '_' {
                    (
                        left_flanking && (!right_flanking || prev_punctuation),
                        right_flanking && (!left_flanking || next_punctuation),
                    )
                } else {
                    (left_flanking, right_flanking)
                };
                nodes.push(Node::Text(std::mem::take(&mut text)));
                nodes.push(Node::Delim(Delim {
                    ch: c,
                    len,
                    orig_len: len,
                    can_open,
                    can_close,
                }));
                i += len;
            }
            _ => {
                text.push(c);
                i += 1;
            }
        }
    }
    nodes.push(Node::Text(text));
    nodes
}

/// Strips one leading and trailing space or line ending from code span content, if both are there
/// and the content is not only whitespace.
fn code_content(content: String) -> String {
    let is_space = |c: char| c == ' ' || c == '\n';
    if content.len() >= 2
        && content.starts_with(is_space)
        && content.ends_with(is_space)
        && !content.chars().all(is_space)
    {
        content[1..content.len() - 1].to_owned()
    } else {
        content
    }
}

/// Matches emphasis delimiters, as in the "process emphasis" procedure of the CommonMark appendix.
///
/// Returns the nodes with the unused delimiter lengths, and for each node the matches that open
/// after it and close before it.
#[allow(clippy::type_complexity)]
fn process_emphasis(mut nodes: Vec<Node>) -> (Vec<Node>, Vec<Vec<(usize, Kind)>>, Vec<Vec<usize>>) {
    let mut opens = vec![Vec::new(); nodes.len()];
    let mut closes = vec![Vec::new(); nodes.len()];
    let delim = |nodes: &[Node], idx: usize| match nodes[idx] {
        Node::Delim(delim) => delim,
        _ => unreachable!("only delimiters are on the stack"),
    };

    let mut stack: Vec<usize> = (0..nodes.len())
        .filter(|&idx| matches!(nodes[idx], Node::Delim(_)))
        .collect();
    // openers at or below this node are not considered again for this kind of closer
    let mut openers_bottom: HashMap<(char, usize, bool), usize> = HashMap::new();
    let mut next_id = 0;
    let mut current = 0;
    while current < stack.len() {
        let closer_idx = stack[current];
        let closer = delim(&nodes, closer_idx);
        if !closer.can_close {
            current += 1;
            continue;
        }
        let is_emphasis = matches!(closer.ch, '*' | '_');
        let key = if is_emphasis {
            (closer.ch, closer.orig_len % 3, closer.can_open)
        } else {
            (closer.ch, 0, false)
        };
        let bottom = openers_bottom.get(&key).copied();

        let mut found = None;
        for opener_pos in (0..current).rev() {
            let opener_idx = stack[opener_pos];
            if bottom.is_some_and(|bottom| opener_idx <= bottom) {
                break;
            }
            let opener = delim(&nodes, opener_idx);
            if opener.ch != closer.ch || !opener.can_open {
                continue;
            }
            // the rule of 3
            if is_emphasis
                && (opener.can_close || closer.can_open)
                && (opener.orig_len + closer.orig_len) % 3 == 0
                && !(opener.orig_len % 3 == 0 && closer.orig_len % 3 == 0)
            {
                continue;
            }
            found = Some(opener_pos);
            break;
        }

        let Some(opener_pos) = found else {
            if current > 0 {
                openers_bottom.insert(key, stack[current - 1]);
            }
            if closer.can_open {
                current += 1;
            } else {
                stack.remove(current);
            }
            continue;
        };

        let opener_idx = stack[opener_pos];
        let opener = delim(&nodes, opener_idx);
        let (used, kind) = match closer.ch {
            '~' => (2, Kind::Strikethrough),
            '|' => (2, Kind::Spoiler),
            _ if opener.len >= 2 && closer.len >= 2 => (2, Kind::Bold),
            _ => (1, Kind::Italic),
        };
        opens[opener_idx].push((next_id, kind));
        closes[closer_idx].push(next_id);
        next_id += 1;
        for (idx, used_len) in [(opener_idx, used), (closer_idx, used)] {
            if let Node::Delim(delim) = &mut nodes[idx] {
                delim.len -= used_len;
            }
        }

        // delimiters between the opener and the closer stay literal
        stack.drain(opener_pos + 1..current);
        current = opener_pos + 1;
        if delim(&nodes, opener_idx).len == 0 {
            stack.remove(opener_pos);
            current -= 1;
        }
        if delim(&nodes, closer_idx).len == 0 {
            stack.remove(current);
        }
    }
    (nodes, opens, closes)
}

/// First of the private use characters that mark the start and the end of a style when sending
const MARKER_BASE: u32 = 0xF0100;

fn marker(kind: Kind, open: bool) -> char {
    let offset = kind as u32 * 2 + u32::from(!open);
    char::from_u32(MARKER_BASE + offset).expect("valid private use character")
}

fn decode_marker(c: char) -> Option<(Kind, bool)> {
    let offset = u32::from(c).checked_sub(MARKER_BASE)?;
    let kind = *KINDS.iter().find(|kind| **kind as u32 == offset / 2)?;
    Some((kind, offset % 2 == 0))
}

/// Replaces the Markdown syntax in a composed message by markers of the styles.
///
/// Marker characters in the text itself are dropped.
pub(crate) fn to_markers(text: &str) -> String {
    let text: String = text
        .chars()
        .filter(|&c| decode_marker(c).is_none())
        .collect();
    let formatted = parse(&text);

    // at the same position, ranges end before others start
    let mut markers: Vec<(usize, bool, char)> = Vec::new();
    for (range, kind) in &formatted.ranges {
        markers.push((range.start, true, marker(*kind, true)));
        markers.push((range.end, false, marker(*kind, false)));
    }
    markers.sort_by_key(|&(pos, open, _)| (pos, open));

    let mut out = String::with_capacity(formatted.text.len() + markers.len() * 4);
    let mut pos = 0;
    for (marker_pos, _, marker) in markers {
        out.push_str(&formatted.text[pos..marker_pos]);
        out.push(marker);
        pos = marker_pos;
    }
    out.push_str(&formatted.text[pos..]);
    out
}

/// Removes the style markers from the text and returns the style body ranges.
///
/// Positions are counted in UTF-16 code units of the returned text, as in the Signal protocol.
pub(crate) fn take_markers(text: &str) -> (String, Vec<BodyRange>) {
    let mut out = String::with_capacity(text.len());
    let mut ranges = Vec::new();
    let mut starts: HashMap<u8, Vec<usize>> = HashMap::new();
    let mut pos = 0;
    for c in text.chars() {
        match decode_marker(c) {
            Some((kind, true)) => starts.entry(kind.bit()).or_default().push(pos),
            Some((kind, false)) => {
                let start = starts.get_mut(&kind.bit()).and_then(Vec::pop);
                if let Some(start) = start
                    && start < pos
                    && let (Ok(start), Ok(end)) = (u16::try_from(start), u16::try_from(pos))
                {
                    ranges.push(BodyRange {
                        start,
                        end,
                        value: AssociatedValue::Style(kind.style()),
                    });
                }
            }
            None => {
                out.push(c);
                pos += c.len_utf16();
            }
        }
    }
    (out, ranges)
}

/// Styles of each character of `text`, as bits of the kinds
fn char_kinds(text: &str, body_ranges: &[BodyRange]) -> Vec<u8> {
    let ranges: Vec<(usize, usize, u8)> = body_ranges
        .iter()
        .filter_map(|range| match &range.value {
            AssociatedValue::Style(style) => Some((
                usize::from(range.start),
                usize::from(range.end),
                Kind::from_style(style)?.bit(),
            )),
            AssociatedValue::MentionUuid(_) => None,
        })
        .collect();
    let mut pos = 0;
    text.chars()
        .map(|c| {
            let kinds = ranges
                .iter()
                .filter(|&&(start, end, _)| start <= pos && pos < end)
                .fold(0, |acc, &(_, _, bit)| acc | bit);
            pos += c.len_utf16();
            kinds
        })
        .collect()
}

fn formatted_char_kinds(formatted: &Formatted) -> Vec<u8> {
    formatted
        .text
        .char_indices()
        .map(|(pos, _)| {
            formatted
                .ranges
                .iter()
                .filter(|(range, _)| range.contains(&pos))
                .fold(0, |acc, (_, kind)| acc | kind.bit())
        })
        .collect()
}

/// Converts a sent message back to Markdown, for editing it.
///
/// The result is parsed back to the same text and styles. Styles which cannot be written so are
/// dropped.
pub(crate) fn to_markdown(text: &str, body_ranges: &[BodyRange]) -> String {
    let kinds = char_kinds(text, body_ranges);
    let round_trips = |markdown: &str| {
        let formatted = parse(markdown);
        formatted.text == text && formatted_char_kinds(&formatted) == kinds
    };
    for escape in [false, true] {
        for italic in ['*', '_'] {
            let markdown = write_markdown(text, &kinds, italic, escape);
            if round_trips(&markdown) {
                return markdown;
            }
        }
    }
    write_markdown(text, &vec![0; kinds.len()], '*', true)
}

/// Delimiter which opens `kind` after `before`
///
/// Emphasis uses `*`, or `_` after a `*` (and the other way round), so that adjacent delimiters
/// do not merge into one delimiter run.
fn delimiter(kind: Kind, italic: char, before: &str) -> &'static str {
    let emphasis = if before.ends_with(italic) {
        if italic == '*' { '_' } else { '*' }
    } else {
        italic
    };
    match (kind, emphasis) {
        (Kind::Spoiler, _) => "||",
        (Kind::Strikethrough, _) => "~~",
        (Kind::Bold, '*') => "**",
        (Kind::Bold, _) => "__",
        (Kind::Italic, '*') => "*",
        (Kind::Italic, _) => "_",
        (Kind::Monospace, _) => "`",
    }
}

fn write_markdown(text: &str, kinds: &[u8], italic: char, escape: bool) -> String {
    let urls = url_ranges(text);
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut out = String::with_capacity(text.len() + 16);
    // open kinds with the delimiter that opened them
    let mut open: Vec<(Kind, &'static str)> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let segment_kinds = kinds[i];
        let end = (i..chars.len())
            .find(|&j| kinds[j] != segment_kinds)
            .unwrap_or(chars.len());
        let wanted: Vec<Kind> = KINDS
            .into_iter()
            .filter(|&kind| kind != Kind::Monospace && segment_kinds & kind.bit() != 0)
            .collect();

        let common = open
            .iter()
            .zip(&wanted)
            .take_while(|((a, _), b)| a == *b)
            .count();
        for &(_, delimiter) in open[common..].iter().rev() {
            out.push_str(delimiter);
        }
        open.truncate(common);
        for &kind in &wanted[common..] {
            let delimiter = delimiter(kind, italic, &out);
            out.push_str(delimiter);
            open.push((kind, delimiter));
        }

        let segment_start = chars[i].0;
        let segment_end = chars.get(end).map_or(text.len(), |&(pos, _)| pos);
        let segment = &text[segment_start..segment_end];
        if segment_kinds & Kind::Monospace.bit() != 0 {
            out.push_str(&code_span(segment));
        } else if escape {
            for &(pos, c) in &chars[i..end] {
                let in_url = urls.iter().any(|url| url.contains(&pos));
                if !in_url && ESCAPABLE.contains(&c) {
                    out.push('\\');
                }
                out.push(c);
            }
        } else {
            out.push_str(segment);
        }
        i = end;
    }
    for &(_, delimiter) in open.iter().rev() {
        out.push_str(delimiter);
    }
    out
}

/// Writes `content` as a code span, with a backtick string longer than any in the content.
fn code_span(content: &str) -> String {
    let mut longest = 0;
    let mut run = 0;
    for c in content.chars() {
        run = if c == '`' { run + 1 } else { 0 };
        longest = longest.max(run);
    }
    let fence = "`".repeat(longest + 1);
    let is_space = |c: char| c == ' ' || c == '\n';
    let pad = content.starts_with('`')
        || content.ends_with('`')
        || (content.starts_with(is_space)
            && content.ends_with(is_space)
            && !content.chars().all(is_space));
    let pad = if pad { " " } else { "" };
    format!("{fence}{pad}{content}{pad}{fence}")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Parses `markdown` and returns the text, with each styled range in brackets and its kind.
    fn show(markdown: &str) -> String {
        let formatted = parse(markdown);
        let mut ranges = formatted.ranges.clone();
        let order = |kind: &Kind| KINDS.iter().position(|k| k == kind);
        ranges
            .sort_by_key(|(range, kind)| (range.start, std::cmp::Reverse(range.end), order(kind)));
        // opening tags in the order of the ranges, closing tags in reverse
        let mut events: Vec<(usize, bool, usize, String)> = Vec::new();
        for (seq, (range, kind)) in ranges.iter().enumerate() {
            let name = match kind {
                Kind::Spoiler => "spoiler",
                Kind::Strikethrough => "strike",
                Kind::Bold => "b",
                Kind::Italic => "i",
                Kind::Monospace => "code",
            };
            events.push((range.start, true, seq, format!("<{name}>")));
            events.push((range.end, false, usize::MAX - seq, format!("</{name}>")));
        }
        events.sort_by_key(|(pos, open, seq, _)| (*pos, *open, *seq));
        let mut out = String::new();
        let mut pos = 0;
        for (event_pos, _, _, tag) in events {
            out.push_str(&formatted.text[pos..event_pos]);
            out.push_str(&tag);
            pos = event_pos;
        }
        out.push_str(&formatted.text[pos..]);
        out
    }

    #[test]
    fn test_emphasis() {
        assert_eq!(show("*foo bar*"), "<i>foo bar</i>");
        assert_eq!(show("_foo bar_"), "<i>foo bar</i>");
        assert_eq!(show("**foo bar**"), "<b>foo bar</b>");
        assert_eq!(show("__foo bar__"), "<b>foo bar</b>");
        assert_eq!(show("***strong emph***"), "<b><i>strong emph</i></b>");
        assert_eq!(show("foo*bar*"), "foo<i>bar</i>");
        assert_eq!(show("*foo **bar** baz*"), "<i>foo <b>bar</b> baz</i>");
    }

    #[test]
    fn test_emphasis_not_applied() {
        // examples from section 6.2 of the CommonMark spec
        assert_eq!(show("a * foo bar*"), "a * foo bar*");
        assert_eq!(show("* a *"), "* a *");
        assert_eq!(show("foo_bar_"), "foo_bar_");
        assert_eq!(show("5*6*78"), "5<i>6</i>78");
        assert_eq!(show("snake_case_name"), "snake_case_name");
        assert_eq!(show("*foo bar *"), "*foo bar *");
        assert_eq!(show("**foo*"), "*<i>foo</i>");
        assert_eq!(show("*foo**"), "<i>foo</i>*");
        assert_eq!(show("*a\n\nb*"), "*a\n\nb*");
    }

    #[test]
    fn test_rule_of_three() {
        assert_eq!(show("*foo**bar**baz*"), "<i>foo<b>bar</b>baz</i>");
        assert_eq!(show("*foo**bar*"), "<i>foo**bar</i>");
        assert_eq!(show("foo***bar***baz"), "foo<b><i>bar</i></b>baz");
    }

    #[test]
    fn test_strikethrough_and_spoiler() {
        assert_eq!(show("~~gone~~"), "<strike>gone</strike>");
        assert_eq!(show("||secret||"), "<spoiler>secret</spoiler>");
        assert_eq!(show("~5 minutes~"), "~5 minutes~");
        assert_eq!(show("~~~no~~~"), "~~~no~~~");
        assert_eq!(show("a | b || c"), "a | b || c");
        assert_eq!(show("**~~both~~**"), "<strike><b>both</b></strike>");
    }

    #[test]
    fn test_code_spans() {
        assert_eq!(show("`code`"), "<code>code</code>");
        assert_eq!(show("`` a ` b ``"), "<code>a ` b</code>");
        assert_eq!(show("`*not emphasis*`"), "<code>*not emphasis*</code>");
        assert_eq!(show("`\\*`"), "<code>\\*</code>");
        assert_eq!(show("`unmatched"), "`unmatched");
        assert_eq!(show("```\nfn main() {}\n```"), "<code>fn main() {}</code>");
        assert_eq!(show("*a `*` b*"), "<i>a <code>*</code> b</i>");
    }

    #[test]
    fn test_backslash_escapes() {
        assert_eq!(show("\\*not emphasis\\*"), "*not emphasis*");
        assert_eq!(show("\\\\*emphasis*"), "\\<i>emphasis</i>");
        assert_eq!(show("C:\\Users\\bob"), "C:\\Users\\bob");
    }

    #[test]
    fn test_urls_are_left_alone() {
        assert_eq!(
            show("see https://example.com/a_b_c/*x*"),
            "see https://example.com/a_b_c/*x*"
        );
        assert_eq!(
            show("**https://example.com/**"),
            "<b>https://example.com/</b>"
        );
    }

    #[test]
    fn test_mention_placeholder_in_emphasis() {
        assert_eq!(show("hi **\u{FFFC}**!"), "hi <b>\u{FFFC}</b>!");
    }

    #[test]
    fn test_lists_and_math_are_not_mangled() {
        assert_eq!(show("* one\n* two"), "* one\n* two");
        assert_eq!(show("2 * 3 * 4"), "2 * 3 * 4");
    }

    #[test]
    fn test_markers_to_body_ranges() {
        // The emoji is two UTF-16 code units long.
        let markers = to_markers("\u{1F436} **bold** and `code`");
        let (text, ranges) = take_markers(&markers);
        assert_eq!(text, "\u{1F436} bold and code");
        assert_eq!(
            ranges,
            vec![
                BodyRange {
                    start: 3,
                    end: 7,
                    value: AssociatedValue::Style(Style::Bold),
                },
                BodyRange {
                    start: 12,
                    end: 16,
                    value: AssociatedValue::Style(Style::Monospace),
                },
            ]
        );
    }

    #[test]
    fn test_markers_in_text_are_dropped() {
        let text = format!("a{}b", marker(Kind::Bold, true));
        let (text, ranges) = take_markers(&to_markers(&text));
        assert_eq!(text, "ab");
        assert!(ranges.is_empty());
    }

    #[test]
    fn test_plain_text_is_unchanged() {
        let text = "hello, world";
        assert_eq!(take_markers(&to_markers(text)), (text.to_owned(), vec![]));
    }

    fn round_trip(markdown: &str) -> String {
        let (text, ranges) = take_markers(&to_markers(markdown));
        to_markdown(&text, &ranges)
    }

    #[test]
    fn test_to_markdown_round_trips() {
        for markdown in [
            "plain",
            "**bold** and *italic*",
            "***both***",
            "~~gone~~ ||secret|| `code`",
            "*a `code` b*",
            "**bold *italic* bold**",
            "snake_case and 2*3",
        ] {
            let (text, ranges) = take_markers(&to_markers(markdown));
            let edited = to_markdown(&text, &ranges);
            let (edited_text, edited_ranges) = take_markers(&to_markers(&edited));
            assert_eq!(edited_text, text, "{markdown} -> {edited}");
            assert_eq!(
                char_kinds(&edited_text, &edited_ranges),
                char_kinds(&text, &ranges),
                "{markdown} -> {edited}"
            );
        }
        assert_eq!(round_trip("**bold** and *italic*"), "**bold** and *italic*");
    }

    #[test]
    fn test_to_markdown_escapes_literal_syntax() {
        // sent as plain text, so it must stay plain when edited and sent again
        assert_eq!(round_trip("\\*not italic\\*"), "\\*not italic\\*");
    }

    #[test]
    fn test_to_markdown_intraword_italic() {
        let text = "foobarbaz";
        let ranges = [BodyRange {
            start: 3,
            end: 6,
            value: AssociatedValue::Style(Style::Italic),
        }];
        assert_eq!(to_markdown(text, &ranges), "foo*bar*baz");
    }

    #[test]
    fn test_to_markdown_overlapping_ranges() {
        // bold "abcd" and italic "cdef" overlap, as another client may send them
        let text = "abcdef";
        let ranges = [
            BodyRange {
                start: 0,
                end: 4,
                value: AssociatedValue::Style(Style::Bold),
            },
            BodyRange {
                start: 2,
                end: 6,
                value: AssociatedValue::Style(Style::Italic),
            },
        ];
        let markdown = to_markdown(text, &ranges);
        let (sent, sent_ranges) = take_markers(&to_markers(&markdown));
        assert_eq!(sent, text);
        assert_eq!(char_kinds(&sent, &sent_ranges), char_kinds(text, &ranges));
    }
}

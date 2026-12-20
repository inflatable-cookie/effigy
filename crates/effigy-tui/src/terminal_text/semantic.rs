//! Quiet highlighting for log lines whose producer sent no colour of its own:
//! timestamps recede, level words stand out and URLs are marked. A line with
//! any producer style is drawn exactly as its producer styled it.
use std::ops::Range;

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

use crate::core::muted;

/// Highlight one rendered line, unless something already styled it.
pub fn highlight_plain_line(line: Line<'static>) -> Line<'static> {
    if !is_plain(line.style) || line.spans.iter().any(|span| !is_plain(span.style)) {
        return line;
    }
    let text: String = line
        .spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect();
    let marks = marks(&text);
    if marks.is_empty() {
        return line;
    }
    // A debug line is background detail, so the whole line recedes with it.
    let base = match marks.iter().find_map(|(_, mark)| match mark {
        Mark::Level(level) => Some(*level),
        _ => None,
    }) {
        Some(Level::Debug) => Style::default().fg(muted()),
        _ => Style::default(),
    };
    let mut spans = Vec::with_capacity(marks.len() * 2 + 1);
    let mut done = 0;
    for (range, mark) in marks {
        if range.start > done {
            spans.push(Span::styled(text[done..range.start].to_owned(), base));
        }
        done = range.end;
        spans.push(Span::styled(text[range].to_owned(), mark.style()));
    }
    if done < text.len() {
        spans.push(Span::styled(text[done..].to_owned(), base));
    }
    Line::from(spans)
}

/// Whether a style draws nothing the terminal's own default would not. A
/// producer that ends colour with `ESC[39m` leaves such a style behind.
fn is_plain(style: Style) -> bool {
    let unset = |color: Option<Color>| matches!(color, None | Some(Color::Reset));
    unset(style.fg) && unset(style.bg) && style.add_modifier.is_empty()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Level {
    Error,
    Warn,
    Info,
    Ready,
    Debug,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mark {
    Timestamp,
    Level(Level),
    Url,
}

impl Mark {
    fn style(self) -> Style {
        let style = Style::default();
        match self {
            Self::Timestamp | Self::Level(Level::Debug) => style.fg(muted()),
            Self::Level(Level::Error) => style.fg(Color::Red),
            Self::Level(Level::Warn) => style.fg(Color::Yellow),
            Self::Level(Level::Info) => style.fg(Color::Cyan),
            Self::Level(Level::Ready) => style.fg(Color::Green),
            Self::Url => style.fg(Color::Cyan).add_modifier(Modifier::UNDERLINED),
        }
    }
}

/// Every mark in `text`, in order and without overlap.
fn marks(text: &str) -> Vec<(Range<usize>, Mark)> {
    let mut marks = Vec::new();
    let mut at = 0;
    if let Some(range) = timestamp(text) {
        at = range.end;
        marks.push((range, Mark::Timestamp));
    }
    let bytes = text.as_bytes();
    while at < bytes.len() {
        if !bytes[at].is_ascii_alphanumeric() && bytes[at] != b'_' {
            at += 1;
            continue;
        }
        // One word: the run of identifier characters, so `NO_ERROR` and
        // `ERROR_CODE` are names rather than levels.
        let start = at;
        while at < bytes.len() && (bytes[at].is_ascii_alphanumeric() || bytes[at] == b'_') {
            at += 1;
        }
        let word = &text[start..at];
        if matches!(word, "http" | "https") && text[at..].starts_with("://") {
            let end = url_end(text, start);
            if end > at + 3 {
                marks.push((start..end, Mark::Url));
            }
            at = end.max(at + 3);
        } else if start > 0 && bytes[start - 1] == b'[' && bytes.get(at) == Some(&b']') {
            // A bracketed word is a level in any case: `[ok]`, `[ERROR]`.
            let tag = word.to_ascii_uppercase();
            let tagged = if tag == "OK" {
                Some(Level::Ready)
            } else {
                level(&tag)
            };
            if let Some(level) = tagged {
                marks.push((start - 1..at + 1, Mark::Level(level)));
                at += 1;
            }
        } else if let Some(level) = level(word) {
            marks.push((start..at, Mark::Level(level)));
        }
    }
    marks
}

/// A bare level word counts only in capitals, so prose such as "no error" and
/// "ready when you are" stays plain.
fn level(word: &str) -> Option<Level> {
    Some(match word {
        "ERROR" | "FATAL" | "FAIL" | "FAILED" => Level::Error,
        "WARN" | "WARNING" => Level::Warn,
        "INFO" => Level::Info,
        "READY" => Level::Ready,
        "DEBUG" | "TRACE" => Level::Debug,
        _ => return None,
    })
}

/// Where a URL ends: at whitespace or a delimiter, without the punctuation of
/// the sentence around it.
fn url_end(text: &str, start: usize) -> usize {
    let rest = &text[start..];
    let end = rest
        .find(|ch: char| ch.is_whitespace() || matches!(ch, '"' | '\'' | '<' | '>' | '`' | '|'))
        .unwrap_or(rest.len());
    let url = rest[..end].trim_end_matches(['.', ',', ';', ':', '!', '?', ')', ']', '}']);
    start + url.len()
}

/// A leading `2026-12-20T10:11:12.345Z`, `2026-12-20 10:11:12` or `10:11:12`,
/// with or without brackets around it.
fn timestamp(text: &str) -> Option<Range<usize>> {
    let bytes = text.as_bytes();
    let start = bytes.iter().position(|byte| *byte != b' ')?;
    let bracketed = bytes[start] == b'[';
    let mut at = start + usize::from(bracketed);
    if let Some(end) = shape(bytes, at, b"dddd-dd-dd") {
        if !matches!(bytes.get(end), Some(b'T' | b't' | b' ')) {
            return None;
        }
        at = end + 1;
    }
    at = shape(bytes, at, b"dd:dd:dd")?;
    let digits = |from: usize| {
        bytes[from..]
            .iter()
            .take_while(|byte| byte.is_ascii_digit())
            .count()
    };
    if matches!(bytes.get(at), Some(b'.' | b',')) && digits(at + 1) > 0 {
        at += 1 + digits(at + 1);
    }
    if matches!(bytes.get(at), Some(b'Z' | b'z')) {
        at += 1;
    } else if matches!(bytes.get(at), Some(b'+' | b'-')) {
        at = shape(bytes, at + 1, b"dd:dd")
            .or_else(|| shape(bytes, at + 1, b"dddd"))
            .unwrap_or(at);
    }
    if bracketed {
        return (bytes.get(at) == Some(&b']')).then_some(start..at + 1);
    }
    // `10:11:12abc` is some other token that happens to begin like a time.
    let ends = bytes
        .get(at)
        .is_none_or(|byte| !byte.is_ascii_alphanumeric() && *byte != b':' && byte.is_ascii());
    ends.then_some(start..at)
}

/// Match `pattern` at `at`, where `d` is any digit; the end when it matches.
fn shape(bytes: &[u8], at: usize, pattern: &[u8]) -> Option<usize> {
    let end = at + pattern.len();
    bytes
        .get(at..end)?
        .iter()
        .zip(pattern)
        .all(|(byte, expected)| match expected {
            b'd' => byte.is_ascii_digit(),
            literal => byte == literal,
        })
        .then_some(end)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn styled(text: &str) -> Vec<(String, Style)> {
        let line = highlight_plain_line(Line::from(text.to_owned()));
        let spans: Vec<_> = line
            .spans
            .into_iter()
            .map(|span| (span.content.into_owned(), span.style))
            .collect();
        let shown: String = spans.iter().map(|(text, _)| text.as_str()).collect();
        assert_eq!(shown, text, "highlighting never changes the text");
        spans
    }
    /// The parts of `text` that are not drawn in the default style.
    fn accents(text: &str) -> Vec<(String, Style)> {
        let mut spans = styled(text);
        spans.retain(|(_, style)| *style != Style::default());
        spans
    }
    fn fg(text: &str, color: Color) -> (String, Style) {
        (text.to_owned(), Style::default().fg(color))
    }

    #[test]
    fn plain_lines_show_their_time_level_and_urls() {
        let url = Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::UNDERLINED);
        assert_eq!(
            styled("2026-12-20T10:11:12.345Z  INFO listening on http://localhost:3000/a?b=1."),
            [
                fg("2026-12-20T10:11:12.345Z", muted()),
                ("  ".into(), Style::default()),
                fg("INFO", Color::Cyan),
                (" listening on ".into(), Style::default()),
                ("http://localhost:3000/a?b=1".into(), url),
                (".".into(), Style::default()),
            ]
        );
        for (word, color) in [
            ("ERROR", Color::Red),
            ("FATAL", Color::Red),
            ("FAIL", Color::Red),
            ("[error]", Color::Red),
            ("[ERROR]", Color::Red),
            ("WARN", Color::Yellow),
            ("WARNING", Color::Yellow),
            ("[warn]", Color::Yellow),
            ("READY", Color::Green),
            ("[ok]", Color::Green),
            ("[info]", Color::Cyan),
        ] {
            assert_eq!(
                accents(&format!("née {word}: text")),
                [fg(word, color)],
                "{word}"
            );
        }
        // Detail recedes as a whole line.
        assert_eq!(
            accents("DEBUG polling"),
            [fg("DEBUG", muted()), fg(" polling", muted())]
        );
    }

    #[test]
    fn timestamps_are_recognised_only_as_a_whole_prefix() {
        for time in [
            "10:11:12",
            "10:11:12.5",
            "[10:11:12]",
            "2026-12-20 10:11:12,345",
            "2026-12-20T10:11:12+01:00",
            "2026-12-20T10:11:12-0500",
            "[2026-12-20T10:11:12Z]",
        ] {
            assert_eq!(accents(&format!("{time} up")), [fg(time, muted())]);
            assert_eq!(accents(time), [fg(time, muted())]);
        }
        for other in [
            "10:11",
            "10:11:12:13 up",
            "at 10:11:12",
            "2026-12-20 up",
            "é",
        ] {
            assert!(accents(other).is_empty(), "{other}");
        }
    }

    #[test]
    fn prose_names_and_bare_schemes_stay_plain() {
        for text in [
            "",
            "no error here, ready when you are",
            "NO_ERROR ERROR_CODE INFORMATION",
            "[vite] ok http:// [",
            "xhttp://not-a-scheme",
        ] {
            assert!(accents(text).is_empty(), "{text}");
        }
    }

    #[test]
    fn a_line_its_producer_styled_is_left_alone() {
        let green = Style::default().fg(Color::Green);
        let line = Line::from(vec![
            Span::styled("ok", green),
            Span::raw(" ERROR http://x"),
        ]);
        assert_eq!(highlight_plain_line(line.clone()), line);
        let bold = Line::from(Span::styled(
            "ERROR",
            Style::default().add_modifier(Modifier::BOLD),
        ));
        assert_eq!(highlight_plain_line(bold.clone()), bold);
        // A producer's reset to the terminal default is not a style.
        let reset = Span::styled("ERROR", Style::default().fg(Color::Reset));
        assert_eq!(
            highlight_plain_line(Line::from(reset)).spans[0].style,
            Style::default().fg(Color::Red)
        );
    }
}

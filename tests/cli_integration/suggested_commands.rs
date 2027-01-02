//! Every command an Effigy message suggests is a command Effigy accepts.
//!
//! effigy#318: error text told an operator to run `effigy tasks status --all`
//! and `effigy container exec app -- …`, and printed the whole help panel for a
//! mistyped word. This test is the guard: it collects every backtick-quoted
//! `effigy …` form in the source of `src/` and `crates/`, substitutes the
//! placeholders a message uses (`<NAME>`, `<run>`, `{selector}`), and parses it
//! with this checkout's real grammar. A form that does not parse fails here.
//!
//! It reads string literals only: a doc comment or a code comment is prose
//! about a command, not a message that tells a person what to type.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use effigy_cli::parse_command;
use walkdir::WalkDir;

/// Spans that are deliberately not one command form, with the reason.
///
/// Keep this list short and truthful: each entry is a shape that cannot be
/// parsed because it is prose or belongs to another build's grammar, never
/// because the command it names is wrong. An entry that stops appearing fails
/// the test.
const NOT_A_COMMAND_FORM: &[(&str, &str)] = &[
    (
        "effigy help sample",
        "`<group>` and `<command>` stand for one of the names the sentence lists, and no list value is a help topic's own name",
    ),
];

/// Top-level words this grammar refuses outright.
///
/// A message that spells one is naming the refusal, so it never suggests it.
const RETIRED_TOP_LEVEL_WORDS: &[&str] = &[
    "watch", "catalog", "demo", "deploy", "graph", "artifact", "artefact", "drafts", "draft",
    "system",
];

/// These following words turn a command mention into a refusal or description.
const REFUSAL_MARKERS: &[&str] = &[
    " is retired",
    " was retired",
    " are retired",
    " was removed",
    " were removed",
    " is unsupported",
    " is not supported",
    " does not accept",
    " does not exist",
    " does not support",
    " is not a form",
    " is not a git URL",
    " is only valid with",
    " requires",
    " needs",
    " takes ",
    " is read-only",
    " is invalid",
    " cannot be combined",
    " could not",
    " cannot ",
    " only ",
    " is not a ",
    " refuses ",
    " stays ",
    " is unchanged",
    " task lookup",
    " names an invalid",
    " failed for ",
];

/// Markers read anywhere in the literal: the sentence may lead with them.
const LITERAL_MARKERS: &[&str] = &[
    "unknown argument",
    "unknown help topic",
    "only supports",
    "is only valid with",
];

/// One suggested form found in the tree.
struct Suggestion {
    file: PathBuf,
    line: usize,
    literal: String,
}

#[test]
fn every_suggested_effigy_command_parses_under_this_grammar() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut suggestions: BTreeMap<String, Suggestion> = BTreeMap::new();
    for file in source_files(root) {
        let text = std::fs::read_to_string(&file).expect("read source file");
        for (line, literal) in string_literals(&text) {
            for (start, span) in backtick_spans(&literal) {
                if !is_effigy_form(&span)
                    || is_refusal(&literal, start)
                    || is_retired(&span)
                    || is_older_version_form(&literal, start)
                {
                    continue;
                }
                let Some(normalised) = normalise(&span) else {
                    continue;
                };
                suggestions.entry(normalised).or_insert(Suggestion {
                    file: file.clone(),
                    line,
                    literal: literal.clone(),
                });
            }
        }
    }
    println!("scanned {} distinct suggested forms", suggestions.len());
    assert!(
        suggestions.len() > 100,
        "the scan must find the messages, found {}",
        suggestions.len()
    );

    let allowlisted: BTreeMap<&str, &str> = NOT_A_COMMAND_FORM.iter().copied().collect();
    let mut failures = Vec::new();
    for (form, suggestion) in &suggestions {
        if allowlisted.contains_key(form.as_str()) {
            continue;
        }
        if let Err(error) = parse_suggestion(form) {
            let context: String = suggestion.literal.chars().take(90).collect();
            failures.push(format!(
                "{}:{} `{}` — {error}\n      literal: {}",
                relative(root, &suggestion.file),
                suggestion.line,
                form,
                context.replace('\n', " ")
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{} suggested command(s) do not parse:\n{}",
        failures.len(),
        failures.join("\n")
    );

    // effigy#313 replaced the held-environment refusal's inventory suggestion
    // with the holder's run commands, so the run forms are the anchors there.
    for anchor in [
        "effigy run stop sample",
        "effigy run status sample",
        "effigy tasks status sample",
        "effigy doctor",
        "effigy container sample up",
        "effigy container sample status",
    ] {
        assert!(
            suggestions.contains_key(anchor),
            "the scan lost the `{anchor}` message"
        );
    }

    for (form, reason) in NOT_A_COMMAND_FORM {
        assert!(
            suggestions.contains_key(*form),
            "stale allowlist entry `{form}` ({reason})"
        );
        assert!(
            parse_suggestion(form).is_err(),
            "`{form}` parses, so it is not an exception ({reason})"
        );
        assert!(!reason.trim().is_empty(), "`{form}` needs a reason");
    }
}

/// `parse_command` takes the argv a shell hands the program — the words after
/// `effigy` — so the message's own `effigy` prefix is dropped.
fn parse_suggestion(form: &str) -> Result<(), String> {
    let args: Vec<String> = form.split(' ').skip(1).map(str::to_owned).collect();
    parse_command(args)
        .map(|_| ())
        .map_err(|error| error.to_string())
}

fn is_refusal(literal: &str, span_start: usize) -> bool {
    if LITERAL_MARKERS
        .iter()
        .any(|marker| literal.contains(marker))
    {
        return true;
    }
    let after = &literal[span_start..];
    REFUSAL_MARKERS.iter().any(|marker| after.contains(marker))
}

/// A suggestion that names an older Effigy version's own command, such as the
/// `effigy container migrate` that only v0.21.0 still has. The message says
/// which version runs it, so this checkout's grammar is not the one to parse it
/// with. Only two spellings count: "the last version that can: `…`" right
/// before the form, and "`…` with v0.x.y" right after it. Any other suggestion
/// in the same literal is still parsed.
fn is_older_version_form(literal: &str, span_start: usize) -> bool {
    let before = literal[..span_start].trim_end_matches('`').trim_end();
    if before.ends_with("the last version that can:") {
        return true;
    }
    literal[span_start..]
        .split_once('`')
        .is_some_and(|(_, rest)| rest.trim_start().starts_with("with v0."))
}

#[test]
fn a_form_is_older_version_only_when_the_message_names_the_version() {
    for literal in [
        "v0.21.0 is the last version that can: `effigy container migrate` there writes it.",
        "Run `effigy container migrate web` with v0.21.0, or declare services.",
    ] {
        let start = literal.find("effigy").expect("form");
        assert!(is_older_version_form(literal, start), "{literal}");
    }
    for literal in [
        "Run `effigy container migrate web` to convert it.",
        "Run `effigy doctor`; v0.21.0 is the last version that can convert it.",
        "Use `effigy tasks` with the installed binary.",
    ] {
        let start = literal.find("effigy").expect("form");
        assert!(!is_older_version_form(literal, start), "{literal}");
    }
}

fn is_retired(span: &str) -> bool {
    span.split_whitespace()
        .nth(1)
        .is_some_and(|word| RETIRED_TOP_LEVEL_WORDS.contains(&word.trim_matches(['`', ','])))
}

fn source_files(root: &Path) -> Vec<PathBuf> {
    let mut files: Vec<_> = ["src", "crates"]
        .into_iter()
        .flat_map(|dir| {
            WalkDir::new(root.join(dir))
                .into_iter()
                .filter_entry(|entry| !entry.file_type().is_dir() || entry.file_name() != "target")
        })
        .filter_map(Result::ok)
        .filter(|entry| {
            !entry.file_type().is_dir() && entry.path().extension().is_some_and(|ext| ext == "rs")
        })
        .map(walkdir::DirEntry::into_path)
        .collect();
    files.sort();
    files
}

fn relative(root: &Path, file: &Path) -> String {
    file.strip_prefix(root)
        .unwrap_or(file)
        .display()
        .to_string()
}

fn is_effigy_form(span: &str) -> bool {
    let span = span.trim();
    span == "effigy" || span.starts_with("effigy ")
}

/// A usage alternation contributes its first flag or placeholder branch.
fn normalise(span: &str) -> Option<String> {
    let mut words = Vec::new();
    for raw in span.split_whitespace() {
        let (word, last) = if let Some((first, _)) = raw.split_once('|') {
            if !raw.contains(['<', '{']) && !first.starts_with('-') {
                return None;
            }
            (first, true)
        } else if raw.ends_with("...") && raw.contains(['<', '{']) {
            (&raw[..raw.len() - 3], true)
        } else if raw.contains("...") || raw.contains('…') {
            break;
        } else {
            (raw, false)
        };
        let word = word.trim_matches(['[', ']', '(', ')', ',', ';', ':', '.', '\'', '"']);
        if !word.is_empty() {
            let value = if word.contains(['<', '{']) {
                sample_value(word, words.last().copied())
            } else {
                word
            };
            words.push(value);
        }
        if last {
            break;
        }
    }
    (!words.is_empty()).then(|| words.join(" "))
}

fn sample_value(placeholder: &str, preceding: Option<&str>) -> &'static str {
    if preceding == Some("--platform") {
        return "linux-any";
    }
    let name = placeholder
        .trim_matches(['<', '>', '{', '}', '[', ']'])
        .to_ascii_lowercase();
    let flag = preceding
        .filter(|flag| flag.starts_with("--"))
        .unwrap_or("");
    for (markers, example) in [
        (
            &["digest", "sha"][..],
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        ),
        (&["token", "scope"][..], "abcdef0123456789abcdef0123456789"),
        (&["url"][..], "https://example.test/repo.git"),
        (
            &["path", "file", "dir", "checkout", "repo", "toml"][..],
            "/tmp/effigy-checkout",
        ),
        (&["manager"][..], "cargo"),
        (&["skill"][..], "northstar/sample"),
        (
            &[
                "gib", "ms", "bytes", "count", "limit", "size", "port", "uid", "seconds", "disk",
            ][..],
            "1",
        ),
    ] {
        if markers
            .iter()
            .any(|marker| name.contains(marker) || flag.contains(marker))
        {
            return example;
        }
    }
    if name == "n" && flag.is_empty() {
        "1"
    } else {
        "sample"
    }
}

/// Backtick-quoted spans in one string literal, each with its start offset.
fn backtick_spans(literal: &str) -> Vec<(usize, String)> {
    let mut spans = Vec::new();
    let mut start = 0;
    while let Some(open) = literal[start..].find('`') {
        let span_start = start + open + 1;
        let Some(close) = literal[span_start..].find('`') else {
            break;
        };
        spans.push((
            span_start,
            literal[span_start..span_start + close].trim().to_owned(),
        ));
        start = span_start + close + 1;
    }
    spans
}

/// Walk Rust string literals, skipping comments and character literals.
fn string_literals(mut source: &str) -> Vec<(usize, String)> {
    let mut literals = Vec::new();
    let mut line = 1;
    while let Some(first) = source.chars().next() {
        let literal = if let Some(quoted) = source.strip_prefix('"') {
            let mut body = String::new();
            let mut chars = quoted.char_indices();
            let end = loop {
                match chars.next() {
                    Some((offset, '"')) => break offset + 2,
                    Some((_, '\\')) => {
                        if let Some((_, escaped)) = chars.next() {
                            body.push(if matches!(escaped, 'n' | 't') {
                                ' '
                            } else {
                                escaped
                            });
                        }
                    }
                    Some((_, character)) => body.push(character),
                    None => break source.len(),
                }
            };
            Some((end, body))
        } else {
            raw_string(source).map(|(end, body)| (end, body.to_owned()))
        };
        let next = if let Some((end, body)) = literal {
            literals.push((line, body));
            end
        } else if source.starts_with("//") {
            source.find('\n').unwrap_or(source.len())
        } else if source.starts_with("/*") {
            block_comment_end(source)
        } else {
            character_literal_end(source).unwrap_or(first.len_utf8())
        };
        let (consumed, remaining) = source.split_at(next);
        line += consumed.bytes().filter(|&byte| byte == b'\n').count();
        source = remaining;
    }
    literals
}

fn raw_string(source: &str) -> Option<(usize, &str)> {
    let raw = source
        .strip_prefix(['b', 'c'])
        .unwrap_or(source)
        .strip_prefix('r')?;
    let hashes = raw.bytes().take_while(|&byte| byte == b'#').count();
    let body = raw[hashes..].strip_prefix('"')?;
    let close = format!("\"{}", "#".repeat(hashes));
    let end = body.find(&close).unwrap_or(body.len());
    let consumed = source.len() - body.len() + (end + close.len()).min(body.len());
    Some((consumed, &body[..end]))
}

fn block_comment_end(source: &str) -> usize {
    let mut depth = 1;
    let mut index = 2;
    let bytes = source.as_bytes();
    while index + 1 < bytes.len() {
        match &bytes[index..index + 2] {
            b"/*" => depth += 1,
            b"*/" => {
                depth -= 1;
                if depth == 0 {
                    return index + 2;
                }
            }
            _ => {
                index += 1;
                continue;
            }
        }
        index += 2;
    }
    source.len()
}

fn character_literal_end(source: &str) -> Option<usize> {
    let mut chars = source.strip_prefix('\'')?.char_indices();
    if chars.next()?.1 == '\\' {
        match chars.next()?.1 {
            'x' => {
                chars.next()?;
                chars.next()?;
            }
            'u' => {
                chars.find(|&(_, character)| character == '}')?;
            }
            _ => {}
        }
    }
    let (offset, close) = chars.next()?;
    (close == '\'').then_some(offset + 2)
}

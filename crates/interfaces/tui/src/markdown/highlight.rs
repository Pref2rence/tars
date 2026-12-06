//! Pure-Rust, zero-unsafe, single-pass `O(n)` lexical syntax highlighter and
//! unified diff line highlighter.

use crate::theme::Theme;
use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};

/// Maximum code-block byte size eligible for lexical highlighting (`64 KiB`).
///
/// Larger inputs fall back immediately to plain unhighlighted lines in `O(n)`
/// time so oversized blocks never stall the background cache or UI.
pub(crate) const MAX_HIGHLIGHT_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Language {
    Rust,
    TypeScript,
    Python,
    Go,
    Shell,
    Json,
    Toml,
    Yaml,
    Sql,
    CFamily,
    Diff,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MultiLineQuote {
    Backtick,
    TripleDouble,
    TripleSingle,
    RustRaw(usize),
}

#[derive(Default, Clone, Copy)]
struct LexerState {
    block_comment_depth: usize,
    multiline_quote: Option<MultiLineQuote>,
}

/// Sanitize untrusted text before placing it into Ratatui `Span`s.
pub(super) fn sanitize_text(input: &str) -> String {
    let escaped = tars_app::permission::escape_untrusted_text(input);
    if escaped.contains('\t') {
        escaped.replace('\t', "    ")
    } else {
        escaped
    }
}

/// Sanitize single-line metadata (language tags, URLs, titles) so no `\n` or
/// control/BiDi characters survive.
pub(super) fn sanitize_single_line(input: &str) -> String {
    let sanitized = sanitize_text(input);
    if sanitized.contains('\n') {
        sanitized.replace('\n', " ")
    } else {
        sanitized
    }
}

/// Parse the first whitespace/comma-delimited token of a fence info string.
fn parse_language(lang: &str) -> Option<Language> {
    let token = lang
        .trim()
        .split(|c: char| c.is_whitespace() || c == ',')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    match token.as_str() {
        "rust" | "rs" => Some(Language::Rust),
        "typescript" | "ts" | "tsx" | "javascript" | "js" | "jsx" => Some(Language::TypeScript),
        "python" | "py" => Some(Language::Python),
        "go" => Some(Language::Go),
        "sh" | "bash" | "zsh" | "shell" => Some(Language::Shell),
        "json" | "jsonc" => Some(Language::Json),
        "toml" => Some(Language::Toml),
        "yaml" | "yml" => Some(Language::Yaml),
        "sql" => Some(Language::Sql),
        "c" | "cpp" | "c++" | "h" | "hpp" => Some(Language::CFamily),
        "diff" | "patch" => Some(Language::Diff),
        _ => None,
    }
}

/// Split sanitized code into logical lines without dropping internal blank lines
/// and without adding a phantom trailing blank line for a single terminating `\n`.
fn split_code_lines(code: &str) -> Vec<&str> {
    if code.is_empty() {
        return Vec::new();
    }
    let body = code.strip_suffix('\n').unwrap_or(code);
    body.split('\n').collect()
}

/// Highlight a code block using a single-pass `O(n)` lexical scanner.
///
/// Unknown/empty languages and inputs larger than [`MAX_HIGHLIGHT_BYTES`] fall
/// back immediately to plain `Style::default()` lines with zero lines dropped.
pub(crate) fn highlight_code(lang: &str, code: &str, theme: &Theme) -> Vec<Line<'static>> {
    let sanitized = sanitize_text(code);
    let lines = split_code_lines(&sanitized);
    if code.len() > MAX_HIGHLIGHT_BYTES || sanitized.len() > MAX_HIGHLIGHT_BYTES {
        return lines
            .into_iter()
            .map(|line| Line::raw(line.to_owned()))
            .collect();
    }
    let Some(language) = parse_language(lang) else {
        return lines
            .into_iter()
            .map(|line| Line::raw(line.to_owned()))
            .collect();
    };
    if language == Language::Diff {
        return lines
            .into_iter()
            .map(|line| highlight_diff_line_sanitized(line, theme))
            .collect();
    }
    let mut state = LexerState::default();
    lines
        .into_iter()
        .map(|line| Line::from(highlight_line(language, line, &mut state, theme)))
        .collect()
}

/// Highlight a single unified diff line (`+` add, `-` del, `@@` hunk, headers muted/bold).
pub(crate) fn highlight_diff_line(line: &str, theme: &Theme) -> Line<'static> {
    let clean = sanitize_single_line(line);
    highlight_diff_line_sanitized(&clean, theme)
}

fn highlight_diff_line_sanitized(line: &str, theme: &Theme) -> Line<'static> {
    let style = if line.starts_with("diff --git ")
        || line.starts_with("index ")
        || line.starts_with("+++")
        || line.starts_with("---")
        || line.starts_with("new file mode ")
        || line.starts_with("deleted file mode ")
        || line.starts_with("similarity index ")
        || line.starts_with("rename from ")
        || line.starts_with("rename to ")
    {
        Style::default()
            .fg(theme.muted)
            .add_modifier(Modifier::BOLD)
    } else if line.starts_with("@@") {
        Style::default().fg(theme.diff_hunk)
    } else if line.starts_with('+') {
        Style::default().fg(theme.diff_add)
    } else if line.starts_with('-') {
        Style::default().fg(theme.diff_del)
    } else {
        Style::default()
    };
    Line::from(vec![Span::styled(line.to_owned(), style)])
}

fn comment_style(theme: &Theme) -> Style {
    Style::default()
        .fg(theme.muted)
        .add_modifier(Modifier::ITALIC)
}

fn string_style(theme: &Theme) -> Style {
    Style::default().fg(theme.syntax_string)
}

pub(super) fn keyword_style(theme: &Theme) -> Style {
    Style::default().fg(theme.syntax_keyword)
}

pub(super) fn type_style(theme: &Theme) -> Style {
    Style::default().fg(theme.syntax_type)
}

pub(super) fn number_style(theme: &Theme) -> Style {
    Style::default().fg(theme.syntax_number)
}

fn push_span(spans: &mut Vec<Span<'static>>, text: &str, style: Style) {
    if text.is_empty() {
        return;
    }
    if let Some(last) = spans.last_mut()
        && last.style == style
    {
        last.content.to_mut().push_str(text);
        return;
    }
    spans.push(Span::styled(text.to_owned(), style));
}

fn supports_slash_comments(lang: Language) -> bool {
    matches!(
        lang,
        Language::Rust | Language::TypeScript | Language::Go | Language::Json | Language::CFamily
    )
}

fn supports_block_comments(lang: Language) -> bool {
    matches!(
        lang,
        Language::Rust
            | Language::TypeScript
            | Language::Go
            | Language::Json
            | Language::Sql
            | Language::CFamily
    )
}

fn supports_hash_comments(lang: Language) -> bool {
    matches!(
        lang,
        Language::Python | Language::Shell | Language::Toml | Language::Yaml
    )
}

fn highlight_line(
    lang: Language,
    line: &str,
    state: &mut LexerState,
    theme: &Theme,
) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    // TOML section header `[section]` / `[[array]]`
    if lang == Language::Toml && state.block_comment_depth == 0 && state.multiline_quote.is_none() {
        let trimmed_start = line.len() - line.trim_start_matches(' ').len();
        if bytes.get(trimmed_start) == Some(&b'[') {
            push_span(&mut spans, &line[..trimmed_start], Style::default());
            if let Some(comment_pos) = find_toml_comment(&line[trimmed_start..]) {
                let abs = trimmed_start + comment_pos;
                push_span(
                    &mut spans,
                    &line[trimmed_start..abs],
                    type_style(theme).add_modifier(Modifier::BOLD),
                );
                push_span(&mut spans, &line[abs..], comment_style(theme));
            } else {
                push_span(
                    &mut spans,
                    &line[trimmed_start..],
                    type_style(theme).add_modifier(Modifier::BOLD),
                );
            }
            return spans;
        }
    }

    // Track whether we're at the start of a key position for TOML/YAML.
    let mut line_key_eligible = matches!(lang, Language::Toml | Language::Yaml);

    while i < len {
        // 1. Continuation of multi-line block comment
        if state.block_comment_depth > 0 {
            let start = i;
            while i < len {
                if lang == Language::Rust && i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'*'
                {
                    state.block_comment_depth += 1;
                    i += 2;
                } else if i + 1 < len && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    state.block_comment_depth -= 1;
                    i += 2;
                    if state.block_comment_depth == 0 {
                        break;
                    }
                } else {
                    i += char_len_at(line, i);
                }
            }
            push_span(&mut spans, &line[start..i], comment_style(theme));
            continue;
        }

        // 2. Continuation of multi-line string / raw string / backtick
        if let Some(mq) = state.multiline_quote {
            let start = i;
            let closed = scan_multiline_quote(lang, line, &mut i, mq);
            if closed {
                state.multiline_quote = None;
            }
            push_span(&mut spans, &line[start..i], string_style(theme));
            continue;
        }

        let b = bytes[i];

        // Whitespace
        if b == b' ' {
            let start = i;
            while i < len && bytes[i] == b' ' {
                i += 1;
            }
            push_span(&mut spans, &line[start..i], Style::default());
            continue;
        }

        // Line / block comments
        if supports_slash_comments(lang) && i + 1 < len && b == b'/' && bytes[i + 1] == b'/' {
            push_span(&mut spans, &line[i..], comment_style(theme));
            break;
        }
        if supports_block_comments(lang) && i + 1 < len && b == b'/' && bytes[i + 1] == b'*' {
            state.block_comment_depth = 1;
            let start = i;
            i += 2;
            while i < len {
                if lang == Language::Rust && i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'*'
                {
                    state.block_comment_depth += 1;
                    i += 2;
                } else if i + 1 < len && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    state.block_comment_depth -= 1;
                    i += 2;
                    if state.block_comment_depth == 0 {
                        break;
                    }
                } else {
                    i += char_len_at(line, i);
                }
            }
            push_span(&mut spans, &line[start..i], comment_style(theme));
            continue;
        }
        if supports_hash_comments(lang)
            && b == b'#'
            && (lang != Language::Yaml || i == 0 || bytes[i - 1] == b' ')
        {
            push_span(&mut spans, &line[i..], comment_style(theme));
            break;
        }
        if lang == Language::Sql && i + 1 < len && b == b'-' && bytes[i + 1] == b'-' {
            push_span(&mut spans, &line[i..], comment_style(theme));
            break;
        }

        // C/C++ preprocessor directive (`#include`, `#define`, etc.)
        if lang == Language::CFamily && b == b'#' && line[..i].trim().is_empty() {
            let start = i;
            i += 1;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            push_span(&mut spans, &line[start..i], keyword_style(theme));
            continue;
        }

        // YAML list prefix `- ` keeps key eligibility for `- key: val`
        if lang == Language::Yaml
            && line_key_eligible
            && b == b'-'
            && bytes.get(i + 1) == Some(&b' ')
        {
            push_span(&mut spans, "- ", Style::default());
            i += 2;
            continue;
        }

        // YAML unquoted key at key position: `key:` (followed by space or EOL)
        if lang == Language::Yaml
            && line_key_eligible
            && b != b'"'
            && b != b'\''
            && let Some(colon_end) = scan_yaml_key(line, i)
        {
            push_span(&mut spans, &line[i..colon_end], type_style(theme));
            push_span(&mut spans, ":", Style::default());
            i = colon_end + 1;
            line_key_eligible = false;
            continue;
        }

        // TOML unquoted key before `=` (including dotted keys like `a.b =`)
        if lang == Language::Toml
            && line_key_eligible
            && (b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            && let Some(key_end) = scan_toml_key(line, i)
        {
            push_span(&mut spans, &line[i..key_end], type_style(theme));
            i = key_end;
            line_key_eligible = false;
            continue;
        }

        // Once we encounter non-whitespace/non-key token on TOML/YAML line, disable key-only shortcut
        if matches!(lang, Language::Toml | Language::Yaml) && b != b'.' && b != b'=' && b != b':' {
            line_key_eligible = false;
        }

        // Rust raw strings: r"...", r#"..."#, br#"..."#, cr#"..."#
        if lang == Language::Rust
            && let Some((prefix_len, hashes)) = detect_rust_raw_string(bytes, i)
        {
            let start = i;
            i += prefix_len;
            let mq = MultiLineQuote::RustRaw(hashes);
            if !scan_multiline_quote(lang, line, &mut i, mq) {
                state.multiline_quote = Some(mq);
            }
            push_span(&mut spans, &line[start..i], string_style(theme));
            continue;
        }

        // Python / TOML triple-quoted strings `"""..."""` or `'''...'''`
        if matches!(lang, Language::Python | Language::Toml)
            && i + 2 < len
            && ((b == b'"' && bytes[i + 1] == b'"' && bytes[i + 2] == b'"')
                || (b == b'\'' && bytes[i + 1] == b'\'' && bytes[i + 2] == b'\''))
        {
            let start = i;
            let mq = if b == b'"' {
                MultiLineQuote::TripleDouble
            } else {
                MultiLineQuote::TripleSingle
            };
            i += 3;
            if !scan_multiline_quote(lang, line, &mut i, mq) {
                state.multiline_quote = Some(mq);
            }
            push_span(&mut spans, &line[start..i], string_style(theme));
            continue;
        }

        // Backtick strings (Go raw strings & JS/TS template literals)
        if matches!(lang, Language::Go | Language::TypeScript) && b == b'`' {
            let start = i;
            i += 1;
            if !scan_multiline_quote(lang, line, &mut i, MultiLineQuote::Backtick) {
                state.multiline_quote = Some(MultiLineQuote::Backtick);
            }
            push_span(&mut spans, &line[start..i], string_style(theme));
            continue;
        }

        // Double-quoted strings
        if b == b'"' {
            let start = i;
            i += 1;
            while i < len {
                if bytes[i] == b'\\' && i + 1 < len {
                    i += 1 + char_len_at(line, i + 1);
                } else if bytes[i] == b'"' {
                    i += 1;
                    break;
                } else {
                    i += char_len_at(line, i);
                }
            }
            let style = if is_quoted_key(lang, line, i) {
                type_style(theme)
            } else {
                string_style(theme)
            };
            push_span(&mut spans, &line[start..i], style);
            continue;
        }

        // Single-quoted strings / Rust char literals & lifetimes
        if b == b'\'' {
            if lang == Language::Rust {
                if let Some(end) = scan_rust_char_literal(line, i) {
                    push_span(&mut spans, &line[i..end], string_style(theme));
                    i = end;
                } else if let Some(end) = scan_rust_lifetime(line, i) {
                    push_span(&mut spans, &line[i..end], type_style(theme));
                    i = end;
                } else {
                    push_span(&mut spans, "'", Style::default());
                    i += 1;
                }
                continue;
            }
            if matches!(
                lang,
                Language::TypeScript
                    | Language::Python
                    | Language::Shell
                    | Language::Toml
                    | Language::Yaml
                    | Language::Sql
                    | Language::CFamily
                    | Language::Go
            ) {
                let start = i;
                i += 1;
                let supports_backslash =
                    !matches!(lang, Language::Toml | Language::Sql | Language::Shell);
                while i < len {
                    if supports_backslash && bytes[i] == b'\\' && i + 1 < len {
                        i += 1 + char_len_at(line, i + 1);
                    } else if lang == Language::Sql
                        && bytes[i] == b'\''
                        && bytes.get(i + 1) == Some(&b'\'')
                    {
                        i += 2;
                    } else if bytes[i] == b'\'' {
                        i += 1;
                        break;
                    } else {
                        i += char_len_at(line, i);
                    }
                }
                let style = if is_quoted_key(lang, line, i) {
                    type_style(theme)
                } else {
                    string_style(theme)
                };
                push_span(&mut spans, &line[start..i], style);
                continue;
            }
        }

        // Shell variables `$VAR`, `${VAR}`
        if lang == Language::Shell && b == b'$' {
            let start = i;
            i += 1;
            if bytes.get(i) == Some(&b'{') {
                i += 1;
                while i < len && bytes[i] != b'}' {
                    i += char_len_at(line, i);
                }
                if i < len && bytes[i] == b'}' {
                    i += 1;
                }
            } else {
                while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
            }
            let style = if i > start + 1 {
                type_style(theme)
            } else {
                Style::default()
            };
            push_span(&mut spans, &line[start..i], style);
            continue;
        }

        // Numbers
        if b.is_ascii_digit() {
            let start = i;
            i = scan_number(bytes, i);
            push_span(&mut spans, &line[start..i], number_style(theme));
            continue;
        }

        // Identifiers / keywords / types / macros
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            i += 1;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let word = &line[start..i];
            if lang == Language::Rust && bytes.get(i) == Some(&b'!') {
                i += 1;
                push_span(&mut spans, &line[start..i], type_style(theme));
            } else if let Some(style) = classify_word(lang, word, theme) {
                push_span(&mut spans, word, style);
            } else {
                push_span(&mut spans, word, Style::default());
            }
            continue;
        }

        // Any other character (punctuation, operators, UTF-8 text)
        let ch_len = char_len_at(line, i);
        push_span(&mut spans, &line[i..i + ch_len], Style::default());
        i += ch_len;
    }

    spans
}

mod keywords;
mod scanner;

use keywords::classify_word;
use scanner::{
    char_len_at, detect_rust_raw_string, find_toml_comment, is_quoted_key, scan_multiline_quote,
    scan_number, scan_rust_char_literal, scan_rust_lifetime, scan_toml_key, scan_yaml_key,
};

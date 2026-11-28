/// Expands a pure-text custom command template with quote-aware argument placeholders.
///
/// Supports single-pass replacement of:
/// - `$$` -> literal `$`
/// - `$ARGUMENTS` -> `raw_args.trim()`
/// - `$1`..`$9` -> 1-based positional token from quote-aware whitespace splitting of `raw_args`
///   (or `""` when absent)
///
/// Substituted argument values are never re-expanded, and shell syntax such as
/// `!{...}` or backticks is always treated as literal plain text.
pub fn expand_command_template(template: &str, raw_args: &str) -> String {
    let args = split_quote_aware_args(raw_args);
    let trimmed_raw = raw_args.trim();
    let bytes = template.as_bytes();
    let mut out = String::with_capacity(template.len());
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'$' {
            let rest = &template[i..];
            if rest.starts_with("$$") {
                out.push('$');
                i += 2;
                continue;
            }
            if let Some(after_kw) = rest.strip_prefix("$ARGUMENTS")
                && !after_kw
                    .as_bytes()
                    .first()
                    .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
            {
                out.push_str(trimmed_raw);
                i += "$ARGUMENTS".len();
                continue;
            }
            if bytes.len() > i + 1
                && (b'1'..=b'9').contains(&bytes[i + 1])
                && !bytes.get(i + 2).is_some_and(|b| b.is_ascii_digit())
            {
                let idx = usize::from(bytes[i + 1] - b'1');
                if let Some(arg) = args.get(idx) {
                    out.push_str(arg);
                }
                i += 2;
                continue;
            }
        }
        let ch = template[i..]
            .chars()
            .next()
            .expect("valid UTF-8 char boundary");
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

fn split_quote_aware_args(raw_args: &str) -> Vec<String> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum QuoteMode {
        None,
        Single,
        Double,
    }

    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut mode = QuoteMode::None;
    let mut chars = raw_args.chars().peekable();

    while let Some(ch) = chars.next() {
        match mode {
            QuoteMode::None => {
                if ch.is_whitespace() {
                    if in_token {
                        args.push(std::mem::take(&mut current));
                        in_token = false;
                    }
                } else if ch == '\'' {
                    in_token = true;
                    mode = QuoteMode::Single;
                } else if ch == '"' {
                    in_token = true;
                    mode = QuoteMode::Double;
                } else if ch == '\\' {
                    in_token = true;
                    if let Some(escaped) = chars.next() {
                        current.push(escaped);
                    } else {
                        current.push('\\');
                    }
                } else {
                    in_token = true;
                    current.push(ch);
                }
            }
            QuoteMode::Single => {
                if ch == '\'' {
                    mode = QuoteMode::None;
                } else {
                    current.push(ch);
                }
            }
            QuoteMode::Double => {
                if ch == '"' {
                    mode = QuoteMode::None;
                } else if ch == '\\' {
                    if let Some(escaped) = chars.next() {
                        current.push(escaped);
                    } else {
                        current.push('\\');
                    }
                } else {
                    current.push(ch);
                }
            }
        }
    }

    if in_token {
        args.push(current);
    }
    args
}

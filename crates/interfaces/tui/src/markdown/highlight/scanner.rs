use super::{Language, MultiLineQuote};

pub(super) fn char_len_at(s: &str, idx: usize) -> usize {
    s[idx..].chars().next().map_or(1, char::len_utf8)
}

pub(super) fn find_toml_comment(slice: &str) -> Option<usize> {
    let bytes = slice.as_bytes();
    let mut in_bracket = true;
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b']' {
            in_bracket = false;
        } else if !in_bracket && b == b'#' {
            return Some(idx);
        }
    }
    None
}

pub(super) fn scan_yaml_key(line: &str, start: usize) -> Option<usize> {
    let bytes = line.as_bytes();
    let mut j = start;
    if !(bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_') {
        return None;
    }
    while j < bytes.len() {
        let b = bytes[j];
        if b == b':' {
            if j > start && (j + 1 == bytes.len() || bytes[j + 1] == b' ') {
                return Some(j);
            }
            return None;
        }
        if b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'/') {
            j += 1;
        } else {
            return None;
        }
    }
    None
}

pub(super) fn scan_toml_key(line: &str, start: usize) -> Option<usize> {
    let bytes = line.as_bytes();
    let mut j = start;
    while j < bytes.len() {
        let b = bytes[j];
        if b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.') {
            j += 1;
        } else {
            break;
        }
    }
    if j == start {
        return None;
    }
    let mut k = j;
    while k < bytes.len() && bytes[k] == b' ' {
        k += 1;
    }
    (bytes.get(k) == Some(&b'=')).then_some(j)
}

pub(super) fn is_quoted_key(lang: Language, line: &str, after_quote: usize) -> bool {
    let rest = line[after_quote..].trim_start_matches(' ');
    match lang {
        Language::Json => rest.starts_with(':'),
        Language::Yaml => rest.starts_with(':') && (rest.len() == 1 || rest.as_bytes()[1] == b' '),
        Language::Toml => rest.starts_with('=') || rest.starts_with('.'),
        _ => false,
    }
}

pub(super) fn detect_rust_raw_string(bytes: &[u8], i: usize) -> Option<(usize, usize)> {
    let prefix = if bytes.get(i) == Some(&b'r') {
        1
    } else if matches!(bytes.get(i), Some(b'b' | b'c')) && bytes.get(i + 1) == Some(&b'r') {
        2
    } else {
        return None;
    };
    let mut j = i + prefix;
    let mut hashes = 0usize;
    while j < bytes.len() && bytes[j] == b'#' {
        hashes += 1;
        j += 1;
    }
    if bytes.get(j) == Some(&b'"') {
        Some(((j + 1) - i, hashes))
    } else {
        None
    }
}

pub(super) fn scan_multiline_quote(
    lang: Language,
    line: &str,
    i: &mut usize,
    mq: MultiLineQuote,
) -> bool {
    let bytes = line.as_bytes();
    let len = bytes.len();
    match mq {
        MultiLineQuote::Backtick => {
            while *i < len {
                if lang == Language::TypeScript && bytes[*i] == b'\\' && *i + 1 < len {
                    *i += 1 + char_len_at(line, *i + 1);
                } else if bytes[*i] == b'`' {
                    *i += 1;
                    return true;
                } else {
                    *i += char_len_at(line, *i);
                }
            }
            false
        }
        MultiLineQuote::TripleDouble => {
            while *i < len {
                if lang == Language::Python && bytes[*i] == b'\\' && *i + 1 < len {
                    *i += 1 + char_len_at(line, *i + 1);
                } else if *i + 2 < len
                    && bytes[*i] == b'"'
                    && bytes[*i + 1] == b'"'
                    && bytes[*i + 2] == b'"'
                {
                    *i += 3;
                    return true;
                } else {
                    *i += char_len_at(line, *i);
                }
            }
            false
        }
        MultiLineQuote::TripleSingle => {
            while *i < len {
                if lang == Language::Python && bytes[*i] == b'\\' && *i + 1 < len {
                    *i += 1 + char_len_at(line, *i + 1);
                } else if *i + 2 < len
                    && bytes[*i] == b'\''
                    && bytes[*i + 1] == b'\''
                    && bytes[*i + 2] == b'\''
                {
                    *i += 3;
                    return true;
                } else {
                    *i += char_len_at(line, *i);
                }
            }
            false
        }
        MultiLineQuote::RustRaw(hashes) => {
            while *i < len {
                if bytes[*i] == b'"' {
                    let mut h = 0usize;
                    while h < hashes && *i + 1 + h < len && bytes[*i + 1 + h] == b'#' {
                        h += 1;
                    }
                    if h == hashes {
                        *i += 1 + hashes;
                        return true;
                    }
                }
                *i += char_len_at(line, *i);
            }
            false
        }
    }
}

pub(super) fn scan_rust_char_literal(line: &str, i: usize) -> Option<usize> {
    let rest = &line[i + 1..];
    let bytes = rest.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    if bytes[0] == b'\\' {
        // Escaped char literal like '\n', '\'', '\x7f', '\u{1f600}'
        let mut j = 1;
        if j < bytes.len() {
            j += char_len_at(rest, j);
        }
        let limit = bytes.len().min(18);
        while j < limit {
            if bytes[j] == b'\'' {
                return Some(i + 1 + j + 1);
            }
            if bytes[j].is_ascii_whitespace() {
                return None;
            }
            j += char_len_at(rest, j);
        }
        return None;
    }
    let mut chars = rest.chars();
    let ch = chars.next()?;
    if ch != '\'' && ch != '\\' && chars.next() == Some('\'') {
        Some(i + 1 + ch.len_utf8() + 1)
    } else {
        None
    }
}

pub(super) fn scan_rust_lifetime(line: &str, i: usize) -> Option<usize> {
    let bytes = line.as_bytes();
    let next = *bytes.get(i + 1)?;
    if !(next.is_ascii_alphabetic() || next == b'_') {
        return None;
    }
    let mut j = i + 2;
    while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_') {
        j += 1;
    }
    Some(j)
}

pub(super) fn scan_number(bytes: &[u8], start: usize) -> usize {
    let mut i = start;
    let len = bytes.len();
    if i + 1 < len
        && bytes[i] == b'0'
        && matches!(bytes[i + 1], b'x' | b'X' | b'b' | b'B' | b'o' | b'O')
    {
        i += 2;
        while i < len && (bytes[i].is_ascii_hexdigit() || bytes[i] == b'_') {
            i += 1;
        }
    } else {
        while i < len && (bytes[i].is_ascii_digit() || bytes[i] == b'_') {
            i += 1;
        }
        if i + 1 < len && bytes[i] == b'.' && bytes[i + 1].is_ascii_digit() {
            i += 1;
            while i < len && (bytes[i].is_ascii_digit() || bytes[i] == b'_') {
                i += 1;
            }
        }
        if i < len && matches!(bytes[i], b'e' | b'E') {
            let mut k = i + 1;
            if k < len && matches!(bytes[k], b'+' | b'-') {
                k += 1;
            }
            if k < len && bytes[k].is_ascii_digit() {
                i = k;
                while i < len && (bytes[i].is_ascii_digit() || bytes[i] == b'_') {
                    i += 1;
                }
            }
        }
    }
    // Optional numeric suffix (e.g. u64, f32, usize, L, u)
    while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
        i += 1;
    }
    i
}

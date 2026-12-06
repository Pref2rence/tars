//! Safe text escaping, tag neutralization, and `<untrusted_data>` wrapping for
//! runtime `<system-reminder>` blocks.

/// Tag prefixes neutralized case-insensitively on ASCII bytes to prevent
/// untrusted content from forging or prematurely closing host reminder tags.
const NEUTRALIZED_TAG_PREFIXES: &[&[u8]] = &[
    b"<system-reminder",
    b"</system-reminder",
    b"<untrusted_data",
    b"</untrusted_data",
];

/// Outer `<system-reminder>` envelope tag prefixes neutralized as defense in
/// depth by [`crate::reminder::ReminderAssembler`] without disturbing
/// host-emitted `<untrusted_data>` wrappers.
const OUTER_REMINDER_TAG_PREFIXES: &[&[u8]] = &[b"<system-reminder", b"</system-reminder"];

/// Case-insensitively neutralize `<system-reminder`, `</system-reminder`,
/// `<untrusted_data`, and `</untrusted_data` by replacing their leading `<`
/// with `&lt;`.
///
/// Scanning operates strictly over ASCII bytes (which cannot appear inside
/// multi-byte UTF-8 sequences), making this function 100% UTF-8 safe and
/// idempotent.
pub fn neutralize_reminder_tags(input: &str) -> String {
    neutralize_prefixes(input, NEUTRALIZED_TAG_PREFIXES)
}

/// Defense-in-depth neutralization of `<system-reminder` and `</system-reminder`
/// used by [`crate::reminder::ReminderAssembler`] on structured item bodies so
/// host-emitted `<untrusted_data>` blocks remain intact while no item can close
/// or forge the outer `<system-reminder>` envelope.
pub(super) fn neutralize_outer_reminder_tags(input: &str) -> String {
    neutralize_prefixes(input, OUTER_REMINDER_TAG_PREFIXES)
}

fn neutralize_prefixes(input: &str, prefixes: &[&[u8]]) -> String {
    let bytes = input.as_bytes();
    let mut out: Option<String> = None;
    let mut i = 0;
    let mut last = 0;

    while i < bytes.len() {
        if bytes[i] == b'<'
            && let Some(matched_len) = matching_tag_prefix_len(&bytes[i..], prefixes)
        {
            let buf = out.get_or_insert_with(|| String::with_capacity(input.len() + 16));
            buf.push_str(&input[last..i]);
            buf.push_str("&lt;");
            buf.push_str(&input[i + 1..i + matched_len]);
            i += matched_len;
            last = i;
            continue;
        }
        i += 1;
    }

    match out {
        Some(mut buf) => {
            buf.push_str(&input[last..]);
            buf
        }
        None => input.to_owned(),
    }
}

fn matching_tag_prefix_len(slice: &[u8], prefixes: &[&[u8]]) -> Option<usize> {
    for &prefix in prefixes {
        if slice.len() >= prefix.len() && slice[..prefix.len()].eq_ignore_ascii_case(prefix) {
            return Some(prefix.len());
        }
    }
    None
}

/// Escape untrusted text for safe inclusion inside a `<system-reminder>` block.
///
/// Runs [`tars_kernel::policy::escape_untrusted_text`] to neutralize ASCII/C1 control
/// characters, BiDi overrides, and Unicode line/paragraph separators while
/// preserving `\n` and `\t`, then runs [`neutralize_reminder_tags`] to prevent
/// forged or closing reminder/untrusted-data XML tags.
///
/// This function is UTF-8 safe and idempotent.
pub fn escape_reminder_text(input: &str) -> String {
    let escaped_controls = tars_kernel::policy::escape_untrusted_text(input);
    neutralize_reminder_tags(&escaped_controls)
}

fn escape_untrusted_source_attr(source: &str) -> String {
    let sanitized = tars_kernel::policy::escape_untrusted_text(source);
    let mut out = String::with_capacity(sanitized.len());
    for ch in sanitized.chars() {
        match ch {
            '\n' | '\t' => out.push(' '),
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}

/// Wrap lower-trust workspace or external content inside an escaped
/// `<untrusted_data source="...">...</untrusted_data>` block.
///
/// `source` is escaped for XML attribute safety (including control/BiDi
/// escaping and collapsing `\n`/`\t` to spaces), and `raw_content` is escaped
/// via [`escape_reminder_text`].
pub fn wrap_untrusted_data(source: &str, raw_content: &str) -> String {
    let escaped_source = escape_untrusted_source_attr(source);
    let escaped_content = escape_reminder_text(raw_content);
    format!("<untrusted_data source=\"{escaped_source}\">\n{escaped_content}\n</untrusted_data>")
}

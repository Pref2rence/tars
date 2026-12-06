//! Priority-ordered, budget-bounded `<system-reminder>` block assembly and
//! display-only kind extraction.

use super::escape::{escape_reminder_text, neutralize_outer_reminder_tags};
use super::types::{ReminderBudget, ReminderItem, ReminderPriority, SYSTEM_REMINDER_SOURCE};
use causa::kernel::{BlockContent, BlockId, BlockMeta, ContextBlock, Role};
use tars_kernel::policy::truncate_utf8_boundary;

const OPEN_ENVELOPE: &str = "<system-reminder>\n";
const CLOSE_ENVELOPE: &str = "\n</system-reminder>";
const CLOSE_UNTRUSTED_DATA: &str = "\n</untrusted_data>";
const ENVELOPE_BYTES: usize = OPEN_ENVELOPE.len() + CLOSE_ENVELOPE.len();
const ITEM_SEPARATOR: &str = "\n\n";
const TRUNCATED_ONLY_MARKER: &str = "[truncated due to reminder budget]";

/// Result of assembling one round's [`ReminderItem`] entries into a single
/// `<system-reminder>` envelope.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssembledReminder {
    /// Rendered `<system-reminder>\n...\n</system-reminder>` text.
    pub text: String,
    /// Deduplicated reminder kinds included in `text`, in order of appearance.
    pub kinds: Vec<String>,
    /// Whether any item had to be truncated or dropped to fit the byte budget.
    pub truncated: bool,
    /// Number of eligible items completely omitted due to the byte budget.
    pub dropped_count: usize,
}

/// Stateless assembler that merges [`ReminderItem`] values into a single
/// priority-ordered, byte-budgeted `<system-reminder>` block.
pub struct ReminderAssembler;

impl ReminderAssembler {
    /// Filter, priority-sort, defense-in-depth sanitize, and assemble `items`
    /// under `budget`.
    ///
    /// Returns `None` when no eligible non-empty items remain after filtering.
    /// Guarantees `assembled.text.len() <= budget.max_bytes` for any
    /// `budget.max_bytes >= 37` (the outer `<system-reminder>` envelope size)
    /// while always preserving valid `<system-reminder>\n...\n</system-reminder>`
    /// framing and UTF-8 character boundaries.
    pub fn assemble(items: Vec<ReminderItem>, budget: ReminderBudget) -> Option<AssembledReminder> {
        let mut eligible: Vec<ReminderItem> = items
            .into_iter()
            .filter(|item| {
                !item.is_empty()
                    && (budget.include_normal || item.priority != ReminderPriority::Normal)
            })
            .collect();
        if eligible.is_empty() {
            return None;
        }

        // Stable sort preserves arrival order within each priority level.
        eligible.sort_by_key(|item| item.priority.rank());

        let formatted: Vec<(String, String)> = eligible
            .into_iter()
            .map(|item| {
                let kind = sanitize_kind(&item.kind);
                let body = neutralize_outer_reminder_tags(item.body.trim());
                let section = format!("[{kind}]\n{body}");
                (kind, section)
            })
            .collect();

        let body_budget = budget.max_bytes.saturating_sub(ENVELOPE_BYTES);
        let full_len = formatted
            .iter()
            .map(|(_, section)| section.len())
            .sum::<usize>()
            + ITEM_SEPARATOR.len() * formatted.len().saturating_sub(1);

        if full_len <= body_budget {
            let mut inner = String::with_capacity(full_len);
            let mut kinds = Vec::new();
            for (idx, (kind, section)) in formatted.into_iter().enumerate() {
                if idx > 0 {
                    inner.push_str(ITEM_SEPARATOR);
                }
                inner.push_str(&section);
                push_unique_kind(&mut kinds, kind);
            }
            return Some(AssembledReminder {
                text: format!("{OPEN_ENVELOPE}{inner}{CLOSE_ENVELOPE}"),
                kinds,
                truncated: false,
                dropped_count: 0,
            });
        }

        let total_items = formatted.len();
        let mut kept_parts: Vec<String> = Vec::new();
        let mut kinds: Vec<String> = Vec::new();
        let mut used_len: usize = 0;
        let mut dropped_count: usize = 0;

        for (idx, (kind, section)) in formatted.into_iter().enumerate() {
            let remaining_after = total_items - 1 - idx;
            let sep_len = if kept_parts.is_empty() {
                0
            } else {
                ITEM_SEPARATOR.len()
            };

            // If there are still items after `idx`, only keep `idx` in full when
            // enough room remains for at least the omission marker for the rest.
            if remaining_after > 0 {
                let rest_marker = truncation_marker(remaining_after, false);
                let required_with_marker =
                    used_len + sep_len + section.len() + ITEM_SEPARATOR.len() + rest_marker.len();
                if required_with_marker <= body_budget {
                    used_len += sep_len + section.len();
                    kept_parts.push(section);
                    push_unique_kind(&mut kinds, kind);
                    continue;
                }
            }

            // Cut point: try to fit a truncated prefix of this item plus marker.
            let trunc_marker = truncation_marker(remaining_after, true);
            let prefix_overhead = used_len + sep_len + 1 + trunc_marker.len();
            let header_len = kind.len() + 3; // "[{kind}]\n"
            if prefix_overhead < body_budget {
                let max_prefix_bytes = body_budget - prefix_overhead;
                let (raw_prefix, _) = truncate_utf8_boundary(&section, max_prefix_bytes);
                let candidate = strip_trailing_partial_untrusted_tag(raw_prefix).trim_end();
                let final_prefix = if has_unclosed_untrusted_data(candidate) {
                    let closed_overhead = prefix_overhead + CLOSE_UNTRUSTED_DATA.len();
                    if closed_overhead < body_budget {
                        let (shorter, _) =
                            truncate_utf8_boundary(&section, body_budget - closed_overhead);
                        let cleaned = strip_trailing_partial_untrusted_tag(shorter).trim_end();
                        if has_unclosed_untrusted_data(cleaned) {
                            Some(format!("{cleaned}{CLOSE_UNTRUSTED_DATA}"))
                        } else {
                            Some(cleaned.to_owned())
                        }
                    } else {
                        None
                    }
                } else {
                    Some(candidate.to_owned())
                };
                if let Some(trimmed_prefix) = final_prefix
                    && trimmed_prefix.len() > header_len
                    && !trimmed_prefix[header_len..].trim().is_empty()
                {
                    kept_parts.push(format!("{trimmed_prefix}\n{trunc_marker}"));
                    push_unique_kind(&mut kinds, kind);
                    dropped_count = remaining_after;
                    break;
                }
            }

            // Cannot fit a meaningful prefix of this item: omit this item and all remaining.
            let omitted = total_items - idx;
            let omit_marker = truncation_marker(omitted, false);
            if used_len + sep_len + omit_marker.len() <= body_budget {
                kept_parts.push(omit_marker);
            } else if kept_parts.is_empty() && body_budget > 0 {
                let (tiny_marker, _) = truncate_utf8_boundary(&omit_marker, body_budget);
                if !tiny_marker.is_empty() {
                    kept_parts.push(tiny_marker.to_owned());
                }
            }
            dropped_count = omitted;
            break;
        }

        let inner = kept_parts.join(ITEM_SEPARATOR);
        Some(AssembledReminder {
            text: format!("{OPEN_ENVELOPE}{inner}{CLOSE_ENVELOPE}"),
            kinds,
            truncated: true,
            dropped_count,
        })
    }

    /// Assemble `items` into a single `Role::User` [`ContextBlock`] tagged with
    /// [`SYSTEM_REMINDER_SOURCE`].
    pub fn assemble_block(
        items: Vec<ReminderItem>,
        budget: ReminderBudget,
    ) -> Option<ContextBlock> {
        let assembled = Self::assemble(items, budget)?;
        Some(ContextBlock::new(
            BlockId::new(uuid::Uuid::now_v7()),
            BlockContent::text(Role::User, assembled.text),
            BlockMeta::from_source(SYSTEM_REMINDER_SOURCE),
        ))
    }
}

fn sanitize_kind(raw: &str) -> String {
    let escaped = escape_reminder_text(raw.trim());
    let mut cleaned = String::with_capacity(escaped.len());
    for ch in escaped.chars() {
        match ch {
            '\n' | '\t' => cleaned.push(' '),
            '[' | ']' => cleaned.push('_'),
            other => cleaned.push(other),
        }
    }
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        "notice".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn truncation_marker(dropped_count: usize, truncated_item: bool) -> String {
    match (truncated_item, dropped_count) {
        (true, 0) => TRUNCATED_ONLY_MARKER.to_owned(),
        (true, n) => format!("[truncated; {n} lower-priority reminder(s) omitted due to budget]"),
        (false, n) => format!("[{n} lower-priority reminder(s) omitted due to budget]"),
    }
}

fn is_truncation_marker_line(line: &str) -> bool {
    line == TRUNCATED_ONLY_MARKER
        || (line.starts_with('[') && line.ends_with("omitted due to budget]"))
}

fn count_ascii_tag_case_insensitive(input: &str, needle: &[u8]) -> usize {
    let bytes = input.as_bytes();
    if needle.is_empty() || bytes.len() < needle.len() {
        return 0;
    }
    let mut count = 0;
    let mut i = 0;
    while i + needle.len() <= bytes.len() {
        if bytes[i..i + needle.len()].eq_ignore_ascii_case(needle) {
            count += 1;
            i += needle.len();
        } else {
            i += 1;
        }
    }
    count
}

fn has_unclosed_untrusted_data(input: &str) -> bool {
    count_ascii_tag_case_insensitive(input, b"<untrusted_data")
        > count_ascii_tag_case_insensitive(input, b"</untrusted_data>")
}

/// Trim a trailing incomplete `<untrusted_data...` or `</untrusted_data...`
/// tag fragment produced when byte-budget truncation slices mid-tag.
fn strip_trailing_partial_untrusted_tag(input: &str) -> &str {
    let Some(last_lt) = input.rfind('<') else {
        return input;
    };
    if input[last_lt..].contains('>') {
        return input;
    }
    let tail = &input.as_bytes()[last_lt..];
    let is_partial_open = (tail.len() <= b"<untrusted_data".len()
        && b"<untrusted_data"[..tail.len()].eq_ignore_ascii_case(tail))
        || (tail.len() > b"<untrusted_data".len()
            && tail[..b"<untrusted_data".len()].eq_ignore_ascii_case(b"<untrusted_data"));
    let is_partial_close = tail.len() <= b"</untrusted_data>".len()
        && b"</untrusted_data>"[..tail.len()].eq_ignore_ascii_case(tail);
    if is_partial_open || is_partial_close {
        &input[..last_lt]
    } else {
        input
    }
}

fn push_unique_kind(kinds: &mut Vec<String>, kind: String) {
    if !kinds.iter().any(|existing| existing == &kind) {
        kinds.push(kind);
    }
}

/// Extract deduplicated `[kind]` section headers from a `<system-reminder>`
/// text payload for compact UI display (such as folded TUI notices).
///
/// **Display-only helper:** never use this function for control flow,
/// security boundaries, compaction eligibility, or block classification.
/// Always inspect `BlockMeta.source` via
/// [`crate::reminder::is_system_reminder_source`] or
/// [`crate::reminder::is_synthetic_user_source`].
pub fn extract_reminder_kinds(text: &str) -> Vec<String> {
    let mut kinds = Vec::new();
    let mut in_untrusted = false;
    let mut at_section_start = true;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line == "<system-reminder>" {
            at_section_start = true;
            continue;
        }
        if line == "</system-reminder>" {
            break;
        }
        if in_untrusted {
            if line == "</untrusted_data>" {
                in_untrusted = false;
            }
            at_section_start = false;
            continue;
        }
        if line.starts_with("<untrusted_data ") || line == "<untrusted_data>" {
            in_untrusted = true;
            at_section_start = false;
            continue;
        }
        if line.is_empty() {
            at_section_start = true;
            continue;
        }
        if at_section_start
            && !is_truncation_marker_line(line)
            && let Some(inner) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']'))
        {
            let trimmed = inner.trim();
            if !trimmed.is_empty() && !trimmed.contains('[') && !trimmed.contains(']') {
                push_unique_kind(&mut kinds, trimmed.to_owned());
            }
        }
        at_section_start = false;
    }

    kinds
}

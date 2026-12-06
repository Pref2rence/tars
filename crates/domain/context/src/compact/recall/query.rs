//! Recall request parsing, string/regex matchers, formatting, and error sanitization.

use crate::ports::{ContextStoreError, HistoryArchiveRepository};
use causa::kernel::{BlockContent, BlockId, ContextBlock, Truncation};
use serde::Deserialize;
use tars_kernel::ids::{
    ARTIFACT_ID_PREFIX, is_canonical_uuid, parse_artifact_id, parse_spilled_artifact_id,
};

/// Maximum output size in bytes (64 KiB).
pub const MAX_OUTPUT_BYTES: usize = 64 * 1024;

/// Longest accepted regular expression, in characters.
const MAX_REGEX_CHARS: usize = 1_000;
/// Bound on the compiled program and lazy DFA of one regular expression.
const REGEX_SIZE_LIMIT: usize = 1 << 20;
/// Characters shown in a block preview.
pub const PREVIEW_CHARS: usize = 200;

/// Small trait abstraction for string matching in recall search.
pub trait Matcher: Send + Sync {
    /// Returns 1-based line numbers and matched line slices for each matching line.
    fn find_matches<'a>(&self, text: &'a str) -> Vec<(usize, &'a str)>;
}

/// Literal substring matcher, supporting optional case-sensitivity.
pub struct LiteralMatcher {
    pattern: String,
    case_sensitive: bool,
}

impl LiteralMatcher {
    /// Construct a literal substring matcher.
    pub fn new(query: &str, case_sensitive: bool) -> Self {
        Self {
            pattern: if case_sensitive {
                query.to_string()
            } else {
                query.to_lowercase()
            },
            case_sensitive,
        }
    }
}

impl Matcher for LiteralMatcher {
    fn find_matches<'a>(&self, text: &'a str) -> Vec<(usize, &'a str)> {
        let mut matches = Vec::new();
        for (idx, line) in text.lines().enumerate() {
            let matched = if self.case_sensitive {
                line.contains(&self.pattern)
            } else {
                line.to_lowercase().contains(&self.pattern)
            };
            if matched {
                matches.push((idx + 1, line));
            }
        }
        matches
    }
}

/// Regular-expression matcher. The `regex` crate matches in linear time, and
/// the size limits bound what a model-supplied pattern can compile to.
pub struct RegexMatcher {
    regex: regex::Regex,
}

impl RegexMatcher {
    /// Compile `query`, or explain why it is refused.
    pub fn new(query: &str, case_sensitive: bool) -> Result<Self, String> {
        if query.chars().count() > MAX_REGEX_CHARS {
            return Err(format!(
                "regular expression is longer than {MAX_REGEX_CHARS} characters"
            ));
        }
        regex::RegexBuilder::new(query)
            .case_insensitive(!case_sensitive)
            .size_limit(REGEX_SIZE_LIMIT)
            .dfa_size_limit(REGEX_SIZE_LIMIT)
            .build()
            .map(|regex| Self { regex })
            .map_err(|error| format!("invalid regular expression: {error}"))
    }
}

impl Matcher for RegexMatcher {
    fn find_matches<'a>(&self, text: &'a str) -> Vec<(usize, &'a str)> {
        text.lines()
            .enumerate()
            .filter(|(_, line)| self.regex.is_match(line))
            .map(|(index, line)| (index + 1, line))
            .collect()
    }
}

/// The matcher for one search call.
pub fn matcher(query: &str, regex: bool, case_sensitive: bool) -> Result<Box<dyn Matcher>, String> {
    if regex {
        Ok(Box::new(RegexMatcher::new(query, case_sensitive)?))
    } else {
        Ok(Box::new(LiteralMatcher::new(query, case_sensitive)))
    }
}

/// Map a Context block to its role and kind labels for recall filtering and display.
pub fn block_role_and_kind(block: &ContextBlock) -> (&'static str, &'static str) {
    match block.content() {
        BlockContent::Message { role, .. } => {
            let role_str = match role {
                causa::kernel::Role::User => "user",
                causa::kernel::Role::Assistant => "assistant",
                causa::kernel::Role::System => "system",
            };
            (role_str, "message")
        }
        BlockContent::ToolCall(_) => ("assistant", "tool_call"),
        BlockContent::ToolResult(_) => ("tool", "tool_result"),
        BlockContent::ToolChange(_) => ("system", "tool_change"),
    }
}

/// The first `PREVIEW_CHARS` (200) characters of `text`, trimmed, with each run of
/// whitespace collapsed to one space. Stops early instead of copying `text`.
pub fn preview(text: &str) -> String {
    let mut out = String::new();
    let mut count = 0;
    let mut pending_space = false;
    for c in text.chars() {
        if c.is_whitespace() {
            pending_space = count > 0;
            continue;
        }
        if pending_space {
            if count == PREVIEW_CHARS {
                break;
            }
            out.push(' ');
            count += 1;
            pending_space = false;
        }
        if count == PREVIEW_CHARS {
            break;
        }
        out.push(c);
        count += 1;
    }
    out
}

/// A block's `role/kind` label, e.g. `assistant/tool_call`.
pub fn label(block: &ContextBlock) -> String {
    let (role, kind) = block_role_and_kind(block);
    format!("{role}/{kind}")
}

/// Bound content bytes to 64 KiB using middle truncation on char boundaries.
pub fn cap_output(content: String) -> (String, Truncation) {
    if content.len() <= MAX_OUTPUT_BYTES {
        return (content, Truncation::None);
    }
    let base_notice = format!(
        "\n[... truncated: {} bytes omitted; page with offset/limit ...]\n",
        content.len()
    );
    let available = MAX_OUTPUT_BYTES.saturating_sub(base_notice.len());
    let head_target = available / 2;
    let tail_target = available - head_target;

    let mut head_end = 0;
    for (idx, _) in content.char_indices() {
        if idx <= head_target {
            head_end = idx;
        } else {
            break;
        }
    }

    let tail_boundary = content.len().saturating_sub(tail_target);
    let mut tail_start = content.len();
    for (idx, _) in content.char_indices() {
        if idx >= tail_boundary {
            tail_start = idx;
            break;
        }
    }
    if tail_start < head_end {
        tail_start = head_end;
    }

    let omitted = tail_start - head_end;
    let notice =
        format!("\n[... truncated: {omitted} bytes omitted; page with offset/limit ...]\n");
    let truncated = format!(
        "{}{}{}",
        &content[..head_end],
        notice,
        &content[tail_start..]
    );
    (truncated, Truncation::Middle)
}

pub(crate) fn sanitize_store_error(err: &ContextStoreError, kind: &str) -> String {
    match err {
        ContextStoreError::NotFound(_) => format!("{kind} file not found"),
        ContextStoreError::Io(io_kind) => format!("I/O error: {io_kind}"),
        other => {
            let msg = other.to_string();
            // Ensure no path containing slashes is leaked.
            if msg.contains('/') || msg.contains('\\') {
                format!("{kind} could not be read")
            } else {
                msg
            }
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RecallParams {
    id: Option<String>,
    query: Option<String>,
    regex: Option<bool>,
    offset: Option<u64>,
    limit: Option<u64>,
    case_sensitive: Option<bool>,
    context: Option<u32>,
    role: Option<String>,
    kind: Option<String>,
}

/// Validated form of one call.
pub(crate) enum Request {
    List {
        record_id: String,
        offset: usize,
        limit: usize,
    },
    Read {
        record_id: String,
        block_id: BlockId,
        offset: usize,
        limit: usize,
    },
    ReadArtifact {
        artifact_id: String,
        offset: usize,
        limit: usize,
    },
    Search {
        matcher: Box<dyn Matcher>,
        context: usize,
        limit: usize,
        role: Option<String>,
        kind: Option<String>,
    },
}

impl Request {
    /// Check the parameters against the live index, or explain the refusal.
    pub(crate) fn parse(
        params: RecallParams,
        store: &dyn HistoryArchiveRepository,
    ) -> Result<Self, String> {
        let offset = params.offset.unwrap_or(0).try_into().unwrap_or(usize::MAX);
        match (params.id, params.query) {
            (None, None) | (Some(_), Some(_)) => {
                Err("must provide exactly one of 'id' or 'query'".into())
            }
            (None, Some(query)) => {
                if query.is_empty() {
                    return Err("search query cannot be empty".into());
                }
                let matcher = matcher(
                    &query,
                    params.regex.unwrap_or(false),
                    params.case_sensitive.unwrap_or(false),
                )?;
                let context = params.context.unwrap_or(0);
                if context > 3 {
                    return Err("search context must be between 0 and 3".into());
                }
                let limit = params.limit.unwrap_or(20);
                if !(1..=20).contains(&limit) {
                    return Err("search limit must be between 1 and 20".into());
                }
                if let Some(role) = &params.role
                    && !matches!(role.as_str(), "user" | "assistant" | "system" | "tool")
                {
                    return Err(format!("invalid role filter: {role}"));
                }
                if let Some(kind) = &params.kind
                    && !matches!(
                        kind.as_str(),
                        "message" | "tool_call" | "tool_result" | "tool_change"
                    )
                {
                    return Err(format!("invalid kind filter: {kind}"));
                }
                Ok(Self::Search {
                    matcher,
                    context: context as usize,
                    limit: limit as usize,
                    role: params.role,
                    kind: params.kind,
                })
            }
            (Some(id), None) => {
                if params.regex.is_some() || params.case_sensitive.is_some() {
                    return Err("regex and case_sensitive apply only to a query".into());
                }
                if id.starts_with(ARTIFACT_ID_PREFIX) {
                    let artifact_id = parse_spilled_artifact_id(&id)?;
                    let limit = params.limit.unwrap_or(12_000);
                    if !(1..=12_000).contains(&limit) {
                        return Err("read limit must be between 1 and 12000".into());
                    }
                    Ok(Self::ReadArtifact {
                        artifact_id: artifact_id.to_owned(),
                        offset,
                        limit: limit as usize,
                    })
                } else if id.contains('/') {
                    let (record_id, block_id) = parse_artifact_id(&id)?;
                    if !store.has_record(record_id) {
                        return Err(format!(
                            "record {record_id} is not in this session's history index"
                        ));
                    }
                    let limit = params.limit.unwrap_or(12_000);
                    if !(1..=12_000).contains(&limit) {
                        return Err("read limit must be between 1 and 12000".into());
                    }
                    Ok(Self::Read {
                        record_id: record_id.to_string(),
                        block_id,
                        offset,
                        limit: limit as usize,
                    })
                } else {
                    if !is_canonical_uuid(&id) {
                        return Err(format!("record id is not a canonical UUID: {id}"));
                    }
                    if !store.has_record(&id) {
                        return Err(format!(
                            "record {id} is not in this session's history index"
                        ));
                    }
                    let limit = params.limit.unwrap_or(100);
                    if !(1..=200).contains(&limit) {
                        return Err("list limit must be between 1 and 200".into());
                    }
                    Ok(Self::List {
                        record_id: id,
                        offset,
                        limit: limit as usize,
                    })
                }
            }
        }
    }
}

pub(crate) fn format_paged_read(
    reference: &str,
    header_extra: Option<&str>,
    pointers: Vec<String>,
    text: &str,
    offset: usize,
    limit: usize,
) -> String {
    let total = text.chars().count();
    let start = offset.min(total);
    let end = start.saturating_add(limit).min(total);
    let byte_at = |chars: usize| {
        text.char_indices()
            .nth(chars)
            .map_or(text.len(), |(byte, _)| byte)
    };
    let (start_byte, end_byte) = (byte_at(start), byte_at(end));
    let header = match header_extra {
        Some(extra) => format!("{reference} {extra} ({total} chars, range {start}..{end})"),
        None => format!("{reference} ({total} chars, range {start}..{end})"),
    };
    let mut lines = vec![header];
    lines.extend(pointers);
    lines.push(text[start_byte..end_byte].to_string());
    if end < total {
        lines.push(format!("more: recall id={reference} offset={end}"));
    }
    lines.join("\n")
}

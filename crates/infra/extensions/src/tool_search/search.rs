//! Deterministic `select:`, bounded `regex:`, and keyword BM25 search engine.

use super::catalog::DeferredToolEntry;
use regex::RegexBuilder;
use std::collections::{HashMap, HashSet};

/// Default number of newly matched tools activated per `tool_search` call.
pub const DEFAULT_TOOL_SEARCH_LIMIT: usize = 5;
/// Maximum number of tools that may be activated or selected per `tool_search` call.
pub const MAX_TOOL_SEARCH_LIMIT: usize = 20;
/// Maximum accepted query string length in bytes.
pub const MAX_QUERY_BYTES: usize = 1024;
/// Compiled regex program size cap for `regex:` queries (128 KiB).
pub const MAX_REGEX_SIZE_BYTES: usize = 128 * 1024;
/// Compiled regex DFA size cap for `regex:` queries (256 KiB).
pub const MAX_REGEX_DFA_SIZE_BYTES: usize = 256 * 1024;

/// Parsed `tool_search` query form.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SearchQuery {
    /// Exact tool selection (`select:<name>[,<name>...]`).
    Select(Vec<String>),
    /// Bounded linear-time regular expression search (`regex:<pattern>`).
    Regex(String),
    /// Default keyword search ranked by weighted Okapi BM25.
    Keywords(String),
}

/// Errors produced when parsing or executing a `tool_search` query.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SearchError {
    /// Query was empty or whitespace-only.
    BlankQuery,
    /// Query exceeded [`MAX_QUERY_BYTES`].
    QueryTooLong,
    /// `select:` contained no tool names after trimming.
    EmptySelection,
    /// `select:` listed more than [`MAX_TOOL_SEARCH_LIMIT`] unique tool names.
    TooManySelections,
    /// `regex:` had an empty pattern.
    EmptyRegex,
    /// `regex:` failed to compile or exceeded bounded compilation limits.
    InvalidRegex(String),
}

impl std::fmt::Display for SearchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BlankQuery => f.write_str("query must not be blank"),
            Self::QueryTooLong => write!(f, "query exceeds {MAX_QUERY_BYTES} bytes"),
            Self::EmptySelection => f.write_str("select: query must name at least one tool"),
            Self::TooManySelections => write!(
                f,
                "select: query exceeds maximum of {MAX_TOOL_SEARCH_LIMIT} tools per call"
            ),
            Self::EmptyRegex => f.write_str("regex: query pattern must not be empty"),
            Self::InvalidRegex(msg) => write!(f, "invalid regex pattern: {msg}"),
        }
    }
}

impl std::error::Error for SearchError {}

/// Result of matching a [`SearchQuery`] against a deferred tool catalog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchOutcome {
    /// Matched tool entries in deterministic priority order (before activation filtering).
    pub matches: Vec<DeferredToolEntry>,
    /// Requested exact names not found in the deferred catalog (`select:` only).
    pub not_found: Vec<String>,
    /// Whether this query was an explicit `select:` list (ignores `limit`).
    pub is_select: bool,
}

impl SearchQuery {
    /// Parse a raw query string into [`SearchQuery`].
    pub fn parse(raw: &str) -> Result<Self, SearchError> {
        if raw.len() > MAX_QUERY_BYTES {
            return Err(SearchError::QueryTooLong);
        }
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(SearchError::BlankQuery);
        }
        if let Some(rest) = trimmed.strip_prefix("select:") {
            let mut seen = HashSet::new();
            let mut names = Vec::new();
            for part in rest.split(',') {
                let name = part.trim();
                if name.is_empty() {
                    continue;
                }
                if seen.insert(name) {
                    names.push(name.to_owned());
                }
            }
            if names.is_empty() {
                return Err(SearchError::EmptySelection);
            }
            if names.len() > MAX_TOOL_SEARCH_LIMIT {
                return Err(SearchError::TooManySelections);
            }
            return Ok(Self::Select(names));
        }
        if let Some(pattern) = trimmed.strip_prefix("regex:") {
            let pattern = pattern.trim();
            if pattern.is_empty() {
                return Err(SearchError::EmptyRegex);
            }
            return Ok(Self::Regex(pattern.to_owned()));
        }
        Ok(Self::Keywords(trimmed.to_owned()))
    }
}

/// Search `entries` using `query` deterministically.
///
/// - `select:`: returns exact matches in request order and reports unknown names.
/// - `regex:`: compiles with bounded linear-time `regex::RegexBuilder` (case-insensitive)
///   and matches against `name`, `source_id`, `description`, and `property_names`,
///   sorted by canonical tool name.
/// - Keywords: ranks with weighted Okapi BM25 and breaks ties by canonical tool name.
pub fn search_deferred_tools(
    query: &SearchQuery,
    entries: &[DeferredToolEntry],
) -> Result<SearchOutcome, SearchError> {
    match query {
        SearchQuery::Select(names) => {
            let by_name: HashMap<&str, &DeferredToolEntry> =
                entries.iter().map(|e| (e.name.as_str(), e)).collect();
            let mut matches = Vec::new();
            let mut not_found = Vec::new();
            for name in names {
                if let Some(entry) = by_name.get(name.as_str()) {
                    matches.push((*entry).clone());
                } else {
                    not_found.push(name.clone());
                }
            }
            Ok(SearchOutcome {
                matches,
                not_found,
                is_select: true,
            })
        }
        SearchQuery::Regex(pattern) => {
            let regex = RegexBuilder::new(pattern)
                .case_insensitive(true)
                .size_limit(MAX_REGEX_SIZE_BYTES)
                .dfa_size_limit(MAX_REGEX_DFA_SIZE_BYTES)
                .build()
                .map_err(|err| SearchError::InvalidRegex(err.to_string()))?;
            let mut matches: Vec<DeferredToolEntry> = entries
                .iter()
                .filter(|entry| {
                    regex.is_match(&entry.name)
                        || regex.is_match(&entry.source_id)
                        || regex.is_match(&entry.description)
                        || entry.property_names.iter().any(|prop| regex.is_match(prop))
                })
                .cloned()
                .collect();
            matches.sort_by(|a, b| a.name.cmp(&b.name));
            Ok(SearchOutcome {
                matches,
                not_found: Vec::new(),
                is_select: false,
            })
        }
        SearchQuery::Keywords(text) => {
            let matches = bm25_rank(text, entries);
            Ok(SearchOutcome {
                matches,
                not_found: Vec::new(),
                is_select: false,
            })
        }
    }
}

/// Tokenize identifiers and prose on `_`, `-`, `.`, whitespace, punctuation, and camelCase.
pub fn tokenize_identifier(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let chars: Vec<char> = text.chars().collect();
    for (idx, &ch) in chars.iter().enumerate() {
        if !ch.is_alphanumeric() {
            if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
            continue;
        }
        let prev = idx.checked_sub(1).map(|i| chars[i]);
        let next = chars.get(idx + 1).copied();
        let camel_boundary = if let Some(p) = prev {
            p.is_alphanumeric()
                && ((p.is_lowercase() && ch.is_uppercase())
                    || (p.is_uppercase()
                        && ch.is_uppercase()
                        && next.is_some_and(char::is_lowercase)))
        } else {
            false
        };
        if camel_boundary && !current.is_empty() {
            tokens.push(std::mem::take(&mut current));
        }
        for lower in ch.to_lowercase() {
            current.push(lower);
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

const BM25_K1: f64 = 1.2;
const BM25_B: f64 = 0.75;
const WEIGHT_NAME: f64 = 4.0;
const WEIGHT_SOURCE: f64 = 2.5;
const WEIGHT_PROPERTY: f64 = 1.5;
const WEIGHT_DESCRIPTION: f64 = 1.0;

struct IndexedDoc<'a> {
    entry: &'a DeferredToolEntry,
    term_weights: HashMap<String, f64>,
    length: f64,
}

fn stem_term(token: &str) -> String {
    if token.len() > 4 && token.ends_with("ies") {
        let mut s = token[..token.len() - 3].to_owned();
        s.push('y');
        return s;
    }
    if token.len() > 4
        && (token.ends_with("ches")
            || token.ends_with("shes")
            || token.ends_with("xes")
            || token.ends_with("zes"))
    {
        return token[..token.len() - 2].to_owned();
    }
    if token.len() > 3
        && token.ends_with('s')
        && !token.ends_with("ss")
        && !token.ends_with("us")
        && !token.ends_with("is")
    {
        return token[..token.len() - 1].to_owned();
    }
    token.to_owned()
}

fn bm25_rank(query_text: &str, entries: &[DeferredToolEntry]) -> Vec<DeferredToolEntry> {
    if entries.is_empty() {
        return Vec::new();
    }
    let query_tokens: Vec<String> = {
        let mut seen = HashSet::new();
        tokenize_identifier(query_text)
            .into_iter()
            .map(|tok| stem_term(&tok))
            .filter(|tok| seen.insert(tok.clone()))
            .collect()
    };
    if query_tokens.is_empty() {
        return Vec::new();
    }

    let mut docs = Vec::with_capacity(entries.len());
    let mut df: HashMap<String, usize> = HashMap::new();
    let mut total_len = 0.0_f64;

    for entry in entries {
        let mut term_weights: HashMap<String, f64> = HashMap::new();
        let mut add_field = |text: &str, weight: f64| {
            for token in tokenize_identifier(text) {
                *term_weights.entry(stem_term(&token)).or_insert(0.0) += weight;
            }
        };
        add_field(&entry.name, WEIGHT_NAME);
        add_field(&entry.source_id, WEIGHT_SOURCE);
        for prop in &entry.property_names {
            add_field(prop, WEIGHT_PROPERTY);
        }
        add_field(&entry.description, WEIGHT_DESCRIPTION);

        let length: f64 = term_weights.values().sum();
        total_len += length;
        for term in term_weights.keys() {
            *df.entry(term.clone()).or_insert(0) += 1;
        }
        docs.push(IndexedDoc {
            entry,
            term_weights,
            length,
        });
    }

    let n = docs.len() as f64;
    let avg_len = (total_len / n).max(1.0);
    let trimmed_lower = query_text.trim().to_ascii_lowercase();

    let mut scored: Vec<(f64, &DeferredToolEntry)> = Vec::new();
    for doc in &docs {
        let mut score = 0.0_f64;
        for token in &query_tokens {
            if let Some(&tf) = doc.term_weights.get(token) {
                let doc_freq = *df.get(token).unwrap_or(&0) as f64;
                let idf = ((n - doc_freq + 0.5) / (doc_freq + 0.5) + 1.0).ln();
                let denom = tf + BM25_K1 * (1.0 - BM25_B + BM25_B * (doc.length / avg_len));
                score += idf * (tf * (BM25_K1 + 1.0)) / denom;
            }
        }
        if doc.entry.name.eq_ignore_ascii_case(&trimmed_lower) {
            score += 5.0;
        }
        if score > 0.0 {
            scored.push((score, doc.entry));
        }
    }

    scored.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.name.cmp(&b.1.name)));
    scored.into_iter().map(|(_, entry)| entry.clone()).collect()
}

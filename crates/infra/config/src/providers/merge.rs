use super::{
    NormalizedUpsert, format_models_line, render_model_limits_sections, rendered_profile_fields,
};
use crate::error::ConfigError;
use crate::paths::toml_string;
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use tars_kernel::definition::{CredentialRef, WebSearchConfig};

#[derive(Clone, Copy, PartialEq, Eq)]
enum ActiveSection {
    TopLevel,
    ProfilesTable,
    TargetProfile,
    TargetProfileSubtable,
    TargetModelLimits,
    Other,
}

#[derive(Default)]
struct LexerState {
    in_ml_basic: bool,
    in_ml_literal: bool,
    bracket_depth: usize,
    brace_depth: usize,
}

impl LexerState {
    fn at_statement_boundary(&self) -> bool {
        !self.in_ml_basic && !self.in_ml_literal && self.bracket_depth == 0 && self.brace_depth == 0
    }

    fn advance_line(&mut self, line: &str) {
        self.advance_slice(line, 0);
    }

    fn advance_slice(&mut self, line: &str, start_byte: usize) {
        let bytes = line.as_bytes();
        let mut i = start_byte;
        let mut in_basic = false;
        let mut in_literal = false;
        let mut escaped = false;

        while i < bytes.len() {
            if self.in_ml_basic {
                if escaped {
                    escaped = false;
                    i += 1;
                    continue;
                }
                if bytes[i] == b'\\' {
                    escaped = true;
                    i += 1;
                    continue;
                }
                if bytes[i..].starts_with(b"\"\"\"") {
                    let mut run = 3;
                    while run < 5 && i + run < bytes.len() && bytes[i + run] == b'"' {
                        run += 1;
                    }
                    self.in_ml_basic = false;
                    i += run;
                    continue;
                }
                i += 1;
                continue;
            }
            if self.in_ml_literal {
                if bytes[i..].starts_with(b"'''") {
                    let mut run = 3;
                    while run < 5 && i + run < bytes.len() && bytes[i + run] == b'\'' {
                        run += 1;
                    }
                    self.in_ml_literal = false;
                    i += run;
                    continue;
                }
                i += 1;
                continue;
            }
            if in_basic {
                if escaped {
                    escaped = false;
                    i += 1;
                    continue;
                }
                if bytes[i] == b'\\' {
                    escaped = true;
                    i += 1;
                    continue;
                }
                if bytes[i] == b'"' {
                    in_basic = false;
                }
                i += 1;
                continue;
            }
            if in_literal {
                if bytes[i] == b'\'' {
                    in_literal = false;
                }
                i += 1;
                continue;
            }

            match bytes[i] {
                b'#' => break,
                b'"' => {
                    if bytes[i..].starts_with(b"\"\"\"") {
                        self.in_ml_basic = true;
                        i += 3;
                    } else {
                        in_basic = true;
                        i += 1;
                    }
                }
                b'\'' => {
                    if bytes[i..].starts_with(b"'''") {
                        self.in_ml_literal = true;
                        i += 3;
                    } else {
                        in_literal = true;
                        i += 1;
                    }
                }
                b'[' => {
                    self.bracket_depth += 1;
                    i += 1;
                }
                b']' => {
                    self.bracket_depth = self.bracket_depth.saturating_sub(1);
                    i += 1;
                }
                b'{' => {
                    self.brace_depth += 1;
                    i += 1;
                }
                b'}' => {
                    self.brace_depth = self.brace_depth.saturating_sub(1);
                    i += 1;
                }
                _ => i += 1,
            }
        }
    }
}

struct LinePiece<'a> {
    text: &'a str,
    eol: &'a str,
}

fn split_lines_preserving_eol(text: &str) -> Vec<LinePiece<'_>> {
    let mut lines = Vec::new();
    let bytes = text.as_bytes();
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            if i > start && bytes[i - 1] == b'\r' {
                lines.push(LinePiece {
                    text: &text[start..i - 1],
                    eol: &text[i - 1..=i],
                });
            } else {
                lines.push(LinePiece {
                    text: &text[start..i],
                    eol: &text[i..=i],
                });
            }
            start = i + 1;
        }
        i += 1;
    }
    if start < text.len() {
        lines.push(LinePiece {
            text: &text[start..],
            eol: "",
        });
    }
    lines
}

pub(super) fn rendered_web_search_fields(config: &WebSearchConfig) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(enabled) = config.enabled {
        lines.push(format!("enabled = {enabled}"));
    }
    lines.push(format!(
        "provider = {}",
        toml_string(config.provider.as_str())
    ));
    if let Some(endpoint) = &config.endpoint {
        lines.push(format!("endpoint = {}", toml_string(endpoint)));
    }
    match &config.credential {
        Some(CredentialRef::Store(name)) => {
            lines.push(format!("credential = {}", toml_string(name)));
        }
        Some(CredentialRef::Environment(env)) => {
            lines.push(format!("api_key_env = {}", toml_string(env)));
        }
        None => {}
    }
    if let Some(max_results) = config.max_results {
        lines.push(format!("max_results = {max_results}"));
    }
    if let Some(timeout_secs) = config.timeout_secs {
        lines.push(format!("timeout_secs = {timeout_secs}"));
    }
    if let Some(summary_max_chars) = config.summary_max_chars {
        lines.push(format!("summary_max_chars = {summary_max_chars}"));
    }
    lines
}

fn validate_existing_toml_syntax(existing: &str) -> Result<(), ConfigError> {
    toml::from_str::<toml::Table>(existing)
        .map(|_| ())
        .map_err(|error: toml::de::Error| {
            let offset = error
                .span()
                .map_or(0, |span| span.start)
                .min(existing.len());
            let prefix = &existing[..existing.floor_char_boundary(offset)];
            ConfigError::Syntax {
                line: prefix.bytes().filter(|byte| *byte == b'\n').count() + 1,
                column: prefix.rsplit('\n').next().unwrap_or("").chars().count() + 1,
            }
        })
}

pub(super) fn merge_web_search_config(
    existing: &str,
    config: &WebSearchConfig,
) -> Result<String, ConfigError> {
    validate_existing_toml_syntax(existing)?;

    let eol = if existing.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let lines = split_lines_preserving_eol(existing);
    let mut lexer = LexerState::default();
    let mut in_target = false;
    let mut header_line: Option<usize> = None;
    let mut first_statement_line: Option<usize> = None;
    let mut removed_spans: Vec<(usize, usize)> = Vec::new();

    let mut i = 0;
    while i < lines.len() {
        let line = lines[i].text;
        if !lexer.at_statement_boundary() {
            lexer.advance_line(line);
            i += 1;
            continue;
        }

        let trimmed_offset = line.len() - line.trim_start_matches([' ', '\t']).len();
        let trimmed = &line[trimmed_offset..];
        if trimmed.is_empty() || trimmed.starts_with('#') {
            i += 1;
            continue;
        }

        if trimmed.starts_with("[[") {
            let _ = parse_table_header(trimmed, true)?;
            in_target = false;
            i += 1;
            continue;
        }

        if trimmed.starts_with('[') {
            let segments = parse_table_header(trimmed, false)?;
            if segments.len() == 1 && segments[0] == "web_search" {
                if header_line.is_some() {
                    return Err(ConfigError::UnsupportedProfileLayout);
                }
                header_line = Some(i);
                in_target = true;
            } else if segments.first().map(String::as_str) == Some("web_search") {
                return Err(ConfigError::UnsupportedProfileLayout);
            } else {
                in_target = false;
            }
            i += 1;
            continue;
        }

        let (lhs, after_eq_rel) = parse_assignment_lhs(trimmed)?;
        let start_line = i;
        lexer.advance_slice(line, trimmed_offset + after_eq_rel);
        while !lexer.at_statement_boundary() && i + 1 < lines.len() {
            i += 1;
            lexer.advance_line(lines[i].text);
        }
        let end_line = i;

        if header_line.is_none() && lhs.first().map(String::as_str) == Some("web_search") {
            return Err(ConfigError::UnsupportedProfileLayout);
        }
        if in_target {
            if first_statement_line.is_none() {
                first_statement_line = Some(start_line);
            }
            removed_spans.push((start_line, end_line));
        }
        i += 1;
    }

    let rendered = rendered_web_search_fields(config);
    let mut out = String::with_capacity(existing.len() + 256);

    if let Some(target_header) = header_line {
        let mut skip = vec![false; lines.len()];
        for (start, end) in removed_spans {
            for slot in &mut skip[start..=end] {
                *slot = true;
            }
        }
        let insert_at = first_statement_line;
        for (idx, piece) in lines.iter().enumerate() {
            if insert_at == Some(idx) {
                for field in &rendered {
                    out.push_str(field);
                    out.push_str(eol);
                }
            }
            if !skip[idx] {
                out.push_str(piece.text);
                if !piece.eol.is_empty() {
                    out.push_str(piece.eol);
                } else if idx == target_header && insert_at.is_none() {
                    out.push_str(eol);
                }
            }
            if insert_at.is_none() && idx == target_header {
                for field in &rendered {
                    out.push_str(field);
                    out.push_str(eol);
                }
            }
        }
    } else {
        out.push_str(existing);
        if !out.is_empty() {
            if !out.ends_with('\n') {
                out.push_str(eol);
            }
            if !out.ends_with("\n\n") && !out.ends_with("\r\n\r\n") {
                out.push_str(eol);
            }
        }
        out.push_str("[web_search]");
        out.push_str(eol);
        for field in &rendered {
            out.push_str(field);
            out.push_str(eol);
        }
    }

    if !out.ends_with('\n') {
        out.push_str(eol);
    }
    Ok(out)
}

pub(super) fn merge_existing_config(
    existing: &str,
    input: &NormalizedUpsert<'_>,
) -> Result<String, ConfigError> {
    // Validate existing TOML syntax first so line/column syntax errors stay accurate.
    validate_existing_toml_syntax(existing)?;

    let eol = if existing.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let lines = split_lines_preserving_eol(existing);
    let mut lexer = LexerState::default();
    let mut section = ActiveSection::TopLevel;

    let mut has_default_profile = false;
    let mut first_table_line: Option<usize> = None;
    let mut last_top_level_content_line: Option<usize> = None;

    let mut target_header_line: Option<usize> = None;
    let mut target_last_managed_line: Option<usize> = None;
    let mut target_block_end_line: Option<usize> = None;
    let mut managed_spans: HashMap<&'static str, (usize, usize)> = HashMap::new();
    let manage_model_limits = input.clear_profile_limits || !input.model_limits.is_empty();
    let mut removed_subtable_spans: Vec<(usize, usize)> = Vec::new();
    let mut table_header_lines: HashSet<usize> = HashSet::new();

    let mut i = 0;
    while i < lines.len() {
        let line = lines[i].text;
        if !lexer.at_statement_boundary() {
            lexer.advance_line(line);
            i += 1;
            continue;
        }

        let trimmed_offset = line.len() - line.trim_start_matches([' ', '\t']).len();
        let trimmed = &line[trimmed_offset..];
        if trimmed.is_empty() || trimmed.starts_with('#') {
            i += 1;
            continue;
        }

        if trimmed.starts_with("[[") {
            if first_table_line.is_none() {
                first_table_line = Some(i);
            }
            table_header_lines.insert(i);
            let segments = parse_table_header(trimmed, true)?;
            if segments.first().map(String::as_str) == Some("profiles") {
                return Err(ConfigError::UnsupportedProfileLayout);
            }
            section = ActiveSection::Other;
            i += 1;
            continue;
        }

        if trimmed.starts_with('[') {
            if first_table_line.is_none() {
                first_table_line = Some(i);
            }
            table_header_lines.insert(i);
            let segments = parse_table_header(trimmed, false)?;
            section = if segments.len() == 1 && segments[0] == "profiles" {
                ActiveSection::ProfilesTable
            } else if segments.len() == 2
                && segments[0] == "profiles"
                && segments[1] == input.profile_name
            {
                if target_header_line.is_some() {
                    return Err(ConfigError::UnsupportedProfileLayout);
                }
                target_header_line = Some(i);
                target_block_end_line = Some(i);
                ActiveSection::TargetProfile
            } else if segments.len() >= 3
                && segments[0] == "profiles"
                && segments[1] == input.profile_name
            {
                if !is_known_profile_subtable(&segments[2]) {
                    return Err(ConfigError::UnsupportedProfileLayout);
                }
                if segments[2] == "model_limits" {
                    if manage_model_limits {
                        removed_subtable_spans.push((i, i));
                    }
                    ActiveSection::TargetModelLimits
                } else {
                    target_block_end_line = Some(i);
                    ActiveSection::TargetProfileSubtable
                }
            } else {
                ActiveSection::Other
            };
            i += 1;
            continue;
        }

        let (lhs, after_eq_rel) = parse_assignment_lhs(trimmed)?;
        let start_line = i;
        lexer.advance_slice(line, trimmed_offset + after_eq_rel);
        while !lexer.at_statement_boundary() && i + 1 < lines.len() {
            i += 1;
            lexer.advance_line(lines[i].text);
        }
        let end_line = i;

        match section {
            ActiveSection::TopLevel => {
                last_top_level_content_line = Some(end_line);
                if lhs.len() == 1 && lhs[0] == "default_profile" {
                    has_default_profile = true;
                } else if lhs.first().map(String::as_str) == Some("profiles") {
                    return Err(ConfigError::UnsupportedProfileLayout);
                }
            }
            ActiveSection::ProfilesTable => {
                return Err(ConfigError::UnsupportedProfileLayout);
            }
            ActiveSection::TargetProfile => {
                target_block_end_line = Some(end_line);
                if lhs.len() == 1
                    && let Some(key) = managed_key_name(
                        &lhs[0],
                        input.clear_profile_limits || input.context_window.is_some(),
                        manage_model_limits,
                    )
                {
                    if managed_spans.contains_key(key) {
                        return Err(ConfigError::UnsupportedProfileLayout);
                    }
                    managed_spans.insert(key, (start_line, end_line));
                    target_last_managed_line = Some(end_line);
                }
            }
            ActiveSection::TargetProfileSubtable => {
                target_block_end_line = Some(end_line);
            }
            ActiveSection::TargetModelLimits => {
                if manage_model_limits {
                    removed_subtable_spans.push((start_line, end_line));
                }
            }
            ActiveSection::Other => {}
        }
        i += 1;
    }

    let mut out = String::with_capacity(existing.len() + 256);
    let default_profile_line = if !has_default_profile {
        Some(format!(
            "default_profile = {}",
            toml_string(input.profile_name)
        ))
    } else {
        None
    };

    let top_insert_after = last_top_level_content_line;
    let mut default_inserted = default_profile_line.is_none();
    let model_limits_text = render_model_limits_sections(input, eol);

    if let Some(header_line) = target_header_line {
        let mut replacement_by_start: HashMap<usize, Option<String>> = HashMap::new();
        let mut skip_lines = vec![false; lines.len()];
        let mut placed_keys: Vec<&'static str> = Vec::new();

        for &(start, end) in &removed_subtable_spans {
            if table_header_lines.contains(&start) {
                let mut back = start;
                while back > 0 && lines[back - 1].text.trim().is_empty() {
                    back -= 1;
                    skip_lines[back] = true;
                }
            }
            for slot in &mut skip_lines[start..=end] {
                *slot = true;
            }
        }

        let desired = desired_key_lines(input);
        for (key, maybe_line) in &desired {
            if let Some(&(start, end)) = managed_spans.get(key) {
                for slot in &mut skip_lines[start..=end] {
                    *slot = true;
                }
                replacement_by_start.insert(start, maybe_line.clone());
                if maybe_line.is_some() {
                    placed_keys.push(key);
                }
            }
        }

        if manage_model_limits && let Some(&(start, end)) = managed_spans.get("model_limits") {
            for slot in &mut skip_lines[start..=end] {
                *slot = true;
            }
            replacement_by_start.insert(start, None);
        }

        // Remove api_key_env (or replace it with credential if credential was absent).
        if let Some(&(start, end)) = managed_spans.get("api_key_env") {
            for slot in &mut skip_lines[start..=end] {
                *slot = true;
            }
            if !placed_keys.contains(&"credential") {
                let cred_line = desired
                    .iter()
                    .find(|(k, _)| *k == "credential")
                    .and_then(|(_, v)| v.clone());
                replacement_by_start.insert(start, cred_line);
                placed_keys.push("credential");
            } else {
                replacement_by_start.insert(start, None);
            }
        }

        let extra_insert_after = target_last_managed_line.unwrap_or(header_line);
        let limits_insert_after = target_block_end_line
            .unwrap_or(extra_insert_after)
            .max(extra_insert_after);
        let missing_lines: Vec<String> = desired
            .into_iter()
            .filter(|(k, v)| v.is_some() && !placed_keys.contains(k))
            .filter_map(|(_, v)| v)
            .collect();

        for (idx, line_piece) in lines.iter().enumerate() {
            if !default_inserted && first_table_line == Some(idx) && top_insert_after.is_none() {
                if let Some(ref line_text) = default_profile_line {
                    out.push_str(line_text);
                    out.push_str(eol);
                    out.push_str(eol);
                }
                default_inserted = true;
            }

            if let Some(maybe_replacement) = replacement_by_start.get(&idx) {
                if let Some(replacement) = maybe_replacement {
                    out.push_str(replacement);
                    out.push_str(eol);
                }
            } else if !skip_lines[idx] {
                out.push_str(line_piece.text);
                if !line_piece.eol.is_empty() {
                    out.push_str(line_piece.eol);
                } else if (idx == extra_insert_after && !missing_lines.is_empty())
                    || (idx == limits_insert_after && !model_limits_text.is_empty())
                {
                    out.push_str(eol);
                }
            }

            if !default_inserted && top_insert_after == Some(idx) {
                if let Some(ref line_text) = default_profile_line {
                    out.push_str(line_text);
                    out.push_str(eol);
                }
                default_inserted = true;
            }

            if idx == extra_insert_after {
                for missing in &missing_lines {
                    out.push_str(missing);
                    out.push_str(eol);
                }
            }

            if idx == limits_insert_after && !model_limits_text.is_empty() {
                if !out.is_empty() && !out.ends_with("\n\n") && !out.ends_with("\r\n\r\n") {
                    out.push_str(eol);
                }
                out.push_str(&model_limits_text);
            }
        }

        if !default_inserted && let Some(ref line_text) = default_profile_line {
            if !out.is_empty() && !out.ends_with('\n') {
                out.push_str(eol);
            }
            out.push_str(line_text);
            out.push_str(eol);
        }
    } else {
        for (idx, line_piece) in lines.iter().enumerate() {
            if !default_inserted && first_table_line == Some(idx) && top_insert_after.is_none() {
                if let Some(ref line_text) = default_profile_line {
                    out.push_str(line_text);
                    out.push_str(eol);
                    out.push_str(eol);
                }
                default_inserted = true;
            }
            out.push_str(line_piece.text);
            out.push_str(line_piece.eol);
            if !default_inserted && top_insert_after == Some(idx) {
                if line_piece.eol.is_empty() {
                    out.push_str(eol);
                }
                if let Some(ref line_text) = default_profile_line {
                    out.push_str(line_text);
                    out.push_str(eol);
                }
                default_inserted = true;
            }
        }
        if !default_inserted && let Some(ref line_text) = default_profile_line {
            if !out.is_empty() && !out.ends_with('\n') {
                out.push_str(eol);
            }
            out.push_str(line_text);
            out.push_str(eol);
        }
        if !out.is_empty() {
            if !out.ends_with('\n') {
                out.push_str(eol);
            }
            if !out.ends_with("\n\n") && !out.ends_with("\r\n\r\n") {
                out.push_str(eol);
            }
        }
        let _ = write!(out, "[profiles.{}]{eol}", input.profile_name);
        for field_line in rendered_profile_fields(input) {
            out.push_str(&field_line);
            out.push_str(eol);
        }
        if !model_limits_text.is_empty() {
            out.push_str(eol);
            out.push_str(&model_limits_text);
        }
    }

    if !out.ends_with('\n') {
        out.push_str(eol);
    }
    Ok(out)
}

fn desired_key_lines(input: &NormalizedUpsert<'_>) -> Vec<(&'static str, Option<String>)> {
    let profile_max = (!input.clear_profile_limits)
        .then_some(input.max_output_tokens)
        .flatten();
    let mut lines = vec![
        (
            "provider",
            Some(format!(
                "provider = {}",
                toml_string(input.provider.as_str())
            )),
        ),
        (
            "model",
            Some(format!("model = {}", toml_string(input.model))),
        ),
        ("models", format_models_line(&input.models)),
        (
            "credential",
            Some(format!("credential = {}", toml_string(input.credential))),
        ),
        (
            "endpoint",
            input
                .endpoint
                .map(|ep| format!("endpoint = {}", toml_string(ep))),
        ),
        (
            "max_output_tokens",
            profile_max.map(|mt| format!("max_output_tokens = {mt}")),
        ),
    ];
    if input.clear_profile_limits {
        lines.push(("context_window", None));
    } else if let Some(context_window) = input.context_window {
        lines.push((
            "context_window",
            Some(format!("context_window = {context_window}")),
        ));
    }
    lines
}

fn managed_key_name(
    key: &str,
    manage_context_window: bool,
    manage_model_limits: bool,
) -> Option<&'static str> {
    match key {
        "provider" => Some("provider"),
        "model" => Some("model"),
        "models" => Some("models"),
        "credential" => Some("credential"),
        "api_key_env" => Some("api_key_env"),
        "endpoint" => Some("endpoint"),
        "max_output_tokens" | "max_tokens" => Some("max_output_tokens"),
        "context_window" if manage_context_window => Some("context_window"),
        "model_limits" if manage_model_limits => Some("model_limits"),
        _ => None,
    }
}

fn is_known_profile_subtable(name: &str) -> bool {
    matches!(
        name,
        "extra_body"
            | "extra_tools"
            | "render_options"
            | "tool_limits"
            | "write_limits"
            | "command"
            | "code_execution"
            | "model_limits"
    )
}

fn parse_table_header(trimmed: &str, array_table: bool) -> Result<Vec<String>, ConfigError> {
    let mut rest = if array_table {
        trimmed
            .strip_prefix("[[")
            .ok_or(ConfigError::UnsupportedProfileLayout)?
    } else {
        trimmed
            .strip_prefix('[')
            .ok_or(ConfigError::UnsupportedProfileLayout)?
    };
    let mut segments = Vec::new();
    loop {
        rest = rest.trim_start_matches([' ', '\t']);
        let (segment, after_seg) = parse_key_segment(rest)?;
        segments.push(segment);
        rest = after_seg.trim_start_matches([' ', '\t']);
        if let Some(after_dot) = rest.strip_prefix('.') {
            rest = after_dot;
            continue;
        }
        let closing = if array_table { "]]" } else { "]" };
        if let Some(after_close) = rest.strip_prefix(closing) {
            let tail = after_close.trim_start_matches([' ', '\t']);
            if tail.is_empty() || tail.starts_with('#') {
                return Ok(segments);
            }
        }
        return Err(ConfigError::UnsupportedProfileLayout);
    }
}

fn parse_assignment_lhs(trimmed: &str) -> Result<(Vec<String>, usize), ConfigError> {
    let total_len = trimmed.len();
    let mut rest = trimmed;
    let mut segments = Vec::new();
    loop {
        rest = rest.trim_start_matches([' ', '\t']);
        let (segment, after_seg) = parse_key_segment(rest)?;
        segments.push(segment);
        rest = after_seg.trim_start_matches([' ', '\t']);
        if let Some(after_dot) = rest.strip_prefix('.') {
            rest = after_dot;
            continue;
        }
        if let Some(after_eq) = rest.strip_prefix('=') {
            let offset = total_len - after_eq.len();
            return Ok((segments, offset));
        }
        return Err(ConfigError::UnsupportedProfileLayout);
    }
}

fn parse_key_segment(input: &str) -> Result<(String, &str), ConfigError> {
    if let Some(after_open) = input.strip_prefix('"') {
        let mut out = String::new();
        let mut chars = after_open.char_indices();
        while let Some((idx, ch)) = chars.next() {
            match ch {
                '\\' => {
                    let (_, esc) = chars.next().ok_or(ConfigError::UnsupportedProfileLayout)?;
                    out.push(match esc {
                        '\\' => '\\',
                        '"' => '"',
                        'n' => '\n',
                        'r' => '\r',
                        't' => '\t',
                        other => other,
                    });
                }
                '"' => return Ok((out, &after_open[idx + 1..])),
                other => out.push(other),
            }
        }
        return Err(ConfigError::UnsupportedProfileLayout);
    }

    if let Some(after_open) = input.strip_prefix('\'') {
        if let Some(end) = after_open.find('\'') {
            return Ok((after_open[..end].to_owned(), &after_open[end + 1..]));
        }
        return Err(ConfigError::UnsupportedProfileLayout);
    }

    let len = input
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-')
        .count();
    if len == 0 {
        return Err(ConfigError::UnsupportedProfileLayout);
    }
    Ok((input[..len].to_owned(), &input[len..]))
}

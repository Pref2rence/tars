use super::super::types::{AgentDiagnosticKind, AgentModelConfig};
use std::collections::HashSet;
use tars_kernel::definition::{BuiltinTool, Temperature, valid_server_id};

const MAX_NAME_LEN: usize = 64;
const MAX_DESCRIPTION_CHARS: usize = 1024;

pub(super) fn parse_tools_value(
    raw_rest: &str,
    lines: &[&str],
    mut idx: usize,
) -> Result<(Vec<BuiltinTool>, usize), (AgentDiagnosticKind, String)> {
    let trimmed = strip_inline_comment(raw_rest.trim());
    let raw_items: Vec<String> = if trimmed.starts_with('[') {
        if !trimmed.ends_with(']') {
            return Err((
                AgentDiagnosticKind::InvalidTools,
                "unterminated inline tools list; expected closing ']'".into(),
            ));
        }
        let inner = trimmed[1..trimmed.len() - 1].trim();
        if inner.is_empty() {
            Vec::new()
        } else {
            let mut items = Vec::new();
            for part in inner.split(',') {
                let item = parse_inline_scalar(part.trim())
                    .map_err(|msg| (AgentDiagnosticKind::InvalidTools, msg.to_owned()))?;
                items.push(item);
            }
            items
        }
    } else if trimmed.is_empty() {
        let mut items = Vec::new();
        while idx < lines.len() {
            let next = lines[idx];
            let next_trimmed = next.trim();
            if next_trimmed.is_empty() || next_trimmed.starts_with('#') {
                idx += 1;
                continue;
            }
            if !next.starts_with(' ') && !next.starts_with('\t') && !next.starts_with('-') {
                break;
            }
            let item_rest = next_trimmed
                .strip_prefix("- ")
                .or_else(|| (next_trimmed == "-").then_some(""))
                .ok_or_else(|| {
                    (
                        AgentDiagnosticKind::InvalidTools,
                        format!("expected '- <tool_name>' list item at line {}", idx + 2),
                    )
                })?;
            let item_clean = strip_inline_comment(item_rest.trim());
            let item = parse_inline_scalar(item_clean)
                .map_err(|msg| (AgentDiagnosticKind::InvalidTools, msg.to_owned()))?;
            items.push(item);
            idx += 1;
        }
        items
    } else {
        return Err((
            AgentDiagnosticKind::InvalidTools,
            "frontmatter 'tools' must be a YAML list of built-in tool names".into(),
        ));
    };

    let mut seen = HashSet::with_capacity(raw_items.len());
    let mut out = Vec::with_capacity(raw_items.len());
    for raw in raw_items {
        let Some(tool) = BuiltinTool::from_name(&raw) else {
            return Err((
                AgentDiagnosticKind::InvalidTools,
                format!("unknown tool '{raw}' in frontmatter 'tools'"),
            ));
        };
        if !seen.insert(tool) {
            return Err((
                AgentDiagnosticKind::InvalidTools,
                format!("duplicate tool '{raw}' in frontmatter 'tools'"),
            ));
        }
        out.push(tool);
    }
    Ok((out, idx))
}

pub(super) fn parse_mcp_value(
    raw_rest: &str,
    lines: &[&str],
    idx: usize,
) -> Result<(Vec<String>, usize), (AgentDiagnosticKind, String)> {
    parse_mcp_list(raw_rest, lines, idx, false)
}

fn parse_mcp_list(
    raw_rest: &str,
    lines: &[&str],
    mut idx: usize,
    pins: bool,
) -> Result<(Vec<String>, usize), (AgentDiagnosticKind, String)> {
    let trimmed = strip_inline_comment(raw_rest.trim());
    let raw_items: Vec<String> = if trimmed.starts_with('[') {
        if !trimmed.ends_with(']') {
            return Err((
                AgentDiagnosticKind::InvalidMcp,
                "unterminated inline mcp list; expected closing ']'".into(),
            ));
        }
        let inner = trimmed[1..trimmed.len() - 1].trim();
        if inner.is_empty() {
            Vec::new()
        } else {
            let mut items = Vec::new();
            for part in inner.split(',') {
                let item = parse_inline_scalar(part.trim())
                    .map_err(|msg| (AgentDiagnosticKind::InvalidMcp, msg.to_owned()))?;
                items.push(item);
            }
            items
        }
    } else if trimmed.is_empty() {
        let mut items = Vec::new();
        while idx < lines.len() {
            let next = lines[idx];
            let next_trimmed = next.trim();
            if next_trimmed.is_empty() || next_trimmed.starts_with('#') {
                idx += 1;
                continue;
            }
            if !next.starts_with(' ') && !next.starts_with('\t') && !next.starts_with('-') {
                break;
            }
            if pins && !next_trimmed.starts_with('-') {
                break;
            }
            let item_rest = next_trimmed
                .strip_prefix("- ")
                .or_else(|| (next_trimmed == "-").then_some(""))
                .ok_or_else(|| {
                    (
                        AgentDiagnosticKind::InvalidMcp,
                        format!("expected '- <server_id>' list item at line {}", idx + 2),
                    )
                })?;
            let item_clean = strip_inline_comment(item_rest.trim());
            let item = parse_inline_scalar(item_clean)
                .map_err(|msg| (AgentDiagnosticKind::InvalidMcp, msg.to_owned()))?;
            items.push(item);
            idx += 1;
        }
        items
    } else {
        return Err((
            AgentDiagnosticKind::InvalidMcp,
            "frontmatter 'mcp' must be a YAML list of MCP server IDs".into(),
        ));
    };

    if pins {
        return Ok((raw_items, idx));
    }
    let mut seen = HashSet::with_capacity(raw_items.len());
    let mut out = Vec::with_capacity(raw_items.len());
    for raw in raw_items {
        if !valid_server_id(&raw) {
            return Err((
                AgentDiagnosticKind::InvalidMcp,
                format!("invalid MCP server id '{raw}' in frontmatter 'mcp'"),
            ));
        }
        if !seen.insert(raw.clone()) {
            return Err((
                AgentDiagnosticKind::InvalidMcp,
                format!("duplicate MCP server id '{raw}' in frontmatter 'mcp'"),
            ));
        }
        out.push(raw);
    }
    Ok((out, idx))
}

pub(super) fn parse_model_value(
    raw_rest: &str,
    lines: &[&str],
    mut idx: usize,
) -> Result<(AgentModelConfig, usize), (AgentDiagnosticKind, String)> {
    let trimmed = strip_inline_comment(raw_rest.trim());
    let mut cfg = AgentModelConfig::default();
    let mut seen_keys = HashSet::new();

    if trimmed.starts_with('{') {
        if !trimmed.ends_with('}') {
            return Err((
                AgentDiagnosticKind::InvalidModel,
                "unterminated inline model map; expected closing '}'".into(),
            ));
        }
        let inner = trimmed[1..trimmed.len() - 1].trim();
        if inner.is_empty() {
            return Err((
                AgentDiagnosticKind::InvalidModel,
                "frontmatter 'model' map must not be empty".into(),
            ));
        }
        for pair in inner.split(',') {
            let Some((raw_k, raw_v)) = pair.split_once(':') else {
                return Err((
                    AgentDiagnosticKind::InvalidModel,
                    format!("expected key: value in inline model map: {pair:?}"),
                ));
            };
            let k = raw_k.trim();
            let v = parse_inline_scalar(raw_v.trim())
                .map_err(|msg| (AgentDiagnosticKind::InvalidModel, msg.to_owned()))?;
            apply_model_field(&mut cfg, &mut seen_keys, k, &v)?;
        }
        return Ok((cfg, idx));
    }

    if !trimmed.is_empty() {
        return Err((
            AgentDiagnosticKind::InvalidModel,
            "frontmatter 'model' must be a nested mapping".into(),
        ));
    }

    let mut base_indent: Option<usize> = None;
    while idx < lines.len() {
        let next = lines[idx];
        let next_trimmed = next.trim();
        if next_trimmed.is_empty() || next_trimmed.starts_with('#') {
            idx += 1;
            continue;
        }
        let indent = next
            .bytes()
            .take_while(|b| *b == b' ' || *b == b'\t')
            .count();
        if indent == 0 {
            break;
        }
        match base_indent {
            None => base_indent = Some(indent),
            Some(expected) if indent != expected => {
                return Err((
                    AgentDiagnosticKind::InvalidModel,
                    format!(
                        "inconsistent indentation in 'model' map at line {}",
                        idx + 2
                    ),
                ));
            }
            Some(_) => {}
        }
        let Some((raw_k, raw_v)) = next_trimmed.split_once(':') else {
            return Err((
                AgentDiagnosticKind::InvalidModel,
                format!("expected key: value in 'model' map at line {}", idx + 2),
            ));
        };
        let k = raw_k.trim();
        idx += 1;
        let (val, next_idx) = parse_scalar_value(raw_v, lines, idx, false, indent + 1)?
            .ok_or_else(|| {
                (
                    AgentDiagnosticKind::InvalidModel,
                    format!("model.{k} must have a scalar value"),
                )
            })?;
        idx = next_idx;
        apply_model_field(&mut cfg, &mut seen_keys, k, &val)?;
    }

    if seen_keys.is_empty() {
        return Err((
            AgentDiagnosticKind::InvalidModel,
            "frontmatter 'model' mapping must contain at least one field".into(),
        ));
    }

    Ok((cfg, idx))
}

fn apply_model_field(
    cfg: &mut AgentModelConfig,
    seen: &mut HashSet<String>,
    key: &str,
    value: &str,
) -> Result<(), (AgentDiagnosticKind, String)> {
    if !seen.insert(key.to_owned()) {
        return Err((
            AgentDiagnosticKind::InvalidModel,
            format!("duplicate key 'model.{key}'"),
        ));
    }
    match key {
        "profile" => {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                return Err((
                    AgentDiagnosticKind::InvalidModel,
                    "model.profile must not be blank".into(),
                ));
            }
            cfg.profile = Some(trimmed.to_owned());
        }
        "id" => {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                return Err((
                    AgentDiagnosticKind::InvalidModel,
                    "model.id must not be blank".into(),
                ));
            }
            cfg.id = Some(trimmed.to_owned());
        }
        "reasoning_effort" => {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                return Err((
                    AgentDiagnosticKind::InvalidModel,
                    "model.reasoning_effort must not be blank".into(),
                ));
            }
            cfg.reasoning_effort = Some(trimmed.to_owned());
        }
        "temperature" => {
            let parsed = value.trim().parse::<f32>().map_err(|_| {
                (
                    AgentDiagnosticKind::InvalidModel,
                    format!("invalid model.temperature: {value:?}"),
                )
            })?;
            let temp = Temperature::new(parsed)
                .map_err(|err| (AgentDiagnosticKind::InvalidModel, err.to_string()))?;
            cfg.temperature = Some(temp);
        }
        "max_output_tokens" | "max_tokens" => {
            if cfg.max_output_tokens.is_some() {
                return Err((
                    AgentDiagnosticKind::InvalidModel,
                    "model.max_output_tokens and model.max_tokens cannot both be set".into(),
                ));
            }
            let parsed = value.trim().parse::<u32>().map_err(|_| {
                (
                    AgentDiagnosticKind::InvalidModel,
                    format!("invalid model.{key}: {value:?}"),
                )
            })?;
            if parsed == 0 {
                return Err((
                    AgentDiagnosticKind::InvalidModel,
                    format!("model.{key} must be positive"),
                ));
            }
            cfg.max_output_tokens = Some(parsed);
        }
        unknown => {
            return Err((
                AgentDiagnosticKind::InvalidModel,
                format!("unknown key 'model.{unknown}'"),
            ));
        }
    }
    Ok(())
}

pub(super) fn parse_scalar_value(
    raw_rest: &str,
    lines: &[&str],
    mut idx: usize,
    allow_unquoted_colon_fallback: bool,
    min_continuation_indent: usize,
) -> Result<Option<(String, usize)>, (AgentDiagnosticKind, String)> {
    let trimmed = raw_rest.trim();

    if trimmed.is_empty() || trimmed.starts_with('#') {
        return Ok(None);
    }

    if let Some((folded, chomp_strip)) = parse_block_indicator(trimmed) {
        let mut block_lines = Vec::new();
        while idx < lines.len() {
            let next = lines[idx];
            if next.trim().is_empty() {
                block_lines.push("");
                idx += 1;
                continue;
            }
            let indent = next
                .bytes()
                .take_while(|b| *b == b' ' || *b == b'\t')
                .count();
            if indent >= min_continuation_indent {
                block_lines.push(next);
                idx += 1;
            } else {
                break;
            }
        }
        while block_lines.last().is_some_and(|l| l.is_empty()) {
            block_lines.pop();
        }
        let min_indent = block_lines
            .iter()
            .filter(|l| !l.trim().is_empty())
            .map(|l| l.bytes().take_while(|b| *b == b' ' || *b == b'\t').count())
            .min()
            .unwrap_or(0);
        let stripped: Vec<&str> = block_lines
            .iter()
            .map(|l| {
                if l.len() >= min_indent {
                    &l[min_indent..]
                } else {
                    ""
                }
            })
            .collect();
        let mut joined = if folded {
            fold_lines(&stripped)
        } else {
            stripped.join("\n")
        };
        if chomp_strip {
            joined = joined.trim_end_matches('\n').to_owned();
        }
        return Ok(Some((joined, idx)));
    }

    if trimmed.starts_with('"') {
        let parsed = parse_double_quoted(trimmed).map_err(|msg| {
            (
                AgentDiagnosticKind::InvalidFrontmatter,
                format!("invalid double-quoted frontmatter value: {msg}"),
            )
        })?;
        return Ok(Some((parsed, idx)));
    }

    if trimmed.starts_with('\'') {
        let parsed = parse_single_quoted(trimmed).map_err(|msg| {
            (
                AgentDiagnosticKind::InvalidFrontmatter,
                format!("invalid single-quoted frontmatter value: {msg}"),
            )
        })?;
        return Ok(Some((parsed, idx)));
    }

    let mut parts = vec![trimmed.to_owned()];
    while idx < lines.len() {
        let next = lines[idx];
        if next.trim().is_empty() {
            break;
        }
        let indent = next
            .bytes()
            .take_while(|b| *b == b' ' || *b == b'\t')
            .count();
        if indent >= min_continuation_indent {
            parts.push(next.trim().to_owned());
            idx += 1;
        } else {
            break;
        }
    }
    let combined = parts.join(" ");
    if !allow_unquoted_colon_fallback && let Some((before, _)) = combined.split_once(" #") {
        return Ok(Some((before.trim_end().to_owned(), idx)));
    }
    Ok(Some((combined, idx)))
}

pub(super) fn parse_inline_scalar(raw: &str) -> Result<String, &'static str> {
    if raw.is_empty() {
        return Err("empty list or map scalar");
    }
    if raw.starts_with('"') {
        return parse_double_quoted(raw);
    }
    if raw.starts_with('\'') {
        return parse_single_quoted(raw);
    }
    Ok(raw.to_owned())
}

pub(super) fn strip_inline_comment(input: &str) -> &str {
    if input.starts_with('#') {
        return "";
    }
    if let Some((before, _)) = input.split_once(" #") {
        before.trim_end()
    } else {
        input
    }
}

fn parse_block_indicator(value: &str) -> Option<(bool, bool)> {
    let head = value.split('#').next()?.trim();
    match head {
        "|" | "|+" => Some((false, false)),
        "|-" => Some((false, true)),
        ">" | ">+" => Some((true, false)),
        ">-" => Some((true, true)),
        _ => None,
    }
}

fn fold_lines(lines: &[&str]) -> String {
    let mut out = String::new();
    for (i, line) in lines.iter().enumerate() {
        if i > 0 {
            if line.is_empty() || lines[i - 1].is_empty() {
                out.push('\n');
            } else {
                out.push(' ');
            }
        }
        out.push_str(line);
    }
    out
}

fn parse_double_quoted(input: &str) -> Result<String, &'static str> {
    let mut chars = input.chars();
    if chars.next() != Some('"') {
        return Err("missing opening quote");
    }
    let mut out = String::new();
    let mut closed = false;
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                closed = true;
                break;
            }
            '\\' => match chars.next() {
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some('/') => out.push('/'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => return Err("unterminated escape"),
            },
            other => out.push(other),
        }
    }
    if !closed {
        return Err("unterminated double-quoted string");
    }
    let rest: String = chars.collect();
    let rest_trimmed = rest.trim();
    if !rest_trimmed.is_empty() && !rest_trimmed.starts_with('#') {
        return Err("unexpected trailing characters after closing quote");
    }
    Ok(out)
}

fn parse_single_quoted(input: &str) -> Result<String, &'static str> {
    let mut chars = input.chars().peekable();
    if chars.next() != Some('\'') {
        return Err("missing opening quote");
    }
    let mut out = String::new();
    let mut closed = false;
    while let Some(c) = chars.next() {
        if c == '\'' {
            if chars.peek() == Some(&'\'') {
                chars.next();
                out.push('\'');
            } else {
                closed = true;
                break;
            }
        } else {
            out.push(c);
        }
    }
    if !closed {
        return Err("unterminated single-quoted string");
    }
    let rest: String = chars.collect();
    let rest_trimmed = rest.trim();
    if !rest_trimmed.is_empty() && !rest_trimmed.starts_with('#') {
        return Err("unexpected trailing characters after closing quote");
    }
    Ok(out)
}

pub(super) fn validate_name(name: &str) -> Result<(), (AgentDiagnosticKind, String)> {
    if name.is_empty() || name.len() > MAX_NAME_LEN {
        return Err((
            AgentDiagnosticKind::InvalidName,
            format!("agent name must be 1..={MAX_NAME_LEN} characters"),
        ));
    }
    if name.starts_with('-') || name.ends_with('-') || name.contains("--") {
        return Err((
            AgentDiagnosticKind::InvalidName,
            format!("agent name {name:?} must not start/end with '-' or contain '--'"),
        ));
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err((
            AgentDiagnosticKind::InvalidName,
            format!("agent name {name:?} may only contain [a-z0-9-]"),
        ));
    }
    Ok(())
}

pub(super) fn validate_description(
    description: &str,
) -> Result<String, (AgentDiagnosticKind, String)> {
    let trimmed = description.trim();
    let char_count = trimmed.chars().count();
    if char_count == 0 {
        return Err((
            AgentDiagnosticKind::InvalidDescription,
            "agent description must not be empty".into(),
        ));
    }
    if char_count > MAX_DESCRIPTION_CHARS {
        return Err((
            AgentDiagnosticKind::InvalidDescription,
            format!("agent description exceeds {MAX_DESCRIPTION_CHARS} characters ({char_count})"),
        ));
    }
    Ok(trimmed.to_owned())
}

pub(super) fn parse_search(
    lines: &[&str],
    mut idx: usize,
) -> Result<(tars_kernel::definition::ToolSearchOverrides, usize), (AgentDiagnosticKind, String)> {
    let mut policy = tars_kernel::definition::ToolSearchOverrides::default();
    let error = |line: usize| {
        (
            AgentDiagnosticKind::InvalidFrontmatter,
            format!(
                "invalid or duplicate tool_search field at line {}",
                line + 2
            ),
        )
    };
    while let Some(line) = lines.get(idx) {
        let trimmed = strip_inline_comment(line.trim());
        if trimmed.is_empty() {
            idx += 1;
            continue;
        }
        if !line.starts_with(' ') {
            break;
        }
        let line_idx = idx;
        let error = || error(line_idx);
        let (key, value) = trimmed.split_once(':').ok_or_else(error)?;
        let value = value.trim();
        let scalar = || parse_inline_scalar(value).map_err(|_| error());
        idx += 1;
        match key.trim() {
            "mode" if policy.mode.is_none() => {
                policy.mode = Some(scalar()?.parse().map_err(|_| error())?)
            }
            "max_dynamic_tools" if policy.max_dynamic_tools.is_none() => {
                policy.max_dynamic_tools = Some(scalar()?.parse().map_err(|_| error())?)
            }
            "pinned_tools" if policy.pinned_tools.is_none() => {
                let (pins, next) = parse_mcp_list(value, lines, idx, true)?;
                policy.pinned_tools = Some(pins);
                idx = next;
            }
            _ => return Err(error()),
        }
    }
    if policy == Default::default() {
        return Err(error(idx));
    }
    policy
        .validate()
        .map_err(|e| (AgentDiagnosticKind::InvalidFrontmatter, e.to_string()))?;
    Ok((policy, idx))
}

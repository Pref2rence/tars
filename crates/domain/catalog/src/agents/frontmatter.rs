use super::types::{AgentDiagnosticKind, AgentModelConfig};
use tars_kernel::definition::{BuiltinTool, SystemPromptMode};
use tars_kernel::ids::AgentInteraction;

const MAX_TIMEOUT_SECS: u64 = 86_400;

/// Validated YAML frontmatter fields extracted from an agent Markdown file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentFrontmatter {
    /// Validated preset name (`1..=64` `[a-z0-9-]`).
    pub name: String,
    /// Non-empty description (`1..=1024` Unicode scalar values).
    pub description: String,
    /// Optional explicit built-in tool allowlist.
    pub tools: Option<Vec<BuiltinTool>>,
    /// Optional list of MCP server IDs referenced from user/trusted-workspace MCP definitions.
    pub mcp: Option<Vec<String>>,
    /// Partial policy applied to this agent's deferred catalog.
    pub tool_search: Option<tars_kernel::definition::ToolSearchOverrides>,
    /// Optional prompt mode (`append` or `replace_all`).
    pub system_prompt_mode: Option<SystemPromptMode>,
    /// Optional nested `model` overrides.
    pub model: Option<AgentModelConfig>,
    /// Optional positive model round ceiling.
    pub max_model_rounds: Option<u32>,
    /// Optional timeout ceiling in `1..=86400`.
    pub timeout_secs: Option<u64>,
    /// Optional default interaction mode.
    pub default_interaction: Option<AgentInteraction>,
}

/// Parsed agent Markdown document containing validated frontmatter and optional role prompt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedAgentDocument {
    /// Validated frontmatter metadata.
    pub meta: AgentFrontmatter,
    /// Trimmed Markdown body after closing `---`, or `None` when blank.
    pub role_prompt: Option<String>,
}

/// Parses and validates an agent `.md` document with strict YAML frontmatter.
///
/// Unknown top-level or nested keys, invalid tool names, duplicate keys, and
/// out-of-range numeric settings are rejected with a structured diagnostic kind.
pub fn parse_agent_document(
    content: &str,
) -> Result<ParsedAgentDocument, (AgentDiagnosticKind, String)> {
    let trimmed_bom = content.strip_prefix('\u{feff}').unwrap_or(content);
    let (frontmatter_text, body) = split_frontmatter(trimmed_bom)?;
    let meta = parse_frontmatter_fields(frontmatter_text)?;
    let trimmed_body = body.trim();
    let role_prompt = (!trimmed_body.is_empty()).then(|| trimmed_body.to_owned());
    Ok(ParsedAgentDocument { meta, role_prompt })
}

fn split_frontmatter(content: &str) -> Result<(&str, &str), (AgentDiagnosticKind, String)> {
    let mut offset = 0usize;
    let mut lines = content.split_inclusive('\n');
    let Some(first_line) = lines.next() else {
        return Err((
            AgentDiagnosticKind::InvalidFrontmatter,
            "agent file is empty; expected YAML frontmatter starting with ---".into(),
        ));
    };
    if first_line.trim_end_matches(['\r', '\n', ' ', '\t']) != "---" {
        return Err((
            AgentDiagnosticKind::InvalidFrontmatter,
            "agent file must start with YAML frontmatter delimiter ---".into(),
        ));
    }
    offset += first_line.len();
    let fm_start = offset;

    for line in lines {
        if line.trim_end_matches(['\r', '\n', ' ', '\t']) == "---" {
            let fm_end = offset;
            let body_start = offset + line.len();
            return Ok((&content[fm_start..fm_end], &content[body_start..]));
        }
        offset += line.len();
    }

    Err((
        AgentDiagnosticKind::InvalidFrontmatter,
        "unterminated YAML frontmatter; missing closing ---".into(),
    ))
}

fn parse_frontmatter_fields(fm: &str) -> Result<AgentFrontmatter, (AgentDiagnosticKind, String)> {
    let lines: Vec<&str> = fm
        .lines()
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect();

    let mut name: Option<String> = None;
    let mut description: Option<String> = None;
    let mut tools: Option<Vec<BuiltinTool>> = None;
    let mut tool_search = None;
    let mut mcp: Option<Vec<String>> = None;
    let mut system_prompt_mode: Option<SystemPromptMode> = None;
    let mut model: Option<AgentModelConfig> = None;
    let mut max_model_rounds: Option<u32> = None;
    let mut timeout_secs: Option<u64> = None;
    let mut default_interaction: Option<AgentInteraction> = None;

    let mut idx = 0usize;
    while idx < lines.len() {
        let line = lines[idx];
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            idx += 1;
            continue;
        }
        if line.starts_with(' ') || line.starts_with('\t') || line.starts_with('-') {
            return Err((
                AgentDiagnosticKind::InvalidFrontmatter,
                format!(
                    "unexpected indented or list line in frontmatter: line {}",
                    idx + 2
                ),
            ));
        }
        let Some((raw_key, raw_rest)) = line.split_once(':') else {
            return Err((
                AgentDiagnosticKind::InvalidFrontmatter,
                format!("expected key: value in frontmatter: line {}", idx + 2),
            ));
        };
        let key = raw_key.trim();
        if key.is_empty() {
            return Err((
                AgentDiagnosticKind::InvalidFrontmatter,
                format!("empty frontmatter key at line {}", idx + 2),
            ));
        }
        idx += 1;

        match key {
            "name" => {
                if name.is_some() {
                    return Err((
                        AgentDiagnosticKind::InvalidFrontmatter,
                        "duplicate frontmatter key 'name'".into(),
                    ));
                }
                let (val, next_idx) = parse_scalar_value(raw_rest, &lines, idx, false, 1)?
                    .ok_or_else(|| {
                        (
                            AgentDiagnosticKind::InvalidName,
                            "frontmatter 'name' must be a scalar string".into(),
                        )
                    })
                    .and_then(|(s, n)| {
                        validate_name(&s)?;
                        Ok((s, n))
                    })?;
                name = Some(val);
                idx = next_idx;
            }
            "description" => {
                if description.is_some() {
                    return Err((
                        AgentDiagnosticKind::InvalidFrontmatter,
                        "duplicate frontmatter key 'description'".into(),
                    ));
                }
                let (val, next_idx) = parse_scalar_value(raw_rest, &lines, idx, true, 1)?
                    .ok_or_else(|| {
                        (
                            AgentDiagnosticKind::InvalidDescription,
                            "frontmatter 'description' must be a scalar string".into(),
                        )
                    })
                    .and_then(|(s, n)| {
                        let desc = validate_description(&s)?;
                        Ok((desc, n))
                    })?;
                description = Some(val);
                idx = next_idx;
            }
            "tools" => {
                if tools.is_some() {
                    return Err((
                        AgentDiagnosticKind::InvalidFrontmatter,
                        "duplicate frontmatter key 'tools'".into(),
                    ));
                }
                let (parsed_tools, next_idx) = parse_tools_value(raw_rest, &lines, idx)?;
                tools = Some(parsed_tools);
                idx = next_idx;
            }
            "mcp" => {
                if mcp.is_some() {
                    return Err((
                        AgentDiagnosticKind::InvalidFrontmatter,
                        "duplicate frontmatter key 'mcp'".into(),
                    ));
                }
                let (parsed_mcp, next_idx) = parse_mcp_value(raw_rest, &lines, idx)?;
                mcp = Some(parsed_mcp);
                idx = next_idx;
            }
            "system_prompt_mode" => {
                if system_prompt_mode.is_some() {
                    return Err((
                        AgentDiagnosticKind::InvalidFrontmatter,
                        "duplicate frontmatter key 'system_prompt_mode'".into(),
                    ));
                }
                let (raw_val, next_idx) = parse_scalar_value(raw_rest, &lines, idx, false, 1)?
                    .ok_or_else(|| {
                        (
                            AgentDiagnosticKind::InvalidSystemPromptMode,
                            "frontmatter 'system_prompt_mode' must be 'append' or 'replace_all'"
                                .into(),
                        )
                    })?;
                let mode = match raw_val.trim() {
                    "append" => SystemPromptMode::Append,
                    "replace_all" => SystemPromptMode::ReplaceAll,
                    other => {
                        return Err((
                            AgentDiagnosticKind::InvalidSystemPromptMode,
                            format!(
                                "invalid 'system_prompt_mode' {other:?}; expected 'append' or 'replace_all'"
                            ),
                        ));
                    }
                };
                system_prompt_mode = Some(mode);
                idx = next_idx;
            }
            "model" => {
                if model.is_some() {
                    return Err((
                        AgentDiagnosticKind::InvalidFrontmatter,
                        "duplicate frontmatter key 'model'".into(),
                    ));
                }
                let (parsed_model, next_idx) = parse_model_value(raw_rest, &lines, idx)?;
                model = Some(parsed_model);
                idx = next_idx;
            }
            "tool_search" => {
                if tool_search.is_some() || !raw_rest.trim().is_empty() {
                    return Err((
                        AgentDiagnosticKind::InvalidFrontmatter,
                        "expected one tool_search block".into(),
                    ));
                }
                let (policy, next) = values::parse_search(&lines, idx)?;
                tool_search = Some(policy);
                idx = next;
            }
            "max_model_rounds" => {
                if max_model_rounds.is_some() {
                    return Err((
                        AgentDiagnosticKind::InvalidFrontmatter,
                        "duplicate frontmatter key 'max_model_rounds'".into(),
                    ));
                }
                let (raw_num, next_idx) = parse_scalar_value(raw_rest, &lines, idx, false, 1)?
                    .ok_or_else(|| {
                        (
                            AgentDiagnosticKind::InvalidLimits,
                            "frontmatter 'max_model_rounds' must be a positive integer".into(),
                        )
                    })?;
                let rounds = raw_num.trim().parse::<u32>().map_err(|_| {
                    (
                        AgentDiagnosticKind::InvalidLimits,
                        format!("invalid 'max_model_rounds': {raw_num:?}"),
                    )
                })?;
                if rounds == 0 {
                    return Err((
                        AgentDiagnosticKind::InvalidLimits,
                        "frontmatter 'max_model_rounds' must be positive".into(),
                    ));
                }
                max_model_rounds = Some(rounds);
                idx = next_idx;
            }
            "timeout_secs" => {
                if timeout_secs.is_some() {
                    return Err((
                        AgentDiagnosticKind::InvalidFrontmatter,
                        "duplicate frontmatter key 'timeout_secs'".into(),
                    ));
                }
                let (raw_num, next_idx) = parse_scalar_value(raw_rest, &lines, idx, false, 1)?
                    .ok_or_else(|| {
                        (
                            AgentDiagnosticKind::InvalidLimits,
                            "frontmatter 'timeout_secs' must be an integer in 1..=86400".into(),
                        )
                    })?;
                let secs = raw_num.trim().parse::<u64>().map_err(|_| {
                    (
                        AgentDiagnosticKind::InvalidLimits,
                        format!("invalid 'timeout_secs': {raw_num:?}"),
                    )
                })?;
                if !(1..=MAX_TIMEOUT_SECS).contains(&secs) {
                    return Err((
                        AgentDiagnosticKind::InvalidLimits,
                        format!("frontmatter 'timeout_secs' ({secs}) must be in 1..=86400"),
                    ));
                }
                timeout_secs = Some(secs);
                idx = next_idx;
            }
            "default_interaction" => {
                if default_interaction.is_some() {
                    return Err((
                        AgentDiagnosticKind::InvalidFrontmatter,
                        "duplicate frontmatter key 'default_interaction'".into(),
                    ));
                }
                let (raw_val, next_idx) = parse_scalar_value(raw_rest, &lines, idx, false, 1)?
                    .ok_or_else(|| {
                        (
                            AgentDiagnosticKind::InvalidLimits,
                            "frontmatter 'default_interaction' must be 'single_work' or 'reusable'"
                                .into(),
                        )
                    })?;
                let interaction = raw_val
                    .trim()
                    .parse::<AgentInteraction>()
                    .map_err(|e| (AgentDiagnosticKind::InvalidLimits, e.to_string()))?;
                default_interaction = Some(interaction);
                idx = next_idx;
            }
            unknown => {
                return Err((
                    AgentDiagnosticKind::InvalidFrontmatter,
                    format!("unknown frontmatter key '{unknown}'"),
                ));
            }
        }
    }

    let name = name.ok_or_else(|| {
        (
            AgentDiagnosticKind::InvalidName,
            "missing required frontmatter field 'name'".into(),
        )
    })?;
    let description = description.ok_or_else(|| {
        (
            AgentDiagnosticKind::InvalidDescription,
            "missing required frontmatter field 'description'".into(),
        )
    })?;

    Ok(AgentFrontmatter {
        name,
        description,
        tools,
        mcp,
        tool_search,
        system_prompt_mode,
        model,
        max_model_rounds,
        timeout_secs,
        default_interaction,
    })
}

mod values;

use values::{
    parse_mcp_value, parse_model_value, parse_scalar_value, parse_tools_value,
    validate_description, validate_name,
};

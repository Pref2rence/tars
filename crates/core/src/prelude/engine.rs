use super::budget::{
    DynamicDraft, FoldedRawSections, RenderedSections, apply_budget, apply_budget_folded,
    effective_budget_bytes, push_xml_escaped,
};
use super::contract::{
    BASE_HOST_CONTRACT, DynamicSection, PRELUDE_BASE_SOURCE, PRELUDE_STATIC_CUSTOM_SOURCE,
    dynamic_section_from_prefix_source, dynamic_section_from_update_source,
};
use super::types::{
    CapabilityCategory, DynamicCustomSlot, DynamicUpdate, InitialPrelude,
    MAX_DISCOVERED_INSTRUCTION_DIRS, PreludeBudgetConfig, PreludeDefinition, PreludeDiagnostic,
    PreludeDiagnosticKind, PreludeError, PreludeRuntimeState,
};
use crate::agents::{AgentDiscovery, AgentPreset, AgentRegistry, ModelProfile};
use crate::policy::escape_untrusted_text;
use crate::skills::{SkillDiscovery, SkillEntry, SkillRegistry};
use async_trait::async_trait;
use causa::kernel::{
    BlockContent, BlockId, BlockMeta, ContentPart, ContextBlock, ProcessorContext, ProcessorError,
    Role, ToolBatch, ToolBatchProcessor, ToolResultStatus,
};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

const MAX_PRELUDE_FILE_BYTES: usize = 1024 * 1024;

/// Builds the initial static (`Role::System`) and dynamic (`Role::User`) prelude
/// blocks for a new session or transient invocation.
///
/// Strict mode is used for file reads: absent default `AGENTS.md` files are
/// silently skipped, whereas an unreadable, non-UTF-8, oversized, or non-file
/// `AGENTS.md` or explicit `DynamicCustomSlot::File` fails immediately.
/// Individual invalid `SKILL.md` entries are skipped with structured diagnostics.
pub fn build_initial_prelude(
    definition: &PreludeDefinition,
    state: &PreludeRuntimeState,
    budget: &PreludeBudgetConfig,
) -> Result<InitialPrelude, PreludeError> {
    let (registry, mut diagnostics) = discover_skills_for_prelude(definition, state);
    let (agent_registry, agent_diags) = discover_agents_non_workspace_for_prelude(definition);
    diagnostics.extend(agent_diags);
    build_initial_prelude_with_registries(
        definition,
        state,
        budget,
        registry,
        agent_registry,
        &BTreeMap::new(),
        diagnostics,
    )
}

pub(crate) fn build_initial_prelude_with_registries(
    definition: &PreludeDefinition,
    state: &PreludeRuntimeState,
    budget: &PreludeBudgetConfig,
    registry: SkillRegistry,
    agent_registry: AgentRegistry,
    model_profiles: &BTreeMap<String, ModelProfile>,
    diagnostics: Vec<PreludeDiagnostic>,
) -> Result<InitialPrelude, PreludeError> {
    let static_blocks = build_static_blocks(definition);
    let static_bytes = blocks_text_bytes(&static_blocks);
    let effective_budget = effective_budget_bytes(budget);

    let skills: Vec<SkillEntry> = registry.iter().cloned().collect();
    let agents: Vec<AgentPreset> = if definition.agents_enabled {
        agent_registry.iter().cloned().collect()
    } else {
        Vec::new()
    };
    let profiles: Vec<ModelProfile> = if definition.agents_enabled {
        model_profiles.values().cloned().collect()
    } else {
        Vec::new()
    };

    let user_instructions = read_optional_agents_md_strict(
        definition.config_dir.as_deref(),
        DynamicSection::UserInstructions,
    )?;
    let workspace_instructions = read_optional_agents_md_strict(
        state.workspace_root.as_deref(),
        DynamicSection::WorkspaceInstructions,
    )?;
    let dynamic_custom = match &definition.dynamic_custom {
        Some(DynamicCustomSlot::Inline(text)) => Some(sanitize_instruction_text(
            text,
            DynamicSection::DynamicCustom.xml_tag(),
        )),
        Some(DynamicCustomSlot::File(path)) => read_explicit_dynamic_file_strict(path)?,
        None => None,
    };

    let env_body = render_env_body(state, definition.skills_enabled && !skills.is_empty());
    let draft = DynamicDraft {
        user_instructions,
        workspace_instructions,
        skills,
        agents,
        model_profiles: profiles,
        env: Some(env_body),
        dynamic_custom,
    };

    let (rendered, final_budget) = tighten_to_window(
        &draft,
        &static_blocks,
        static_bytes,
        effective_budget,
        budget,
    );

    let mut blocks = static_blocks;
    for sec in DynamicSection::ALL {
        if let Some(text) = rendered_section_text(&rendered, sec) {
            blocks.push(make_block(Role::User, sec.prefix_source(), text));
        }
    }

    Ok(InitialPrelude {
        blocks,
        registry,
        agent_registry,
        diagnostics,
        effective_budget_bytes: final_budget,
    })
}

/// Derives each [`DynamicSection`]'s latest effective canonical text from `existing_blocks`.
///
/// Returns `None` for sections that were never emitted or whose latest block is
/// a `removed="true"` tombstone.
pub fn effective_section_contents(
    existing_blocks: &[ContextBlock],
) -> BTreeMap<DynamicSection, Option<String>> {
    let mut map: BTreeMap<DynamicSection, Option<String>> = BTreeMap::new();
    for sec in DynamicSection::ALL {
        map.insert(sec, None);
    }

    for block in existing_blocks {
        let Some(source) = block.meta().source.as_deref() else {
            continue;
        };
        let Some(sec) = dynamic_section_from_prefix_source(source)
            .or_else(|| dynamic_section_from_update_source(source))
        else {
            continue;
        };
        let Some(text) = extract_text(block) else {
            continue;
        };
        map.insert(sec, canonicalize_section_block_text(sec, &text));
    }

    map
}

/// Reconstructs discovered subdirectory instruction paths from persisted context
/// blocks on session reopen so `evaluate_dynamic_updates` does not emit spurious
/// removal/re-injection blocks when those subdirectories still exist.
pub(crate) fn extract_discovered_instruction_dirs_from_context(
    blocks: &[ContextBlock],
    workspace_root: Option<&Path>,
) -> BTreeSet<PathBuf> {
    let effective = effective_section_contents(blocks);
    let Some(Some(ws_xml)) = effective.get(&DynamicSection::WorkspaceInstructions) else {
        return BTreeSet::new();
    };
    let canon_root = match workspace_root {
        Some(root) => match fs::canonicalize(root) {
            Ok(canon) => Some(canon),
            Err(_) => return BTreeSet::new(),
        },
        None => None,
    };

    let mut dirs = BTreeSet::new();
    for line in ws_xml.lines() {
        let Some(inner) = line
            .strip_prefix("<!-- ")
            .and_then(|rest| rest.strip_suffix(" -->"))
        else {
            continue;
        };
        let Some(rel_str) = inner
            .strip_suffix("/AGENTS.md")
            .or_else(|| inner.strip_suffix("/CLAUDE.md"))
        else {
            continue;
        };
        let Some(rel_dir) = validate_relative_instruction_dir(rel_str) else {
            continue;
        };
        if let Some(canon_root) = &canon_root
            && !subdir_instruction_exists_inside_root(canon_root, &rel_dir)
        {
            continue;
        }
        if !dirs.contains(&rel_dir) {
            if dirs.len() >= MAX_DISCOVERED_INSTRUCTION_DIRS {
                break;
            }
            dirs.insert(rel_dir);
        }
    }
    dirs
}

fn validate_relative_instruction_dir(rel_str: &str) -> Option<PathBuf> {
    if rel_str.is_empty()
        || rel_str.contains('\0')
        || rel_str.starts_with('/')
        || rel_str.ends_with('/')
        || rel_str.contains("//")
    {
        return None;
    }
    let rel_path = Path::new(rel_str);
    if rel_path.is_absolute() {
        return None;
    }
    let mut normalized = PathBuf::new();
    for comp in rel_path.components() {
        match comp {
            Component::Normal(part) if !part.is_empty() => normalized.push(part),
            _ => return None,
        }
    }
    (!normalized.as_os_str().is_empty()).then_some(normalized)
}

fn subdir_instruction_exists_inside_root(canon_root: &Path, rel_dir: &Path) -> bool {
    let candidate_dir = canon_root.join(rel_dir);
    let Ok(canon_dir) = fs::canonicalize(&candidate_dir) else {
        return false;
    };
    if !canon_dir.starts_with(canon_root) || canon_dir == canon_root {
        return false;
    }
    let Ok(Some((_, candidate_file))) = select_dir_instruction_candidate(&canon_dir) else {
        return false;
    };
    let Ok(canon_file) = fs::canonicalize(&candidate_file) else {
        return false;
    };
    canon_file.starts_with(canon_root) && fs::metadata(&canon_file).is_ok_and(|meta| meta.is_file())
}

/// Evaluates current dynamic prelude state in tolerant mode and emits incremental
/// `tars:prelude:update:*` `Role::User` blocks only for sections that changed,
/// were newly added, or were removed compared to `existing_blocks`.
pub fn evaluate_dynamic_updates(
    existing_blocks: &[ContextBlock],
    definition: &PreludeDefinition,
    state: &PreludeRuntimeState,
    budget: &PreludeBudgetConfig,
) -> DynamicUpdate {
    let (registry, mut diagnostics) = discover_skills_for_prelude(definition, state);
    let (agent_registry, agent_diags) = discover_agents_non_workspace_for_prelude(definition);
    diagnostics.extend(agent_diags);
    evaluate_dynamic_updates_with_registries(
        existing_blocks,
        definition,
        state,
        budget,
        registry,
        agent_registry,
        &BTreeMap::new(),
        diagnostics,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn evaluate_dynamic_updates_with_registries(
    existing_blocks: &[ContextBlock],
    definition: &PreludeDefinition,
    state: &PreludeRuntimeState,
    budget: &PreludeBudgetConfig,
    registry: SkillRegistry,
    agent_registry: AgentRegistry,
    model_profiles: &BTreeMap<String, ModelProfile>,
    mut diagnostics: Vec<PreludeDiagnostic>,
) -> DynamicUpdate {
    let previous = effective_section_contents(existing_blocks);
    let (static_blocks, static_bytes) = leading_static_blocks(existing_blocks, definition);
    let effective_budget = effective_budget_bytes(budget);

    let skills: Vec<SkillEntry> = registry.iter().cloned().collect();
    let agents: Vec<AgentPreset> = if definition.agents_enabled {
        agent_registry.iter().cloned().collect()
    } else {
        Vec::new()
    };
    let profiles: Vec<ModelProfile> = if definition.agents_enabled {
        model_profiles.values().cloned().collect()
    } else {
        Vec::new()
    };

    let mut keep_previous = [false; 6];

    let user_instructions = match read_optional_agents_md_tolerant(
        definition.config_dir.as_deref(),
        DynamicSection::UserInstructions,
        &mut diagnostics,
    ) {
        Ok(val) => val,
        Err(()) => {
            keep_previous[section_index(DynamicSection::UserInstructions)] = true;
            previous
                .get(&DynamicSection::UserInstructions)
                .and_then(|v| v.as_deref())
                .and_then(|t| strip_outer_tag(DynamicSection::UserInstructions, t))
        }
    };

    let workspace_instructions = match read_optional_agents_md_tolerant(
        state.workspace_root.as_deref(),
        DynamicSection::WorkspaceInstructions,
        &mut diagnostics,
    ) {
        Ok(root_opt) => merge_subdir_workspace_instructions(
            state.workspace_root.as_deref(),
            root_opt,
            &state.discovered_instruction_dirs,
            &mut diagnostics,
        ),
        Err(()) => {
            keep_previous[section_index(DynamicSection::WorkspaceInstructions)] = true;
            previous
                .get(&DynamicSection::WorkspaceInstructions)
                .and_then(|v| v.as_deref())
                .and_then(|t| strip_outer_tag(DynamicSection::WorkspaceInstructions, t))
        }
    };

    let dynamic_custom = match &definition.dynamic_custom {
        Some(DynamicCustomSlot::Inline(text)) => Some(sanitize_instruction_text(
            text,
            DynamicSection::DynamicCustom.xml_tag(),
        )),
        Some(DynamicCustomSlot::File(path)) => match read_explicit_dynamic_file_tolerant(
            path,
            DynamicSection::DynamicCustom,
            &mut diagnostics,
        ) {
            Ok(val) => val,
            Err(()) => {
                keep_previous[section_index(DynamicSection::DynamicCustom)] = true;
                previous
                    .get(&DynamicSection::DynamicCustom)
                    .and_then(|v| v.as_deref())
                    .and_then(|t| strip_outer_tag(DynamicSection::DynamicCustom, t))
            }
        },
        None => None,
    };

    let env_body = render_env_body(state, definition.skills_enabled && !skills.is_empty());
    let draft = DynamicDraft {
        user_instructions,
        workspace_instructions,
        skills,
        agents,
        model_profiles: profiles,
        env: Some(env_body),
        dynamic_custom,
    };

    let (rendered, _) = tighten_to_window(
        &draft,
        &static_blocks,
        static_bytes,
        effective_budget,
        budget,
    );

    let mut update_blocks = Vec::new();
    let mut skills_changed = false;
    let mut agents_changed = false;

    for sec in DynamicSection::ALL {
        if keep_previous[section_index(sec)] {
            continue;
        }
        let prev = previous.get(&sec).and_then(|v| v.as_deref());
        let curr = rendered_section_text(&rendered, sec);
        match (prev, curr) {
            (None, None) => {}
            (Some(p), Some(c)) if p == c => {}
            (Some(_), None) => {
                if sec == DynamicSection::Skills {
                    skills_changed = true;
                } else if sec == DynamicSection::Agents {
                    agents_changed = true;
                }
                update_blocks.push(make_block(
                    Role::User,
                    sec.update_source(),
                    removal_marker(sec),
                ));
            }
            (_, Some(c)) => {
                if sec == DynamicSection::Skills {
                    skills_changed = true;
                } else if sec == DynamicSection::Agents {
                    agents_changed = true;
                }
                update_blocks.push(make_block(
                    Role::User,
                    sec.update_source(),
                    mark_updated_tag(sec, &c),
                ));
            }
        }
    }

    DynamicUpdate {
        blocks: update_blocks,
        registry,
        agent_registry,
        diagnostics,
        skills_changed,
        agents_changed,
    }
}

/// Folds the dynamic prelude prefix plus all `tars:prelude:update:*` blocks in
/// `blocks[..k]` into canonical `tars:prelude:*` `Role::User` prefix blocks in
/// [`DynamicSection::ALL`] order, re-applying the unified budget and window
/// tightening against the leading static `Role::System` blocks and `budget`.
pub(crate) fn fold_dynamic_prefix(
    blocks: &[ContextBlock],
    k: usize,
    budget: &PreludeBudgetConfig,
) -> Vec<ContextBlock> {
    let effective = effective_section_contents(&blocks[..k]);
    let mut static_blocks = Vec::new();
    for block in blocks {
        if matches!(
            block.content(),
            BlockContent::Message {
                role: Role::System,
                ..
            }
        ) {
            static_blocks.push(block.clone());
        } else if !matches!(block.content(), BlockContent::ToolChange(_)) {
            break;
        }
    }
    let static_bytes = blocks_text_bytes(&static_blocks);
    let initial_budget = effective_budget_bytes(budget);

    let raw_user = effective
        .get(&DynamicSection::UserInstructions)
        .and_then(|v| v.as_deref())
        .and_then(|t| strip_outer_tag(DynamicSection::UserInstructions, t));
    let raw_ws = effective
        .get(&DynamicSection::WorkspaceInstructions)
        .and_then(|v| v.as_deref())
        .and_then(|t| strip_outer_tag(DynamicSection::WorkspaceInstructions, t));
    let raw_dyn = effective
        .get(&DynamicSection::DynamicCustom)
        .and_then(|v| v.as_deref())
        .and_then(|t| strip_outer_tag(DynamicSection::DynamicCustom, t));
    let raw_env = effective
        .get(&DynamicSection::Env)
        .and_then(|v| v.as_deref())
        .and_then(|t| strip_outer_tag(DynamicSection::Env, t));
    let skills_xml = effective
        .get(&DynamicSection::Skills)
        .and_then(|v| v.as_deref());
    let agents_xml = effective
        .get(&DynamicSection::Agents)
        .and_then(|v| v.as_deref());

    let make_rendered = || RenderedSections {
        user_instructions: effective
            .get(&DynamicSection::UserInstructions)
            .cloned()
            .flatten(),
        workspace_instructions: effective
            .get(&DynamicSection::WorkspaceInstructions)
            .cloned()
            .flatten(),
        skills: effective.get(&DynamicSection::Skills).cloned().flatten(),
        agents: effective.get(&DynamicSection::Agents).cloned().flatten(),
        env: effective.get(&DynamicSection::Env).cloned().flatten(),
        dynamic_custom: effective
            .get(&DynamicSection::DynamicCustom)
            .cloned()
            .flatten(),
    };

    let raw = FoldedRawSections {
        user_instructions: raw_user.as_deref(),
        workspace_instructions: raw_ws.as_deref(),
        dynamic_custom: raw_dyn.as_deref(),
        env: raw_env.as_deref(),
        skills_xml,
        agents_xml,
    };
    let (rendered, _) = tighten_loop(&static_blocks, initial_budget, budget, |target_budget| {
        apply_budget_folded(make_rendered(), &raw, static_bytes, target_budget)
    });

    let mut out = Vec::new();
    for sec in DynamicSection::ALL {
        if let Some(text) = rendered_section_text(&rendered, sec) {
            out.push(make_block(Role::User, sec.prefix_source(), text));
        }
    }
    out
}

fn section_index(sec: DynamicSection) -> usize {
    match sec {
        DynamicSection::UserInstructions => 0,
        DynamicSection::WorkspaceInstructions => 1,
        DynamicSection::Skills => 2,
        DynamicSection::Agents => 3,
        DynamicSection::Env => 4,
        DynamicSection::DynamicCustom => 5,
    }
}

fn build_static_blocks(definition: &PreludeDefinition) -> Vec<ContextBlock> {
    let mut blocks = vec![make_block(
        Role::System,
        PRELUDE_BASE_SOURCE,
        BASE_HOST_CONTRACT.to_owned(),
    )];
    if let Some(custom) = &definition.static_custom
        && !custom.is_empty()
    {
        blocks.push(make_block(
            Role::System,
            PRELUDE_STATIC_CUSTOM_SOURCE,
            custom.0.clone(),
        ));
    }
    blocks
}

fn leading_static_blocks(
    existing_blocks: &[ContextBlock],
    definition: &PreludeDefinition,
) -> (Vec<ContextBlock>, usize) {
    let mut static_blocks = Vec::new();
    for block in existing_blocks {
        let is_sys = matches!(
            block.content(),
            BlockContent::Message {
                role: Role::System,
                ..
            }
        );
        if is_sys {
            static_blocks.push(block.clone());
        } else if !matches!(block.content(), BlockContent::ToolChange(_)) {
            break;
        }
    }
    if static_blocks.is_empty() {
        static_blocks = build_static_blocks(definition);
    }
    let bytes = blocks_text_bytes(&static_blocks);
    (static_blocks, bytes)
}

fn blocks_text_bytes(blocks: &[ContextBlock]) -> usize {
    blocks
        .iter()
        .filter_map(extract_text)
        .map(|s| s.len())
        .sum()
}

fn tighten_to_window(
    draft: &DynamicDraft,
    static_blocks: &[ContextBlock],
    static_bytes: usize,
    initial_budget: usize,
    budget_config: &PreludeBudgetConfig,
) -> (RenderedSections, usize) {
    tighten_loop(
        static_blocks,
        initial_budget,
        budget_config,
        |target_budget| apply_budget(draft, static_bytes, target_budget),
    )
}

fn tighten_loop(
    static_blocks: &[ContextBlock],
    initial_budget: usize,
    budget_config: &PreludeBudgetConfig,
    render_with_budget: impl Fn(usize) -> RenderedSections,
) -> (RenderedSections, usize) {
    let mut current_budget = initial_budget;
    let mut rendered = render_with_budget(current_budget);

    let Some(window) = budget_config.context_window else {
        return (rendered, current_budget);
    };

    let trigger_line =
        u64::try_from(u128::from(window) * u128::from(budget_config.compact_threshold) / 100)
            .unwrap_or(u64::MAX);
    let half_line_tokens = trigger_line / 2;

    for _ in 0..4 {
        let mut candidate_blocks = static_blocks.to_vec();
        for sec in DynamicSection::ALL {
            if let Some(text) = rendered_section_text(&rendered, sec) {
                candidate_blocks.push(make_block(Role::User, sec.prefix_source(), text));
            }
        }
        let serialized_bytes: u64 = candidate_blocks
            .iter()
            .map(|b| {
                serde_json::to_vec(b)
                    .map(|v| u64::try_from(v.len()).unwrap_or(u64::MAX))
                    .unwrap_or(u64::MAX)
            })
            .sum();
        let total_tokens = serialized_bytes
            .div_ceil(3)
            .saturating_add(budget_config.folded_tool_declaration_estimate);
        if total_tokens <= half_line_tokens {
            break;
        }
        let excess_tokens = total_tokens - half_line_tokens;
        let step_down = usize::try_from(excess_tokens.saturating_mul(3).saturating_add(64))
            .unwrap_or(usize::MAX);
        let next_budget = current_budget.saturating_sub(step_down);
        if next_budget == current_budget {
            break;
        }
        current_budget = next_budget;
        rendered = render_with_budget(current_budget);
    }

    (rendered, current_budget)
}

pub(crate) fn discover_skills_for_prelude(
    definition: &PreludeDefinition,
    state: &PreludeRuntimeState,
) -> (SkillRegistry, Vec<PreludeDiagnostic>) {
    if !definition.skills_enabled {
        return (SkillRegistry::new(), Vec::new());
    }
    let discovery = SkillDiscovery::discover(
        &definition.skill_dirs,
        state.workspace_root.as_deref(),
        definition.include_workspace_skills,
    );
    let diagnostics = discovery
        .diagnostics
        .into_iter()
        .map(PreludeDiagnostic::from)
        .collect();
    (discovery.registry, diagnostics)
}

pub(crate) fn discover_agents_non_workspace_for_prelude(
    definition: &PreludeDefinition,
) -> (AgentRegistry, Vec<PreludeDiagnostic>) {
    if !definition.agents_enabled {
        return (AgentRegistry::new(), Vec::new());
    }
    let discovery = AgentDiscovery::discover_non_workspace(
        definition.config_dir.as_deref(),
        &definition.agent_dirs,
    );
    let diagnostics = discovery
        .diagnostics
        .into_iter()
        .map(PreludeDiagnostic::from)
        .collect();
    (discovery.registry, diagnostics)
}

enum InstructionReadOutcome {
    Found(String),
    NotFound,
    Failed {
        path: PathBuf,
        failure: FileReadFailure,
    },
}

fn read_dir_instructions(dir: &Path, section: DynamicSection) -> InstructionReadOutcome {
    let primary_path = dir.join("AGENTS.md");
    match read_text_file(&primary_path) {
        Ok(text) => {
            if text.trim().is_empty() {
                InstructionReadOutcome::NotFound
            } else {
                InstructionReadOutcome::Found(sanitize_instruction_text(&text, section.xml_tag()))
            }
        }
        Err(FileReadFailure::NotFound) => {
            if section != DynamicSection::WorkspaceInstructions {
                return InstructionReadOutcome::NotFound;
            }
            let fallback_path = dir.join("CLAUDE.md");
            match read_text_file(&fallback_path) {
                Ok(text) => {
                    if text.trim().is_empty() {
                        InstructionReadOutcome::NotFound
                    } else {
                        InstructionReadOutcome::Found(sanitize_instruction_text(
                            &text,
                            section.xml_tag(),
                        ))
                    }
                }
                Err(FileReadFailure::NotFound) => InstructionReadOutcome::NotFound,
                Err(failure) => InstructionReadOutcome::Failed {
                    path: fallback_path,
                    failure,
                },
            }
        }
        Err(failure) => InstructionReadOutcome::Failed {
            path: primary_path,
            failure,
        },
    }
}

fn read_optional_agents_md_strict(
    dir: Option<&Path>,
    section: DynamicSection,
) -> Result<Option<String>, PreludeError> {
    let Some(dir) = dir else {
        return Ok(None);
    };
    match read_dir_instructions(dir, section) {
        InstructionReadOutcome::Found(sanitized_text) => Ok(Some(sanitized_text)),
        InstructionReadOutcome::NotFound => Ok(None),
        InstructionReadOutcome::Failed { path, failure } => Err(failure.into_error(path)),
    }
}

fn read_explicit_dynamic_file_strict(path: &Path) -> Result<Option<String>, PreludeError> {
    match read_text_file(path) {
        Ok(text) => {
            if text.trim().is_empty() {
                Ok(None)
            } else {
                Ok(Some(sanitize_instruction_text(
                    &text,
                    DynamicSection::DynamicCustom.xml_tag(),
                )))
            }
        }
        Err(err) => Err(err.into_error(path.to_owned())),
    }
}
enum FileReadFailure {
    NotFound,
    Io(io::ErrorKind),
    NotAFile,
    TooLarge,
    InvalidUtf8,
}

impl FileReadFailure {
    fn into_error(self, path: std::path::PathBuf) -> PreludeError {
        match self {
            Self::NotFound => PreludeError::Io {
                path,
                kind: io::ErrorKind::NotFound,
            },
            Self::Io(kind) => PreludeError::Io { path, kind },
            Self::NotAFile => PreludeError::NotAFile { path },
            Self::TooLarge => PreludeError::TooLarge {
                path,
                limit: MAX_PRELUDE_FILE_BYTES,
            },
            Self::InvalidUtf8 => PreludeError::InvalidUtf8 { path },
        }
    }

    fn into_diagnostic(
        self,
        section: DynamicSection,
        path: std::path::PathBuf,
    ) -> PreludeDiagnostic {
        match self {
            Self::NotFound => PreludeDiagnostic {
                section: Some(section),
                path,
                kind: PreludeDiagnosticKind::IoError,
                message: "file not found".into(),
            },
            Self::Io(kind) => PreludeDiagnostic {
                section: Some(section),
                path,
                kind: PreludeDiagnosticKind::IoError,
                message: format!("I/O error reading prelude file: {kind:?}"),
            },
            Self::NotAFile => PreludeDiagnostic {
                section: Some(section),
                path,
                kind: PreludeDiagnosticKind::NotAFile,
                message: "prelude path is not a regular file".into(),
            },
            Self::TooLarge => PreludeDiagnostic {
                section: Some(section),
                path,
                kind: PreludeDiagnosticKind::TooLarge,
                message: format!("prelude file exceeds {MAX_PRELUDE_FILE_BYTES} bytes"),
            },
            Self::InvalidUtf8 => PreludeDiagnostic {
                section: Some(section),
                path,
                kind: PreludeDiagnosticKind::InvalidUtf8,
                message: "prelude file is not valid UTF-8".into(),
            },
        }
    }
}

fn read_text_file(path: &Path) -> Result<String, FileReadFailure> {
    let meta = match fs::metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(FileReadFailure::NotFound);
        }
        Err(error) => return Err(FileReadFailure::Io(error.kind())),
    };
    if !meta.is_file() {
        return Err(FileReadFailure::NotAFile);
    }
    let file = File::open(path).map_err(|e| FileReadFailure::Io(e.kind()))?;
    let mut bytes = Vec::new();
    file.take(MAX_PRELUDE_FILE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| FileReadFailure::Io(e.kind()))?;
    if bytes.len() > MAX_PRELUDE_FILE_BYTES {
        return Err(FileReadFailure::TooLarge);
    }
    String::from_utf8(bytes).map_err(|_| FileReadFailure::InvalidUtf8)
}

fn read_optional_agents_md_tolerant(
    dir: Option<&Path>,
    section: DynamicSection,
    diagnostics: &mut Vec<PreludeDiagnostic>,
) -> Result<Option<String>, ()> {
    let Some(dir) = dir else {
        return Ok(None);
    };
    match read_dir_instructions(dir, section) {
        InstructionReadOutcome::Found(sanitized_text) => Ok(Some(sanitized_text)),
        InstructionReadOutcome::NotFound => Ok(None),
        InstructionReadOutcome::Failed { path, failure } => {
            diagnostics.push(failure.into_diagnostic(section, path));
            Err(())
        }
    }
}

fn merge_subdir_workspace_instructions(
    workspace_root: Option<&Path>,
    root_opt: Option<String>,
    discovered_dirs: &BTreeSet<PathBuf>,
    diagnostics: &mut Vec<PreludeDiagnostic>,
) -> Option<String> {
    if discovered_dirs.is_empty() {
        return root_opt;
    }
    let Some(root) = workspace_root else {
        return root_opt;
    };
    let Ok(canon_root) = fs::canonicalize(root) else {
        return root_opt;
    };

    let mut segments = Vec::new();
    if let Some(root_text) = root_opt {
        segments.push(root_text);
    }
    for rel_dir in discovered_dirs.iter().take(MAX_DISCOVERED_INSTRUCTION_DIRS) {
        if rel_dir.as_os_str().is_empty() {
            continue;
        }
        if let Some((file_name, sanitized_text)) =
            read_subdir_instructions_tolerant(&canon_root, rel_dir, diagnostics)
        {
            let rel_display = escape_untrusted_text(&rel_dir.to_string_lossy()).replace('\\', "/");
            let header = sanitize_instruction_text(
                &format!("<!-- {rel_display}/{file_name} -->"),
                DynamicSection::WorkspaceInstructions.xml_tag(),
            );
            segments.push(format!("{header}\n{sanitized_text}"));
        }
    }
    if segments.is_empty() {
        None
    } else {
        Some(segments.join("\n\n"))
    }
}

fn read_subdir_instructions_tolerant(
    canon_root: &Path,
    rel_dir: &Path,
    diagnostics: &mut Vec<PreludeDiagnostic>,
) -> Option<(&'static str, String)> {
    let candidate_dir = canon_root.join(rel_dir);
    let canon_dir = match fs::canonicalize(&candidate_dir) {
        Ok(path) => path,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return None,
        Err(error) => {
            diagnostics.push(
                FileReadFailure::Io(error.kind())
                    .into_diagnostic(DynamicSection::WorkspaceInstructions, candidate_dir),
            );
            return None;
        }
    };
    if !canon_dir.starts_with(canon_root) || canon_dir == canon_root {
        diagnostics.push(PreludeDiagnostic {
            section: Some(DynamicSection::WorkspaceInstructions),
            path: candidate_dir,
            kind: PreludeDiagnosticKind::IoError,
            message: "subdirectory instruction path resolves outside workspace root".into(),
        });
        return None;
    }

    let (file_name, candidate_file) = match select_dir_instruction_candidate(&canon_dir) {
        Ok(Some(chosen)) => chosen,
        Ok(None) => return None,
        Err((path, failure)) => {
            diagnostics.push(failure.into_diagnostic(DynamicSection::WorkspaceInstructions, path));
            return None;
        }
    };
    let canon_file = match fs::canonicalize(&candidate_file) {
        Ok(path) => path,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return None,
        Err(error) => {
            diagnostics.push(
                FileReadFailure::Io(error.kind())
                    .into_diagnostic(DynamicSection::WorkspaceInstructions, candidate_file),
            );
            return None;
        }
    };
    if !canon_file.starts_with(canon_root) {
        diagnostics.push(PreludeDiagnostic {
            section: Some(DynamicSection::WorkspaceInstructions),
            path: candidate_file,
            kind: PreludeDiagnosticKind::IoError,
            message: "subdirectory instruction file resolves outside workspace root".into(),
        });
        return None;
    }

    match read_text_file(&canon_file) {
        Ok(text) => {
            if text.trim().is_empty() {
                None
            } else {
                Some((
                    file_name,
                    sanitize_instruction_text(
                        &text,
                        DynamicSection::WorkspaceInstructions.xml_tag(),
                    ),
                ))
            }
        }
        Err(FileReadFailure::NotFound) => None,
        Err(failure) => {
            diagnostics.push(
                failure.into_diagnostic(DynamicSection::WorkspaceInstructions, candidate_file),
            );
            None
        }
    }
}

/// Safely read a subdirectory's `AGENTS.md` (or fallback `CLAUDE.md`) strictly
/// inside `workspace_root`, reusing the prelude's canonicalization, symlink
/// escape rejection, and bounded UTF-8 file read.
///
/// Returns `Some((file_name, raw_text))` when a non-empty regular UTF-8 file
/// exists inside `workspace_root`, or `None` when absent, unreadable, invalid
/// UTF-8, oversized, or escaping `workspace_root`.
pub(crate) fn read_subdir_instruction_file_raw(
    workspace_root: &Path,
    rel_dir: &Path,
) -> Option<(&'static str, String)> {
    if rel_dir.as_os_str().is_empty() {
        return None;
    }
    let canon_root = fs::canonicalize(workspace_root).ok()?;
    let candidate_dir = canon_root.join(rel_dir);
    let canon_dir = fs::canonicalize(&candidate_dir).ok()?;
    if !canon_dir.starts_with(&canon_root) || canon_dir == canon_root {
        return None;
    }
    let (file_name, candidate_file) = select_dir_instruction_candidate(&canon_dir).ok()??;
    let canon_file = fs::canonicalize(&candidate_file).ok()?;
    if !canon_file.starts_with(&canon_root) {
        return None;
    }
    let text = read_text_file(&canon_file).ok()?;
    if text.trim().is_empty() {
        None
    } else {
        Some((file_name, text))
    }
}

fn select_dir_instruction_candidate(
    canon_dir: &Path,
) -> Result<Option<(&'static str, PathBuf)>, (PathBuf, FileReadFailure)> {
    let primary = canon_dir.join("AGENTS.md");
    match fs::symlink_metadata(&primary) {
        Ok(_) => Ok(Some(("AGENTS.md", primary))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let fallback = canon_dir.join("CLAUDE.md");
            match fs::symlink_metadata(&fallback) {
                Ok(_) => Ok(Some(("CLAUDE.md", fallback))),
                Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(err) => Err((fallback, FileReadFailure::Io(err.kind()))),
            }
        }
        Err(error) => Err((primary, FileReadFailure::Io(error.kind()))),
    }
}

fn read_explicit_dynamic_file_tolerant(
    path: &Path,
    section: DynamicSection,
    diagnostics: &mut Vec<PreludeDiagnostic>,
) -> Result<Option<String>, ()> {
    match read_text_file(path) {
        Ok(text) => {
            if text.trim().is_empty() {
                Ok(None)
            } else {
                Ok(Some(sanitize_instruction_text(&text, section.xml_tag())))
            }
        }
        // Runtime deletion of dynamic_context_file produces a removal block (`None`).
        Err(FileReadFailure::NotFound) => Ok(None),
        Err(err) => {
            diagnostics.push(err.into_diagnostic(section, path.to_owned()));
            Err(())
        }
    }
}

fn sanitize_instruction_text(raw: &str, outer_tag: &str) -> String {
    let escaped = escape_untrusted_text(raw);
    let closing = format!("</{outer_tag}");
    neutralize_case_insensitive_closing_tag(&escaped, &closing)
}

fn neutralize_case_insensitive_closing_tag(input: &str, needle_lower: &str) -> String {
    let lower = input.to_ascii_lowercase();
    if !lower.contains(needle_lower) {
        return input.to_owned();
    }
    let mut out = String::with_capacity(input.len() + 8);
    let mut pos = 0usize;
    while let Some(rel) = lower[pos..].find(needle_lower) {
        let abs = pos + rel;
        // `abs` is safe on UTF-8 boundary because `needle_lower` is ASCII,
        // wait: `.to_ascii_lowercase()` preserves byte length!
        out.push_str(&input[pos..abs]);
        out.push_str("&lt;");
        out.push_str(&input[abs + 1..abs + needle_lower.len()]);
        pos = abs + needle_lower.len();
    }
    out.push_str(&input[pos..]);
    out
}

fn render_env_body(state: &PreludeRuntimeState, skills_active: bool) -> String {
    let mut caps = state.capabilities.clone();
    if skills_active {
        caps.insert(CapabilityCategory::Skills);
    } else {
        caps.remove(&CapabilityCategory::Skills);
    }
    let caps_text = if caps.is_empty() {
        "(none)".to_owned()
    } else {
        caps.iter()
            .map(|c| c.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut ws_escaped = String::new();
    match &state.workspace_root {
        Some(root) => push_xml_escaped(&mut ws_escaped, &root.to_string_lossy()),
        None => ws_escaped.push_str("(none)"),
    }
    let mut platform_escaped = String::new();
    push_xml_escaped(&mut platform_escaped, &state.platform);
    format!(
        "platform: {platform_escaped}\nworkspace_root: {ws_escaped}\npermission_mode: {}\ncapabilities: {caps_text}",
        state.permission_mode.as_str()
    )
}

fn rendered_section_text(rendered: &RenderedSections, sec: DynamicSection) -> Option<String> {
    match sec {
        DynamicSection::UserInstructions => rendered.user_instructions.clone(),
        DynamicSection::WorkspaceInstructions => rendered.workspace_instructions.clone(),
        DynamicSection::Skills => rendered.skills.clone(),
        DynamicSection::Agents => rendered.agents.clone(),
        DynamicSection::Env => rendered.env.clone(),
        DynamicSection::DynamicCustom => rendered.dynamic_custom.clone(),
    }
}

fn removal_marker(sec: DynamicSection) -> String {
    format!("<{} removed=\"true\" />", sec.xml_tag())
}

fn mark_updated_tag(sec: DynamicSection, canonical_xml: &str) -> String {
    let open_prefix = format!("<{}", sec.xml_tag());
    if let Some(rest) = canonical_xml.strip_prefix(&open_prefix) {
        format!("{open_prefix} updated=\"true\"{rest}")
    } else {
        canonical_xml.to_owned()
    }
}

fn canonicalize_section_block_text(sec: DynamicSection, text: &str) -> Option<String> {
    if text == removal_marker(sec) {
        return None;
    }
    let updated_with_space = format!("<{} updated=\"true\" ", sec.xml_tag());
    let updated_with_close = format!("<{} updated=\"true\">", sec.xml_tag());
    if let Some(rest) = text.strip_prefix(&updated_with_space) {
        Some(format!("<{} {rest}", sec.xml_tag()))
    } else if let Some(rest) = text.strip_prefix(&updated_with_close) {
        Some(format!("<{}>{rest}", sec.xml_tag()))
    } else {
        Some(text.to_owned())
    }
}

fn strip_outer_tag(sec: DynamicSection, canonical_xml: &str) -> Option<String> {
    let open = format!("<{}>\n", sec.xml_tag());
    let close = format!("\n</{}>", sec.xml_tag());
    canonical_xml
        .strip_prefix(&open)
        .and_then(|s| s.strip_suffix(&close))
        .map(str::to_owned)
}

fn extract_text(block: &ContextBlock) -> Option<String> {
    let BlockContent::Message { parts, .. } = block.content() else {
        return None;
    };
    let mut out = String::new();
    for part in parts {
        if let ContentPart::Text(text) = part {
            out.push_str(&text.0);
        }
    }
    Some(out)
}

fn make_block(role: Role, source: &str, text: String) -> ContextBlock {
    ContextBlock::new(
        BlockId::new(uuid::Uuid::now_v7()),
        BlockContent::text(role, text),
        BlockMeta::from_source(source),
    )
}

/// Post-execution processor discovering `AGENTS.md` / `CLAUDE.md` in ancestor
/// subdirectories touched by successful `read_file`, `write_file`, or `edit_file` calls.
pub(crate) struct SubdirInstructionsProcessor {
    canon_workspace_root: PathBuf,
    discovered_dirs: Arc<Mutex<BTreeSet<PathBuf>>>,
}

impl SubdirInstructionsProcessor {
    /// Construct a processor bound to `workspace_root` and the session's shared set.
    ///
    /// Returns `None` if `workspace_root` cannot be canonicalized.
    pub(crate) fn new(
        workspace_root: &Path,
        discovered_dirs: Arc<Mutex<BTreeSet<PathBuf>>>,
    ) -> Option<Self> {
        let canon_workspace_root = fs::canonicalize(workspace_root).ok()?;
        Some(Self {
            canon_workspace_root,
            discovered_dirs,
        })
    }

    fn inspect_tool_path(&self, raw_path: &str) {
        let trimmed = raw_path.trim();
        if trimmed.is_empty() || trimmed.contains('\0') {
            return;
        }
        let candidate_path = {
            let p = Path::new(trimmed);
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                self.canon_workspace_root.join(p)
            }
        };
        let Ok(canon_target) = fs::canonicalize(&candidate_path) else {
            return;
        };
        if !canon_target.starts_with(&self.canon_workspace_root) {
            return;
        }
        let Some(target_parent) = canon_target.parent() else {
            return;
        };
        if !target_parent.starts_with(&self.canon_workspace_root) {
            return;
        }
        let Ok(rel_parent) = target_parent.strip_prefix(&self.canon_workspace_root) else {
            return;
        };
        if rel_parent.as_os_str().is_empty() {
            return;
        }

        let mut acc = PathBuf::new();
        for comp in rel_parent.components() {
            let Component::Normal(part) = comp else {
                continue;
            };
            acc.push(part);
            let dir_path = self.canon_workspace_root.join(&acc);
            let Ok(canon_dir) = fs::canonicalize(&dir_path) else {
                continue;
            };
            if !canon_dir.starts_with(&self.canon_workspace_root)
                || canon_dir == self.canon_workspace_root
            {
                continue;
            }
            let Ok(Some((_, candidate_file))) = select_dir_instruction_candidate(&canon_dir) else {
                continue;
            };
            let Ok(canon_file) = fs::canonicalize(&candidate_file) else {
                continue;
            };
            if !canon_file.starts_with(&self.canon_workspace_root)
                || !fs::metadata(&canon_file).is_ok_and(|meta| meta.is_file())
            {
                continue;
            }
            let Ok(canon_rel_dir) = canon_dir.strip_prefix(&self.canon_workspace_root) else {
                continue;
            };
            if canon_rel_dir.as_os_str().is_empty() {
                continue;
            }
            let mut set = self
                .discovered_dirs
                .lock()
                .expect("discovered instruction dirs lock");
            if !set.contains(canon_rel_dir) && set.len() < MAX_DISCOVERED_INSTRUCTION_DIRS {
                set.insert(canon_rel_dir.to_path_buf());
            }
        }
    }
}

#[async_trait]
impl ToolBatchProcessor for SubdirInstructionsProcessor {
    async fn process(
        &self,
        batch: &mut ToolBatch,
        _ctx: &ProcessorContext<'_>,
    ) -> Result<(), ProcessorError> {
        for entry in batch.results() {
            let Some((_, payload)) = entry.result() else {
                continue;
            };
            if payload.status != ToolResultStatus::Succeeded {
                continue;
            }
            let tool_name = entry.call().input.tool_name.as_str();
            if !matches!(tool_name, "read_file" | "write_file" | "edit_file") {
                continue;
            }
            if let Some(raw_path) = entry
                .call()
                .input
                .arguments
                .get("path")
                .and_then(serde_json::Value::as_str)
            {
                self.inspect_tool_path(raw_path);
            }
        }
        Ok(())
    }
}

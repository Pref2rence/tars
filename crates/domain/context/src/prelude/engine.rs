use super::budget::{
    DynamicDraft, FoldedRawSections, RenderedSections, apply_budget, apply_budget_folded,
    effective_budget_bytes,
};
use super::contract::{
    DynamicSection, dynamic_section_from_prefix_source, dynamic_section_from_update_source,
};
use super::instructions::{
    merge_subdir_workspace_instructions, read_explicit_dynamic_file_strict,
    read_explicit_dynamic_file_tolerant, read_optional_agents_md_strict,
    read_optional_agents_md_tolerant, subdir_instruction_exists_inside_root,
    validate_relative_instruction_dir,
};
use super::sections::{
    blocks_text_bytes, build_static_blocks, canonicalize_section_block_text, extract_text,
    leading_static_blocks, make_block, mark_updated_tag, removal_marker, render_env_body,
    rendered_section_text, sanitize_instruction_text, section_index, strip_outer_tag,
};
use super::types::{
    DynamicCustomSlot, DynamicUpdate, InitialPrelude, MAX_DISCOVERED_INSTRUCTION_DIRS,
    PreludeBudgetConfig, PreludeDefinition, PreludeDiagnostic, PreludeError, PreludeRuntimeState,
};
use causa::kernel::{BlockContent, ContextBlock, Role};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use tars_catalog::agents::{AgentDiscovery, AgentPreset, AgentRegistry, ModelProfile};
use tars_catalog::skills::{SkillDiscovery, SkillEntry, SkillRegistry};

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

/// Build the initial prelude from pre-discovered skill, agent, and model-profile registries.
pub fn build_initial_prelude_with_registries(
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
/// Extract workspace-relative subdirectory instruction paths present in active `Context` blocks.
pub fn extract_discovered_instruction_dirs_from_context(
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
/// Evaluate incremental dynamic prelude updates using pre-discovered registries.
pub fn evaluate_dynamic_updates_with_registries(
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
/// Fold an initial prelude's oversized dynamic prefix within configured retention bounds.
pub fn fold_dynamic_prefix(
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

/// Discover non-workspace and workspace skills configured in `definition`.
pub fn discover_skills_for_prelude(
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
    (
        discovery
            .registry
            .with_disabled(&definition.disabled_skills),
        diagnostics,
    )
}

/// Discover non-workspace agent presets configured in `definition`.
pub fn discover_agents_non_workspace_for_prelude(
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

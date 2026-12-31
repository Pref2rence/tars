use super::*;
use causa::kernel::{BlockContent, ContentPart, ContextBlock, Role};
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use tars_kernel::policy::PermissionMode;

fn block_text(block: &ContextBlock) -> &str {
    match block.content() {
        BlockContent::Message { parts, .. } => match &parts[0] {
            ContentPart::Text(t) => &t.0,
            _ => panic!("expected text part"),
        },
        _ => panic!("expected message block"),
    }
}

fn block_role(block: &ContextBlock) -> Role {
    match block.content() {
        BlockContent::Message { role, .. } => *role,
        _ => panic!("expected message block"),
    }
}

fn write_skill(root: &Path, name: &str, desc: &str) {
    let dir = root.join(name);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: {desc}\n---\n# {name}\n"),
    )
    .unwrap();
}

#[test]
fn base_contract_and_source_predicates_match_spec() {
    assert!(
        (1500..=2500).contains(&BASE_HOST_CONTRACT.len()),
        "BASE_HOST_CONTRACT length {} outside 1.5..2.5 KiB",
        BASE_HOST_CONTRACT.len()
    );
    assert!(!BASE_HOST_CONTRACT.contains("current_permission_mode"));
    assert!(!BASE_HOST_CONTRACT.contains("read-only mode active"));

    assert!(is_prelude_prefix_source(PRELUDE_BASE_SOURCE));
    assert!(is_prelude_prefix_source(PRELUDE_STATIC_CUSTOM_SOURCE));
    assert!(!is_prelude_update_source(PRELUDE_BASE_SOURCE));
    assert!(is_any_prelude_source(PRELUDE_BASE_SOURCE));

    for sec in DynamicSection::ALL {
        assert!(is_prelude_prefix_source(sec.prefix_source()));
        assert!(!is_prelude_update_source(sec.prefix_source()));
        assert!(is_prelude_update_source(sec.update_source()));
        assert!(!is_prelude_prefix_source(sec.update_source()));
        assert!(is_any_prelude_source(sec.prefix_source()));
        assert!(is_any_prelude_source(sec.update_source()));
        assert_eq!(
            dynamic_section_from_prefix_source(sec.prefix_source()),
            Some(sec)
        );
        assert_eq!(
            dynamic_section_from_update_source(sec.update_source()),
            Some(sec)
        );
    }

    assert!(!is_any_prelude_source("tars:compaction"));
    assert!(!is_any_prelude_source("user"));
    assert!(!is_prelude_prefix_source("tars:prelude:unknown"));
    assert!(!is_prelude_update_source("tars:prelude:update:unknown"));
}

#[test]
fn initial_prelude_orders_static_then_dynamic_omits_empty_and_is_deterministic() {
    let temp = tempfile::tempdir().unwrap();
    let cfg_dir = temp.path().join("cfg");
    let ws_dir = temp.path().join("ws");
    let dyn_file = temp.path().join("dyn.txt");
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::create_dir_all(ws_dir.join(".tars/skills")).unwrap();

    fs::write(cfg_dir.join("AGENTS.md"), "User rule: stay concise.").unwrap();
    fs::write(ws_dir.join("AGENTS.md"), "Workspace rule: run tests.").unwrap();
    fs::write(&dyn_file, "Current sprint: SI-P1").unwrap();
    write_skill(
        &ws_dir.join(".tars/skills"),
        "beta-skill",
        "Second alphabetically",
    );
    write_skill(
        &ws_dir.join(".tars/skills"),
        "alpha-skill",
        "First <alphabetically> & safe",
    );

    let def = PreludeDefinition {
        static_custom: Some(StaticCustomSlot::new("Static custom rules")),
        dynamic_custom: Some(DynamicCustomSlot::File(dyn_file)),
        config_dir: Some(cfg_dir),
        skill_dirs: Vec::new(),
        include_workspace_skills: true,
        skills_enabled: true,
        ..Default::default()
    };
    let mut caps = BTreeSet::new();
    caps.insert(CapabilityCategory::WorkspaceRead);
    caps.insert(CapabilityCategory::Recall);
    let state = PreludeRuntimeState {
        workspace_root: Some(ws_dir),
        permission_mode: PermissionMode::Ask,
        capabilities: caps,
        platform: "linux".into(),
        discovered_instruction_dirs: BTreeSet::new(),
    };
    let budget = PreludeBudgetConfig::default();

    let first = build_initial_prelude(&def, &state, &budget).unwrap();
    let second = build_initial_prelude(&def, &state, &budget).unwrap();

    let sources: Vec<(&str, Role)> = first
        .blocks
        .iter()
        .map(|b| (b.meta().source.as_deref().unwrap(), block_role(b)))
        .collect();
    assert_eq!(
        sources,
        vec![
            (PRELUDE_BASE_SOURCE, Role::System),
            (PRELUDE_STATIC_CUSTOM_SOURCE, Role::System),
            (PRELUDE_USER_INSTRUCTIONS_SOURCE, Role::User),
            (PRELUDE_WORKSPACE_INSTRUCTIONS_SOURCE, Role::User),
            (PRELUDE_SKILLS_SOURCE, Role::User),
            (PRELUDE_AGENTS_SOURCE, Role::User),
            (PRELUDE_ENV_SOURCE, Role::User),
            (PRELUDE_DYNAMIC_CUSTOM_SOURCE, Role::User),
        ]
    );

    // Byte-deterministic output across runs
    let texts_1: Vec<&str> = first.blocks.iter().map(block_text).collect();
    let texts_2: Vec<&str> = second.blocks.iter().map(block_text).collect();
    assert_eq!(texts_1, texts_2);

    // Skills sorted alphabetically and XML-escaped
    let skills_xml = block_text(&first.blocks[4]);
    let alpha_pos = skills_xml.find("<name>alpha-skill</name>").unwrap();
    let beta_pos = skills_xml.find("<name>beta-skill</name>").unwrap();
    assert!(alpha_pos < beta_pos);
    assert!(skills_xml.contains("First &lt;alphabetically&gt; &amp; safe"));

    // Agents block includes built-in explore & general
    let agents_xml = block_text(&first.blocks[5]);
    assert!(agents_xml.contains("<name>explore</name>"));
    assert!(agents_xml.contains("<name>general</name>"));

    // Env block includes platform, workspace_root, permission_mode, capabilities
    let env_xml = block_text(&first.blocks[6]);
    assert!(env_xml.contains("platform: linux"));
    assert!(env_xml.contains("permission_mode: ask"));
    assert!(env_xml.contains("capabilities: workspace_read, recall, skills"));
}

#[test]
fn zero_skills_and_empty_optional_sections_are_omitted() {
    let temp = tempfile::tempdir().unwrap();
    let ws_dir = temp.path().join("ws");
    fs::create_dir_all(&ws_dir).unwrap();

    let def = PreludeDefinition {
        agents_enabled: false,
        ..Default::default()
    };
    let state = PreludeRuntimeState {
        workspace_root: Some(ws_dir),
        permission_mode: PermissionMode::ReadOnly,
        capabilities: BTreeSet::new(),
        platform: "macos".into(),
        discovered_instruction_dirs: BTreeSet::new(),
    };
    let out = build_initial_prelude(&def, &state, &PreludeBudgetConfig::default()).unwrap();
    let sources: Vec<&str> = out
        .blocks
        .iter()
        .map(|b| b.meta().source.as_deref().unwrap())
        .collect();
    assert_eq!(sources, vec![PRELUDE_BASE_SOURCE, PRELUDE_ENV_SOURCE]);
    assert!(!block_text(&out.blocks[1]).contains("skills"));
}

#[test]
fn budget_degradation_order_utf8_safety_and_small_window_tightening() {
    let temp = tempfile::tempdir().unwrap();
    let cfg_dir = temp.path().join("cfg");
    let ws_dir = temp.path().join("ws");
    let skills_dir = ws_dir.join(".tars/skills");
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::create_dir_all(&skills_dir).unwrap();

    // Multi-byte UTF-8 characters everywhere to test boundary safety
    let user_rules = "用户规则：".repeat(1200); // ~18 KiB
    let ws_rules = "工作区规则：".repeat(1200); // ~21 KiB
    fs::write(cfg_dir.join("AGENTS.md"), &user_rules).unwrap();
    fs::write(ws_dir.join("AGENTS.md"), &ws_rules).unwrap();

    for i in 0..30 {
        write_skill(
            &skills_dir,
            &format!("skill-{i:02}"),
            &"很长的技能描述内容用于触发预算降级 ".repeat(8),
        );
    }

    let dyn_text = "动态上下文：".repeat(600); // ~10.8 KiB
    let def = PreludeDefinition {
        static_custom: Some(StaticCustomSlot::new("Static custom note")),
        dynamic_custom: Some(DynamicCustomSlot::Inline(dyn_text)),
        config_dir: Some(cfg_dir),
        skill_dirs: Vec::new(),
        include_workspace_skills: true,
        skills_enabled: true,
        ..Default::default()
    };
    let state = PreludeRuntimeState {
        workspace_root: Some(ws_dir),
        permission_mode: PermissionMode::Ask,
        capabilities: BTreeSet::new(),
        platform: "linux".into(),
        discovered_instruction_dirs: BTreeSet::new(),
    };

    // 1. Default 24 KiB budget
    let out_default = build_initial_prelude(&def, &state, &PreludeBudgetConfig::default()).unwrap();
    let total_text_bytes: usize = out_default.blocks.iter().map(|b| block_text(b).len()).sum();
    assert!(
        total_text_bytes <= DEFAULT_TOTAL_BUDGET_BYTES,
        "total {total_text_bytes} > {DEFAULT_TOTAL_BUDGET_BYTES}"
    );
    // Base is never truncated
    assert_eq!(block_text(&out_default.blocks[0]), BASE_HOST_CONTRACT);
    // Skills degraded to name-only or tail-truncated
    let skills_block = out_default
        .blocks
        .iter()
        .find(|b| b.meta().source.as_deref() == Some(PRELUDE_SKILLS_SOURCE))
        .unwrap();
    assert!(block_text(skills_block).contains("descriptions omitted"));

    // 2. Small 14K window with folded tool estimate: must fit <= trigger_line / 2
    let small_budget = PreludeBudgetConfig {
        context_window: Some(14_000),
        compact_threshold: 70,
        folded_tool_declaration_estimate: 600,
    };
    let out_small = build_initial_prelude(&def, &state, &small_budget).unwrap();
    assert_eq!(block_text(&out_small.blocks[0]), BASE_HOST_CONTRACT);

    let serialized_bytes: u64 = out_small
        .blocks
        .iter()
        .map(|b| u64::try_from(serde_json::to_vec(b).unwrap().len()).unwrap())
        .sum();
    let prefix_tokens =
        serialized_bytes.div_ceil(3) + small_budget.folded_tool_declaration_estimate;
    let trigger_line = 14_000 * 70 / 100;
    assert!(
        prefix_tokens <= trigger_line / 2,
        "prefix_tokens {prefix_tokens} exceeds half trigger_line {}",
        trigger_line / 2
    );
}

#[test]
fn dynamic_diff_emits_only_changes_handles_removal_tombstones_and_is_tolerant_at_runtime() {
    let temp = tempfile::tempdir().unwrap();
    let ws_dir = temp.path().join("ws");
    let dyn_file = temp.path().join("dyn.md");
    fs::create_dir_all(&ws_dir).unwrap();
    fs::write(ws_dir.join("AGENTS.md"), "Rule v1").unwrap();
    fs::write(&dyn_file, "Dyn v1").unwrap();

    let def = PreludeDefinition {
        static_custom: None,
        dynamic_custom: Some(DynamicCustomSlot::File(dyn_file.clone())),
        config_dir: None,
        skill_dirs: Vec::new(),
        include_workspace_skills: true,
        skills_enabled: true,
        ..Default::default()
    };
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut state = PreludeRuntimeState {
        workspace_root: Some(ws_dir.clone()),
        permission_mode: PermissionMode::Ask,
        capabilities: BTreeSet::new(),
        platform: "linux".into(),
        discovered_instruction_dirs: BTreeSet::new(),
    };
    let budget = PreludeBudgetConfig::default();

    let initial = build_initial_prelude(&def, &state, &budget).unwrap();
    let mut blocks = initial.blocks;

    // Turn 2: nothing changed -> 0 update blocks
    let turn2 = evaluate_dynamic_updates(&blocks, &def, &state, &budget);
    assert!(turn2.blocks.is_empty());
    assert!(turn2.diagnostics.is_empty());

    // Turn 3: change only permission mode -> only tars:prelude:update:env emitted
    state.permission_mode = PermissionMode::WorkspaceAccess;
    let turn3 = evaluate_dynamic_updates(&blocks, &def, &state, &budget);
    assert_eq!(turn3.blocks.len(), 1);
    assert_eq!(
        turn3.blocks[0].meta().source.as_deref(),
        Some(DynamicSection::Env.update_source())
    );
    assert!(block_text(&turn3.blocks[0]).contains("<env updated=\"true\">"));
    assert!(block_text(&turn3.blocks[0]).contains("permission_mode: workspace-access"));
    blocks.extend(turn3.blocks);

    // Turn 4: unchanged after update -> 0 update blocks
    let turn4 = evaluate_dynamic_updates(&blocks, &def, &state, &budget);
    assert!(turn4.blocks.is_empty());

    // Turn 5: delete workspace AGENTS.md and dynamic_context_file -> tombstones emitted once
    fs::remove_file(ws_dir.join("AGENTS.md")).unwrap();
    fs::remove_file(&dyn_file).unwrap();
    let turn5 = evaluate_dynamic_updates(&blocks, &def, &state, &budget);
    assert_eq!(turn5.blocks.len(), 2);
    assert_eq!(
        block_text(&turn5.blocks[0]),
        "<workspace_instructions removed=\"true\" />"
    );
    assert_eq!(
        block_text(&turn5.blocks[1]),
        "<dynamic_context removed=\"true\" />"
    );
    blocks.extend(turn5.blocks);

    // Turn 6: still deleted -> 0 update blocks
    let turn6 = evaluate_dynamic_updates(&blocks, &def, &state, &budget);
    assert!(turn6.blocks.is_empty());

    // Turn 7: recreate AGENTS.md with invalid UTF-8 -> tolerant mode keeps previous (absent) & logs diagnostic
    fs::write(ws_dir.join("AGENTS.md"), [0xff, 0xfe, 0x00]).unwrap();
    let turn7 = evaluate_dynamic_updates(&blocks, &def, &state, &budget);
    assert!(turn7.blocks.is_empty());
    assert_eq!(turn7.diagnostics.len(), 1);
    assert_eq!(
        turn7.diagnostics[0].kind,
        PreludeDiagnosticKind::InvalidUtf8
    );

    // Turn 8: fix AGENTS.md -> updated="true" emitted again
    fs::write(ws_dir.join("AGENTS.md"), "Rule v2").unwrap();
    let turn8 = evaluate_dynamic_updates(&blocks, &def, &state, &budget);
    assert_eq!(turn8.blocks.len(), 1);
    assert!(block_text(&turn8.blocks[0]).contains("<workspace_instructions updated=\"true\">"));
    assert!(block_text(&turn8.blocks[0]).contains("Rule v2"));
}

#[test]
fn strict_creation_fails_on_invalid_utf8_or_missing_explicit_dynamic_file() {
    let temp = tempfile::tempdir().unwrap();
    let ws_dir = temp.path().join("ws");
    fs::create_dir_all(&ws_dir).unwrap();
    fs::write(ws_dir.join("AGENTS.md"), [0xff, 0xfe]).unwrap();

    let state = PreludeRuntimeState {
        workspace_root: Some(ws_dir),
        permission_mode: PermissionMode::Ask,
        capabilities: BTreeSet::new(),
        platform: "linux".into(),
        discovered_instruction_dirs: BTreeSet::new(),
    };
    let err = build_initial_prelude(
        &PreludeDefinition::default(),
        &state,
        &PreludeBudgetConfig::default(),
    )
    .unwrap_err();
    assert!(matches!(err, PreludeError::InvalidUtf8 { .. }));

    // Missing explicit dynamic file also errors in strict creation mode
    let missing_dyn = PreludeDefinition {
        dynamic_custom: Some(DynamicCustomSlot::File(temp.path().join("absent.md"))),
        ..Default::default()
    };
    let state_clean = PreludeRuntimeState {
        workspace_root: None,
        permission_mode: PermissionMode::Ask,
        capabilities: BTreeSet::new(),
        platform: "linux".into(),
        discovered_instruction_dirs: BTreeSet::new(),
    };
    assert!(
        build_initial_prelude(&missing_dyn, &state_clean, &PreludeBudgetConfig::default()).is_err()
    );
}

#[test]
fn workspace_instructions_fall_back_to_claude_md_only_when_agents_md_missing() {
    let temp = tempfile::tempdir().unwrap();
    let cfg_dir = temp.path().join("cfg");
    let ws_dir = temp.path().join("ws");
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::create_dir_all(&ws_dir).unwrap();

    // UserInstructions does NOT fall back to CLAUDE.md
    fs::write(cfg_dir.join("CLAUDE.md"), "user claude should be ignored").unwrap();
    // WorkspaceInstructions falls back to CLAUDE.md when AGENTS.md is NotFound
    fs::write(ws_dir.join("CLAUDE.md"), "claude fallback rule").unwrap();

    let def = PreludeDefinition {
        config_dir: Some(cfg_dir.clone()),
        agents_enabled: false,
        ..Default::default()
    };
    let state = PreludeRuntimeState {
        workspace_root: Some(ws_dir.clone()),
        permission_mode: PermissionMode::Ask,
        capabilities: BTreeSet::new(),
        platform: "linux".into(),
        discovered_instruction_dirs: BTreeSet::new(),
    };
    let budget = PreludeBudgetConfig::default();

    let init = build_initial_prelude(&def, &state, &budget).unwrap();
    let eff = effective_section_contents(&init.blocks);
    assert_eq!(eff[&DynamicSection::UserInstructions], None);
    let ws_text = eff[&DynamicSection::WorkspaceInstructions]
        .as_deref()
        .unwrap();
    assert!(ws_text.contains("claude fallback rule"), "{ws_text}");

    // When AGENTS.md is created, AGENTS.md wins and CLAUDE.md is NOT included/duplicated.
    fs::write(ws_dir.join("AGENTS.md"), "primary agents rule").unwrap();
    let update = evaluate_dynamic_updates(&init.blocks, &def, &state, &budget);
    assert_eq!(update.blocks.len(), 1);
    let updated_ws = block_text(&update.blocks[0]);
    assert!(updated_ws.contains("primary agents rule"), "{updated_ws}");
    assert!(!updated_ws.contains("claude fallback rule"), "{updated_ws}");

    // Strict mode: invalid UTF-8 AGENTS.md fails immediately without falling back to CLAUDE.md
    fs::write(ws_dir.join("AGENTS.md"), [0xff, 0xfe]).unwrap();
    let err = build_initial_prelude(&def, &state, &budget).unwrap_err();
    assert!(matches!(err, PreludeError::InvalidUtf8 { .. }));

    // Tolerant mode: invalid UTF-8 AGENTS.md keeps previous and logs diagnostic without falling back
    let mut blocks_with_agents = init.blocks.clone();
    blocks_with_agents.extend(update.blocks);
    let diag_update = evaluate_dynamic_updates(&blocks_with_agents, &def, &state, &budget);
    assert!(diag_update.blocks.is_empty());
    assert_eq!(diag_update.diagnostics.len(), 1);
    assert_eq!(
        diag_update.diagnostics[0].kind,
        PreludeDiagnosticKind::InvalidUtf8
    );

    // Unix symlink CLAUDE.md -> AGENTS.md must not duplicate when AGENTS.md exists
    #[cfg(unix)]
    {
        fs::write(ws_dir.join("AGENTS.md"), "single symlink source").unwrap();
        fs::remove_file(ws_dir.join("CLAUDE.md")).unwrap();
        std::os::unix::fs::symlink(ws_dir.join("AGENTS.md"), ws_dir.join("CLAUDE.md")).unwrap();
        let sym_init = build_initial_prelude(&def, &state, &budget).unwrap();
        let sym_eff = effective_section_contents(&sym_init.blocks);
        let sym_ws = sym_eff[&DynamicSection::WorkspaceInstructions]
            .as_deref()
            .unwrap();
        assert_eq!(sym_ws.matches("single symlink source").count(), 1);
    }
}

#[tokio::test]
async fn subdir_instructions_processor_discovers_ancestors_caps_at_16_and_tolerates_runtime_errors()
{
    use causa::kernel::{
        BlockId, CallControl, CancellationToken, ProcessorContext, RoundId, ToolBatch,
        ToolBatchProcessor, ToolCallContext, ToolCallPayload, ToolOutput, ToolResultPayload,
        ToolResultStatus, TurnId,
    };
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    let temp = tempfile::tempdir().unwrap();
    let ws = temp.path().join("ws");
    let a = ws.join("a");
    let b = a.join("b");
    fs::create_dir_all(&b).unwrap();
    fs::write(ws.join("AGENTS.md"), "root rule").unwrap();
    fs::write(a.join("AGENTS.md"), "subdir a rule").unwrap();
    fs::write(b.join("CLAUDE.md"), "subdir b claude rule").unwrap();
    fs::write(b.join("file.rs"), "fn main() {}").unwrap();
    fs::write(ws.join("top.rs"), "// top").unwrap();

    let discovered = Arc::new(Mutex::new(BTreeSet::<PathBuf>::new()));
    let processor = super::SubdirInstructionsProcessor::new(&ws, discovered.clone()).unwrap();
    let turn_id = TurnId::new("subdir-test");
    let control = CallControl::new(CancellationToken::new(), None);
    let pctx = ProcessorContext::new(&turn_id, RoundId(0), &[], &control);

    let make_batch = |tool_name: &str, path: &str, status: ToolResultStatus| {
        let call_id = BlockId::new(uuid::Uuid::now_v7());
        let call = ToolCallContext::new(
            call_id,
            ToolCallPayload::new(tool_name, serde_json::json!({"path": path})),
        );
        let mut batch = ToolBatch::new(vec![call]).unwrap();
        batch
            .resolve_at(
                0,
                BlockId::new(uuid::Uuid::now_v7()),
                ToolResultPayload::new(call_id, status, ToolOutput::new(serde_json::json!("ok"))),
            )
            .unwrap();
        batch
    };

    // Failed calls and non-(read/write/edit) tools do not record subdirectories
    let mut failed_batch = make_batch("read_file", "a/b/file.rs", ToolResultStatus::Failed);
    processor.process(&mut failed_batch, &pctx).await.unwrap();
    assert!(discovered.lock().unwrap().is_empty());

    let mut list_batch = make_batch("list_directory", "a/b/file.rs", ToolResultStatus::Succeeded);
    processor.process(&mut list_batch, &pctx).await.unwrap();
    assert!(discovered.lock().unwrap().is_empty());

    // Root file does not insert empty path
    let mut top_batch = make_batch("read_file", "top.rs", ToolResultStatus::Succeeded);
    processor.process(&mut top_batch, &pctx).await.unwrap();
    assert!(discovered.lock().unwrap().is_empty());

    // Succeeded read_file on a/b/file.rs discovers both `a` and `a/b`
    let mut ok_batch = make_batch("read_file", "a/b/file.rs", ToolResultStatus::Succeeded);
    processor.process(&mut ok_batch, &pctx).await.unwrap();
    let recorded: Vec<String> = discovered
        .lock()
        .unwrap()
        .iter()
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .collect();
    assert_eq!(recorded, vec!["a", "a/b"]);

    // Evaluate dynamic updates: appends subdir instructions in deterministic order
    let def = PreludeDefinition {
        agents_enabled: false,
        ..Default::default()
    };
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut state = PreludeRuntimeState {
        workspace_root: Some(ws.clone()),
        permission_mode: PermissionMode::Ask,
        capabilities: BTreeSet::new(),
        platform: "linux".into(),
        discovered_instruction_dirs: discovered.lock().unwrap().clone(),
    };
    let budget = PreludeBudgetConfig::default();
    let init = build_initial_prelude(
        &def,
        &PreludeRuntimeState {
            discovered_instruction_dirs: BTreeSet::new(),
            ..state.clone()
        },
        &budget,
    )
    .unwrap();
    let update = evaluate_dynamic_updates(&init.blocks, &def, &state, &budget);
    assert_eq!(update.blocks.len(), 1);
    let body = block_text(&update.blocks[0]);
    assert!(body.contains("root rule"), "{body}");
    assert!(
        body.contains("<!-- a/AGENTS.md -->\nsubdir a rule"),
        "{body}"
    );
    assert!(
        body.contains("<!-- a/b/CLAUDE.md -->\nsubdir b claude rule"),
        "{body}"
    );

    // If a discovered subdir file becomes invalid UTF-8 later, root and healthy subdirs stay intact!
    fs::write(b.join("CLAUDE.md"), [0xff, 0xfe]).unwrap();
    let mut blocks_after = init.blocks.clone();
    blocks_after.extend(update.blocks);
    let degraded = evaluate_dynamic_updates(&blocks_after, &def, &state, &budget);
    assert_eq!(degraded.diagnostics.len(), 1);
    assert_eq!(
        degraded.diagnostics[0].kind,
        PreludeDiagnosticKind::InvalidUtf8
    );
    assert_eq!(degraded.blocks.len(), 1);
    let degraded_body = block_text(&degraded.blocks[0]);
    assert!(degraded_body.contains("root rule"), "{degraded_body}");
    assert!(degraded_body.contains("subdir a rule"), "{degraded_body}");
    assert!(
        !degraded_body.contains("subdir b claude rule"),
        "{degraded_body}"
    );

    // Cap at 16 discovered subdirectories
    for i in 0..20 {
        let sub = ws.join(format!("cap_{i:02}"));
        fs::create_dir_all(&sub).unwrap();
        fs::write(sub.join("AGENTS.md"), format!("cap {i}")).unwrap();
        fs::write(sub.join("item.txt"), "x").unwrap();
        let mut b_cap = make_batch(
            "edit_file",
            &format!("cap_{i:02}/item.txt"),
            ToolResultStatus::Succeeded,
        );
        processor.process(&mut b_cap, &pctx).await.unwrap();
    }
    assert_eq!(
        discovered.lock().unwrap().len(),
        super::MAX_DISCOVERED_INSTRUCTION_DIRS
    );

    // Symlink escape rejection (both escaping target and escaping AGENTS.md)
    #[cfg(unix)]
    {
        let outside = temp.path().join("outside_secret.md");
        fs::write(&outside, "SECRET_DO_NOT_LEAK").unwrap();
        let esc_dir = ws.join("escaped");
        fs::create_dir_all(&esc_dir).unwrap();
        fs::write(esc_dir.join("ok.txt"), "ok").unwrap();
        std::os::unix::fs::symlink(&outside, esc_dir.join("AGENTS.md")).unwrap();
        // Even if CLAUDE.md exists cleanly, escaping AGENTS.md must block fallback and reject `escaped`
        fs::write(esc_dir.join("CLAUDE.md"), "should not fallback").unwrap();

        let isolated = Arc::new(Mutex::new(BTreeSet::<PathBuf>::new()));
        let iso_proc = super::SubdirInstructionsProcessor::new(&ws, isolated.clone()).unwrap();
        let mut esc_batch = make_batch("write_file", "escaped/ok.txt", ToolResultStatus::Succeeded);
        iso_proc.process(&mut esc_batch, &pctx).await.unwrap();
        assert!(
            isolated.lock().unwrap().is_empty(),
            "escaping symlink AGENTS.md must not be recorded"
        );

        // Also verify evaluate_dynamic_updates rejects escaping symlink if pre-populated in state
        state.discovered_instruction_dirs = std::iter::once(PathBuf::from("escaped")).collect();
        let esc_update = evaluate_dynamic_updates(&init.blocks, &def, &state, &budget);
        assert!(
            !esc_update
                .blocks
                .iter()
                .any(|b| block_text(b).contains("SECRET_DO_NOT_LEAK"))
        );
        assert!(!esc_update.diagnostics.is_empty());
    }
}

#[test]
fn extract_discovered_instruction_dirs_validates_reconstructs_and_caps() {
    let temp = tempfile::tempdir().unwrap();
    let ws = temp.path().join("ws");
    let sub_a = ws.join("a");
    let sub_ab = sub_a.join("b");
    let deleted_dir = ws.join("deleted");
    fs::create_dir_all(&sub_ab).unwrap();
    fs::create_dir_all(&deleted_dir).unwrap();
    fs::write(ws.join("AGENTS.md"), "root rule").unwrap();
    fs::write(sub_a.join("AGENTS.md"), "a rule").unwrap();
    fs::write(sub_ab.join("CLAUDE.md"), "ab claude rule").unwrap();

    // Build persisted context with valid and forged/invalid/stale headers.
    let mut header_lines = vec![
        "root rule".to_owned(),
        "<!-- a/AGENTS.md -->\na rule".to_owned(),
        "<!-- a/b/CLAUDE.md -->\nab claude rule".to_owned(),
        "<!-- deleted/AGENTS.md -->\nstale deleted rule".to_owned(),
        "<!-- ../escape/AGENTS.md -->\nbad parent".to_owned(),
        "<!-- ./dot/AGENTS.md -->\nbad dot".to_owned(),
        "<!-- /abs/AGENTS.md -->\nbad abs".to_owned(),
        "<!-- a//b/AGENTS.md -->\nbad double slash".to_owned(),
        "<!-- trailing//AGENTS.md -->\nbad trailing".to_owned(),
        "<!-- /AGENTS.md -->\nbad empty".to_owned(),
        "<!-- C:\\win/AGENTS.md -->\nbad prefix".to_owned(),
    ];
    for i in 0..20 {
        let cap_dir = ws.join(format!("cap_{i:02}"));
        fs::create_dir_all(&cap_dir).unwrap();
        fs::write(cap_dir.join("AGENTS.md"), format!("cap {i}")).unwrap();
        header_lines.push(format!("<!-- cap_{i:02}/AGENTS.md -->\ncap {i}"));
    }

    #[cfg(unix)]
    {
        let outside = temp.path().join("outside.md");
        fs::write(&outside, "SECRET").unwrap();
        let esc_dir = ws.join("escaped");
        fs::create_dir_all(&esc_dir).unwrap();
        std::os::unix::fs::symlink(&outside, esc_dir.join("AGENTS.md")).unwrap();
        header_lines.push("<!-- escaped/AGENTS.md -->\nSECRET".to_owned());
    }

    let ws_block = ContextBlock::new(
        causa::kernel::BlockId::new(uuid::Uuid::now_v7()),
        BlockContent::text(
            Role::User,
            format!(
                "<workspace_instructions>\n{}\n</workspace_instructions>",
                header_lines.join("\n\n")
            ),
        ),
        causa::kernel::BlockMeta::from_source(PRELUDE_WORKSPACE_INSTRUCTIONS_SOURCE),
    );

    // Without workspace_root: validates relative path shape and caps at MAX_DISCOVERED_INSTRUCTION_DIRS.
    let without_root =
        extract_discovered_instruction_dirs_from_context(std::slice::from_ref(&ws_block), None);
    assert_eq!(without_root.len(), super::MAX_DISCOVERED_INSTRUCTION_DIRS);
    assert!(without_root.contains(Path::new("a")));
    assert!(without_root.contains(&Path::new("a").join("b")));
    assert!(!without_root.iter().any(|p| {
        let s = p.to_string_lossy();
        s.contains("..") || s.contains('.') && s == "." || s.starts_with('/')
    }));

    // With workspace_root: skips deleted/escaped subdirs, preserves existing ones, caps at 16.
    let with_root = extract_discovered_instruction_dirs_from_context(&[ws_block], Some(&ws));
    assert_eq!(with_root.len(), super::MAX_DISCOVERED_INSTRUCTION_DIRS);
    assert!(with_root.contains(Path::new("a")));
    assert!(with_root.contains(&Path::new("a").join("b")));
    assert!(!with_root.contains(Path::new("deleted")));
    assert!(!with_root.contains(Path::new("escaped")));

    // Reconstructing into PreludeRuntimeState yields zero spurious update blocks when files exist.
    let clean_block = ContextBlock::new(
        causa::kernel::BlockId::new(uuid::Uuid::now_v7()),
        BlockContent::text(
            Role::User,
            "<workspace_instructions>\nroot rule\n\n<!-- a/AGENTS.md -->\na rule\n\n<!-- a/b/CLAUDE.md -->\nab claude rule\n</workspace_instructions>",
        ),
        causa::kernel::BlockMeta::from_source(PRELUDE_WORKSPACE_INSTRUCTIONS_SOURCE),
    );
    let def = PreludeDefinition {
        agents_enabled: false,
        ..Default::default()
    };
    let budget = PreludeBudgetConfig::default();
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut state = PreludeRuntimeState {
        workspace_root: Some(ws.clone()),
        permission_mode: PermissionMode::Ask,
        capabilities: BTreeSet::new(),
        platform: "linux".into(),
        discovered_instruction_dirs: BTreeSet::new(),
    };
    let init = build_initial_prelude(&def, &state, &budget).unwrap();
    let mut reopened_blocks = init.blocks;
    reopened_blocks.push(clean_block);

    state.discovered_instruction_dirs =
        extract_discovered_instruction_dirs_from_context(&reopened_blocks, Some(&ws));
    let update = evaluate_dynamic_updates(&reopened_blocks, &def, &state, &budget);
    assert!(
        update.blocks.is_empty(),
        "reconstructed discovered dirs must produce zero spurious updates: {:?}",
        update.blocks
    );
}

#[test]
fn static_blocks_respect_system_prompt_mode_append_and_replace_all() {
    use super::sections::{build_static_blocks, extract_text};
    use tars_kernel::definition::SystemPromptMode;

    let append_def = PreludeDefinition {
        static_custom: Some(StaticCustomSlot::new("Custom host role")),
        system_prompt_mode: SystemPromptMode::Append,
        ..Default::default()
    };
    let append_blocks = build_static_blocks(&append_def);
    assert_eq!(append_blocks.len(), 2);
    assert_eq!(
        append_blocks[0].meta().source.as_deref(),
        Some(PRELUDE_BASE_SOURCE)
    );
    assert_eq!(
        append_blocks[1].meta().source.as_deref(),
        Some(PRELUDE_STATIC_CUSTOM_SOURCE)
    );

    let replace_def = PreludeDefinition {
        static_custom: Some(StaticCustomSlot::new("Replacement prompt")),
        system_prompt_mode: SystemPromptMode::ReplaceAll,
        ..Default::default()
    };
    let replace_blocks = build_static_blocks(&replace_def);
    assert_eq!(replace_blocks.len(), 1);
    assert_eq!(
        replace_blocks[0].meta().source.as_deref(),
        Some(PRELUDE_STATIC_CUSTOM_SOURCE)
    );
    assert_eq!(
        extract_text(&replace_blocks[0]).as_deref(),
        Some("Replacement prompt")
    );
}

//! Interval bounds, active skill protection, and summary replacement planning.

use super::{estimate, sealed, segment, summary};
use crate::ports::PlannedReplacement;
use crate::prelude::{PreludeBudgetConfig, fold_dynamic_prefix, is_prelude_update_source};
use causa::kernel::{BlockContent, BlockId, ContextBlock};
use std::collections::HashSet;
use tars_catalog::skills::{
    make_standalone_skill_block, parse_standalone_skill_block, parse_tool_result_skill,
};
use tars_kernel::history::CompactionAbandon;

/// Where a summary or micro-compaction cuts: the end of the head, the tail
/// start `k`, the protected positions between them, and promoted `load_skill`
/// blocks.
pub struct SummaryInterval {
    /// End index of the head (`fixed_prefix` + brief chain).
    pub head_end: usize,
    /// Cut point starting the retained tail.
    pub k: usize,
    /// Sorted protected block indices within `head_end..k`.
    pub protected: Vec<usize>,
    /// Whether any protected work input lies in `head_end..k`.
    pub request_in_progress: bool,
    /// `load_skill` `ToolResult` blocks promoted to standalone `tars:skill` blocks.
    pub promoted_skills: Vec<(usize, ContextBlock)>,
}

/// Compute `head_end..k` and the protected positions inside it using the exact
/// boundary rules shared by `Summarize` and `MicroCompact`.
pub fn compute_interval_bounds(
    blocks: &[ContextBlock],
    window: Option<u64>,
    threshold: u8,
    current_inputs: &HashSet<BlockId>,
) -> Result<SummaryInterval, CompactionAbandon> {
    if has_unpaired_tools(blocks) {
        return Err(CompactionAbandon::UnpairedMaterials);
    }
    let head_end = segment::head_end(blocks);
    let fixed_prefix = segment::fixed_prefix_estimate(blocks);
    let budget = segment::retained_tail_budget(window, threshold, fixed_prefix)
        .map_err(|_| CompactionAbandon::PrefixTooLarge)?;
    let k =
        sealed::tail_start_outside_open_loop(blocks, segment::tail_start(blocks, head_end, budget));
    let k = trim_trailing_work_inputs(blocks, head_end, k, current_inputs);
    let work_inputs = segment::protected_positions(blocks, head_end, k, current_inputs);
    let request_in_progress = !work_inputs.is_empty();
    let skill_budget = segment::skill_protection_budget(window, threshold, fixed_prefix);
    let (skill_protected, promoted_skills) =
        plan_skill_protection(blocks, head_end, k, skill_budget);
    let mut protected = work_inputs;
    protected.extend(skill_protected);
    protected.sort_unstable();
    protected.dedup();
    Ok(SummaryInterval {
        head_end,
        k,
        protected,
        request_in_progress,
        promoted_skills,
    })
}

enum SkillOccurrenceKind {
    Standalone,
    ToolResult { promoted_text: String },
}

struct SkillOccurrence {
    index: usize,
    name: String,
    kind: SkillOccurrenceKind,
}

fn plan_skill_protection(
    blocks: &[ContextBlock],
    head_end: usize,
    k: usize,
    budget_tokens: u64,
) -> (Vec<usize>, Vec<(usize, ContextBlock)>) {
    let mut occurrences = Vec::new();
    let mut latest_by_name: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();

    for (index, block) in blocks.iter().enumerate().skip(head_end) {
        if let Some((name, _sha256)) = parse_standalone_skill_block(block) {
            latest_by_name.insert(name.clone(), index);
            occurrences.push(SkillOccurrence {
                index,
                name,
                kind: SkillOccurrenceKind::Standalone,
            });
        } else if let Some((name, _sha256, promoted_text)) = parse_tool_result_skill(block) {
            latest_by_name.insert(name.clone(), index);
            occurrences.push(SkillOccurrence {
                index,
                name,
                kind: SkillOccurrenceKind::ToolResult { promoted_text },
            });
        }
    }

    let mut used_bytes = 0u64;
    let mut interval_candidates = Vec::new();
    for occ in occurrences {
        if latest_by_name.get(&occ.name) != Some(&occ.index) {
            continue;
        }
        if occ.index >= k {
            used_bytes = used_bytes.saturating_add(segment::block_bytes(&blocks[occ.index]));
        } else {
            interval_candidates.push(occ);
        }
    }

    let mut protected_indices = Vec::new();
    let mut promoted_skills = Vec::new();
    // Retain newest active skills first; once a skill exceeds the protection
    // budget, evict it and all older skills into the summary.
    for occ in interval_candidates.into_iter().rev() {
        match occ.kind {
            SkillOccurrenceKind::Standalone => {
                let bytes = segment::block_bytes(&blocks[occ.index]);
                let next_bytes = used_bytes.saturating_add(bytes);
                if estimate::estimate_bytes(next_bytes) <= budget_tokens {
                    used_bytes = next_bytes;
                    protected_indices.push(occ.index);
                } else {
                    break;
                }
            }
            SkillOccurrenceKind::ToolResult { promoted_text } => {
                let promoted_block = make_standalone_skill_block(promoted_text);
                let bytes = segment::block_bytes(&promoted_block);
                let next_bytes = used_bytes.saturating_add(bytes);
                if estimate::estimate_bytes(next_bytes) <= budget_tokens {
                    used_bytes = next_bytes;
                    promoted_skills.push((occ.index, promoted_block));
                } else {
                    break;
                }
            }
        }
    }

    protected_indices.sort_unstable();
    promoted_skills.sort_by_key(|(index, _)| *index);
    (protected_indices, promoted_skills)
}

/// The replacements of a summary over `interval` with `brief` standing for it,
/// plus an atomic fold of dynamic prelude updates in `head_end..k` back into
/// the dynamic prefix when present.
pub fn build_summary_replacements(
    blocks: &[ContextBlock],
    interval: &SummaryInterval,
    brief: ContextBlock,
    window: Option<u64>,
    threshold: u8,
) -> Vec<PlannedReplacement> {
    let has_updates = blocks[interval.head_end..interval.k].iter().any(|block| {
        block
            .meta()
            .source
            .as_deref()
            .is_some_and(is_prelude_update_source)
    });
    if !has_updates {
        return summary_replacements(blocks, interval, brief);
    }

    let fixed_end = segment::fixed_prefix_end(blocks);
    let dynamic_start = blocks[..fixed_end]
        .iter()
        .position(segment::is_prelude_dynamic_prefix)
        .unwrap_or(fixed_end);

    let tools = causa::kernel::current_tools(blocks);
    let folded_tool_declaration_estimate = if tools.is_empty() {
        0
    } else {
        let decl = ContextBlock::new(
            BlockId::new(uuid::Uuid::nil()),
            BlockContent::ToolChange(causa::kernel::ToolChange::between(&[], &tools)),
            causa::kernel::BlockMeta::default(),
        );
        estimate::estimate_bytes(segment::block_bytes(&decl))
    };
    let budget = PreludeBudgetConfig {
        context_window: window,
        compact_threshold: threshold,
        folded_tool_declaration_estimate,
    };
    let mut folded_dynamic = fold_dynamic_prefix(blocks, interval.k, &budget);

    let existing_dynamic: Vec<&ContextBlock> = blocks[dynamic_start..fixed_end]
        .iter()
        .filter(|b| segment::is_prelude_dynamic_prefix(b))
        .collect();
    let unchanged = existing_dynamic.len() == folded_dynamic.len()
        && existing_dynamic
            .iter()
            .zip(&folded_dynamic)
            .all(|(old, new)| {
                old.meta().source == new.meta().source && old.content() == new.content()
            });
    if unchanged {
        return summary_replacements(blocks, interval, brief);
    }

    for block in &blocks[dynamic_start..fixed_end] {
        if let BlockContent::ToolChange(change) = block.content() {
            folded_dynamic.push(ContextBlock::new(
                summary::new_block_id(),
                BlockContent::ToolChange(change.clone()),
                block.meta().clone(),
            ));
        }
    }

    if dynamic_start < fixed_end {
        let prefix_replacement = if !folded_dynamic.is_empty() {
            Some(PlannedReplacement {
                range: dynamic_start..fixed_end,
                with: folded_dynamic,
            })
        } else if dynamic_start > 0 {
            // Synthetic edge case where all dynamic sections were removed and no `env` existed:
            // put the preceding static block back unchanged to remove `dynamic_start..fixed_end`.
            Some(PlannedReplacement {
                range: (dynamic_start - 1)..fixed_end,
                with: vec![blocks[dynamic_start - 1].clone()],
            })
        } else {
            None
        };
        let mut out = Vec::new();
        if let Some(rep) = prefix_replacement {
            out.push(rep);
        }
        out.extend(summary_replacements(blocks, interval, brief));
        return out;
    }

    // `dynamic_start == fixed_end`: no prior dynamic prefix blocks existed.
    if fixed_end < interval.head_end {
        let mut out = vec![PlannedReplacement {
            range: fixed_end..fixed_end,
            with: folded_dynamic,
        }];
        out.extend(summary_replacements(blocks, interval, brief));
        return out;
    }

    let mut new_blocks = folded_dynamic;
    new_blocks.extend(segment::tool_delta(
        &blocks[..interval.head_end],
        &blocks[..interval.k],
    ));
    new_blocks.push(brief);
    sealed::strip_after(
        blocks,
        interval.head_end,
        segment::replacements_with_skills(
            blocks,
            interval.head_end,
            interval.k,
            &interval.protected,
            &interval.promoted_skills,
            new_blocks,
        ),
    )
}

/// The replacements of a summary over `interval` with `brief` standing for it.
///
/// The interval's tool changes, folded into one declaration before the brief,
/// keep the frame's tool state exactly as it was; sealed items are removed
/// from the replies after the change.
pub fn summary_replacements(
    blocks: &[ContextBlock],
    interval: &SummaryInterval,
    brief: ContextBlock,
) -> Vec<PlannedReplacement> {
    let mut new_blocks: Vec<ContextBlock> =
        segment::tool_delta(&blocks[..interval.head_end], &blocks[..interval.k])
            .into_iter()
            .collect();
    new_blocks.push(brief);
    sealed::strip_after(
        blocks,
        interval.head_end,
        segment::replacements_with_skills(
            blocks,
            interval.head_end,
            interval.k,
            &interval.protected,
            &interval.promoted_skills,
            new_blocks,
        ),
    )
}

/// Whether the material still has declarations without answers.
///
/// Auto and manual compaction both require a clean Context; the repair path
/// owns interrupted material and must not be bypassed by a summary.
pub fn has_unpaired_tools(blocks: &[ContextBlock]) -> bool {
    let calls = blocks
        .iter()
        .filter_map(|block| match block.content() {
            BlockContent::ToolCall(_) => Some(block.id()),
            _ => None,
        })
        .collect::<HashSet<_>>();
    let answered = blocks
        .iter()
        .filter_map(|block| match block.content() {
            BlockContent::ToolResult(result) => Some(result.call_block_id),
            _ => None,
        })
        .collect::<HashSet<_>>();
    !calls.is_subset(&answered)
}

/// Clamp `k` before any trailing current-work inputs (and any trailing
/// `ToolChange` appended right after them before the first model round).
///
/// When a work submits a large input `U` on Round 0 before the model has seen
/// `U`, `segment::tail_start` can push `k` past `U` to `blocks.len()`. Keeping
/// `U` in the retained tail `blocks[k..]` excludes the uncached `U` from the
/// brief request and keeps it verbatim after the brief.
pub fn trim_trailing_work_inputs(
    blocks: &[ContextBlock],
    head_end: usize,
    k: usize,
    current_inputs: &HashSet<BlockId>,
) -> usize {
    if current_inputs.is_empty() {
        return k;
    }
    let mut cursor = k;
    let mut saw_work_input = false;
    while cursor > head_end {
        let block = &blocks[cursor - 1];
        if current_inputs.contains(&block.id()) {
            saw_work_input = true;
            cursor -= 1;
        } else if !saw_work_input && matches!(block.content(), BlockContent::ToolChange(_)) {
            cursor -= 1;
        } else {
            break;
        }
    }
    if saw_work_input && (cursor == head_end || segment::is_cut_point(blocks, cursor)) {
        cursor
    } else {
        k
    }
}

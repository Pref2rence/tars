//! Explicit, instance-bound material repair; never resumes or executes old work.

mod inspect;
mod plan;
mod types;

pub use types::{
    AutoRepairEligibility, OriginalBatchPreview, OriginalResultPreview, RepairDiagnosis,
    RepairError, RepairInspection, RepairIssue, RepairIssueKind, RepairMode, RepairPlan,
    RepairSummary, RepairWarningKind, RepairWriteWarning, UnpairedDeclarationPreview,
};

pub(crate) use inspect::PendingAdmissionCheck;
#[cfg(test)]
pub(crate) use inspect::admission_check_with_media;
pub(super) use inspect::{build_repair_inspection, diagnose_with_media, inspect_original_batch};
#[cfg(test)]
pub(super) use plan::definition_allows_builtin_tool;
pub(super) use plan::{
    build_repair_plan_from_snapshot, capture_uncommitted_for_mode, source_check,
};

#[cfg(test)]
mod measurements;

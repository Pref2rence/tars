//! Blocking worker executing validated `recall` operations against [`HistoryArchiveRepository`].

use super::query::{
    Matcher, PREVIEW_CHARS, Request, block_role_and_kind, format_paged_read, label, preview,
    sanitize_store_error,
};
use crate::compact::block_text::block_to_text;
use crate::ports::{ContextStoreError, HistoryArchiveRepository};
use causa::kernel::{BlockContent, BlockId, CallControl, ContextBlock};
use std::collections::HashMap;
use std::sync::Arc;
use tars_kernel::history::HistoryRecordEntry;
use tars_kernel::ids::{ARTIFACT_ID_PREFIX, parse_spilled_artifact_id};
use tars_kernel::time::format_timestamp_utc;
use tokio_util::sync::CancellationToken;

/// Stop signal seen by the blocking worker: the call's own control, or the
/// tool future being dropped.
pub(crate) struct WorkerStop {
    pub(crate) call: CallControl,
    pub(crate) dropped: CancellationToken,
}

impl WorkerStop {
    pub(crate) fn stopped(&self) -> bool {
        self.dropped.is_cancelled() || self.call.check().is_err()
    }
}

/// Cancels the worker when the tool future returns or is dropped.
pub(crate) struct CancelOnDrop(pub(crate) CancellationToken);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

/// What the worker produced: text for a successful result, a refusal, or a stop.
pub(crate) enum Outcome {
    Text(String),
    Failed(String),
    Stopped,
}

/// Everything one blocking worker needs.
pub(crate) struct Worker {
    pub(crate) store: Arc<dyn HistoryArchiveRepository>,
    pub(crate) entries: Vec<HistoryRecordEntry>,
    /// Inserted block id → id of the record that inserted it.
    pub(crate) inserted: HashMap<BlockId, String>,
    pub(crate) stop: WorkerStop,
}

impl Worker {
    pub(crate) fn run(&self, request: Request) -> Outcome {
        if self.stop.stopped() {
            return Outcome::Stopped;
        }
        match request {
            Request::List {
                record_id,
                offset,
                limit,
            } => self.list(&record_id, offset, limit),
            Request::Read {
                record_id,
                block_id,
                offset,
                limit,
            } => self.read(&record_id, block_id, offset, limit),
            Request::ReadArtifact {
                artifact_id,
                offset,
                limit,
            } => self.read_artifact(&artifact_id, offset, limit),
            Request::Search {
                matcher,
                context,
                limit,
                role,
                kind,
            } => self.search(
                matcher.as_ref(),
                context,
                limit,
                role.as_deref(),
                kind.as_deref(),
            ),
        }
    }

    /// Pointer lines for a block:
    /// - `original: recall id=<record_id>` if an earlier rewrite inserted it;
    /// - `artifact: recall id=artifact:<artifact_id>` if it is a spilled tool result.
    fn pointers(&self, block: &ContextBlock) -> Vec<String> {
        let mut lines = Vec::new();
        if let Some(record_id) = self.inserted.get(&block.id()) {
            lines.push(format!("original: recall id={record_id}"));
        }
        if let BlockContent::ToolResult(result) = block.content()
            && let Some(artifact) = &result.output.artifact
            && parse_spilled_artifact_id(&artifact.id).is_ok()
        {
            lines.push(format!("artifact: recall id={}", artifact.id));
        }
        lines
    }

    fn list(&self, record_id: &str, offset: usize, limit: usize) -> Outcome {
        let record = match self.store.read_record(record_id) {
            Ok(record) => record,
            Err(error) => {
                return Outcome::Failed(format!(
                    "history record {record_id} cannot be read: {}",
                    sanitize_store_error(&error, "record")
                ));
            }
        };
        let originals: Vec<&ContextBlock> = record
            .replacements
            .iter()
            .flat_map(|replacement| &replacement.originals)
            .collect();
        let total = originals.len();
        let mut lines = vec![format!(
            "{} {} {} {} ({total} blocks)",
            record.record_id,
            record.kind.name(),
            record.trigger.name(),
            format_timestamp_utc(record.created_at_ms),
        )];
        let start = offset.min(total);
        let end = start.saturating_add(limit).min(total);
        for (index, block) in originals[start..end].iter().enumerate() {
            if self.stop.stopped() {
                return Outcome::Stopped;
            }
            let text = block_to_text(block);
            lines.push(format!(
                "{} {} {}/{} ({} chars): {}",
                start + index,
                label(block),
                record.record_id,
                block.id().0,
                text.chars().count(),
                preview(&text)
            ));
            lines.extend(self.pointers(block));
        }
        if end < total {
            lines.push(format!("more: recall id={} offset={end}", record.record_id));
        }
        Outcome::Text(lines.join("\n"))
    }

    fn read(&self, record_id: &str, block_id: BlockId, offset: usize, limit: usize) -> Outcome {
        let block = match self.store.read_original_block(record_id, block_id) {
            Ok(block) => block,
            // Index and membership refusals name ids only.
            Err(error @ ContextStoreError::InvalidHistory(_)) => {
                return Outcome::Failed(sanitize_store_error(&error, "record"));
            }
            Err(error) => {
                return Outcome::Failed(format!(
                    "history record {record_id} cannot be read: {}",
                    sanitize_store_error(&error, "record")
                ));
            }
        };
        if self.stop.stopped() {
            return Outcome::Stopped;
        }
        let text = block_to_text(&block);
        let reference = format!("{record_id}/{}", block_id.0);
        Outcome::Text(format_paged_read(
            &reference,
            Some(&label(&block)),
            self.pointers(&block),
            &text,
            offset,
            limit,
        ))
    }

    fn read_artifact(&self, artifact_id: &str, offset: usize, limit: usize) -> Outcome {
        let bytes = match self.store.read_spilled_artifact(artifact_id, None) {
            Ok(bytes) => bytes,
            Err(error) => {
                return Outcome::Failed(format!(
                    "artifact {ARTIFACT_ID_PREFIX}{artifact_id} cannot be read: {}",
                    sanitize_store_error(&error, "artifact")
                ));
            }
        };
        if self.stop.stopped() {
            return Outcome::Stopped;
        }
        let text = match String::from_utf8(bytes) {
            Ok(text) => text,
            Err(_) => {
                return Outcome::Failed(format!(
                    "artifact {ARTIFACT_ID_PREFIX}{artifact_id} is not valid UTF-8 text"
                ));
            }
        };
        let reference = format!("{ARTIFACT_ID_PREFIX}{artifact_id}");
        Outcome::Text(format_paged_read(
            &reference,
            None,
            Vec::new(),
            &text,
            offset,
            limit,
        ))
    }

    fn search(
        &self,
        matcher: &dyn Matcher,
        context: usize,
        limit: usize,
        role: Option<&str>,
        kind: Option<&str>,
    ) -> Outcome {
        let mut hits = Vec::new();
        let mut more_hits = false;
        let mut unreadable = Vec::new();
        // Newest record first; inside a record, last block first.
        'records: for entry in self.entries.iter().rev() {
            if self.stop.stopped() {
                return Outcome::Stopped;
            }
            let record = match self.store.read_record(&entry.record_id) {
                Ok(record) => record,
                Err(error) => {
                    unreadable.push((
                        entry.record_id.clone(),
                        sanitize_store_error(&error, "record"),
                    ));
                    continue;
                }
            };
            let originals: Vec<&ContextBlock> = record
                .replacements
                .iter()
                .flat_map(|replacement| &replacement.originals)
                .collect();
            for (index, block) in originals.iter().enumerate().rev() {
                if self.stop.stopped() {
                    return Outcome::Stopped;
                }
                let (block_role, block_kind) = block_role_and_kind(block);
                if role.is_some_and(|role| role != block_role)
                    || kind.is_some_and(|kind| kind != block_kind)
                {
                    continue;
                }
                let text = block_to_text(block);
                let matches = matcher.find_matches(&text);
                if matches.is_empty() {
                    continue;
                }
                if hits.len() >= limit {
                    more_hits = true;
                    break 'records;
                }
                let mut lines = vec![format!(
                    "{}/{} {}",
                    record.record_id,
                    block.id().0,
                    label(block)
                )];
                for (line_number, line) in matches.iter().take(3) {
                    let line: String = line.chars().take(PREVIEW_CHARS).collect();
                    lines.push(format!("L{line_number}: {line}"));
                }
                lines.extend(self.pointers(block));
                if context > 0 {
                    let before = index.saturating_sub(context)..index;
                    let after = (index + 1)..(index + 1 + context).min(originals.len());
                    for (side, range) in [("before", before), ("after", after)] {
                        for neighbour in &originals[range] {
                            lines.push(format!(
                                "  {side}: {}/{} {}: {}",
                                record.record_id,
                                neighbour.id().0,
                                label(neighbour),
                                preview(&block_to_text(neighbour))
                            ));
                        }
                    }
                }
                hits.push(lines.join("\n"));
            }
        }
        let mut output = if hits.is_empty() {
            "no hits found for query".to_string()
        } else {
            let mut text = hits.join("\n\n");
            if more_hits {
                text.push_str("\n\nmore hits exist; suggest narrowing query");
            }
            text
        };
        for (record_id, reason) in unreadable {
            output.push_str(&format!("\nunreadable: {record_id} ({reason})"));
        }
        Outcome::Text(output)
    }
}

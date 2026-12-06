use super::types::{ToolPhase, ToolProgress, ToolProgressSnapshot};
use crate::session::{ProgressUpdate, WorkProgress, WorkRef};
use causa::kernel::{
    BlockContent, ContextBlock, InvocationId, ToolBatch, ToolCallContext, ToolResultStatus,
};
use causa::runtime::RunEvent;
use std::collections::HashSet;
use std::io::{self, Write};
use std::sync::{Arc, Mutex};
use tokio::sync::broadcast;
use tokio::task::JoinHandle;
use tokio_util::task::TaskTracker;

const MAX_CALLS: usize = 128;

struct State {
    snapshot: ToolProgressSnapshot,
    frozen: bool,
    settled: HashSet<causa::kernel::BlockId>,
    watched: HashSet<causa::kernel::BlockId>,
    started: HashSet<causa::kernel::BlockId>,
}

struct Inner {
    work: WorkRef,
    sender: broadcast::Sender<Arc<WorkProgress>>,
    state: Mutex<State>,
    tasks: TaskTracker,
    sealed: Mutex<bool>,
}

/// Per-work application observation and supervision handle supplied during assembly.
///
/// Clones refer to one retained work. Workspace adapters use this handle to
/// report real starts and register blocking jobs; the supervisor drains those
/// jobs before publishing a terminal result. This is not a persistent task log.
#[derive(Clone)]
pub struct ToolReporter(Arc<Inner>);

impl ToolReporter {
    /// Construct a new bounded [`ToolReporter`] bound to `work` and progress `sender`.
    pub fn new(work: WorkRef, sender: broadcast::Sender<Arc<WorkProgress>>) -> Self {
        Self(Arc::new(Inner {
            work,
            sender,
            state: Mutex::new(State {
                snapshot: ToolProgressSnapshot::default(),
                frozen: false,
                settled: HashSet::new(),
                watched: HashSet::new(),
                started: HashSet::new(),
            }),
            tasks: TaskTracker::new(),
            sealed: Mutex::new(false),
        }))
    }

    /// Record that `call` is waiting for admission or confirmation.
    pub fn waiting(&self, call: &ToolCallContext) {
        self.operation_stage(call, false);
        self.report(call, ToolPhase::Waiting, None);
    }

    /// Record that `call` has acquired permits and begun executing.
    pub fn running(&self, call: &ToolCallContext) {
        // Keep actual start information even when a controlled runner return
        // has already settled its conservative UnknownOutcome payload.
        self.operation_stage(call, true);
        self.report(call, ToolPhase::Running, None);
    }

    /// Record that `call` produced an output payload with `status`.
    pub fn returned(&self, call: &ToolCallContext, status: ToolResultStatus) {
        self.report(call, ToolPhase::Returned, Some(status));
    }

    /// Spawn a synchronous blocking job tracked under this work's shutdown drain barrier.
    pub fn spawn_blocking<F, R>(&self, operation: F) -> JoinHandle<R>
    where
        F: FnOnce() -> R + Send + 'static,
        R: Send + 'static,
    {
        // TaskTracker::close alone does not prevent later spawns. Serialize
        // admission against drain and reject an internal late dispatch.
        let sealed = self.0.sealed.lock().expect("tool task admission");
        assert!(!*sealed, "cannot start a tool job after work settlement");
        self.0.tasks.spawn_blocking(operation)
    }

    /// Seal admission and await all spawned blocking jobs before work settlement.
    pub async fn drain(&self) {
        {
            let mut sealed = self.0.sealed.lock().expect("tool task admission");
            *sealed = true;
            self.0.tasks.close();
        }
        self.0.tasks.wait().await;
    }

    /// Broadcast one advisory compaction observation for this work.
    pub fn compaction(
        &self,
        invocation_id: InvocationId,
        progress: tars_kernel::history::CompactionProgress,
    ) {
        let _ = self.0.sender.send(std::sync::Arc::new(WorkProgress {
            work: self.0.work.clone(),
            invocation_id,
            update: ProgressUpdate::Compaction(progress),
        }));
    }

    /// Snapshot currently retained bounded tool declarations and states.
    pub fn snapshot(&self) -> Arc<ToolProgressSnapshot> {
        Arc::new(
            self.0
                .state
                .lock()
                .expect("tool observations have no callbacks")
                .snapshot
                .clone(),
        )
    }

    /// Freeze the retained snapshot once blocking tasks drain at work settlement.
    pub fn freeze(&self) {
        let mut state = self
            .0
            .state
            .lock()
            .expect("tool observations have no callbacks");
        let State {
            snapshot,
            watched,
            started,
            ..
        } = &mut *state;
        for call in &mut snapshot.calls {
            call.operation_not_started |=
                watched.contains(&call.call_block_id) && !started.contains(&call.call_block_id);
            // Causa dispatch can enter a wrapper before it acquires a file slot.
            // Only after tracked jobs are drained is absence of a physical
            // start final. Preserve the original status/U; this projection adds
            // the application's narrower execution fact.
            if call.status == Some(ToolResultStatus::UnknownOutcome) {
                if call.phase != ToolPhase::Committed {
                    call.phase = if call.operation_not_started {
                        ToolPhase::NotStarted
                    } else {
                        ToolPhase::Unknown
                    };
                }
                continue;
            }
            match call.phase {
                ToolPhase::Waiting => {
                    call.phase = ToolPhase::NotStarted;
                    call.operation_not_started = true;
                }
                ToolPhase::Running => {
                    call.phase = ToolPhase::Unknown;
                    call.status = Some(ToolResultStatus::UnknownOutcome);
                }
                _ => {}
            }
        }
        state.frozen = true;
    }

    fn operation_stage(&self, call: &ToolCallContext, started: bool) {
        let mut state = self
            .0
            .state
            .lock()
            .expect("tool observations have no callbacks");
        if state.frozen
            || !state
                .snapshot
                .calls
                .iter()
                .any(|row| row.call_block_id == call.call_block_id)
        {
            return;
        }
        state.watched.insert(call.call_block_id);
        if started {
            state.started.insert(call.call_block_id);
        }
    }

    /// Maps runner events onto the updates below, which tests call directly with facts.
    pub fn observe(&self, event: &RunEvent<'_>) {
        match event {
            RunEvent::ToolBatchReady {
                invocation_id,
                batch,
                ..
            } => self.batch_ready(invocation_id, batch),
            RunEvent::ToolBatchReturned {
                invocation_id,
                batch,
                ..
            } => self.batch_returned(invocation_id, batch),
            RunEvent::BlocksCommitted {
                invocation_id,
                blocks,
                ..
            } => self.blocks_committed(invocation_id, blocks),
            _ => {}
        }
    }

    /// Record all declarations in a dispatched tool batch as `Waiting`.
    pub fn batch_ready(&self, invocation_id: &InvocationId, batch: &ToolBatch) {
        for entry in batch.calls() {
            self.update(entry.call(), invocation_id, ToolPhase::Waiting, None, false);
        }
    }

    /// Settled calls keep this result; later wrapper callbacks cannot reopen them.
    pub fn batch_returned(&self, invocation_id: &InvocationId, batch: &ToolBatch) {
        for entry in batch.results() {
            if let Some((_, result)) = entry.result() {
                self.update(
                    entry.call(),
                    invocation_id,
                    ToolPhase::Returned,
                    Some(result.status.clone()),
                    true,
                );
            }
        }
        for entry in batch.calls() {
            self.update(
                entry.call(),
                invocation_id,
                ToolPhase::NotStarted,
                None,
                true,
            );
        }
    }

    /// Only an actual result append marks a call committed.
    pub fn blocks_committed(&self, invocation_id: &InvocationId, blocks: &[ContextBlock]) {
        for block in blocks {
            if let BlockContent::ToolResult(result) = block.content() {
                let event = {
                    let mut state = self
                        .0
                        .state
                        .lock()
                        .expect("tool observations have no callbacks");
                    if state.frozen {
                        return;
                    }
                    state
                        .snapshot
                        .calls
                        .iter_mut()
                        .find(|call| {
                            call.call_block_id == result.call_block_id
                                && call.invocation_id == *invocation_id
                        })
                        .map(|call| {
                            call.phase = ToolPhase::Committed;
                            call.status = Some(result.status.clone());
                            call.clone()
                        })
                };
                if let Some(event) = event {
                    self.send(event);
                }
            }
        }
    }

    fn report(&self, call: &ToolCallContext, phase: ToolPhase, status: Option<ToolResultStatus>) {
        let invocation = self
            .0
            .state
            .lock()
            .expect("tool observations have no callbacks")
            .snapshot
            .calls
            .iter()
            .find(|row| row.call_block_id == call.call_block_id)
            .map(|row| row.invocation_id.clone());
        if let Some(invocation) = invocation {
            self.update(call, &invocation, phase, status, false);
        }
    }

    /// Record the pre-dispatch permission decision evaluated for `call`.
    pub fn record_permission_decision(
        &self,
        call: &ToolCallContext,
        invocation: &InvocationId,
        decision: tars_kernel::policy::PermissionDecision,
    ) {
        let event = {
            let mut state = self
                .0
                .state
                .lock()
                .expect("tool observations have no callbacks");
            if state.frozen {
                return;
            }
            let position = state.snapshot.calls.iter().position(|entry| {
                entry.call_block_id == call.call_block_id && entry.invocation_id == *invocation
            });
            if let Some(pos) = position {
                state.snapshot.calls[pos].permission_decision = Some(decision);
                state.snapshot.calls[pos].clone()
            } else if state.snapshot.calls.len() < MAX_CALLS {
                let next = ToolProgress {
                    invocation_id: invocation.clone(),
                    call_block_id: call.call_block_id,
                    tool_name: bounded(&call.input.tool_name, 128),
                    arguments_summary: argument_summary(&call.input.arguments),
                    phase: ToolPhase::Waiting,
                    status: None,
                    operation_not_started: false,
                    permission_decision: Some(decision),
                };
                state.snapshot.calls.push(next.clone());
                next
            } else {
                state.snapshot.truncated = true;
                return;
            }
        };
        self.send(event);
    }

    fn update(
        &self,
        call: &ToolCallContext,
        invocation: &InvocationId,
        phase: ToolPhase,
        status: Option<ToolResultStatus>,
        authoritative: bool,
    ) {
        let event = {
            let mut state = self
                .0
                .state
                .lock()
                .expect("tool observations have no callbacks");
            if state.frozen {
                return;
            }
            if !authoritative && state.settled.contains(&call.call_block_id) {
                return;
            }
            let position = state.snapshot.calls.iter().position(|entry| {
                entry.call_block_id == call.call_block_id && entry.invocation_id == *invocation
            });
            if authoritative && position.is_some() {
                state.settled.insert(call.call_block_id);
            }
            let existing_decision =
                position.and_then(|pos| state.snapshot.calls[pos].permission_decision.clone());
            let next = ToolProgress {
                invocation_id: invocation.clone(),
                call_block_id: call.call_block_id,
                tool_name: bounded(&call.input.tool_name, 128),
                arguments_summary: argument_summary(&call.input.arguments),
                phase,
                status,
                operation_not_started: phase == ToolPhase::NotStarted,
                permission_decision: existing_decision,
            };
            if let Some(position) = position {
                let previous = &state.snapshot.calls[position];
                // A late start from a queued blocking closure must not reopen
                // a call already settled by the runner's controlled return.
                if (matches!(phase, ToolPhase::Waiting | ToolPhase::Running)
                    && !matches!(previous.phase, ToolPhase::Waiting | ToolPhase::Running))
                    || previous.phase == ToolPhase::Committed
                    || *previous == next
                {
                    return;
                }
                state.snapshot.calls[position] = next.clone();
            } else if state.snapshot.calls.len() < MAX_CALLS {
                state.snapshot.calls.push(next.clone());
            } else {
                state.snapshot.truncated = true;
                return;
            }
            if authoritative {
                state.settled.insert(call.call_block_id);
            }
            next
        };
        self.send(event);
    }

    fn send(&self, call: ToolProgress) {
        let _ = self.0.sender.send(Arc::new(WorkProgress {
            work: self.0.work.clone(),
            invocation_id: call.invocation_id.clone(),
            update: ProgressUpdate::Tool(call),
        }));
    }
}

fn bounded(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_owned();
    }
    let mut end = limit - '…'.len_utf8();
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

const ARGUMENT_SUMMARY_MAX_BYTES: usize = 256;

fn json_encoded_len(map: &serde_json::Map<String, serde_json::Value>) -> usize {
    struct Counter(usize);
    impl Write for Counter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0 += buf.len();
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut counter = Counter(0);
    let _ = serde_json::to_writer(&mut counter, map);
    counter.0
}

fn compact_string_entry(
    compacted: &mut serde_json::Map<String, serde_json::Value>,
    key: &str,
    text: &str,
) {
    compacted.insert(key.to_owned(), serde_json::Value::String(text.to_owned()));
    if json_encoded_len(compacted) <= ARGUMENT_SUMMARY_MAX_BYTES {
        return;
    }
    let mut cuts: Vec<usize> = text
        .char_indices()
        .skip(1)
        .take(ARGUMENT_SUMMARY_MAX_BYTES)
        .map(|(idx, _)| idx)
        .collect();
    if text.chars().nth(ARGUMENT_SUMMARY_MAX_BYTES).is_none() && !text.is_empty() {
        cuts.push(text.len());
    }
    let mut lo = 0usize;
    let mut hi = cuts.len();
    let mut best: Option<String> = None;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let cut = cuts[mid];
        let candidate = format!("{}…", &text[..cut]);
        compacted.insert(key.to_owned(), serde_json::Value::String(candidate.clone()));
        if json_encoded_len(compacted) <= ARGUMENT_SUMMARY_MAX_BYTES {
            best = Some(candidate);
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    if let Some(candidate) = best {
        compacted.insert(key.to_owned(), serde_json::Value::String(candidate));
    } else {
        compacted.remove(key);
    }
}

fn compact_object_summary(map: &serde_json::Map<String, serde_json::Value>) -> Option<String> {
    const PRIORITY_KEYS: &[&str] = &[
        "agent",
        "agent_id",
        "operation_id",
        "path",
        "command",
        "query",
        "pattern",
        "name",
        "id",
        "url",
        "prompt",
        "text",
        "content",
        "code",
    ];
    let mut compacted = serde_json::Map::new();
    for key in PRIORITY_KEYS {
        if let Some(val) = map.get(*key) {
            match val {
                serde_json::Value::String(s) => compact_string_entry(&mut compacted, key, s),
                other => {
                    compacted.insert((*key).to_owned(), other.clone());
                    if json_encoded_len(&compacted) > ARGUMENT_SUMMARY_MAX_BYTES {
                        compacted.remove(*key);
                    }
                }
            }
        }
    }
    for (key, val) in map {
        if compacted.contains_key(key) || PRIORITY_KEYS.contains(&key.as_str()) {
            continue;
        }
        match val {
            serde_json::Value::String(s) => compact_string_entry(&mut compacted, key, s),
            other => {
                compacted.insert(key.clone(), other.clone());
                if json_encoded_len(&compacted) > ARGUMENT_SUMMARY_MAX_BYTES {
                    compacted.remove(key);
                }
            }
        }
    }
    if compacted.is_empty() {
        return None;
    }
    serde_json::to_string(&compacted)
        .ok()
        .filter(|s| s.len() <= ARGUMENT_SUMMARY_MAX_BYTES)
}

/// Format a bounded JSON argument summary for progress snapshots and transcripts.
pub fn argument_summary(value: &serde_json::Value) -> String {
    struct Limited(Vec<u8>);
    impl Write for Limited {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let remaining = ARGUMENT_SUMMARY_MAX_BYTES.saturating_sub(self.0.len());
            if remaining == 0 {
                return Err(io::Error::other("argument preview full"));
            }
            let count = remaining.min(bytes.len());
            self.0.extend_from_slice(&bytes[..count]);
            Ok(count)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut output = Limited(Vec::with_capacity(ARGUMENT_SUMMARY_MAX_BYTES));
    let truncated = serde_json::to_writer(&mut output, value).is_err();
    if truncated
        && let serde_json::Value::Object(map) = value
        && let Some(valid_json) = compact_object_summary(map)
    {
        return valid_json;
    }
    let end = std::str::from_utf8(&output.0).map_or_else(|e| e.valid_up_to(), |_| output.0.len());
    let text = std::str::from_utf8(&output.0[..end]).expect("validated UTF-8");
    if truncated {
        bounded(&format!("{text}…"), ARGUMENT_SUMMARY_MAX_BYTES)
    } else {
        text.to_owned()
    }
}

impl tars_kernel::ports::ToolProgressPort for ToolReporter {
    fn waiting(&self, call: &ToolCallContext) {
        ToolReporter::waiting(self, call);
    }

    fn running(&self, call: &ToolCallContext) {
        ToolReporter::running(self, call);
    }

    fn returned(&self, call: &ToolCallContext, status: ToolResultStatus) {
        ToolReporter::returned(self, call, status);
    }

    fn record_permission_decision(
        &self,
        call: &ToolCallContext,
        invocation: &InvocationId,
        decision: tars_kernel::policy::PermissionDecision,
    ) {
        ToolReporter::record_permission_decision(self, call, invocation, decision);
    }

    fn compaction(
        &self,
        invocation: &InvocationId,
        progress: tars_kernel::history::CompactionProgress,
    ) {
        ToolReporter::compaction(self, invocation.clone(), progress);
    }

    fn spawn_blocking_erased(
        &self,
        operation: tars_kernel::ports::BoxedBlockingJob,
    ) -> tars_kernel::ports::BoxedBlockingJoin {
        let handle = ToolReporter::spawn_blocking(self, operation);
        Box::pin(async move {
            handle
                .await
                .map_err(|_| tars_kernel::ports::BlockingTaskError)
        })
    }
}

//! Built-in `recall` tool reading original material removed by compaction
//! or spilled to the session's artifact archive.
//!
//! Provides four call forms:
//! 1. List original blocks of a rewrite record by record ID (`id = "<record id>"`).
//! 2. Read full block text by block reference (`id = "<record id>/<block id>"`).
//! 3. Read full spilled tool output by artifact reference (`id = "artifact:<artifact id>"`).
//! 4. Search original blocks across all records (`query = "..."`).

mod query;
mod worker;

pub use query::{
    LiteralMatcher, MAX_OUTPUT_BYTES, Matcher, RegexMatcher, block_role_and_kind, cap_output,
    preview,
};

use super::runtime::CompactionRuntime;
use async_trait::async_trait;
use causa::kernel::{
    CallControl, Tool, ToolCallContext, ToolDefinition, ToolOutput, ToolResultPayload,
    ToolResultStatus, Truncation,
};
use query::{RecallParams, Request};
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use tars_kernel::definition::BuiltinTool;
use tars_kernel::policy::ToolPermissionClass;
use tars_kernel::ports::{ToolProgressPort, spawn_supervised_blocking};
use tars_kernel::tool::{ManagedTool, ReadOnlyManagedTool, ToolCallIntent, managed_tool_metadata};
use tokio_util::sync::CancellationToken;
use worker::{CancelOnDrop, Outcome, Worker, WorkerStop};

/// Name of the built-in recall tool advertised to models.
pub const TOOL_NAME: &str = BuiltinTool::Recall.name();

/// Model-facing description explaining what recall does and its call forms.
pub const TOOL_DESCRIPTION: &str = "\
Read back conversation material that compaction removed or oversized tool output spilled. \
id=<record id> lists its original blocks; id=<record id>/<block id> reads one block; \
id=artifact:<artifact id> reads a spilled tool output artifact. \
query searches all records, newest first (literal text, or a regex with regex=true). \
Ids come from tool spill notices, brief pointers, listings and search hits.";

fn failed(call: &ToolCallContext, error: impl Into<String>) -> ToolResultPayload {
    ToolResultPayload::new(
        call.call_block_id,
        ToolResultStatus::Failed,
        ToolOutput::new(serde_json::json!({ "error": error.into() })),
    )
}

fn stopped(call: &ToolCallContext, control: &CallControl) -> ToolResultPayload {
    let status = if control.is_cancelled() {
        ToolResultStatus::Cancelled
    } else {
        ToolResultStatus::TimedOut
    };
    ToolResultPayload::new(
        call.call_block_id,
        status,
        ToolOutput::new(serde_json::json!({
            "error": "operation stopped before obtaining a result"
        })),
    )
}

/// Optional synchronous test hook invoked right after `Running` is reported.
#[cfg(any(test, feature = "test-support"))]
pub type RecallTestGateHook = Arc<dyn Fn() + Send + Sync>;

/// The built-in recall tool implementation.
pub struct RecallTool {
    runtime: Arc<CompactionRuntime>,
    reporter: Arc<dyn ToolProgressPort>,
    timeout_secs: u64,
    /// Pauses the worker after it reports Running, so tests can stop a call in flight.
    #[cfg(any(test, feature = "test-support"))]
    gate: std::sync::Mutex<Option<RecallTestGateHook>>,
}

impl RecallTool {
    /// Construct a `RecallTool` bound to `runtime` and reporting progress through `reporter`.
    pub fn new(
        runtime: Arc<CompactionRuntime>,
        reporter: Arc<dyn ToolProgressPort>,
        timeout_secs: u64,
    ) -> Self {
        Self {
            runtime,
            reporter,
            timeout_secs,
            #[cfg(any(test, feature = "test-support"))]
            gate: std::sync::Mutex::new(None),
        }
    }

    /// Install or clear a test pause hook fired right after `Running` is reported.
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_test_gate(&self, hook: Option<RecallTestGateHook>) {
        *self.gate.lock().expect("recall gate lock") = hook;
    }

    fn finish(&self, call: &ToolCallContext, output: ToolResultPayload) -> ToolResultPayload {
        self.reporter.returned(call, output.status.clone());
        output
    }

    /// Execute `recall` as an internal read-only subcall without emitting
    /// `ToolProgressPort` entries or passing through `ToolBatchProcessor`.
    pub async fn execute_subcall(
        &self,
        arguments: serde_json::Value,
        control: &CallControl,
    ) -> Result<String, (ToolResultStatus, String)> {
        self.execute_inner(&arguments, control, None)
            .await
            .map(|(text, _)| text)
    }

    async fn execute_inner(
        &self,
        arguments: &serde_json::Value,
        control: &CallControl,
        call_ctx: Option<&ToolCallContext>,
    ) -> Result<(String, Truncation), (ToolResultStatus, String)> {
        if control.check().is_err() {
            let status = if control.is_cancelled() {
                ToolResultStatus::Cancelled
            } else {
                ToolResultStatus::TimedOut
            };
            return Err((
                status,
                "operation stopped before obtaining a result".to_owned(),
            ));
        }
        let params: RecallParams = serde_json::from_value(arguments.clone()).map_err(|error| {
            (
                ToolResultStatus::Failed,
                format!("invalid recall parameters: {error}"),
            )
        })?;
        let Some(store) = self.runtime.artifact_reader() else {
            return Err((
                ToolResultStatus::Failed,
                "history store is not available for this session".to_owned(),
            ));
        };
        let request = Request::parse(params, store.as_ref())
            .map_err(|error| (ToolResultStatus::Failed, error))?;

        // Next-layer pointers come from the live index; no record file is read.
        let entries = self.runtime.entries();
        let mut inserted = HashMap::new();
        for entry in &entries {
            for &block_id in &entry.inserted_block_ids {
                inserted.insert(block_id, entry.record_id.clone());
            }
        }

        let control = control.with_timeout(Duration::from_secs(self.timeout_secs));
        if let Some(call) = call_ctx {
            self.reporter.waiting(call);
        }
        let dropped = CancellationToken::new();
        let _cancel = CancelOnDrop(dropped.clone());
        let worker = Worker {
            store,
            entries,
            inserted,
            stop: WorkerStop {
                call: control.clone(),
                dropped,
            },
        };
        let reporter_for_worker = call_ctx.map(|call| (self.reporter.clone(), call.clone()));
        #[cfg(any(test, feature = "test-support"))]
        let gate = self.gate.lock().expect("recall gate lock").clone();
        let run_blocking = move || {
            if worker.stop.stopped() {
                return Outcome::Stopped;
            }
            if let Some((ref reporter, ref call_owned)) = reporter_for_worker {
                reporter.running(call_owned);
            }
            #[cfg(any(test, feature = "test-support"))]
            if let Some(gate) = gate {
                gate();
            }
            worker.run(request)
        };
        let task: Pin<Box<dyn Future<Output = Option<Outcome>> + Send>> = if call_ctx.is_some() {
            let join = spawn_supervised_blocking(self.reporter.as_ref(), run_blocking);
            Box::pin(async move { join.await.ok() })
        } else {
            let join = tokio::task::spawn_blocking(run_blocking);
            Box::pin(async move { join.await.ok() })
        };

        let deadline = async {
            match control.deadline() {
                Some(deadline) => tokio::time::sleep_until(deadline.into()).await,
                None => std::future::pending::<()>().await,
            }
        };
        let stop_err = || {
            let status = if control.is_cancelled() {
                ToolResultStatus::Cancelled
            } else {
                ToolResultStatus::TimedOut
            };
            Err((
                status,
                "operation stopped before obtaining a result".to_owned(),
            ))
        };
        tokio::select! {
            biased;
            _ = control.cancellation_token().cancelled() => stop_err(),
            _ = deadline => stop_err(),
            result = task => match result {
                Some(Outcome::Text(text)) => Ok(cap_output(text)),
                Some(Outcome::Failed(error)) => Err((ToolResultStatus::Failed, error)),
                Some(Outcome::Stopped) => stop_err(),
                None => Err((ToolResultStatus::Failed, "recall worker thread panicked".to_owned())),
            },
        }
    }
}

/// JSON Schema and description for the built-in `recall` tool.
pub fn recall_tool_definition() -> ToolDefinition {
    ToolDefinition::new(
        TOOL_NAME,
        TOOL_DESCRIPTION,
        serde_json::json!({
            "type": "object",
            "properties": {
                "id": { "type": "string", "description": "Record id, <record id>/<block id>, or artifact:<artifact id>." },
                "query": { "type": "string", "description": "Text to search for, per line." },
                "regex": { "type": "boolean", "description": "Query is a regex. Default false." },
                "case_sensitive": { "type": "boolean", "description": "Default false." },
                "offset": { "type": "integer", "minimum": 0, "description": "Blocks to skip in a listing, characters to skip in a read." },
                "limit": { "type": "integer", "minimum": 1, "description": "Listing: blocks (max 200). Read: characters (max 12000). Search: hits (max 20)." },
                "context": { "type": "integer", "minimum": 0, "maximum": 3, "description": "Neighbouring blocks to show around each search hit." },
                "role": { "type": "string", "enum": ["user", "assistant", "system", "tool"] },
                "kind": { "type": "string", "enum": ["message", "tool_call", "tool_result", "tool_change"] }
            },
            "additionalProperties": false
        }),
    )
}

#[async_trait]
impl ManagedTool for RecallTool {
    fn classify(&self, _arguments: &serde_json::Value) -> ToolCallIntent {
        ToolCallIntent {
            class: ToolPermissionClass::KnownReadOnly,
            command_subject: None,
        }
    }
}

#[async_trait]
impl Tool for RecallTool {
    fn definition(&self) -> ToolDefinition {
        recall_tool_definition()
    }

    fn metadata(&self) -> causa::kernel::ToolMetadata {
        managed_tool_metadata(Arc::new(ReadOnlyManagedTool))
    }

    async fn execute(
        &self,
        call: &ToolCallContext,
        control: &CallControl,
        _store: Option<&dyn causa::kernel::ArtifactStore>,
    ) -> ToolResultPayload {
        let payload = match self
            .execute_inner(&call.input.arguments, control, Some(call))
            .await
        {
            Ok((text, truncation)) => {
                let mut output = ToolOutput::new(serde_json::Value::String(text));
                output.truncation = truncation;
                ToolResultPayload::new(call.call_block_id, ToolResultStatus::Succeeded, output)
            }
            Err((ToolResultStatus::Cancelled | ToolResultStatus::TimedOut, _)) => {
                stopped(call, control)
            }
            Err((_, error)) => failed(call, error),
        };
        self.finish(call, payload)
    }
}

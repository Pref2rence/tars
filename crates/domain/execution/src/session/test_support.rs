//! Shared scripted gateway fixtures used by streaming progress and application tests.

use causa::kernel::{
    CallControl, ModelGateway, ModelInvokeError, ModelInvokeErrorKind, ModelItem, ModelOutput,
    ModelRequest, ModelResponse, ModelStopReason, ModelStream, StreamDelta,
};
use causa::runtime::{ToolExecutor, ToolExecutorOptions, TurnRunner};
use futures_util::StreamExt;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tokio::sync::Notify;

/// Terminal behavior scripted for [`ScriptGateway`].
#[derive(Clone, Copy)]
pub enum Ending {
    /// Emit `StreamDelta::Done` after all scripted deltas.
    Complete,
    /// Emit `StreamDelta::Error` after all scripted deltas.
    Error,
    /// Terminate the stream abruptly with `None` (EOF without `Done`).
    Eof,
}

/// Configurable mock [`ModelGateway`] streaming fixed deltas and ending behavior.
pub struct ScriptGateway {
    /// Pre-scripted deltas streamed in order before reaching [`Self::ending`].
    pub deltas: Vec<StreamDelta>,
    /// Terminal event emitted after `deltas`.
    pub ending: Ending,
    /// Optional barrier awaited before emitting the terminal event.
    pub release: Option<Arc<Notify>>,
    /// Counter incremented on every `stream` call.
    pub calls: Arc<AtomicUsize>,
}

#[async_trait::async_trait]
impl ModelGateway for ScriptGateway {
    async fn invoke(
        &self,
        _: &ModelRequest,
        _: &CallControl,
    ) -> Result<ModelOutput, ModelInvokeError> {
        panic!("Session must use gateway.stream through run_streaming");
    }

    async fn stream(
        &self,
        _: &ModelRequest,
        _: &CallControl,
    ) -> Result<ModelStream, ModelInvokeError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let release = self.release.clone();
        let ending = self.ending;
        Ok(Box::pin(
            futures_util::stream::iter(self.deltas.clone()).chain(
                futures_util::stream::once(async move {
                    if let Some(release) = release {
                        release.notified().await;
                    }
                    match ending {
                        Ending::Complete => Some(StreamDelta::Done {
                            final_output: final_output(),
                        }),
                        Ending::Error => Some(StreamDelta::Error {
                            error: ModelInvokeError::new(
                                ModelInvokeErrorKind::Permanent,
                                "script stream failure",
                            ),
                        }),
                        Ending::Eof => None,
                    }
                })
                .filter_map(futures_util::future::ready),
            ),
        ))
    }
}

/// Deterministic `ModelOutput` emitted when [`Ending::Complete`] finishes.
pub fn final_output() -> ModelOutput {
    ModelOutput::new(
        ModelResponse {
            items: vec![ModelItem::text("authoritative saved output")],
        },
        ModelStopReason::EndTurn,
    )
}

/// Build a `TurnRunner` backed by `gateway` and an empty `ToolExecutor`.
pub fn runner(gateway: ScriptGateway) -> Arc<TurnRunner> {
    Arc::new(TurnRunner::new(
        Arc::new(gateway),
        Arc::new(ToolExecutor::new(vec![], ToolExecutorOptions::default()).unwrap()),
    ))
}

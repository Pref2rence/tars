//! Opportunistic background warmup of [`LazySandbox`] and [`SearchRuntime`]
//! while waiting for an LLM response.

use async_trait::async_trait;
use causa::kernel::{
    CallControl, ModelGateway, ModelInvokeError, ModelOutput, ModelRequest, ModelStream,
};
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tars_sandbox::LazySandbox;
use tars_tools::SearchRuntime;

/// Minimum LLM wait time before triggering background sandbox probing.
///
/// Short local mock turns (`BM02-B`) finish well below this threshold and never
/// spawn a probe; real network LLM calls wait past it and hide the ~40 ms
/// one-time OS sandbox canary probe behind model TTFT.
const DEFAULT_WARMUP_DELAY: Duration = Duration::from_millis(15);

#[cfg(test)]
type ProbeFn = Arc<dyn Fn() + Send + Sync>;

/// [`ModelGateway`] wrapper that triggers a single background `LazySandbox`
/// and `SearchRuntime` (`rg`) warmup if an upstream model call is still
/// waiting past a short delay.
#[derive(Clone)]
pub(crate) struct SandboxWarmupGateway {
    inner: Arc<dyn ModelGateway>,
    sandbox: LazySandbox,
    search: Option<Arc<SearchRuntime>>,
    delay: Duration,
    started: Arc<AtomicBool>,
    #[cfg(test)]
    probe_override: Option<ProbeFn>,
}

impl std::fmt::Debug for SandboxWarmupGateway {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SandboxWarmupGateway")
            .field("delay", &self.delay)
            .field("probed", &self.sandbox.is_probed())
            .field(
                "rg_resolved",
                &self.search.as_ref().map(|sr| sr.is_rg_resolved()),
            )
            .field("started", &self.started.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl SandboxWarmupGateway {
    /// Wrap `inner` so slow model responses warm `sandbox` and `search` in the background.
    pub(crate) fn new(
        inner: Arc<dyn ModelGateway>,
        sandbox: LazySandbox,
        search: Option<Arc<SearchRuntime>>,
    ) -> Self {
        Self {
            inner,
            sandbox,
            search,
            delay: DEFAULT_WARMUP_DELAY,
            started: Arc::new(AtomicBool::new(false)),
            #[cfg(test)]
            probe_override: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_delay_and_probe(
        inner: Arc<dyn ModelGateway>,
        sandbox: LazySandbox,
        delay: Duration,
        probe_override: ProbeFn,
    ) -> Self {
        Self {
            inner,
            sandbox,
            search: None,
            delay,
            started: Arc::new(AtomicBool::new(false)),
            probe_override: Some(probe_override),
        }
    }

    fn is_warmed(&self) -> bool {
        self.sandbox.is_probed() && self.search.as_ref().is_none_or(|sr| sr.is_rg_resolved())
    }

    fn spawn_warmup_if_needed(&self) {
        if self.is_warmed() || self.started.swap(true, Ordering::AcqRel) {
            return;
        }
        let sandbox = self.sandbox.clone();
        let search = self.search.clone();
        #[cfg(test)]
        let probe_override = self.probe_override.clone();
        drop(tokio::task::spawn_blocking(move || {
            #[cfg(test)]
            if let Some(probe) = probe_override {
                probe();
                return;
            }
            if !sandbox.is_probed() {
                let _ = sandbox.get_or_probe();
            }
            if let Some(search) = search {
                search.warmup_rg();
            }
        }));
    }

    async fn run_with_warmup<F, T>(&self, fut: F) -> T
    where
        F: Future<Output = T>,
    {
        if self.is_warmed() || self.started.load(Ordering::Acquire) {
            return fut.await;
        }
        tokio::pin!(fut);
        let sleep = tokio::time::sleep(self.delay);
        tokio::pin!(sleep);
        tokio::select! {
            biased;
            result = &mut fut => result,
            () = &mut sleep => {
                self.spawn_warmup_if_needed();
                fut.await
            }
        }
    }
}

#[async_trait]
impl ModelGateway for SandboxWarmupGateway {
    async fn invoke(
        &self,
        request: &ModelRequest,
        control: &CallControl,
    ) -> Result<ModelOutput, ModelInvokeError> {
        self.run_with_warmup(self.inner.invoke(request, control))
            .await
    }

    async fn stream(
        &self,
        request: &ModelRequest,
        control: &CallControl,
    ) -> Result<ModelStream, ModelInvokeError> {
        self.run_with_warmup(self.inner.stream(request, control))
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use causa::kernel::{
        ContextFrame, InvocationId, ModelItem, ModelRef, ModelResponse, ModelStopReason, RoundId,
        StreamDelta, TurnId,
    };
    use std::sync::atomic::AtomicUsize;
    use tars_sandbox::Sandbox;
    use tars_sandbox::test_support::RecordingBackend;
    use tokio::sync::Notify;
    use tokio_util::sync::CancellationToken;

    fn test_request() -> ModelRequest {
        ModelRequest::new(
            InvocationId {
                turn_id: TurnId::new("turn-1"),
                round_id: RoundId(0),
            },
            ContextFrame { blocks: vec![] },
            ModelRef::new("test-model"),
        )
    }

    fn ok_output(text: &str) -> ModelOutput {
        ModelOutput::new(
            ModelResponse {
                items: vec![ModelItem::text(text)],
            },
            ModelStopReason::EndTurn,
        )
    }

    struct DelayedGateway {
        delay: Duration,
    }

    #[async_trait]
    impl ModelGateway for DelayedGateway {
        async fn invoke(
            &self,
            _request: &ModelRequest,
            _control: &CallControl,
        ) -> Result<ModelOutput, ModelInvokeError> {
            if !self.delay.is_zero() {
                tokio::time::sleep(self.delay).await;
            }
            Ok(ok_output("ok"))
        }

        async fn stream(
            &self,
            _request: &ModelRequest,
            _control: &CallControl,
        ) -> Result<ModelStream, ModelInvokeError> {
            if !self.delay.is_zero() {
                tokio::time::sleep(self.delay).await;
            }
            let output = ok_output("ok");
            Ok(Box::pin(futures_util::stream::iter([StreamDelta::Done {
                final_output: output,
            }])))
        }
    }

    #[tokio::test]
    async fn fast_response_does_not_trigger_warmup_probe() {
        let count = Arc::new(AtomicUsize::new(0));
        let probe_count = count.clone();
        let gateway = SandboxWarmupGateway::with_delay_and_probe(
            Arc::new(DelayedGateway {
                delay: Duration::from_millis(1),
            }),
            LazySandbox::platform(),
            Duration::from_millis(50),
            Arc::new(move || {
                probe_count.fetch_add(1, Ordering::SeqCst);
            }),
        );
        let control = CallControl::new(CancellationToken::new(), None);
        let out = gateway.invoke(&test_request(), &control).await.unwrap();
        assert_eq!(out.stop_reason, ModelStopReason::EndTurn);
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(count.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn slow_stream_and_invoke_trigger_warmup_once() {
        let count = Arc::new(AtomicUsize::new(0));
        let done = Arc::new(Notify::new());
        let probe_count = count.clone();
        let probe_done = done.clone();
        let gateway = SandboxWarmupGateway::with_delay_and_probe(
            Arc::new(DelayedGateway {
                delay: Duration::from_millis(40),
            }),
            LazySandbox::platform(),
            Duration::from_millis(5),
            Arc::new(move || {
                probe_count.fetch_add(1, Ordering::SeqCst);
                probe_done.notify_one();
            }),
        );
        let control = CallControl::new(CancellationToken::new(), None);
        let _stream = gateway.stream(&test_request(), &control).await.unwrap();
        tokio::time::timeout(Duration::from_secs(1), done.notified())
            .await
            .expect("warmup probe should run during slow stream");
        assert_eq!(count.load(Ordering::SeqCst), 1);

        // A subsequent slow invoke must not re-trigger the warmup probe.
        let out = gateway.invoke(&test_request(), &control).await.unwrap();
        assert_eq!(out.stop_reason, ModelStopReason::EndTurn);
        tokio::time::sleep(Duration::from_millis(15)).await;
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn already_probed_sandbox_skips_warmup_even_on_slow_response() {
        let count = Arc::new(AtomicUsize::new(0));
        let probe_count = count.clone();
        let err = Sandbox::open_with(Box::new(RecordingBackend::unavailable())).unwrap_err();
        let probed = LazySandbox::from_result(Err(err));
        let gateway = SandboxWarmupGateway::with_delay_and_probe(
            Arc::new(DelayedGateway {
                delay: Duration::from_millis(25),
            }),
            probed,
            Duration::from_millis(1),
            Arc::new(move || {
                probe_count.fetch_add(1, Ordering::SeqCst);
            }),
        );
        let control = CallControl::new(CancellationToken::new(), None);
        let out = gateway.invoke(&test_request(), &control).await.unwrap();
        assert_eq!(out.stop_reason, ModelStopReason::EndTurn);
        tokio::time::sleep(Duration::from_millis(15)).await;
        assert_eq!(count.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn slow_response_warms_search_runtime_rg_resolution() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let workspace = {
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
            {
                tars_tools::workspace::Workspace::open(&root).unwrap()
            }
            #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
            {
                tars_tools::workspace::Workspace::detached_for_command_tests()
            }
        };
        let err = Sandbox::open_with(Box::new(RecordingBackend::unavailable())).unwrap_err();
        let search = SearchRuntime::bind_with_sandbox(workspace, &root, None, Err(err)).unwrap();
        assert!(!search.is_rg_resolved());

        let gateway = SandboxWarmupGateway {
            inner: Arc::new(DelayedGateway {
                delay: Duration::from_millis(30),
            }),
            sandbox: search.shared_sandbox(),
            search: Some(search.clone()),
            delay: Duration::from_millis(2),
            started: Arc::new(AtomicBool::new(false)),
            probe_override: None,
        };
        let control = CallControl::new(CancellationToken::new(), None);
        let out = gateway.invoke(&test_request(), &control).await.unwrap();
        assert_eq!(out.stop_reason, ModelStopReason::EndTurn);

        for _ in 0..40 {
            if search.is_rg_resolved() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(search.is_rg_resolved());
    }
}

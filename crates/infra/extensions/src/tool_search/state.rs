//! Per-agent monotonically additive activation state for deferred tools.

use causa::kernel::{ContextBlock, current_tools};
use std::collections::HashSet;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use tars_kernel::definition::BuiltinTool;

#[derive(Debug, Default)]
struct Inner {
    ordered: Vec<String>,
    set: HashSet<String>,
}

/// Thread-safe per-agent set of activated deferred tool names.
///
/// Activations are monotonically additive and preserve append order so
/// re-bound tool surfaces remain deterministic and prompt-cache friendly
/// (including OpenAI Responses' additive-only `additional_tools` contract).
#[derive(Debug, Default)]
pub struct ActivatedToolsState {
    inner: Mutex<Inner>,
    version: AtomicU64,
}

impl ActivatedToolsState {
    /// Construct an empty activation state with version `0`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Monotonic counter incremented whenever at least one new tool name is activated.
    pub fn version(&self) -> u64 {
        self.version.load(Ordering::SeqCst)
    }

    /// Whether `name` is currently active for this agent.
    pub fn is_active(&self, name: &str) -> bool {
        self.inner
            .lock()
            .expect("activated tools lock")
            .set
            .contains(name)
    }

    /// Number of activated tool names currently tracked.
    pub fn len(&self) -> usize {
        self.inner
            .lock()
            .expect("activated tools lock")
            .ordered
            .len()
    }

    /// Whether no deferred tools have been activated yet.
    pub fn is_empty(&self) -> bool {
        self.inner
            .lock()
            .expect("activated tools lock")
            .ordered
            .is_empty()
    }

    /// Snapshot activated tool names in deterministic append order.
    pub fn ordered_names(&self) -> Vec<String> {
        self.inner
            .lock()
            .expect("activated tools lock")
            .ordered
            .clone()
    }

    /// Activate one tool name if not already active.
    ///
    /// Returns `true` if the tool was newly activated (and increments [`Self::version`]).
    pub fn activate(&self, name: &str) -> bool {
        let mut guard = self.inner.lock().expect("activated tools lock");
        if guard.set.insert(name.to_owned()) {
            guard.ordered.push(name.to_owned());
            self.version.fetch_add(1, Ordering::SeqCst);
            true
        } else {
            false
        }
    }

    /// Atomically activate `names` in order, returning `(newly_activated, already_active)`.
    ///
    /// Duplicate entries inside `names` are only processed once. Increments
    /// [`Self::version`] at most once if any tool is newly activated.
    pub fn activate_many<'a>(
        &self,
        names: impl IntoIterator<Item = &'a str>,
    ) -> (Vec<String>, Vec<String>) {
        let mut guard = self.inner.lock().expect("activated tools lock");
        let mut seen_in_call = HashSet::new();
        let mut activated = Vec::new();
        let mut already_active = Vec::new();
        for name in names {
            if !seen_in_call.insert(name) {
                continue;
            }
            if guard.set.insert(name.to_owned()) {
                guard.ordered.push(name.to_owned());
                activated.push(name.to_owned());
            } else {
                already_active.push(name.to_owned());
            }
        }
        if !activated.is_empty() {
            self.version.fetch_add(1, Ordering::SeqCst);
        }
        (activated, already_active)
    }

    /// Seed activation state from an iterator of tool names, preserving order.
    ///
    /// Built-in tool names are ignored when `skip_builtins` is handled by callers;
    /// this method inserts all unseen names monotonically.
    pub fn seed_from_tool_names<I, S>(&self, names: I) -> usize
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut guard = self.inner.lock().expect("activated tools lock");
        let mut added = 0;
        for name in names {
            let owned = name.into();
            if guard.set.insert(owned.clone()) {
                guard.ordered.push(owned);
                added += 1;
            }
        }
        if added > 0 {
            self.version.fetch_add(1, Ordering::SeqCst);
        }
        added
    }

    /// Restore activated non-built-in tools from `causa::kernel::current_tools(blocks)`.
    ///
    /// Called on session/subagent reopen and after compaction so previously
    /// activated MCP tools stay callable without re-searching.
    pub fn sync_from_context(&self, blocks: &[ContextBlock]) -> usize {
        let names = current_tools(blocks)
            .into_iter()
            .map(|tool| tool.name)
            .filter(|name| !BuiltinTool::is_builtin_name(name));
        self.seed_from_tool_names(names)
    }
}

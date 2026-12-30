//! Per-agent activation state for deferred tools.

use crate::mcp::ClientToolBudget;
use causa::kernel::{ContextBlock, current_tools};
use std::collections::{BTreeMap, HashSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use tars_kernel::definition::BuiltinTool;

#[derive(Debug, Default)]
struct Inner {
    ordered: Vec<String>,
    set: HashSet<String>,
    windows: BTreeMap<String, Window>,
}

#[derive(Debug, Default)]
struct Window {
    dynamic: HashSet<String>,
    pins: Vec<String>,
    recent: Vec<String>,
    limit: usize,
}

impl Window {
    fn touch(&mut self, name: &str) {
        self.recent.retain(|n| n != name);
        self.recent.push(name.to_owned());
    }
}

#[derive(Default)]
pub(super) struct Activation {
    pub added: Vec<String>,
    pub active: Vec<String>,
    pub evicted: Vec<String>,
    pub skipped: Vec<String>,
}

impl Inner {
    fn remove(&mut self, name: &str) {
        self.set.remove(name);
        self.ordered.retain(|n| n != name);
    }

    fn insert(&mut self, name: &str) -> bool {
        if !self.set.insert(name.to_owned()) {
            return false;
        }
        self.ordered.push(name.to_owned());
        true
    }
}

/// Per-agent bindings. Recency is independent of display order, so a call
/// that only refreshes recency never rewrites the provider tool list.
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

    /// Monotonic counter incremented when bindings change.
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

    /// Apply client preferences only to filtered names actually exposed by this server.
    pub fn configure_budget<'a>(
        &self,
        server: &str,
        budget: &ClientToolBudget,
        names: impl Iterator<Item = &'a str>,
    ) {
        let mut dynamic: HashSet<_> = names.map(str::to_owned).collect();
        let pins: Vec<_> = budget
            .pinned
            .iter()
            .map(|n| format!("mcp_{server}_{n}"))
            .filter(|n| dynamic.remove(n))
            .collect();
        let limit = usize::from(budget.max_dynamic);
        let mut inner = self.inner.lock().expect("activated tools lock");
        let mut old = inner.windows.remove(server).unwrap_or_default();
        let before = inner.ordered.clone();
        for name in old.dynamic.iter().chain(&old.pins) {
            if !dynamic.contains(name) && !pins.contains(name) {
                inner.remove(name);
            }
        }
        old.recent.retain(|n| dynamic.contains(n));
        let mut recent = old.recent;
        for name in &inner.ordered {
            if dynamic.contains(name) && !recent.contains(name) {
                recent.push(name.clone());
            }
        }
        for name in recent.drain(..recent.len().saturating_sub(limit)) {
            inner.remove(&name);
        }
        for name in &pins {
            inner.insert(name);
        }
        inner.windows.insert(
            server.to_owned(),
            Window {
                dynamic,
                pins,
                recent,
                limit,
            },
        );
        if before != inner.ordered {
            self.version.fetch_add(1, Ordering::SeqCst);
        }
    }

    pub(super) fn record_use(&self, name: &str) -> bool {
        let mut inner = self.inner.lock().expect("activated tools lock");
        if !inner.set.contains(name) {
            return false;
        }
        if let Some(w) = inner
            .windows
            .values_mut()
            .find(|w| w.dynamic.contains(name))
        {
            w.touch(name);
        }
        true
    }

    /// Activate one tool name if not already active.
    pub fn activate(&self, name: &str) -> bool {
        !self.activate_batch([name]).added.is_empty()
    }

    // Keep the highest ranked names when a single query exceeds a server's
    // capacity. Never advertise a match that this same batch displaced.
    pub(super) fn activate_batch<'a>(
        &self,
        names: impl IntoIterator<Item = &'a str>,
    ) -> Activation {
        let mut inner = self.inner.lock().expect("activated tools lock");
        let mut result = Activation::default();
        let mut seen = HashSet::new();
        let names: Vec<_> = names.into_iter().filter(|n| seen.insert(*n)).collect();
        // Protect existing exact matches even if they occur late in this query.
        let protected: HashSet<_> = inner
            .windows
            .values()
            .flat_map(|w| {
                names
                    .iter()
                    .copied()
                    .filter(|n| w.dynamic.contains(*n))
                    .take(w.limit)
            })
            .collect();
        for name in names {
            if let Some(w) = inner
                .windows
                .values_mut()
                .find(|w| w.dynamic.contains(name))
            {
                if !protected.contains(name) {
                    result.skipped.push(name.to_owned());
                    continue;
                }
                w.touch(name);
                if w.recent.len() > w.limit {
                    let index = w
                        .recent
                        .iter()
                        .position(|n| !protected.contains(n.as_str()))
                        .expect("at most limit tools protected per server");
                    let evicted = w.recent.remove(index);
                    inner.remove(&evicted);
                    result.evicted.push(evicted);
                }
            }
            if inner.insert(name) {
                result.added.push(name.to_owned());
            } else {
                result.active.push(name.to_owned());
            }
        }
        if !result.added.is_empty() {
            self.version.fetch_add(1, Ordering::SeqCst);
        }
        result
    }

    /// Seed activation state from an iterator of tool names, preserving order.
    ///
    /// Once a budget is live, the preceding round's context must never
    /// resurrect a tool removed by a just-completed search.
    pub fn seed_from_tool_names<I, S>(&self, names: I) -> usize
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut guard = self.inner.lock().expect("activated tools lock");
        let mut added = 0;
        for name in names {
            let owned = name.into();
            if !guard.windows.values().any(|w| w.dynamic.contains(&owned)) && guard.insert(&owned) {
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

//! Thread-safe coalescing reminder queue for asynchronous or push-driven
//! runtime signals (such as future LSP diagnostics).

use super::types::{ReminderContributor, ReminderItem, ReminderRoundContext};
use std::collections::HashMap;
use std::fmt;
use std::sync::Mutex;

struct QueuedEntry {
    seq: u64,
    item: ReminderItem,
}

#[derive(Default)]
struct QueueState {
    next_seq: u64,
    unkeyed: Vec<QueuedEntry>,
    keyed: HashMap<String, QueuedEntry>,
}

/// Thread-safe queue of pending [`ReminderItem`] entries with optional
/// key-based coalescing.
///
/// Pushing an item with `Some(coalesce_key)` replaces any still-pending item
/// sharing that key so rapid asynchronous updates (for example, repeated
/// diagnostics for the same file) collapse to only the latest snapshot before
/// the next model round.
#[derive(Default)]
pub struct CoalescedReminderQueue {
    state: Mutex<QueueState>,
}

impl CoalescedReminderQueue {
    /// Create an empty [`CoalescedReminderQueue`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Enqueue `item`, ignoring empty items (where [`ReminderItem::is_empty`]
    /// is `true`).
    ///
    /// When `coalesce_key` is `Some(key)`, any previously queued entry with
    /// the same key is overwritten with the newer item and sequence number.
    pub fn push(&self, coalesce_key: Option<String>, item: ReminderItem) {
        if item.is_empty() {
            return;
        }
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let seq = state.next_seq;
        state.next_seq = state.next_seq.saturating_add(1);
        let entry = QueuedEntry { seq, item };
        match coalesce_key {
            Some(key) => {
                state.keyed.insert(key, entry);
            }
            None => {
                state.unkeyed.push(entry);
            }
        }
    }

    /// Remove a pending keyed item by `coalesce_key`, returning `true` if an
    /// entry was present and removed.
    pub fn remove_key(&self, coalesce_key: &str) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.keyed.remove(coalesce_key).is_some()
    }

    /// Return the number of pending items currently queued.
    pub fn pending_len(&self) -> usize {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.unkeyed.len() + state.keyed.len()
    }

    /// Return `true` when no pending items are queued.
    pub fn is_empty(&self) -> bool {
        self.pending_len() == 0
    }

    /// Drain all pending items sorted deterministically by
    /// `(priority.rank(), seq)`.
    pub fn drain(&self) -> Vec<ReminderItem> {
        let mut entries = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.unkeyed.is_empty() && state.keyed.is_empty() {
                return Vec::new();
            }
            let unkeyed = std::mem::take(&mut state.unkeyed);
            let keyed = std::mem::take(&mut state.keyed);
            let mut combined = Vec::with_capacity(unkeyed.len() + keyed.len());
            combined.extend(unkeyed);
            combined.extend(keyed.into_values());
            combined
        };
        entries.sort_by_key(|entry| (entry.item.priority.rank(), entry.seq));
        entries.into_iter().map(|entry| entry.item).collect()
    }
}

impl fmt::Debug for CoalescedReminderQueue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CoalescedReminderQueue")
            .field("pending_len", &self.pending_len())
            .finish()
    }
}

impl ReminderContributor for CoalescedReminderQueue {
    fn name(&self) -> &'static str {
        "coalesced_reminder_queue"
    }

    fn collect(&self, _ctx: &ReminderRoundContext, items: &mut Vec<ReminderItem>) {
        items.extend(self.drain());
    }
}

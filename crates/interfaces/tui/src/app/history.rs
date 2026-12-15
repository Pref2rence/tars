//! The expanded conversation shown before the current Context, loaded lazily.
//!
//! The current Context's leading blocks that a rewrite inserted (the tool
//! declaration and the brief) stand for older conversation. A core
//! [`ExpansionCursor`] expands them newest first and stops at each record it
//! needs; the view reads that record in a background job only when the screen
//! is not full or the user scrolled to the top. Opening reads no record. A
//! rewrite made during the session supplies its records in memory; the view
//! rebuilds from the new history run and replays known records synchronously.

use crate::transcript::{Rows, Transcript, TranscriptSegment};
use causa::kernel::{BlockId, ContextBlock};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use tars_context::compact::{
    BlockStatus, ExpansionCursor, ExpansionStep, HistoryRecord, HistoryRecordEntry, HistoryTrigger,
};

/// One request to read a record the expansion needs next.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HistoryRead {
    /// Canonical identity of the record to read.
    pub(crate) record: String,
}

/// One displayed part of the history, in reading order.
enum Piece {
    /// Expanded original blocks.
    Rows(Arc<Transcript>),
    /// Where one rewrite's brief stood: after the originals it replaced.
    Divider {
        trigger: HistoryTrigger,
        estimates: Option<(u64, u64)>,
    },
    /// A record that cannot be read; loading continues with older ones.
    Unreadable,
}

/// The expansion cursor plus the pieces it produced so far.
pub(crate) struct HistoryView {
    cursor: Option<ExpansionCursor>,
    /// Displayed pieces, oldest first.
    pieces: Vec<Piece>,
    /// Number of index entries the view knows about.
    known: usize,
    /// Rewrite records supplied or loaded so far.
    records: HashMap<String, Arc<HistoryRecord>>,
    /// Record the cursor waits for whose read was not started yet.
    needed: Option<String>,
    loading: Option<String>,
    want_earlier: bool,
    finished: bool,
    display: Option<Arc<Transcript>>,
    display_stale: bool,
    /// Whether the record index was already taken for this open instance.
    opened: bool,
}

impl Default for HistoryView {
    fn default() -> Self {
        Self::new()
    }
}

impl HistoryView {
    pub(crate) fn new() -> Self {
        Self {
            cursor: None,
            pieces: Vec::new(),
            known: 0,
            records: HashMap::new(),
            needed: None,
            loading: None,
            want_earlier: false,
            finished: false,
            display: None,
            display_stale: false,
            opened: false,
        }
    }

    /// Forget every loaded piece; called when an instance is opened or closed.
    pub(crate) fn clear(&mut self) {
        *self = Self::new();
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.known == 0 || (self.finished && self.pieces.is_empty())
    }

    /// Number of listed records not read yet.
    pub(crate) fn earlier(&self) -> usize {
        match &self.cursor {
            Some(cursor) if !self.finished => cursor.unread(),
            _ => 0,
        }
    }

    /// Whether older conversation remains to be loaded.
    pub(crate) fn has_earlier(&self) -> bool {
        self.cursor.is_some() && !self.finished
    }

    pub(crate) fn loading(&self) -> bool {
        self.loading.is_some()
    }

    /// Whether a scroll reached the top and asked for earlier conversation.
    pub(crate) fn wants_earlier(&self) -> bool {
        self.want_earlier
    }

    /// Whether any history row is already part of the display.
    ///
    /// Used to decide whether an earlier read must keep the visible rows in
    /// place: the first read only adds content below the header.
    pub(crate) fn has_loaded(&self) -> bool {
        !self.pieces.is_empty()
    }

    pub(crate) fn request_earlier(&mut self) {
        self.want_earlier = true;
    }

    /// The next record to read, or none when the display is satisfied.
    ///
    /// Earlier conversation is read only when the screen is not full or the
    /// user scrolled to the top of the loaded conversation.
    pub(crate) fn next_read(&mut self, fill_screen: bool) -> Option<HistoryRead> {
        self.supply_needed_if_cached();
        if self.loading.is_some() || !self.has_earlier() {
            return None;
        }
        let wanted = fill_screen || self.want_earlier;
        self.want_earlier = false;
        if !wanted {
            return None;
        }
        self.supply_needed_if_cached();
        let record = match self.needed.take() {
            Some(record) => record,
            None => self.advance()?,
        };
        self.loading = Some(record.clone());
        self.display_stale = true;
        Some(HistoryRead { record })
    }

    /// Continue the expansion with one read record.
    pub(crate) fn insert_loaded(&mut self, record: HistoryRecord) {
        let id = record.record_id.clone();
        let arc = Arc::new(record);
        self.records.insert(id.clone(), arc.clone());
        if self.loading.as_deref() == Some(&id) {
            self.loading = None;
            if let Some(cursor) = &mut self.cursor {
                cursor.supply_arc(&id, Ok(arc));
            }
            self.needed = self.advance();
            self.display_stale = true;
        }
        self.supply_needed_if_cached();
    }

    /// Continue the expansion past one record that cannot be read.
    pub(crate) fn mark_unreadable(&mut self, record: &str, error: String) {
        if self.loading.as_deref() == Some(record) {
            self.loading = None;
            if let Some(cursor) = &mut self.cursor {
                cursor.supply_arc(record, Err(error));
            }
            self.needed = self.advance();
            self.display_stale = true;
            self.supply_needed_if_cached();
        }
    }

    fn supply_needed_if_cached(&mut self) {
        while let Some(record_id) = self.needed.take() {
            if let Some(record) = self.records.get(&record_id).cloned() {
                if let Some(cursor) = &mut self.cursor {
                    cursor.supply_arc(&record_id, Ok(record));
                }
                self.needed = self.advance();
                self.display_stale = true;
            } else {
                self.needed = Some(record_id);
                break;
            }
        }
    }

    /// Abandon a read whose adapter disappeared; the record is read again later.
    pub(crate) fn cancel_read(&mut self) {
        if let Some(record) = self.loading.take() {
            self.needed = Some(record);
            self.supply_needed_if_cached();
        }
        self.display_stale = true;
    }

    /// Take the record's current index together with the Context it matches.
    ///
    /// `prefix` is the Context's leading blocks that a rewrite inserted and
    /// `records` are rewrite records supplied in memory. Any refresh that
    /// changes the index rebuilds the cursor from the new history run and
    /// replays known records synchronously (no I/O), stopping at the first
    /// record it does not have. Returns whether the history was rebuilt.
    pub(crate) fn refresh(
        &mut self,
        index: Vec<HistoryRecordEntry>,
        prefix: Vec<ContextBlock>,
        live_tail_ids: &HashSet<BlockId>,
        records: &[Arc<HistoryRecord>],
    ) -> bool {
        for record in records {
            self.records
                .insert(record.record_id.clone(), record.clone());
        }
        if self.opened && index.len() <= self.known {
            // Unchanged, or a stale snapshot that cannot remove a record.
            return false;
        }
        self.opened = true;
        self.cursor = Some(ExpansionCursor::new_for_prefix(
            &prefix,
            index.clone(),
            live_tail_ids,
        ));
        self.pieces.clear();
        self.loading = None;
        self.finished = false;
        self.needed = self.advance();
        self.known = index.len();
        self.display_stale = true;
        self.supply_needed_if_cached();
        true
    }

    /// Run the cursor until it needs a record, prepending what it produced.
    fn advance(&mut self) -> Option<String> {
        let cursor = self.cursor.as_mut()?;
        let mut blocks = Vec::new();
        let mut newest_first = Vec::new();
        let flush = |blocks: &mut Vec<ContextBlock>, pieces: &mut Vec<Piece>| {
            if !blocks.is_empty() {
                blocks.reverse();
                pieces.push(Piece::Rows(Arc::new(Transcript::from_history_blocks(
                    blocks,
                ))));
                blocks.clear();
            }
        };
        let needed = loop {
            match cursor.next() {
                ExpansionStep::Block(block) => {
                    // The inserted blocks of an unreadable record are the
                    // brief already shown below; the row says what is missing.
                    if !matches!(block.status, BlockStatus::Unreadable(_)) {
                        blocks.push(block.block);
                    }
                }
                ExpansionStep::Rewrite(mark) => {
                    flush(&mut blocks, &mut newest_first);
                    newest_first.push(Piece::Divider {
                        trigger: mark.trigger,
                        estimates: Some((mark.estimate_before, mark.estimate_after)),
                    });
                }
                ExpansionStep::Unreadable(_) => {
                    flush(&mut blocks, &mut newest_first);
                    newest_first.push(Piece::Unreadable);
                }
                ExpansionStep::NeedRecord(record) => {
                    if let Some(known) = self.records.get(&record).cloned() {
                        cursor.supply_arc(&record, Ok(known));
                        continue;
                    }
                    flush(&mut blocks, &mut newest_first);
                    break Some(record);
                }
                ExpansionStep::End => {
                    flush(&mut blocks, &mut newest_first);
                    self.finished = true;
                    break None;
                }
            }
        };
        if !newest_first.is_empty() {
            newest_first.reverse();
            newest_first.append(&mut self.pieces);
            self.pieces = newest_first;
            self.display_stale = true;
        }
        needed
    }

    /// Rows of the loaded history part of the conversation, oldest first.
    pub(crate) fn display(&mut self) -> Option<Arc<Transcript>> {
        if self.known == 0 || (self.finished && self.pieces.is_empty()) {
            return None;
        }
        if self.display_stale || self.display.is_none() {
            self.display = Some(Arc::new(self.compose()));
            self.display_stale = false;
        }
        self.display.clone()
    }

    fn compose(&self) -> Transcript {
        let header = if self.loading.is_some() {
            "loading earlier conversation".to_owned()
        } else if self.finished {
            "start of conversation".to_owned()
        } else {
            match self.earlier() {
                0 => "↑ earlier conversation".to_owned(),
                1 => "↑ 1 earlier record".to_owned(),
                count => format!("↑ {count} earlier records"),
            }
        };
        let mut text = header.clone();
        text.push_str("\n\n");
        let mut segments = vec![TranscriptSegment::MutedNotice(header)];
        for piece in &self.pieces {
            match piece {
                Piece::Rows(transcript) => {
                    text.push_str(&transcript.text);
                    if !text.ends_with('\n') {
                        text.push('\n');
                    }
                    if !text.ends_with("\n\n") {
                        text.push('\n');
                    }
                    segments.extend(transcript.segments.iter().cloned());
                }
                Piece::Divider { trigger, estimates } => {
                    let divider = match estimates {
                        Some((before, after)) => format!(
                            "── Compacted ({}, {} → {}) ──",
                            trigger.name(),
                            estimate_label(*before),
                            estimate_label(*after)
                        ),
                        None => format!("── Compacted ({}) ──", trigger.name()),
                    };
                    text.push_str(&divider);
                    text.push_str("\n\n");
                    segments.push(TranscriptSegment::MutedNotice(divider));
                }
                Piece::Unreadable => {
                    let msg = "this history record cannot be read";
                    text.push_str(msg);
                    text.push_str("\n\n");
                    segments.push(TranscriptSegment::MutedNotice(msg.to_owned()));
                }
            }
        }
        Transcript {
            text,
            segments,
            ..Transcript::default()
        }
    }
}

/// Conservative token estimate in a short human form, such as `~140k`.
pub(crate) fn estimate_label(tokens: u64) -> String {
    if tokens >= 1_000_000 {
        format!("~{}M", (tokens + 500_000) / 1_000_000)
    } else if tokens >= 1_000 {
        format!("~{}k", (tokens + 500) / 1_000)
    } else {
        format!("~{tokens}")
    }
}

/// Context window in a short human form, such as `200k`.
pub(crate) fn window_label(window: u64) -> String {
    if window >= 1_000_000 && window.is_multiple_of(1_000_000) {
        format!("{}M", window / 1_000_000)
    } else if window >= 1_000 && window.is_multiple_of(1_000) {
        format!("{}k", window / 1_000)
    } else {
        window.to_string()
    }
}

impl super::Entry {
    /// Drop the cached history display; used when the instance changes.
    pub(super) fn clear_history(&mut self) {
        self.history.clear();
        self.history_rows = None;
        self.history_anchor = None;
        self.scroll_anchor = None;
    }

    /// Remember the line currently at the top of the viewport across a history rebuild.
    pub(super) fn capture_scroll_anchor(&mut self) {
        self.history_anchor = None;
        let Some(scroll) = self.scroll else {
            self.scroll_anchor = None;
            return;
        };
        let history_len = self.history_rows.as_ref().map_or(0, Rows::len);
        let current_len = self.rows.as_ref().map_or(0, Rows::len);
        let total = history_len + current_len;
        if total == 0 || scroll >= total {
            self.scroll_anchor = None;
            return;
        }

        let get_row = |idx: usize| -> Option<String> {
            if idx < history_len {
                self.history_rows.as_ref()?.row_text(idx)
            } else if idx < total {
                self.rows.as_ref()?.row_text(idx - history_len)
            } else {
                None
            }
        };

        let mut rows = Vec::with_capacity(3);
        for offset in 0..3 {
            if let Some(text) = get_row(scroll + offset) {
                rows.push(text);
            } else {
                break;
            }
        }

        if rows.is_empty() {
            self.scroll_anchor = None;
        } else {
            self.scroll_anchor = Some(super::state::ScrollAnchor {
                index: scroll,
                rows,
            });
        }
    }

    /// Restore the scroll position so the anchored line stays at the top of the viewport.
    pub(super) fn restore_scroll_anchor(&mut self) {
        let Some(anchor) = self.scroll_anchor.take() else {
            return;
        };
        if self.scroll != Some(anchor.index) {
            return;
        }
        let history_len = self.history_rows.as_ref().map_or(0, Rows::len);
        let current_len = self.rows.as_ref().map_or(0, Rows::len);
        let total = history_len + current_len;

        let get_row = |idx: usize| -> Option<String> {
            if idx < history_len {
                self.history_rows.as_ref()?.row_text(idx)
            } else if idx < total {
                self.rows.as_ref()?.row_text(idx - history_len)
            } else {
                None
            }
        };

        let mut best_match = None;
        let mut best_dist = usize::MAX;
        let window_start = anchor.index.saturating_sub(64);
        let window_end = anchor.index.saturating_add(64);

        for pos in window_start..=window_end {
            if pos + anchor.rows.len() > total {
                continue;
            }
            let matches = anchor.rows.iter().enumerate().all(|(offset, expected)| {
                get_row(pos + offset).as_deref() == Some(expected.as_str())
            });
            if matches {
                let dist = pos.abs_diff(anchor.index);
                if dist < best_dist {
                    best_dist = dist;
                    best_match = Some(pos);
                }
            }
        }

        if let Some(new_idx) = best_match {
            self.scroll = Some(new_idx);
        } else {
            let max_scroll = self.conversation_len().saturating_sub(1);
            self.scroll = Some(anchor.index.min(max_scroll));
        }
    }

    /// Ask for earlier conversation after a scroll reached the top.
    pub(super) fn request_earlier_history(&mut self) {
        if self.history_rows.is_some() && self.history.has_earlier() {
            self.history.request_earlier();
        }
    }
}

#[cfg(test)]
mod tests;

//! Output capture buffers (`Foreground` head+tail vs `Background` ring) and UTF-8 slicing.

use std::collections::VecDeque;

/// Default per-command output ring buffer capacity (`256 KiB`).
pub const DEFAULT_BACKGROUND_BUFFER_BYTES: usize = 256 * 1024;

/// Reserve held out of `max_output_bytes` when capping foreground command output.
pub(crate) const FOREGROUND_RESULT_RESERVE: usize = 4096;

/// Bounded output slice read from a background shell ring buffer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutputSlice {
    /// Sanitized UTF-8 output text contained in this slice.
    pub output: String,
    /// Byte offset at the beginning of this slice in the command output stream.
    pub offset: usize,
    /// Byte offset immediately following this slice.
    pub next_offset: usize,
    /// Whether additional captured bytes exist beyond `next_offset`.
    pub has_more: bool,
    /// Whether older bytes were overwritten or lost before this slice.
    pub truncated: bool,
}

enum CaptureMode {
    Foreground {
        head: Vec<u8>,
        tail: VecDeque<u8>,
        head_limit: usize,
        tail_limit: usize,
    },
    Background {
        ring: VecDeque<u8>,
        ring_limit: usize,
        read_cursor: usize,
    },
}

/// Unified stdout+stderr byte capture supporting both foreground head+tail bounding
/// and background ring-buffer streaming across `Ctrl-B` handoff.
pub struct LiveOutputCapture {
    total: usize,
    mode: CaptureMode,
}

impl LiveOutputCapture {
    /// Create a foreground head+tail capture bounded by `max_output_bytes`.
    pub fn new_foreground(max_output_bytes: usize) -> Self {
        let budget = max_output_bytes
            .saturating_sub(FOREGROUND_RESULT_RESERVE)
            .max(1024);
        let head_limit = (16 * 1024).min(budget);
        let tail_limit = budget - head_limit;
        Self {
            total: 0,
            mode: CaptureMode::Foreground {
                head: Vec::with_capacity(head_limit),
                tail: VecDeque::with_capacity(tail_limit),
                head_limit,
                tail_limit,
            },
        }
    }

    /// Create a background ring-buffer capture with `ring_limit` byte capacity.
    pub fn new_background(ring_limit: usize) -> Self {
        let ring_limit = ring_limit.max(1024);
        Self {
            total: 0,
            mode: CaptureMode::Background {
                ring: VecDeque::with_capacity(ring_limit.min(64 * 1024)),
                ring_limit,
                read_cursor: 0,
            },
        }
    }

    /// Append bytes from the child stdout/stderr pipe.
    pub fn push(&mut self, bytes: &[u8]) {
        self.total = self.total.saturating_add(bytes.len());
        match &mut self.mode {
            CaptureMode::Foreground {
                head,
                tail,
                head_limit,
                tail_limit,
            } => {
                let mut rest = bytes;
                if head.len() < *head_limit {
                    let take = (*head_limit - head.len()).min(rest.len());
                    head.extend_from_slice(&rest[..take]);
                    rest = &rest[take..];
                }
                if !rest.is_empty() && *tail_limit > 0 {
                    tail.extend(rest);
                    while tail.len() > *tail_limit {
                        tail.pop_front();
                    }
                }
            }
            CaptureMode::Background {
                ring, ring_limit, ..
            } => {
                if bytes.len() >= *ring_limit {
                    ring.clear();
                    ring.extend(&bytes[bytes.len() - *ring_limit..]);
                } else {
                    ring.extend(bytes);
                    while ring.len() > *ring_limit {
                        ring.pop_front();
                    }
                }
            }
        }
    }

    /// Convert a live foreground capture into a background ring buffer without losing
    /// already-captured bytes or stopping the live pipe reader.
    pub fn switch_to_background(&mut self, ring_limit: usize) {
        let ring_limit = ring_limit.max(1024);
        let prev = std::mem::replace(
            &mut self.mode,
            CaptureMode::Background {
                ring: VecDeque::new(),
                ring_limit,
                read_cursor: 0,
            },
        );
        match prev {
            CaptureMode::Foreground { head, tail, .. } => {
                let combined_len = head.len() + tail.len();
                let mut ring = VecDeque::with_capacity(combined_len.min(ring_limit));
                let drop_from_head = combined_len.saturating_sub(ring_limit);
                if drop_from_head < head.len() {
                    ring.extend(&head[drop_from_head..]);
                    ring.extend(tail.iter().copied());
                } else {
                    let drop_from_tail = drop_from_head - head.len();
                    ring.extend(tail.iter().skip(drop_from_tail).copied());
                }
                self.mode = CaptureMode::Background {
                    ring,
                    ring_limit,
                    read_cursor: 0,
                };
            }
            bg @ CaptureMode::Background { .. } => {
                self.mode = bg;
            }
        }
    }

    /// Render the foreground `(output, truncated, omitted_bytes)` summary.
    pub fn finish_foreground(&self) -> (String, bool, usize) {
        let CaptureMode::Foreground {
            head,
            tail,
            head_limit,
            tail_limit,
        } = &self.mode
        else {
            return ("(moved to background)".to_owned(), false, 0);
        };
        let omitted = self.total.saturating_sub(head.len() + tail.len());
        let mut bytes = head.clone();
        bytes.extend(tail.iter().copied());
        let mut text = sanitize_output_bytes(&bytes);
        if text.is_empty() {
            return ("(no output)".to_owned(), omitted > 0, omitted);
        }
        let budget = head_limit.saturating_add(*tail_limit).max(1024);
        if text.len() > budget {
            let mut end = budget;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            text.truncate(end);
            return (text, true, omitted);
        }
        (text, omitted > 0, omitted)
    }

    /// Return the total number of captured bytes observed so far.
    pub fn total_bytes(&self) -> usize {
        self.total
    }

    /// Return `true` when older bytes were dropped to stay within buffer capacity.
    pub fn is_truncated(&self) -> bool {
        match &self.mode {
            CaptureMode::Foreground { head, tail, .. } => {
                self.total > head.len().saturating_add(tail.len())
            }
            CaptureMode::Background { ring, .. } => self.total > ring.len(),
        }
    }

    /// Read incremental bytes from the background ring cursor, advancing the cursor.
    pub fn read_incremental(&mut self, max_bytes: usize) -> OutputSlice {
        let total = self.total;
        let CaptureMode::Background {
            ring, read_cursor, ..
        } = &mut self.mode
        else {
            return OutputSlice {
                output: String::new(),
                offset: total,
                next_offset: total,
                has_more: false,
                truncated: false,
            };
        };
        let base_offset = total.saturating_sub(ring.len());
        let gap_truncated = *read_cursor < base_offset;
        let start = (*read_cursor).max(base_offset).min(total);
        let mut slice = slice_ring(ring, total, start, max_bytes);
        slice.truncated = slice.truncated || gap_truncated;
        *read_cursor = slice.next_offset;
        slice
    }

    /// Read up to `tail_bytes` (capped by `max_bytes`) from the end of the background ring.
    pub fn read_tail(&self, tail_bytes: usize, max_bytes: usize) -> OutputSlice {
        let total = self.total;
        let CaptureMode::Background { ring, .. } = &self.mode else {
            return OutputSlice {
                output: String::new(),
                offset: total,
                next_offset: total,
                has_more: false,
                truncated: false,
            };
        };
        let want = tail_bytes.min(max_bytes).min(ring.len());
        let start = total.saturating_sub(want);
        slice_ring(ring, total, start, want)
    }

    /// Render a tail summary `(text, total_bytes, truncated)` for completion notifications.
    pub fn summary_tail(&self, max_bytes: usize) -> (String, usize, bool) {
        let slice = self.read_tail(max_bytes, max_bytes);
        let text = if slice.output.is_empty() && self.total == 0 {
            "(no output)".to_owned()
        } else {
            slice.output
        };
        (text, self.total, slice.truncated)
    }
}

fn slice_ring(
    ring: &VecDeque<u8>,
    total: usize,
    start_offset: usize,
    max_bytes: usize,
) -> OutputSlice {
    let base_offset = total.saturating_sub(ring.len());
    let truncated = base_offset > 0 || start_offset < base_offset;
    let effective_start = start_offset.max(base_offset).min(total);
    let mut rel_start = effective_start - base_offset;
    let len = ring.len();

    if effective_start > 0 {
        let mut skipped = 0usize;
        while rel_start < len && skipped < 3 && (ring[rel_start] & 0xC0) == 0x80 {
            rel_start += 1;
            skipped += 1;
        }
    }

    if rel_start >= len || max_bytes == 0 {
        let offset = base_offset + rel_start.min(len);
        return OutputSlice {
            output: String::new(),
            offset,
            next_offset: offset,
            has_more: offset < total,
            truncated,
        };
    }

    let mut rel_end = rel_start.saturating_add(max_bytes).min(len);
    if rel_end < len {
        let mut backed = 0usize;
        while rel_end > rel_start && backed < 3 && (ring[rel_end] & 0xC0) == 0x80 {
            rel_end -= 1;
            backed += 1;
        }
        if rel_end == rel_start {
            // Single multi-byte UTF-8 sequence wider than `max_bytes`: advance one codepoint.
            rel_end = (rel_start + 1).min(len);
            while rel_end < len && (ring[rel_end] & 0xC0) == 0x80 {
                rel_end += 1;
            }
        }
    }

    let raw: Vec<u8> = ring
        .iter()
        .skip(rel_start)
        .take(rel_end - rel_start)
        .copied()
        .collect();
    let output = sanitize_output_bytes(&raw);
    let offset = base_offset + rel_start;
    let next_offset = base_offset + rel_end;
    OutputSlice {
        output,
        offset,
        next_offset,
        has_more: next_offset < total,
        truncated,
    }
}

/// Strip non-whitespace control characters from raw shell output bytes.
pub fn sanitize_output_bytes(bytes: &[u8]) -> String {
    let mut text = String::from_utf8_lossy(bytes).into_owned();
    text.retain(|character| matches!(character, '\n' | '\t') || !character.is_control());
    text
}

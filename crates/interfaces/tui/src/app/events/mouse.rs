use super::super::{layout::extract_selected_conversation_text, state::App};
use super::prompts::{scroll_down_lines, scroll_up_lines};

#[derive(Clone, Copy)]
pub(super) enum TrustPromptKind {
    Rules,
    Agents,
    Mcp,
    Config,
}

impl App {
    /// Mouse events never touch the prompt editor. The wheel scrolls the
    /// conversation (or one expanded thinking block's bounded body), a left
    /// click on a `◇ Thought` header toggles that block, and left-dragging
    /// inside conversation text highlights and copies the selection on release.
    pub(super) fn mouse_event(&mut self, mouse: crossterm::event::MouseEvent) {
        if self.startup.is_some()
            || self.quitting
            || self.panel.is_some()
            || self.confirmation.is_some()
            || self.folder_trust.is_some()
        {
            return;
        }
        let hit = self.thinking_hit_at(mouse.column, mouse.row);
        match mouse.kind {
            crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left) => {
                self.text_selection = None;
                self.dirty = true;
                if let Some(hit) = hit
                    && hit.header
                {
                    self.toggle_thinking_block(hit.block_id);
                } else if let Some(target_row) =
                    self.sticky_prompt_target_at(mouse.column, mouse.row)
                {
                    if let Some(entry) = self.entries.get_mut(self.selected)
                        && entry.front_prompt_kind().is_none()
                    {
                        let end = entry.viewport(self.viewport_height).end;
                        let clamped = target_row.min(end);
                        entry.scroll = Some(clamped);
                        entry.scroll_anchor = None;
                        if clamped == 0 {
                            entry.request_earlier_history();
                        }
                    }
                } else if let Some(point) = self.selection_point_at(mouse.column, mouse.row, false)
                {
                    self.text_selection = Some(super::super::state::TextSelection {
                        anchor: point,
                        active: point,
                        dragging: true,
                    });
                }
            }
            crossterm::event::MouseEventKind::Drag(crossterm::event::MouseButton::Left) => {
                if let Some(mut sel) = self.text_selection
                    && sel.dragging
                {
                    let rect = self.transcript_hit_rect.get();
                    if rect.width > 0 && rect.height > 0 {
                        if mouse.row < rect.y {
                            if let Some(entry) = self.entries.get_mut(self.selected)
                                && entry.front_prompt_kind().is_none()
                            {
                                scroll_up_lines(entry, self.viewport_height, 1, false);
                                let line = entry.viewport(self.viewport_height).start;
                                sel.active =
                                    super::super::state::TextSelectionPoint { line, col: 0 };
                            }
                        } else if mouse.row >= rect.y.saturating_add(rect.height) {
                            if let Some(entry) = self.entries.get_mut(self.selected)
                                && entry.front_prompt_kind().is_none()
                            {
                                scroll_down_lines(entry, self.viewport_height, 1);
                                let vp = entry.viewport(self.viewport_height);
                                let total = entry.conversation_len();
                                let line = (vp.start + usize::from(rect.height))
                                    .saturating_sub(1)
                                    .min(total.saturating_sub(1));
                                sel.active = super::super::state::TextSelectionPoint {
                                    line,
                                    col: usize::from(rect.width),
                                };
                            }
                        } else if let Some(point) =
                            self.selection_point_at(mouse.column, mouse.row, true)
                        {
                            sel.active = point;
                        }
                        self.text_selection = Some(sel);
                        self.dirty = true;
                    }
                }
            }
            crossterm::event::MouseEventKind::Up(crossterm::event::MouseButton::Left) => {
                if let Some(mut sel) = self.text_selection.take()
                    && sel.dragging
                {
                    if let Some(point) = self.selection_point_at(mouse.column, mouse.row, true) {
                        sel.active = point;
                    }
                    sel.dragging = false;
                    if !sel.is_empty()
                        && let Some(entry) = self.entries.get(self.selected)
                    {
                        let selected = extract_selected_conversation_text(self, entry, sel);
                        if !selected.trim_matches('\n').is_empty() {
                            self.text_selection = Some(sel);
                            let chars = selected.chars().count();
                            match self.write_clipboard(selected.as_bytes()) {
                                Ok(()) => self
                                    .set_copy_notice(format!("Copied {chars} chars to clipboard")),
                                Err(error) => self.set_copy_notice(format!(
                                    "Failed to copy selection: {}",
                                    crate::transcript::display_single_line(&error.to_string())
                                )),
                            }
                        }
                    }
                    self.dirty = true;
                }
            }
            crossterm::event::MouseEventKind::ScrollUp => self.mouse_wheel(hit, -3),
            crossterm::event::MouseEventKind::ScrollDown => self.mouse_wheel(hit, 3),
            _ => {}
        }
    }

    fn selection_point_at(
        &self,
        column: u16,
        row: u16,
        clamp_edges: bool,
    ) -> Option<super::super::state::TextSelectionPoint> {
        let rect = self.transcript_hit_rect.get();
        let total = self
            .entries
            .get(self.selected)
            .map_or(0, super::super::state::Entry::conversation_len);
        if rect.width == 0 || rect.height == 0 || total == 0 {
            return None;
        }
        let indices = self.transcript_row_indices.borrow();
        if !clamp_edges {
            if column < rect.x
                || column >= rect.x.saturating_add(rect.width)
                || row < rect.y
                || row >= rect.y.saturating_add(rect.height)
            {
                return None;
            }
            let offset = usize::from(row - rect.y);
            let line = indices.get(offset).copied().flatten()?;
            return Some(super::super::state::TextSelectionPoint {
                line,
                col: usize::from(column - rect.x),
            });
        }
        let col = if column <= rect.x {
            0
        } else {
            usize::from(column - rect.x).min(usize::from(rect.width))
        };
        if row < rect.y {
            let line = indices
                .iter()
                .flatten()
                .copied()
                .next()
                .unwrap_or(self.transcript_viewport_start.get())
                .min(total - 1);
            return Some(super::super::state::TextSelectionPoint { line, col: 0 });
        }
        if row >= rect.y.saturating_add(rect.height) {
            let line = indices
                .iter()
                .rev()
                .flatten()
                .copied()
                .next()
                .unwrap_or(total - 1)
                .min(total - 1);
            return Some(super::super::state::TextSelectionPoint {
                line,
                col: usize::from(rect.width),
            });
        }
        let offset = usize::from(row - rect.y);
        if let Some(Some(line)) = indices.get(offset).copied() {
            return Some(super::super::state::TextSelectionPoint { line, col });
        }
        let last_rendered = indices
            .iter()
            .enumerate()
            .rev()
            .find_map(|(i, idx)| idx.map(|line| (i, line)));
        if let Some((last_offset, last_line)) = last_rendered
            && offset > last_offset
        {
            return Some(super::super::state::TextSelectionPoint {
                line: last_line,
                col: usize::from(rect.width),
            });
        }
        let first_line = indices
            .iter()
            .flatten()
            .copied()
            .next()
            .unwrap_or(self.transcript_viewport_start.get())
            .min(total - 1);
        Some(super::super::state::TextSelectionPoint {
            line: first_line,
            col: 0,
        })
    }

    fn sticky_prompt_target_at(&self, column: u16, row: u16) -> Option<usize> {
        let target = self.sticky_prompt_target.get()?;
        let rect = self.transcript_hit_rect.get();
        if rect.width == 0
            || rect.height == 0
            || column < rect.x
            || column >= rect.x.saturating_add(rect.width)
            || row < rect.y
            || row >= rect.y.saturating_add(rect.height)
        {
            return None;
        }
        let offset = usize::from(row - rect.y);
        (target.row_start..target.row_end)
            .contains(&offset)
            .then_some(target.block_start)
    }

    /// Resolve a terminal cell to the thinking row drawn there in the last frame.
    fn thinking_hit_at(&self, column: u16, row: u16) -> Option<crate::transcript::RowHit> {
        let rect = self.transcript_hit_rect.get();
        if rect.width == 0
            || rect.height == 0
            || column < rect.x
            || column >= rect.x.saturating_add(rect.width)
            || row < rect.y
            || row >= rect.y.saturating_add(rect.height)
        {
            return None;
        }
        let index = usize::from(row - rect.y);
        self.transcript_hits.borrow().get(index).copied().flatten()
    }

    fn mouse_wheel(&mut self, hit: Option<crate::transcript::RowHit>, lines: isize) {
        if let Some(hit) = hit {
            let Some(entry) = self.entries.get_mut(self.selected) else {
                return;
            };
            if entry.front_prompt_kind().is_some() {
                return;
            }
            if entry.thinking.is_open(hit.block_id) {
                let total = entry
                    .rows
                    .as_ref()
                    .and_then(|rows| rows.thinking_total(hit.block_id))
                    .or_else(|| {
                        entry
                            .history_rows
                            .as_ref()
                            .and_then(|rows| rows.thinking_total(hit.block_id))
                    })
                    .unwrap_or(0);
                entry.thinking.scroll_by(hit.block_id, lines, total);
                self.rebuild_thinking_rows();
                return;
            }
        }
        let Some(entry) = self.entries.get_mut(self.selected) else {
            return;
        };
        if entry.front_prompt_kind().is_some() {
            return;
        }
        if lines < 0 {
            scroll_up_lines(entry, self.viewport_height, 3, true);
        } else {
            scroll_down_lines(entry, self.viewport_height, 3);
        }
        self.dirty = true;
    }

    fn toggle_thinking_block(&mut self, block_id: causa::kernel::BlockId) {
        let Some(entry) = self.entries.get_mut(self.selected) else {
            return;
        };
        if entry.front_prompt_kind().is_some() {
            return;
        }
        entry.thinking.toggle(block_id);
        self.rebuild_thinking_rows();
    }

    /// Rebuild the selected entry's cached rows after a thinking toggle or
    /// internal scroll, keeping the reading position anchored.
    pub(super) fn rebuild_thinking_rows(&mut self) {
        self.text_selection = None;
        let width = self.view_width;
        if width == 0 {
            return;
        }
        let theme = self.theme();
        let Some(entry) = self.entries.get_mut(self.selected) else {
            return;
        };
        entry.capture_scroll_anchor();
        if entry.rows.is_some() && entry.transcript.text.len() <= 64 * 1024 {
            entry.rows = Some(crate::transcript::Rows::wrap_with_thinking(
                entry.transcript.clone(),
                width,
                &theme,
                &entry.thinking,
            ));
        }
        if entry.history_rows.is_some()
            && let Some(history) = entry.history.display()
            && history.text.len() <= 64 * 1024
        {
            entry.history_rows = Some(crate::transcript::Rows::wrap_with_thinking(
                history,
                width,
                &theme,
                &entry.thinking,
            ));
        }
        entry.restore_scroll_anchor();
        self.dirty = true;
    }
}

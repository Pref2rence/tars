use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// How long keys are ignored after sensitive confirmation content appears or
/// changes without a key press, so keys typed for something else do not decide it.
pub(crate) const CONFIRM_GUARD_WINDOW: Duration = Duration::from_millis(500);

/// Grace window after a `Ctrl+C` cancellation during which an idle `Ctrl+C`
/// arms exit confirmation instead of quitting immediately.
pub(crate) const CTRL_C_EXIT_GRACE_WINDOW: Duration = Duration::from_millis(1500);

/// Minimum active turn duration before emitting a terminal desktop notification.
pub(crate) const NOTIFY_MIN_TURN_DURATION: Duration = Duration::from_secs(5);

/// Armable window that ignores keys until it expires.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct GuardWindow {
    until: Option<Instant>,
}

impl GuardWindow {
    pub(crate) const fn new() -> Self {
        Self { until: None }
    }

    pub(crate) fn arm(&mut self, now: Instant, duration: Duration) {
        self.until = Some(now + duration);
    }

    pub(crate) fn disarm(&mut self) {
        self.until = None;
    }

    pub(crate) fn is_guarded(&self, now: Instant) -> bool {
        self.until.is_some_and(|until| now < until)
    }

    /// Disarm once expired and report it, so the caller can redraw the hint.
    pub(crate) fn check_expired(&mut self, now: Instant) -> bool {
        if self.until.is_some_and(|until| now >= until) {
            self.until = None;
            true
        } else {
            false
        }
    }
}

pub(crate) fn display(value: &str) -> String {
    tars_app::permission::escape_untrusted_text(value).replace('\t', "    ")
}

/// Escape untrusted text and collapse line breaks into spaces for single-line headers/labels.
pub(crate) fn display_single_line(value: &str) -> String {
    display(value).replace('\n', " ")
}

pub(crate) fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let preview: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{preview}…")
    } else {
        preview
    }
}

pub(crate) fn tail_slice_display_width(text: &str, max_width: usize) -> &str {
    if text.width() <= max_width {
        return text;
    }
    let mut cols = 0usize;
    let mut start = text.len();
    for (offset, grapheme) in text.grapheme_indices(true).rev() {
        let w = grapheme.width();
        if cols + w > max_width {
            break;
        }
        cols += w;
        start = offset;
    }
    &text[start..]
}

/// Strip redundant `.` path segments, apply `$HOME` -> `~`, and sanitize control chars.
pub(crate) fn format_path_clean(path: &Path) -> String {
    let mut normalized = PathBuf::new();
    for comp in path.components() {
        if !matches!(comp, std::path::Component::CurDir) {
            normalized.push(comp);
        }
    }
    let clean = if normalized.as_os_str().is_empty() {
        path
    } else {
        normalized.as_path()
    };
    let home = std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .or_else(|| {
            if cfg!(windows) {
                std::env::var_os("USERPROFILE").filter(|h| !h.is_empty())
            } else {
                None
            }
        })
        .map(PathBuf::from);
    let home_replaced = match home.as_deref() {
        Some(home) => {
            if clean == home {
                "~".to_owned()
            } else if let Ok(rel) = clean.strip_prefix(home) {
                let rel_str = rel.to_string_lossy();
                if rel_str.is_empty() {
                    "~".to_owned()
                } else {
                    format!("~/{rel_str}")
                }
            } else {
                clean.display().to_string()
            }
        }
        None => clean.display().to_string(),
    };
    display_single_line(&home_replaced)
}

/// Format a workspace path with `$HOME` -> `~` substitution and tail-preserving ellipsis.
pub(crate) fn format_workspace_label(path: &Path, max_width: usize) -> String {
    let home = std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .or_else(|| {
            if cfg!(windows) {
                std::env::var_os("USERPROFILE").filter(|h| !h.is_empty())
            } else {
                None
            }
        })
        .map(PathBuf::from);
    format_workspace_label_with_home(path, home.as_deref(), max_width)
}

/// Format a workspace path using an explicit home directory (for deterministic tests).
pub(crate) fn format_workspace_label_with_home(
    path: &Path,
    home: Option<&Path>,
    max_width: usize,
) -> String {
    if max_width == 0 {
        return String::new();
    }
    let home_replaced = match home {
        Some(home) if !home.as_os_str().is_empty() => {
            if path == home {
                "~".to_owned()
            } else if let Ok(rel) = path.strip_prefix(home) {
                let rel_str = rel.to_string_lossy();
                if rel_str.is_empty() {
                    "~".to_owned()
                } else {
                    format!("~/{rel_str}")
                }
            } else {
                path.display().to_string()
            }
        }
        _ => path.display().to_string(),
    };
    let escaped = display_single_line(&home_replaced);
    if escaped.width() <= max_width {
        return escaped;
    }

    let parts: Vec<&str> = escaped
        .split(['/', '\\'])
        .filter(|s| !s.is_empty())
        .collect();
    let has_tilde = escaped == "~" || escaped.starts_with("~/") || escaped.starts_with("~\\");

    if has_tilde && parts.len() > 2 {
        let mut tail_parts: Vec<&str> = Vec::new();
        for &part in parts[1..].iter().rev() {
            let tail_width: usize = tail_parts.iter().map(|p| 1 + p.width()).sum();
            let candidate_len = "~/…".width() + tail_width + 1 + part.width();
            if candidate_len <= max_width {
                tail_parts.push(part);
            } else {
                break;
            }
        }
        if !tail_parts.is_empty() {
            tail_parts.reverse();
            return format!("~/…/{}", tail_parts.join("/"));
        }
    }

    if parts.len() >= 2 {
        let mut tail_parts: Vec<&str> = Vec::new();
        for &part in parts.iter().rev() {
            if has_tilde && part == "~" {
                break;
            }
            let tail_width: usize = tail_parts.iter().map(|p| 1 + p.width()).sum();
            let candidate_len = "…".width() + tail_width + 1 + part.width();
            if candidate_len <= max_width {
                tail_parts.push(part);
            } else {
                break;
            }
        }
        if !tail_parts.is_empty() {
            tail_parts.reverse();
            return format!("…/{}", tail_parts.join("/"));
        }
    }

    if max_width == 1 {
        return "…".to_owned();
    }
    let limit = max_width - 1;
    let mut cols = 0usize;
    let mut start = escaped.len();
    for (offset, grapheme) in escaped.grapheme_indices(true).rev() {
        let w = grapheme.width();
        if cols + w > limit {
            break;
        }
        cols += w;
        start = offset;
    }
    format!("…{}", &escaped[start..])
}

pub(crate) fn format_queue_preview(text: &str, max_chars: usize) -> String {
    let collapsed: String = text
        .chars()
        .map(|c| match c {
            '\n' | '\r' | '\t' => ' ',
            other => other,
        })
        .collect();
    let escaped = tars_app::permission::escape_untrusted_text(collapsed.trim());
    truncate_chars(&escaped, max_chars)
}

pub(crate) fn wrapped_hint_rows(hint: &str, width: u16) -> u16 {
    use unicode_width::UnicodeWidthStr;
    let w = usize::from(width.max(1));
    hint.lines()
        .map(|line| line.width().div_ceil(w).max(1))
        .sum::<usize>()
        .max(1) as u16
}

pub(crate) fn wrap_text_to_width(text: &str, max_width: usize) -> Vec<String> {
    use unicode_width::UnicodeWidthChar;
    let max_w = max_width.max(1);
    let mut lines = Vec::new();
    for raw_line in text.lines() {
        if raw_line.is_empty() {
            lines.push(String::new());
            continue;
        }
        let mut current = String::new();
        let mut current_w = 0usize;
        for word in raw_line.split_inclusive(' ') {
            let word_w: usize = word.chars().map(|c| c.width().unwrap_or(0)).sum();
            if current_w > 0 && current_w + word_w > max_w {
                lines.push(current.trim_end().to_owned());
                current.clear();
                current_w = 0;
            }
            if word_w <= max_w {
                current.push_str(word);
                current_w += word_w;
            } else {
                for ch in word.chars() {
                    let ch_w = ch.width().unwrap_or(0);
                    if current_w > 0 && current_w + ch_w > max_w {
                        lines.push(current.trim_end().to_owned());
                        current.clear();
                        current_w = 0;
                    }
                    current.push(ch);
                    current_w += ch_w;
                }
            }
        }
        if !current.is_empty() {
            lines.push(current.trim_end().to_owned());
        }
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

use ratatui_textarea::{CursorMove, TextArea};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use tars_core::permission::escape_untrusted_text;
use tars_core::workspace::{WorkspacePathCandidate, complete_workspace_paths};

const MAX_WORKSPACE_CANDIDATES: usize = 64;
const MAX_NOTICE_CANDIDATES: usize = 6;

/// One slash command candidate passed to editor `Tab` completion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SlashCommandCandidate<'a> {
    pub(crate) name: &'a str,
    pub(crate) takes_args: bool,
}

/// Dynamic context passed to editor and command-palette `Tab` completion.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct CompletionContext<'a> {
    pub(crate) workspace_root: Option<&'a Path>,
    pub(crate) profile_names: &'a [String],
    pub(crate) slash_commands: &'a [SlashCommandCandidate<'a>],
    pub(crate) agent_candidates: &'a [String],
    pub(crate) resume_ids: &'a [String],
    pub(crate) effort_choices: &'a [String],
}

pub(crate) enum CompleteResult {
    None,
    Modified { notice: Option<String> },
    Notice(String),
}

pub(crate) fn set_editor_text(
    editor: &mut TextArea<'static>,
    text: &str,
    cursor_at_first_line_end: bool,
) {
    let mut next = super::editor();
    if !text.is_empty() {
        next.insert_str(text);
    }
    if cursor_at_first_line_end {
        next.move_cursor(CursorMove::Top);
        next.move_cursor(CursorMove::End);
    } else {
        next.move_cursor(CursorMove::Bottom);
        next.move_cursor(CursorMove::End);
    }
    *editor = next;
}

pub(crate) fn set_editor_text_and_cursor(
    editor: &mut TextArea<'static>,
    text: &str,
    cursor: (usize, usize),
) {
    let mut next = super::editor();
    if !text.is_empty() {
        next.insert_str(text);
    }
    next.move_cursor(CursorMove::Top);
    for _ in 0..cursor.0 {
        next.move_cursor(CursorMove::Down);
    }
    next.move_cursor(CursorMove::Head);
    for _ in 0..cursor.1 {
        next.move_cursor(CursorMove::Forward);
    }
    *editor = next;
}

pub(crate) fn complete_editor(
    editor: &mut TextArea<'static>,
    ctx: &CompletionContext<'_>,
) -> CompleteResult {
    let cursor = editor.cursor();
    let (line_count, line) = {
        let lines = editor.lines();
        let Some(line) = lines.get(cursor.0) else {
            return CompleteResult::None;
        };
        (lines.len(), line.clone())
    };
    let cursor_byte = char_col_to_byte(&line, cursor.1);
    let before_cursor = &line[..cursor_byte];

    if line_count == 1
        && before_cursor.starts_with('/')
        && !before_cursor.chars().any(char::is_whitespace)
    {
        return complete_slash_command(editor, &line, cursor_byte, ctx.slash_commands);
    }

    if line_count == 1
        && before_cursor.starts_with('/')
        && let Some((_, arg_prefix, completion)) = complete_slash_arg(before_cursor, ctx)
    {
        return match completion {
            ModelArgCompletion::None => CompleteResult::None,
            ModelArgCompletion::Modified {
                replacement,
                notice,
            } => apply_arg_completion(editor, &line, cursor_byte, arg_prefix, replacement, notice),
            ModelArgCompletion::Notice(notice) => CompleteResult::Notice(notice),
        };
    }

    let token_start = before_cursor
        .char_indices()
        .rev()
        .find(|(_, c)| c.is_whitespace())
        .map_or(0, |(idx, c)| idx + c.len_utf8());
    let token = &before_cursor[token_start..];
    if let Some(raw_prefix) = token.strip_prefix('@') {
        return complete_at_path(
            editor,
            cursor.0,
            &line,
            token_start,
            cursor_byte,
            raw_prefix,
            ctx.workspace_root,
        );
    }

    CompleteResult::None
}

pub(crate) fn slash_command_takes_args(cmd: &str) -> bool {
    matches!(
        cmd,
        "mode"
            | "resume"
            | "model"
            | "copy"
            | "effort"
            | "thinking"
            | "notify"
            | "theme"
            | "find"
            | "auto_compact"
            | "agents"
            | "rules"
            | "queue"
            | "rename"
            | "fork"
            | "image"
            | "export-md"
    )
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ModelArgCompletion {
    None,
    Modified {
        replacement: String,
        notice: Option<String>,
    },
    Notice(String),
}

pub(crate) fn complete_slash_arg<'a>(
    input: &'a str,
    ctx: &CompletionContext<'_>,
) -> Option<(&'static str, &'a str, ModelArgCompletion)> {
    let clean = input.strip_prefix('/').unwrap_or(input);
    let (cmd, rest) = clean.split_once(char::is_whitespace)?;
    let arg_prefix = rest.trim_start();
    let (canonical, result) = match cmd {
        "image" => (
            "image",
            from_path_completion(super::image::complete_image_arg(
                arg_prefix,
                ctx.workspace_root,
            )),
        ),
        "export-md" => (
            "export-md",
            complete_export_md_arg(arg_prefix, ctx.workspace_root),
        ),
        "model" => ("model", complete_model_arg(arg_prefix, ctx.profile_names)),
        "copy" => ("copy", complete_copy_arg(arg_prefix)),
        "effort" => (
            "effort",
            complete_effort_arg(arg_prefix, ctx.effort_choices),
        ),
        "thinking" => ("thinking", complete_thinking_arg(arg_prefix)),
        "notify" => ("notify", complete_notify_arg(arg_prefix)),
        "theme" => ("theme", complete_theme_arg(arg_prefix)),
        "mode" => ("mode", complete_mode_arg(arg_prefix)),
        "auto_compact" => ("auto_compact", complete_auto_compact_arg(arg_prefix)),
        "rules" => ("rules", complete_rules_arg(arg_prefix)),
        "agents" => (
            "agents",
            complete_agent_arg(arg_prefix, ctx.agent_candidates),
        ),
        "resume" => ("resume", complete_resume_arg(arg_prefix, ctx.resume_ids)),
        _ => return None,
    };
    Some((canonical, arg_prefix, result))
}

fn from_path_completion(completion: super::image::ImageArgCompletion) -> ModelArgCompletion {
    match completion {
        super::image::ImageArgCompletion::None => ModelArgCompletion::None,
        super::image::ImageArgCompletion::Modified {
            replacement,
            notice,
        } => ModelArgCompletion::Modified {
            replacement,
            notice,
        },
        super::image::ImageArgCompletion::Notice(notice) => ModelArgCompletion::Notice(notice),
    }
}

pub(crate) fn complete_export_md_arg(
    arg_prefix: &str,
    workspace_root: Option<&Path>,
) -> ModelArgCompletion {
    from_path_completion(super::image::complete_local_path_arg(
        arg_prefix,
        workspace_root,
    ))
}

pub(crate) fn complete_model_arg(arg_prefix: &str, candidates: &[String]) -> ModelArgCompletion {
    complete_dynamic_arg(
        "Models",
        "No model profiles configured",
        "No matching model or profile for",
        candidates,
        arg_prefix,
        false,
    )
}

pub(crate) fn complete_agent_arg(arg_prefix: &str, candidates: &[String]) -> ModelArgCompletion {
    complete_dynamic_arg(
        "Agents",
        "Open a session first for /agents",
        "No matching agent for",
        candidates,
        arg_prefix,
        true,
    )
}

pub(crate) fn complete_resume_arg(arg_prefix: &str, resume_ids: &[String]) -> ModelArgCompletion {
    if arg_prefix.chars().any(char::is_whitespace) {
        return ModelArgCompletion::None;
    }
    if resume_ids.is_empty() {
        return ModelArgCompletion::Notice("No saved sessions available".into());
    }
    let mut short_counts: HashMap<&str, usize> = HashMap::new();
    for id in resume_ids {
        let short = id.get(..8).unwrap_or(id.as_str());
        *short_counts.entry(short).or_default() += 1;
    }
    let mut short_or_unique = Vec::with_capacity(resume_ids.len());
    let mut seen = HashSet::new();
    for id in resume_ids {
        let short = id.get(..8).unwrap_or(id.as_str());
        let candidate = if short_counts.get(short).copied().unwrap_or(0) > 1 {
            id.clone()
        } else {
            short.to_owned()
        };
        if seen.insert(candidate.clone()) {
            short_or_unique.push(candidate);
        }
    }
    let result = complete_dynamic_arg(
        "Sessions",
        "No saved sessions available",
        "No matching session ID for",
        &short_or_unique,
        arg_prefix,
        true,
    );
    if arg_prefix.chars().count() > 8
        && matches!(&result, ModelArgCompletion::Notice(n) if n.starts_with("No matching "))
    {
        return complete_dynamic_arg(
            "Sessions",
            "No saved sessions available",
            "No matching session ID for",
            resume_ids,
            arg_prefix,
            true,
        );
    }
    result
}

fn complete_dynamic_arg(
    label: &str,
    empty_msg: &str,
    no_match_prefix: &str,
    candidates: &[String],
    arg_prefix: &str,
    skip_if_exact: bool,
) -> ModelArgCompletion {
    if arg_prefix.chars().any(char::is_whitespace) {
        return ModelArgCompletion::None;
    }
    if candidates.is_empty() {
        return ModelArgCompletion::Notice(empty_msg.into());
    }
    let mut matches: Vec<&str> = candidates
        .iter()
        .map(String::as_str)
        .filter(|name| name.starts_with(arg_prefix))
        .collect();
    if matches.is_empty() && !arg_prefix.is_empty() {
        let lower = arg_prefix.to_ascii_lowercase();
        matches = candidates
            .iter()
            .map(String::as_str)
            .filter(|name| name.to_ascii_lowercase().starts_with(&lower))
            .collect();
    }
    match matches.as_slice() {
        [] => ModelArgCompletion::Notice(format!(
            "{no_match_prefix} '{}'",
            escape_untrusted_text(arg_prefix)
        )),
        [single] => {
            if skip_if_exact && *single == arg_prefix {
                ModelArgCompletion::None
            } else {
                ModelArgCompletion::Modified {
                    replacement: (*single).to_owned(),
                    notice: None,
                }
            }
        }
        many => {
            let lcp = longest_common_prefix(many);
            let notice =
                format_candidate_notice(label, many.iter().map(|name| escape_untrusted_text(name)));
            if lcp.len() > arg_prefix.len() {
                ModelArgCompletion::Modified {
                    replacement: lcp,
                    notice: Some(notice),
                }
            } else {
                ModelArgCompletion::Notice(notice)
            }
        }
    }
}

fn apply_arg_completion(
    editor: &mut TextArea<'static>,
    line: &str,
    cursor_byte: usize,
    arg_prefix: &str,
    replacement: String,
    notice: Option<String>,
) -> CompleteResult {
    let command_prefix_len = cursor_byte - arg_prefix.len();
    let command_prefix = &line[..command_prefix_len];
    let completed = format!("{command_prefix}{replacement}");
    let new_line = format!("{completed}{}", &line[cursor_byte..]);
    let target_col = completed.chars().count();
    replace_line_and_move_cursor(editor, 0, new_line, target_col);
    CompleteResult::Modified { notice }
}

pub(crate) fn complete_copy_arg(arg_prefix: &str) -> ModelArgCompletion {
    const COPY_SUBCOMMANDS: [&str; 2] = ["code", "id"];
    if arg_prefix.chars().any(char::is_whitespace) {
        let lower = arg_prefix.to_ascii_lowercase();
        if lower.starts_with("code ") || lower.starts_with("code\t") {
            return ModelArgCompletion::Notice("Usage: /copy code [N] (1-based index)".into());
        }
        return ModelArgCompletion::None;
    }
    let lower = arg_prefix.to_ascii_lowercase();
    let matches: Vec<&str> = COPY_SUBCOMMANDS
        .iter()
        .copied()
        .filter(|sub| sub.starts_with(&lower))
        .collect();
    match matches.as_slice() {
        [] => ModelArgCompletion::Notice(format!(
            "No matching /copy subcommand for '{}'",
            escape_untrusted_text(arg_prefix)
        )),
        [single] => {
            if *single == lower && *single == "code" {
                ModelArgCompletion::Notice("Usage: /copy code [N] (1-based index)".into())
            } else if *single == lower {
                ModelArgCompletion::None
            } else {
                ModelArgCompletion::Modified {
                    replacement: (*single).to_owned(),
                    notice: None,
                }
            }
        }
        many => ModelArgCompletion::Notice(format_candidate_notice(
            "Copy",
            many.iter().map(|s| (*s).to_owned()),
        )),
    }
}

pub(crate) fn complete_effort_arg(
    arg_prefix: &str,
    effort_choices: &[String],
) -> ModelArgCompletion {
    const DEFAULT_EFFORT_CHOICES: [&str; 7] =
        ["off", "low", "medium", "high", "xhigh", "max", "default"];
    if effort_choices.is_empty() {
        return complete_fixed_subcommand("Effort", "effort", &DEFAULT_EFFORT_CHOICES, arg_prefix);
    }
    let refs: Vec<&str> = effort_choices.iter().map(String::as_str).collect();
    complete_fixed_subcommand("Effort", "effort", &refs, arg_prefix)
}

pub(crate) fn complete_thinking_arg(arg_prefix: &str) -> ModelArgCompletion {
    const THINKING_CHOICES: [&str; 2] = ["on", "off"];
    complete_fixed_subcommand("Thinking", "thinking", &THINKING_CHOICES, arg_prefix)
}

pub(crate) fn complete_notify_arg(arg_prefix: &str) -> ModelArgCompletion {
    const NOTIFY_CHOICES: [&str; 5] = ["auto", "osc9", "osc777", "bel", "off"];
    complete_fixed_subcommand("Notify", "notify", &NOTIFY_CHOICES, arg_prefix)
}

pub(crate) fn complete_theme_arg(arg_prefix: &str) -> ModelArgCompletion {
    const THEME_CHOICES: [&str; 4] = ["auto", "dark", "light", "high-contrast"];
    complete_fixed_subcommand("Theme", "theme", &THEME_CHOICES, arg_prefix)
}

pub(crate) fn complete_mode_arg(arg_prefix: &str) -> ModelArgCompletion {
    const MODE_CHOICES: [&str; 4] = ["ask", "workspace-access", "read-only", "full-access"];
    complete_fixed_subcommand("Mode", "mode", &MODE_CHOICES, arg_prefix)
}

pub(crate) fn complete_auto_compact_arg(arg_prefix: &str) -> ModelArgCompletion {
    const AUTO_COMPACT_CHOICES: [&str; 3] = ["on", "off", "status"];
    complete_fixed_subcommand(
        "Auto-compact",
        "auto_compact",
        &AUTO_COMPACT_CHOICES,
        arg_prefix,
    )
}

pub(crate) fn complete_rules_arg(arg_prefix: &str) -> ModelArgCompletion {
    const RULES_CHOICES: [&str; 3] = ["list", "remove", "clear"];
    if arg_prefix.chars().any(char::is_whitespace) {
        let lower = arg_prefix.to_ascii_lowercase();
        if lower.starts_with("remove ") || lower.starts_with("remove\t") {
            return ModelArgCompletion::Notice(
                "Usage: /rules remove <N> (1-based session rule index)".into(),
            );
        }
        return ModelArgCompletion::None;
    }
    complete_fixed_subcommand("Rules", "rules", &RULES_CHOICES, arg_prefix)
}

fn complete_fixed_subcommand(
    label: &str,
    cmd_name: &str,
    choices: &[&str],
    arg_prefix: &str,
) -> ModelArgCompletion {
    if arg_prefix.chars().any(char::is_whitespace) {
        return ModelArgCompletion::None;
    }
    let lower = arg_prefix.to_ascii_lowercase();
    let matches: Vec<&str> = choices
        .iter()
        .copied()
        .filter(|choice| choice.starts_with(&lower))
        .collect();
    match matches.as_slice() {
        [] => ModelArgCompletion::Notice(format!(
            "No matching /{cmd_name} option for '{}'",
            escape_untrusted_text(arg_prefix)
        )),
        [single] => {
            if *single == lower {
                ModelArgCompletion::None
            } else {
                ModelArgCompletion::Modified {
                    replacement: (*single).to_owned(),
                    notice: None,
                }
            }
        }
        many => {
            let lcp = longest_common_prefix(many);
            let notice = format_candidate_notice(label, many.iter().map(|s| (*s).to_owned()));
            if lcp.len() > lower.len() {
                ModelArgCompletion::Modified {
                    replacement: lcp,
                    notice: Some(notice),
                }
            } else {
                ModelArgCompletion::Notice(notice)
            }
        }
    }
}

fn complete_slash_command(
    editor: &mut TextArea<'static>,
    line: &str,
    cursor_byte: usize,
    slash_commands: &[SlashCommandCandidate<'_>],
) -> CompleteResult {
    let prefix = line[..cursor_byte].strip_prefix('/').unwrap_or("");
    let lower = prefix.to_lowercase();
    let mut matches: Vec<SlashCommandCandidate<'_>> = slash_commands
        .iter()
        .copied()
        .filter(|cmd| cmd.name.starts_with(&lower))
        .collect();
    if matches.is_empty() && !lower.is_empty() {
        matches = slash_commands
            .iter()
            .copied()
            .filter(|cmd| cmd.name.contains(&lower))
            .collect();
    }

    match matches.as_slice() {
        [] => CompleteResult::Notice(format!(
            "No matching command for '/{}'",
            escape_untrusted_text(prefix)
        )),
        [cmd] => {
            let replacement = if cmd.takes_args {
                format!("/{} ", cmd.name)
            } else {
                format!("/{}", cmd.name)
            };
            let new_line = format!("{replacement}{}", &line[cursor_byte..]);
            let target_col = replacement.chars().count();
            replace_line_and_move_cursor(editor, 0, new_line, target_col);
            CompleteResult::Modified { notice: None }
        }
        many => {
            let names: Vec<&str> = many.iter().map(|c| c.name).collect();
            let lcp = longest_common_prefix(&names);
            let notice = format_candidate_notice("Commands", names.iter().map(|s| format!("/{s}")));
            if lcp.len() > lower.len() {
                let replacement = format!("/{lcp}");
                let new_line = format!("{replacement}{}", &line[cursor_byte..]);
                let target_col = replacement.chars().count();
                replace_line_and_move_cursor(editor, 0, new_line, target_col);
                CompleteResult::Modified {
                    notice: Some(notice),
                }
            } else {
                CompleteResult::Notice(notice)
            }
        }
    }
}

fn complete_at_path(
    editor: &mut TextArea<'static>,
    row: usize,
    line: &str,
    token_start: usize,
    cursor_byte: usize,
    raw_prefix: &str,
    workspace_root: Option<&Path>,
) -> CompleteResult {
    if raw_prefix == ".."
        || raw_prefix.starts_with('/')
        || raw_prefix.contains('\0')
        || raw_prefix.contains('\\')
        || raw_prefix.split('/').any(|part| part == "..")
    {
        return CompleteResult::Notice(format!(
            "Invalid workspace path '@{}'",
            escape_untrusted_text(raw_prefix)
        ));
    }
    let Some(root) = workspace_root else {
        return CompleteResult::Notice("No workspace root configured for this session".into());
    };

    let candidates = complete_workspace_paths(root, raw_prefix, MAX_WORKSPACE_CANDIDATES);
    match candidates.as_slice() {
        [] => CompleteResult::Notice(format!(
            "No workspace path matches '@{}'",
            escape_untrusted_text(raw_prefix)
        )),
        [single] => {
            let suffix = if single.is_dir { "/" } else { " " };
            let replacement = format!("@{}{suffix}", single.relative_path);
            let new_line = format!(
                "{}{replacement}{}",
                &line[..token_start],
                &line[cursor_byte..]
            );
            let target_col = line[..token_start].chars().count() + replacement.chars().count();
            replace_line_and_move_cursor(editor, row, new_line, target_col);
            CompleteResult::Modified { notice: None }
        }
        many => {
            let paths: Vec<&str> = many.iter().map(|c| c.relative_path.as_str()).collect();
            let lcp = longest_common_prefix(&paths);
            let notice = format_candidate_notice("Paths", many.iter().map(format_path_candidate));
            let normalized_prefix = raw_prefix.trim_start_matches("./");
            if lcp.len() > normalized_prefix.len() {
                let replacement = format!("@{lcp}");
                let new_line = format!(
                    "{}{replacement}{}",
                    &line[..token_start],
                    &line[cursor_byte..]
                );
                let target_col = line[..token_start].chars().count() + replacement.chars().count();
                replace_line_and_move_cursor(editor, row, new_line, target_col);
                CompleteResult::Modified {
                    notice: Some(notice),
                }
            } else {
                CompleteResult::Notice(notice)
            }
        }
    }
}

fn format_path_candidate(candidate: &WorkspacePathCandidate) -> String {
    let escaped = escape_untrusted_text(&candidate.relative_path);
    if candidate.is_dir {
        format!("{escaped}/")
    } else {
        escaped
    }
}

fn format_candidate_notice(label: &str, items: impl IntoIterator<Item = String>) -> String {
    let all: Vec<String> = items.into_iter().collect();
    let shown: Vec<&str> = all
        .iter()
        .take(MAX_NOTICE_CANDIDATES)
        .map(String::as_str)
        .collect();
    if all.len() > MAX_NOTICE_CANDIDATES {
        format!(
            "{label}: {} (+{} more)",
            shown.join(", "),
            all.len() - MAX_NOTICE_CANDIDATES
        )
    } else {
        format!("{label}: {}", shown.join(", "))
    }
}

fn longest_common_prefix(items: &[&str]) -> String {
    let Some((first, rest)) = items.split_first() else {
        return String::new();
    };
    let mut prefix_end = first.len();
    for other in rest {
        let mut matched = 0;
        for (a, b) in first.chars().zip(other.chars()) {
            if a != b {
                break;
            }
            matched += a.len_utf8();
        }
        prefix_end = prefix_end.min(matched);
    }
    first[..prefix_end].to_owned()
}

pub(crate) fn char_col_to_byte(line: &str, col: usize) -> usize {
    line.char_indices()
        .nth(col)
        .map_or(line.len(), |(idx, _)| idx)
}

pub(crate) fn replace_range_in_editor(
    editor: &mut TextArea<'static>,
    row: usize,
    start_byte: usize,
    end_byte: usize,
    replacement: &str,
) -> bool {
    let Some(line) = editor.lines().get(row).cloned() else {
        return false;
    };
    if start_byte > end_byte
        || end_byte > line.len()
        || !line.is_char_boundary(start_byte)
        || !line.is_char_boundary(end_byte)
    {
        return false;
    }
    let new_line = format!("{}{replacement}{}", &line[..start_byte], &line[end_byte..]);
    let target_col = line[..start_byte].chars().count() + replacement.chars().count();
    replace_line_and_move_cursor(editor, row, new_line, target_col);
    true
}

fn replace_line_and_move_cursor(
    editor: &mut TextArea<'static>,
    row: usize,
    new_line: String,
    target_col: usize,
) {
    let mut lines: Vec<String> = editor.lines().to_vec();
    if row < lines.len() {
        lines[row] = new_line;
    }
    set_editor_text_and_cursor(editor, &lines.join("\n"), (row, target_col));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn editor_with(text: &str) -> TextArea<'static> {
        let mut ed = crate::input::editor();
        ed.insert_str(text);
        ed
    }

    #[test]
    fn complete_mode_auto_compact_and_rules_args() {
        let ctx = CompletionContext::default();

        let mut ed = editor_with("/mode wo");
        assert!(matches!(
            complete_editor(&mut ed, &ctx),
            CompleteResult::Modified { notice: None }
        ));
        assert_eq!(ed.lines(), &["/mode workspace-access"]);

        let mut ed = editor_with("/mode ");
        match complete_editor(&mut ed, &ctx) {
            CompleteResult::Notice(n) => {
                assert!(n.starts_with("Mode: ") && n.contains("full-access"), "{n}");
            }
            _ => panic!("expected Mode notice"),
        }

        let mut ed = editor_with("/auto_compact st");
        assert!(matches!(
            complete_editor(&mut ed, &ctx),
            CompleteResult::Modified { notice: None }
        ));
        assert_eq!(ed.lines(), &["/auto_compact status"]);

        let mut ed = editor_with("/auto_compact o");
        match complete_editor(&mut ed, &ctx) {
            CompleteResult::Notice(n) => assert!(n.contains("on") && n.contains("off"), "{n}"),
            _ => panic!("expected Auto-compact choices"),
        }

        let mut ed = editor_with("/rules r");
        assert!(matches!(
            complete_editor(&mut ed, &ctx),
            CompleteResult::Modified { notice: None }
        ));
        assert_eq!(ed.lines(), &["/rules remove"]);

        let mut ed = editor_with("/rules remove ");
        match complete_editor(&mut ed, &ctx) {
            CompleteResult::Notice(n) => assert!(n.contains("Usage: /rules remove"), "{n}"),
            _ => panic!("expected usage notice"),
        }
    }

    #[test]
    fn complete_agents_and_resume_candidates() {
        let agents = vec![
            "main".to_owned(),
            "explore".to_owned(),
            "a1b2c3d4".to_owned(),
        ];
        let resume_ids = vec![
            "019abc12-1111-7000-8000-000000000001".to_owned(),
            "019abc12-2222-7000-8000-000000000002".to_owned(),
            "deadbeef-3333-7000-8000-000000000003".to_owned(),
        ];
        let ctx = CompletionContext {
            agent_candidates: &agents,
            resume_ids: &resume_ids,
            ..Default::default()
        };

        let mut ed = editor_with("/agents ex");
        assert!(matches!(
            complete_editor(&mut ed, &ctx),
            CompleteResult::Modified { notice: None }
        ));
        assert_eq!(ed.lines(), &["/agents explore"]);

        let mut ed = editor_with("/agents ma");
        assert!(matches!(
            complete_editor(&mut ed, &ctx),
            CompleteResult::Modified { notice: None }
        ));
        assert_eq!(ed.lines(), &["/agents main"]);

        let mut ed = editor_with("/agents a1");
        assert!(matches!(
            complete_editor(&mut ed, &ctx),
            CompleteResult::Modified { notice: None }
        ));
        assert_eq!(ed.lines(), &["/agents a1b2c3d4"]);

        // Unique 8-char prefix completes to short prefix.
        let mut ed = editor_with("/resume dead");
        assert!(matches!(
            complete_editor(&mut ed, &ctx),
            CompleteResult::Modified { notice: None }
        ));
        assert_eq!(ed.lines(), &["/resume deadbeef"]);

        // Colliding 8-char prefix completes via unique full IDs.
        let mut ed = editor_with("/resume 019abc12-2");
        assert!(matches!(
            complete_editor(&mut ed, &ctx),
            CompleteResult::Modified { notice: None }
        ));
        assert_eq!(
            ed.lines(),
            &["/resume 019abc12-2222-7000-8000-000000000002"]
        );

        // Extending past 8 chars of a unique prefix completes to full ID.
        let mut ed = editor_with("/resume deadbeef-3");
        assert!(matches!(
            complete_editor(&mut ed, &ctx),
            CompleteResult::Modified { notice: None }
        ));
        assert_eq!(
            ed.lines(),
            &["/resume deadbeef-3333-7000-8000-000000000003"]
        );
    }

    #[test]
    fn complete_export_md_paths_without_image_extension_filter() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("docs")).unwrap();
        std::fs::write(dir.path().join("docs/notes.md"), "hi").unwrap();
        std::fs::write(dir.path().join("docs/report.txt"), "hi").unwrap();

        let ctx = CompletionContext {
            workspace_root: Some(dir.path()),
            ..Default::default()
        };

        let mut ed = editor_with("/export-md do");
        assert!(matches!(
            complete_editor(&mut ed, &ctx),
            CompleteResult::Modified { notice: None }
        ));
        assert_eq!(ed.lines(), &["/export-md docs/"]);

        let mut ed = editor_with("/export-md docs/no");
        assert!(matches!(
            complete_editor(&mut ed, &ctx),
            CompleteResult::Modified { notice: None }
        ));
        assert_eq!(ed.lines(), &["/export-md docs/notes.md"]);

        let mut ed = editor_with("/export-md docs/re");
        assert!(matches!(
            complete_editor(&mut ed, &ctx),
            CompleteResult::Modified { notice: None }
        ));
        assert_eq!(ed.lines(), &["/export-md docs/report.txt"]);

        let mut ed = editor_with("/export-md docs/");
        match complete_editor(&mut ed, &ctx) {
            CompleteResult::Notice(n) => {
                assert!(n.contains("notes.md") && n.contains("report.txt"), "{n}");
            }
            _ => panic!("expected Paths notice"),
        }
    }
}

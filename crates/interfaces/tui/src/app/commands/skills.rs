use super::{App, InfoKind, Panel};
use crate::{input, text::display_single_line};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use tars_catalog::skills::SkillEntry;

impl App {
    pub(super) fn skills_command(&mut self, query: &str) {
        let (action, arg) = query.split_once(char::is_whitespace).unwrap_or((query, ""));
        let managing = matches!(action, "add" | "remove");
        if managing {
            let Some(session) = self
                .entries
                .get(self.selected)
                .and_then(|e| e.session.as_ref())
            else {
                self.set_active_notice("Open a session to manage skills.");
                return;
            };
            let path = arg.trim();
            let root = if let Some(rest) = path.strip_prefix("~/")
                && let Some(home) = tars_config::process_home_dir()
            {
                home.join(rest.trim_start_matches('/'))
            } else {
                std::path::PathBuf::from(path)
            };
            if !root.is_absolute() {
                self.set_active_notice(
                    "Use /skills add|remove <absolute directory of skill packages>",
                );
                return;
            }
            if let Err(err) = session.set_skill_source(&root, action == "add") {
                self.set_active_notice(format!(
                    "Could not {action} source ({err}). Check the directory and its skill packages."
                ));
                return;
            }
            self.set_active_notice(if action == "add" {
                "Skill source added to this session."
            } else {
                "Skill source detached. Files preserved."
            });
        }
        self.panel = Some(Panel::Skills {
            query: if managing {
                String::new()
            } else {
                query.to_owned()
            },
            selected: 0,
        });
    }

    pub(crate) fn matching_skills(&self, query: &str) -> Vec<SkillEntry> {
        let Some(session) = self
            .entries
            .get(self.selected)
            .and_then(|e| e.session.as_ref())
        else {
            return vec![];
        };
        let query = query.trim().trim_start_matches('$').to_lowercase();
        let mut skills = session.skill_catalog();
        skills.retain(|s| s.name.contains(&query) || s.description.to_lowercase().contains(&query));
        let ws = self.active_at_completion_workspace();
        let project = ws.as_ref().map(|p| p.join(".tars/skills"));
        let agents = ws.as_ref().map(|p| p.join(".agents/skills"));
        skills.sort_by(|a, b| {
            let rank = |s: &SkillEntry| {
                if Some(&s.source_root) == project.as_ref() {
                    0
                } else if Some(&s.source_root) == agents.as_ref() {
                    1
                } else {
                    2
                }
            };
            rank(a)
                .cmp(&rank(b))
                .then_with(|| a.source_root.cmp(&b.source_root))
        });
        skills
    }

    pub(crate) fn skill_source(&self, s: &SkillEntry, width: usize) -> String {
        if let Some(ws) = self.active_at_completion_workspace()
            && let Ok(relative) = s.source_root.strip_prefix(ws)
            && (relative == std::path::Path::new(".tars/skills")
                || relative == std::path::Path::new(".agents/skills"))
        {
            return format!("Project · {}", relative.display());
        }
        let global = tars_config::process_home_dir()
            .is_some_and(|home| home.join(".agents/skills") == s.source_root)
            || self
                .entries
                .get(self.selected)
                .and_then(|e| e.session.as_ref())
                .and_then(|session| session.definition().prelude.config_dir)
                .is_some_and(|dir| dir.join("skills") == s.source_root);
        let label = if global { "Global" } else { "Configured" };
        let path = crate::text::format_workspace_label(
            &s.source_root,
            width.saturating_sub(label.len() + 3),
        );
        format!("{label} · {path}")
    }

    pub(crate) fn disabled_skills(&self) -> std::collections::BTreeSet<String> {
        self.entries
            .get(self.selected)
            .and_then(|e| e.session.as_ref())
            .map(|session| session.definition().prelude.disabled_skills)
            .unwrap_or_default()
    }

    pub(crate) fn skill_badges(&self, skills: &[SkillEntry]) -> Vec<String> {
        let loaded = self
            .entries
            .get(self.selected)
            .and_then(|e| e.session.as_ref())
            .map(|session| session.loaded_skill_digests())
            .unwrap_or_default();
        let disabled = self.disabled_skills();
        let draft = self
            .active_editor()
            .lines()
            .iter()
            .flat_map(|line| line.split_whitespace())
            .filter_map(|word| word.strip_prefix('$'))
            .collect::<std::collections::HashSet<_>>();
        skills
            .iter()
            .map(|skill| {
                let mut label = String::new();
                if disabled.contains(&skill.name) {
                    label.push_str(" [off]");
                }
                if draft.contains(skill.name.as_str()) {
                    label.push_str(" [draft]");
                }
                if let Some(hash) = loaded.get(&skill.name) {
                    label.push_str(if hash == &skill.sha256 {
                        " [loaded]"
                    } else {
                        " [version differs]"
                    });
                }
                label
            })
            .collect()
    }

    pub(super) fn skill_key(&mut self, query: &mut String, selected: &mut usize, key: KeyEvent) {
        let skills = self.matching_skills(query);
        let last = skills.len().saturating_sub(1);
        *selected = (*selected).min(last);
        let code = match key.code {
            KeyCode::Char(c) if key.modifiers == KeyModifiers::CONTROL => {
                match c.to_ascii_lowercase() {
                    'p' => KeyCode::PageUp,
                    'n' => KeyCode::PageDown,
                    'a' => KeyCode::Home,
                    'e' => KeyCode::End,
                    _ => key.code,
                }
            }
            code => code,
        };
        let current = skills.get(*selected);
        let off = current.is_some_and(|s| self.disabled_skills().contains(&s.name));
        match code {
            _ if input::control(key, 't') && current.is_some() => {
                let name = &skills[*selected].name;
                if let Some(session) = self.entries[self.selected].session.as_ref()
                    && let Err(err) = session.set_skill_enabled(name, off)
                {
                    self.set_active_notice(format!("Could not change skill: {err}"));
                }
            }
            KeyCode::Up => *selected = selected.saturating_sub(1),
            KeyCode::Down => *selected = (*selected + 1).min(last),
            KeyCode::Home => *selected = 0,
            KeyCode::End => *selected = last,
            KeyCode::PageUp | KeyCode::PageDown if !skills.is_empty() => {
                let mut starts = (0..skills.len())
                    .filter(|&i| i == 0 || skills[i - 1].source_root != skills[i].source_root);
                if code == KeyCode::PageDown {
                    if let Some(next) = starts.find(|&i| i > *selected) {
                        *selected = next;
                    }
                } else {
                    *selected = starts.rfind(|&i| i < *selected).unwrap_or(0);
                }
            }
            KeyCode::Backspace => {
                query.pop();
                *selected = 0;
            }
            KeyCode::Char(c)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                query.push(c);
                *selected = 0;
            }
            KeyCode::Enter | KeyCode::Tab
                if key.kind == KeyEventKind::Press && !skills.is_empty() && !off =>
            {
                let editor = self.active_editor_mut();
                let cursor = editor.cursor();
                let line = &editor.lines()[cursor.0];
                let byte = input::char_col_to_byte(line, cursor.1);
                let space = if line[..byte].ends_with(|c: char| !c.is_whitespace()) {
                    " "
                } else {
                    ""
                };
                editor.insert_str(format!("{space}${} ", skills[*selected].name));
                self.entries[self.selected].reset_history_cursor();
                return;
            }
            KeyCode::Right if !skills.is_empty() => {
                let s = &skills[*selected];
                let mut lines = vec![
                    display_single_line(&s.description),
                    String::new(),
                    self.skill_source(s, usize::MAX),
                    display_single_line(&s.skill_file.to_string_lossy()),
                ];
                for (kind, paths) in [
                    ("scripts", &s.resources.scripts),
                    ("references", &s.resources.references),
                    ("assets", &s.resources.assets),
                ] {
                    lines.push(format!("{} {kind}", paths.len()));
                    lines.extend(
                        paths
                            .iter()
                            .map(|path| format!("  {}", display_single_line(path))),
                    );
                }
                self.picker_parents.push(Panel::Skills {
                    query: query.clone(),
                    selected: *selected,
                });
                self.panel = Some(Panel::Info {
                    title: format!(
                        "${}{} · Esc back",
                        s.name,
                        self.skill_badges(std::slice::from_ref(s))[0]
                    ),
                    kind: InfoKind::Plain,
                    scroll: 0,
                    lines,
                });
                return;
            }
            _ => {}
        }
        self.panel = Some(Panel::Skills {
            query: std::mem::take(query),
            selected: *selected,
        });
    }

    pub(in crate::app) fn expand_skill_mentions(
        session: &tars_app::application::ManagedSession,
        text: String,
    ) -> String {
        if !text.contains('$') {
            return text;
        }
        let skills = session.available_skills();
        let mut names = Vec::new();
        for name in text.split_whitespace().filter_map(|w| w.strip_prefix('$')) {
            if skills.iter().any(|s| s.name == name) && !names.contains(&name) {
                names.push(name);
            }
        }
        if names.is_empty() {
            return text;
        }
        format!(
            "Load and follow these skills using the `load_skill` tool in order: `{}`.\n\nUser request:\n{text}",
            names.join("`, `")
        )
    }
}

//! Tests for Daily UX Wave 1 Phase 2 (D3 custom commands + /skill:<name>, D4 /effort + /thinking).

use super::support::*;
use crate::{app::Panel, preview::Preview, render};
use causa::kernel::{InvocationId, RoundId, TurnId};
use crossterm::event::{Event, KeyCode};
use ratatui::{Terminal, backend::TestBackend};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

fn screen(app: &crate::app::App) -> String {
    let mut terminal = Terminal::new(TestBackend::new(100, 40)).unwrap();
    terminal.draw(|frame| render::draw(frame, app)).unwrap();
    terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect()
}

fn type_str(app: &mut crate::app::App, s: &str) {
    for ch in s.chars() {
        app.event(key(KeyCode::Char(ch)));
    }
}

fn info_lines(app: &crate::app::App) -> Vec<String> {
    match &app.panel {
        Some(Panel::Info { lines, .. }) => lines.clone(),
        other => panic!("expected Panel::Info, present: {}", other.is_some()),
    }
}

async fn spawn_anthropic_wire_server()
-> (String, Arc<Mutex<Vec<Value>>>, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/v1/messages", listener.local_addr().unwrap());
    let requests = Arc::new(Mutex::new(Vec::new()));
    let captured = requests.clone();
    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let captured = captured.clone();
            tokio::spawn(async move {
                let mut data = Vec::new();
                let (header_end, content_len) = loop {
                    let mut chunk = [0; 4096];
                    let Ok(count) = socket.read(&mut chunk).await else {
                        return;
                    };
                    if count == 0 {
                        return;
                    }
                    data.extend_from_slice(&chunk[..count]);
                    if let Some(end) = data.windows(4).position(|b| b == b"\r\n\r\n") {
                        let headers = String::from_utf8_lossy(&data[..end]);
                        let len = headers
                            .lines()
                            .find_map(|line| {
                                let (name, value) = line.split_once(':')?;
                                name.eq_ignore_ascii_case("content-length")
                                    .then(|| value.trim().parse::<usize>().unwrap())
                            })
                            .unwrap_or(0);
                        break (end + 4, len);
                    }
                };
                while data.len() < header_end + content_len {
                    let mut chunk = [0; 4096];
                    let Ok(count) = socket.read(&mut chunk).await else {
                        return;
                    };
                    if count == 0 {
                        return;
                    }
                    data.extend_from_slice(&chunk[..count]);
                }
                let body: Value =
                    serde_json::from_slice(&data[header_end..header_end + content_len]).unwrap();
                captured.lock().unwrap().push(body);

                let sse = [
                    format!(
                        "event: message_start\ndata: {}\n\n",
                        json!({"type":"message_start","message":{"id":"m1","content":[],"stop_reason":null}})
                    ),
                    format!(
                        "event: content_block_start\ndata: {}\n\n",
                        json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}})
                    ),
                    format!(
                        "event: content_block_delta\ndata: {}\n\n",
                        json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"ok"}})
                    ),
                    format!(
                        "event: content_block_stop\ndata: {}\n\n",
                        json!({"type":"content_block_stop","index":0})
                    ),
                    format!(
                        "event: message_delta\ndata: {}\n\n",
                        json!({"type":"message_delta","delta":{"stop_reason":"end_turn"}})
                    ),
                    format!(
                        "event: message_stop\ndata: {}\n\n",
                        json!({"type":"message_stop"})
                    ),
                ]
                .concat();
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}",
                    sse.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    (endpoint, requests, handle)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn du05_du06_tui_custom_commands_trust_gating_no_builtin_hijack_and_skill_dispatch() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_dir = dir.path().join("cfg");
    let ws = dir.path().join("ws");
    let user_cmds = cfg_dir.join("commands");
    let ws_cmds = ws.join(".tars").join("commands");
    let ws_skill = ws.join(".tars").join("skills").join("triage");
    std::fs::create_dir_all(&user_cmds).unwrap();
    std::fs::create_dir_all(&ws_cmds).unwrap();
    std::fs::create_dir_all(&ws_skill).unwrap();

    // User custom commands (including an attempted built-in hijack `new.md`).
    std::fs::write(
        user_cmds.join("review.md"),
        "---\ndescription: User review\nargument-hint: <file>\n---\nUserReview $1 | All:$ARGUMENTS | Cost:$$1 | !{echo pwned}\n",
    )
    .unwrap();
    std::fs::write(user_cmds.join("new.md"), "HIJACKED_NEW").unwrap();

    // Workspace custom commands (override `review`, add `deploy`, attempt hijack `help`).
    std::fs::write(
        ws_cmds.join("review.md"),
        "---\ndescription: Workspace review\nargument-hint: <target>\n---\nWsReview 1=[$1] All=[$ARGUMENTS] Cost=$$2 !{id}\n",
    )
    .unwrap();
    std::fs::write(
        ws_cmds.join("deploy.md"),
        "---\ndescription: Deploy service\n---\nDeploy target: $ARGUMENTS\n",
    )
    .unwrap();
    std::fs::write(ws_cmds.join("help.md"), "HIJACKED_HELP").unwrap();

    // Workspace skill.
    std::fs::write(
        ws_skill.join("SKILL.md"),
        "---\nname: triage\ndescription: Triage failing tests\n---\nInvestigate failures.\n",
    )
    .unwrap();

    // Config file under `cfg/config.toml` so `options.config.config_dir()` is `Some(cfg_dir)`.
    let cfg_file = cfg_dir.join("config.toml");
    let server = Server::new().await;
    std::fs::write(
        &cfg_file,
        format!(
            "version = 1\ndefault_profile = 'local'\n[profiles.local]\nprovider = 'openai-chat'\nmodel = 'fixture-model'\nendpoint = '{}'\napi_key_env = 'PATH'\n",
            server.endpoint
        ),
    )
    .unwrap();
    let loaded_config = Arc::new(
        tars_core::config::Config::load(tars_core::config::ConfigSource::File(cfg_file)).unwrap(),
    );

    let mut app = crate::app::App::new(crate::options::Options {
        store: dir.path().join("store"),
        recovery_dir: dir.path().to_path_buf(),
        config: Arc::clone(&loaded_config),
        profile: None,
        preset: None,
        config_path: None,
        credentials_path: None,
        workspace: Some(ws.clone()),
        code_execution_enabled: None,
        no_config: false,
        check_folder_trust: false,
        startup_action: crate::options::StartupAction::Default,
    });
    app.clock = crate::app::Clock::manual(std::time::Instant::now());

    // 1. Without open session, `/skill:triage` shows friendly notice without submitting.
    app.event(Event::Paste("/skill:triage".into()));
    app.event(key(KeyCode::Enter));
    assert_eq!(app.notice, "Open a session before running a skill command.");
    assert_eq!(server.requests.lock().unwrap().len(), 0);
    app.scratch_editor = crate::input::editor();

    // 2. Open session in UNTRUSTED workspace (trusted_workspace == None):
    // `.tars/commands/` MUST NOT load; user commands & session skills DO load.
    let mut def = fixture_definition("openai-chat", &server.endpoint);
    def.workspace_root = Some(ws.clone());
    def.prelude.config_dir = Some(cfg_dir.clone());
    def.prelude.skills_enabled = true;
    def.prelude.include_workspace_skills = true;
    create_with_definition(&mut app, def).await;

    assert!(!app.custom_commands.commands.contains_key("deploy"));
    assert_eq!(
        app.custom_commands.commands["review"].scope,
        tars_core::commands::CommandScope::User
    );

    // `/new` built-in MUST NOT be hijacked by `new.md`!
    let before_count = app.entries.len();
    app.event(Event::Paste("/new".into()));
    app.event(key(KeyCode::Enter));
    until(&mut app, |a| {
        a.entries.len() == before_count + 1 && a.entries[a.selected].session.is_some()
    })
    .await;
    assert_eq!(server.requests.lock().unwrap().len(), 0);

    // 3. Trust the workspace via FolderTrustChecked -> `.tars/commands/` now activates!
    let canon_ws = std::fs::canonicalize(&ws).unwrap();
    app.complete(crate::app::jobs::Message::FolderTrustChecked(
        ws.clone(),
        crate::app::jobs::FolderTrustCheck::Trusted(canon_ws),
    ));
    assert!(app.custom_commands.commands.contains_key("deploy"));
    assert_eq!(
        app.custom_commands.commands["review"].scope,
        tars_core::commands::CommandScope::Workspace
    );

    // `/` popup lists custom commands ([workspace], [user]) + [skill].
    app.event(key(KeyCode::Char('/')));
    let popup_items = app.matching_slash_command_items("");
    let names: Vec<&str> = popup_items.iter().map(|i| i.name.as_str()).collect();
    assert!(names.contains(&"deploy"));
    assert!(names.contains(&"review"));
    assert!(names.contains(&"skill:triage"));
    // Built-in `new` & `help` appear exactly once (never duplicated/hijacked).
    assert_eq!(names.iter().filter(|n| **n == "new").count(), 1);
    assert_eq!(names.iter().filter(|n| **n == "help").count(), 1);
    let popup_view = screen(&app);
    assert!(popup_view.contains("/help"), "{popup_view}");
    app.event(key(KeyCode::Esc));

    // Panel::Commands Tab completion completes `dep` -> `deploy `.
    app.event(key(KeyCode::Char('/')));
    type_str(&mut app, "dep");
    app.event(key(KeyCode::Tab));
    match &app.panel {
        Some(Panel::Commands { query, .. }) => assert_eq!(query, "deploy "),
        _ => panic!("expected Panel::Commands after Tab"),
    }
    app.event(key(KeyCode::Esc));

    // Editor Tab completion (via paste into editor) completes `/dep` -> `/deploy `.
    app.event(Event::Paste("/dep".into()));
    app.event(key(KeyCode::Tab));
    assert_eq!(app.entries[app.selected].editor.lines(), &["/deploy "]);
    app.entries[app.selected].editor = crate::input::editor();

    // Execute overridden workspace `/review "foo bar" baz` -> expands template & submits cleanly.
    app.event(Event::Paste("/review \"foo bar\" baz".into()));
    app.event(key(KeyCode::Enter));
    until(&mut app, |_a| server.requests.lock().unwrap().len() == 1).await;
    {
        let reqs = server.requests.lock().unwrap();
        let last_msg = reqs.last().unwrap()["messages"]
            .as_array()
            .unwrap()
            .last()
            .unwrap()["content"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(
            last_msg.contains("WsReview 1=[foo bar] All=[\"foo bar\" baz] Cost=$2 !{id}"),
            "{last_msg}"
        );
    }

    // While turn 1 is still running, `/deploy prod` queues into `queued_prompts`!
    app.event(Event::Paste("/deploy prod".into()));
    app.event(key(KeyCode::Enter));
    assert_eq!(app.entries[app.selected].queued_prompts.len(), 1);
    assert_eq!(
        app.entries[app.selected].queued_prompts[0].text,
        "Deploy target: prod\n"
    );
    app.entries[app.selected].queued_prompts.clear();

    // Finish turn 1.
    server.release.add_permits(1);
    until(&mut app, |a| {
        a.entries[a.selected].execution == "Completed" && !a.entries[a.selected].is_turn_running()
    })
    .await;

    // 4. `/skill:triage fix flaky test` submits structured load_skill prompt;
    // `/skill:missing` shows notice without submitting.
    app.event(Event::Paste("/skill:missing".into()));
    app.event(key(KeyCode::Enter));
    assert!(
        app.entries[app.selected]
            .notice
            .contains("Unknown skill 'missing'"),
        "{}",
        app.entries[app.selected].notice
    );
    assert_eq!(server.requests.lock().unwrap().len(), 1);
    app.entries[app.selected].editor = crate::input::editor();

    app.event(Event::Paste("/skill:triage fix flaky test".into()));
    app.event(key(KeyCode::Enter));
    until(&mut app, |_a| server.requests.lock().unwrap().len() == 2).await;
    {
        let reqs = server.requests.lock().unwrap();
        let last = reqs.last().unwrap().to_string();
        assert!(last.contains("load_skill"), "{last}");
        assert!(last.contains("triage"), "{last}");
        assert!(last.contains("fix flaky test"), "{last}");
    }
    server.release.add_permits(1);
    until(&mut app, |a| {
        a.entries[a.selected].execution == "Completed" && !a.entries[a.selected].is_turn_running()
    })
    .await;

    let store_dir = dir.path().join("store");
    let resumed_id = app.entries[app.selected].id().to_owned();
    app.quitting = true;
    until(&mut app, |a| a.done).await;

    // 5. Reopen via `-r <id>` (`StartupAction::Resume`) on a trusted workspace refreshes
    //    `trusted_workspace` silently (never triggers `FolderTrustWizard`) and loads `.tars/commands`.
    let trust_host = tars_core::application::SessionHost::new(Some(store_dir.clone()));
    trust_host
        .trust_workspace_folder(&ws)
        .await
        .expect("trust ws in sqlite");
    drop(trust_host);
    let mut resumed_app = crate::app::App::new(crate::options::Options {
        store: store_dir.clone(),
        recovery_dir: dir.path().to_path_buf(),
        config: Arc::clone(&loaded_config),
        profile: None,
        preset: None,
        config_path: None,
        credentials_path: None,
        workspace: Some(ws.clone()),
        code_execution_enabled: None,
        no_config: true,
        check_folder_trust: true,
        startup_action: crate::options::StartupAction::Resume(resumed_id),
    });
    resumed_app.clock = crate::app::Clock::manual(std::time::Instant::now());
    resumed_app.list();
    until(&mut resumed_app, |a| {
        !a.listing && a.jobs.is_empty() && a.entries.iter().any(|e| e.session.is_some())
    })
    .await;
    assert!(
        resumed_app.folder_trust.is_none(),
        "resuming via -r must never pop FolderTrustWizard"
    );
    assert!(
        resumed_app.trusted_workspace.is_some(),
        "silent trust cache refresh should populate trusted_workspace on trusted -r resume"
    );
    resumed_app.event(key(KeyCode::Char('/')));
    let resumed_cmds = resumed_app.matching_slash_command_items("");
    assert!(
        resumed_cmds.iter().any(|i| i.name == "deploy"),
        "expected workspace command `deploy` on `-r` resume, got: {:?}",
        resumed_cmds.iter().map(|i| &i.name).collect::<Vec<_>>()
    );
    resumed_app.event(key(KeyCode::Esc));
    resumed_app.quitting = true;
    until(&mut resumed_app, |a| a.done).await;

    // Counterexample: `-r` resume in an UNTRUSTED workspace shows no wizard AND keeps `.tars/commands` blocked.
    let untrusted_ws = dir.path().join("untrusted-resume-ws");
    std::fs::create_dir_all(untrusted_ws.join(".tars/commands")).unwrap();
    std::fs::write(
        untrusted_ws.join(".tars/commands/secretcmd.md"),
        "Must stay hidden when untrusted: $ARGUMENTS\n",
    )
    .unwrap();
    let mut seed_app = super::support::app(dir.path());
    let mut untrusted_def = fixture_definition("openai-chat", &server.endpoint);
    untrusted_def.workspace_root = Some(untrusted_ws.clone());
    create_with_definition(&mut seed_app, untrusted_def).await;
    let untrusted_id = seed_app.entries[0].id().to_owned();
    seed_app.quitting = true;
    until(&mut seed_app, |a| a.done).await;

    let mut untrusted_app = crate::app::App::new(crate::options::Options {
        store: store_dir,
        recovery_dir: dir.path().to_path_buf(),
        config: Arc::clone(&loaded_config),
        profile: None,
        preset: None,
        config_path: None,
        credentials_path: None,
        workspace: Some(untrusted_ws.clone()),
        code_execution_enabled: None,
        no_config: true,
        check_folder_trust: true,
        startup_action: crate::options::StartupAction::Resume(untrusted_id),
    });
    untrusted_app.clock = crate::app::Clock::manual(std::time::Instant::now());
    untrusted_app.list();
    until(&mut untrusted_app, |a| {
        !a.listing && a.jobs.is_empty() && a.entries.iter().any(|e| e.session.is_some())
    })
    .await;
    assert!(untrusted_app.folder_trust.is_none());
    assert!(untrusted_app.trusted_workspace.is_none());
    assert!(
        !untrusted_app
            .custom_commands
            .commands
            .contains_key("secretcmd")
    );
    untrusted_app.quitting = true;
    until(&mut untrusted_app, |a| a.done).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn du08_tui_effort_command_badge_status_and_thinking_toggle() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(dir.path());
    let (endpoint, requests, server_task) = spawn_anthropic_wire_server().await;
    create_provider(&mut app, "anthropic", &endpoint).await;

    // 1. `/effort` with no args reports unset + usage.
    app.event(Event::Paste("/effort".into()));
    app.event(key(KeyCode::Enter));
    assert!(
        app.entries[0].notice.contains("Reasoning effort: unset"),
        "{}",
        app.entries[0].notice
    );

    // Tab completion on `/effort h` -> `/effort high`.
    app.event(Event::Paste("/effort h".into()));
    app.event(key(KeyCode::Tab));
    assert_eq!(app.entries[0].editor.lines(), &["/effort high"]);
    app.event(key(KeyCode::Enter));
    assert_eq!(
        app.entries[0]
            .session
            .as_ref()
            .unwrap()
            .reasoning_effort()
            .as_deref(),
        Some("high")
    );
    assert!(
        app.entries[0].notice.is_empty(),
        "{}",
        app.entries[0].notice
    );
    let view = screen(&app);
    assert!(view.contains(" ask · high "), "{view}");
    assert!(!view.contains("fixture-model · high"), "{view}");
    assert!(!view.contains("effort:"), "{view}");
    assert!(!view.contains("Reasoning effort set"), "{view}");

    // `/status` includes `Reasoning effort: high`.
    app.event(Event::Paste("/status".into()));
    app.event(key(KeyCode::Enter));
    let status_joined = info_lines(&app).join("\n");
    assert!(
        status_joined.contains("Reasoning effort: high"),
        "{status_joined}"
    );
    app.event(key(KeyCode::Esc));

    // Submit turn -> Anthropic wire JSON has thinking: {"type": "adaptive"} and effort "high".
    until(&mut app, |a| {
        matches!(
            a.entries[0].session.as_ref().unwrap().status().save,
            tars_core::application::SaveStatus::Saved { .. }
        )
    })
    .await;
    app.event(Event::Paste("hello".into()));
    app.event(key(KeyCode::Enter));
    until(&mut app, |a| {
        requests.lock().unwrap().len() == 1
            && a.entries[0].execution == "Completed"
            && !a.entries[0].is_turn_running()
    })
    .await;
    {
        let reqs = requests.lock().unwrap();
        assert_eq!(reqs[0]["thinking"], json!({"type": "adaptive"}));
        assert_eq!(reqs[0]["output_config"]["effort"], json!("high"));
    }

    // `/effort off` -> wire JSON has thinking: {"type": "disabled"} and no output_config.effort.
    app.event(Event::Paste("/effort off".into()));
    app.event(key(KeyCode::Enter));
    assert!(
        app.entries[0].notice.is_empty(),
        "{}",
        app.entries[0].notice
    );
    let off_view = screen(&app);
    assert!(off_view.contains("ask · fixture-model · off"), "{off_view}");
    assert!(!off_view.contains("effort:"), "{off_view}");
    until(&mut app, |a| {
        matches!(
            a.entries[0].session.as_ref().unwrap().status().save,
            tars_core::application::SaveStatus::Saved { .. }
        )
    })
    .await;
    app.event(Event::Paste("hello 2".into()));
    app.event(key(KeyCode::Enter));
    until(&mut app, |a| {
        requests.lock().unwrap().len() == 2
            && a.entries[0].execution == "Completed"
            && !a.entries[0].is_turn_running()
    })
    .await;
    {
        let reqs = requests.lock().unwrap();
        assert_eq!(reqs[1]["thinking"], json!({"type": "disabled"}));
        assert!(reqs[1].get("output_config").is_none());
    }

    // `/effort default` clears override -> effort disappears from composer badge without notice spam.
    app.event(Event::Paste("/effort default".into()));
    app.event(key(KeyCode::Enter));
    assert_eq!(
        app.entries[0].session.as_ref().unwrap().reasoning_effort(),
        None
    );
    assert!(
        app.entries[0].notice.is_empty(),
        "{}",
        app.entries[0].notice
    );
    let default_view = screen(&app);
    assert!(
        default_view.contains("ask · fixture-model "),
        "{default_view}"
    );
    assert!(
        !default_view.contains("ask · fixture-model · "),
        "{default_view}"
    );
    assert!(!default_view.contains("effort:"), "{default_view}");

    // 2. `/thinking` toggle + Preview >6-row expansion & persistence across Preview::start.
    assert!(!app.show_thinking);
    let mut preview = Preview::default();
    preview.start(
        InvocationId {
            turn_id: TurnId::new("t1"),
            round_id: RoundId(0),
        },
        app.show_thinking,
    );
    preview.append_reasoning(
        "line 1\nline 2\nline 3\nline 4\nline 5\nline 6\nline 7\nline 8",
        false,
    );
    preview.layout(80);
    // Default (`show_thinking == false`): remains single-row collapsed during streaming to prevent scroll jumps.
    assert!(preview.is_reasoning_collapsed());
    assert_eq!(preview.reasoning_tail_window(), (0, 0));
    // Body text arrives -> remains single-row collapsed when `show_thinking == false`.
    preview.append("answer", false);
    preview.layout(80);
    assert!(preview.is_reasoning_collapsed());
    assert_eq!(preview.reasoning_tail_window(), (0, 0));

    // `/thinking ` + Tab completes `on` or `off`, and `/thinking on` expands immediately.
    app.event(Event::Paste("/thinking o".into()));
    app.event(key(KeyCode::Tab));
    assert!(app.entries[0].notice.contains("Thinking: on, off"));
    app.entries[0].editor = crate::input::editor();

    app.entries[0].preview = preview;
    app.event(Event::Paste("/thinking on".into()));
    app.event(key(KeyCode::Enter));
    assert!(app.show_thinking);
    assert!(!app.entries[0].preview.is_reasoning_collapsed());
    assert_eq!(app.entries[0].preview.reasoning_tail_window(), (0, 8));

    // Starting a new Preview turn passes `app.show_thinking` so preference persists.
    app.entries[0].preview.start(
        InvocationId {
            turn_id: TurnId::new("t2"),
            round_id: RoundId(0),
        },
        app.show_thinking,
    );
    app.entries[0]
        .preview
        .append_reasoning("a\nb\nc\nd\ne\nf\ng", false);
    app.entries[0].preview.append("body", false);
    app.entries[0].preview.layout(80);
    assert!(!app.entries[0].preview.is_reasoning_collapsed());
    assert_eq!(app.entries[0].preview.reasoning_tail_window(), (0, 7));

    app.event(Event::Paste("/thinking off".into()));
    app.event(key(KeyCode::Enter));
    assert!(!app.show_thinking);
    assert!(app.entries[0].preview.is_reasoning_collapsed());

    app.quitting = true;
    until(&mut app, |a| a.done).await;
    server_task.abort();
}

fn minimal_png() -> Vec<u8> {
    let mut bytes = Vec::from(*b"\x89PNG\r\n\x1a\n");
    bytes.extend_from_slice(&[0x00, 0x00, 0x00, 0x0D, b'I', b'H', b'D', b'R']);
    bytes.extend_from_slice(&[0x00; 17]);
    bytes
}

fn alt(letter: char) -> Event {
    Event::Key(crossterm::event::KeyEvent::new(
        KeyCode::Char(letter),
        crossterm::event::KeyModifiers::ALT,
    ))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn du09_tui_large_paste_chips_atomic_edit_scratch_history_editor_queue_and_submit() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(dir.path());

    // 1. Scratch editor: 6-line paste creates chip, triggers draft guard, and Backspace removes atomically.
    let six_lines = "alpha\nbeta\ngamma\ndelta\nepsilon\nzeta";
    app.event(Event::Paste(six_lines.into()));
    assert_eq!(app.scratch_editor.lines(), &["[Pasted text #1 +6 lines]"]);
    assert!(!app.scratch_paste_store.is_empty());
    assert!(app.scratch_has_text_draft());
    app.event(ctrl('q'));
    assert!(app.confirmation.is_some());
    app.event(key(KeyCode::Char('n')));
    assert!(!app.quitting);
    app.event(key(KeyCode::Backspace));
    assert_eq!(app.scratch_editor.lines(), &[""]);
    assert!(app.scratch_paste_store.is_empty());
    assert!(!app.scratch_has_text_draft());

    // Open session with a local image file to verify image path paste still wins over text chips.
    let img_path = dir.path().join("shot.png");
    std::fs::write(&img_path, minimal_png()).unwrap();
    let server = Server::new().await;
    create(&mut app, &server.endpoint).await;

    // 2. Pasting a local image path attaches image rather than creating a chip.
    app.event(Event::Paste(img_path.display().to_string()));
    assert_eq!(app.entries[0].pending_images.len(), 1);
    assert!(app.entries[0].paste_store.is_empty());
    app.entries[0].pending_images.clear();

    // 3. Small paste (< 6 lines and < 400 chars) inserts inline without chip.
    app.event(Event::Paste("line1\nline2\nline3\nline4\nline5".into()));
    assert_eq!(app.entries[0].editor.lines().len(), 5);
    assert!(app.entries[0].paste_store.is_empty());
    app.entries[0].editor = crate::input::editor();

    // 4. UTF-8 prefix + single-line >= 400 chars chip -> atomic Delete from before chip.
    let long_single = "x".repeat(400);
    app.event(Event::Paste("中文🚀 ".into()));
    app.event(Event::Paste(long_single.clone()));
    assert_eq!(
        app.entries[0].editor.lines(),
        &["中文🚀 [Pasted text #1 (400 chars)]"]
    );
    app.event(key(KeyCode::Home));
    for _ in 0.."中文🚀 ".chars().count() {
        app.event(key(KeyCode::Right));
    }
    app.event(key(KeyCode::Delete));
    assert_eq!(app.entries[0].editor.lines(), &["中文🚀 "]);
    assert!(app.entries[0].paste_store.is_empty());
    app.entries[0].editor = crate::input::editor();

    // 5. External $EDITOR receives single-pass expanded text, and returning edited text clears chips.
    let self_ref_body = format!(
        "head\n[Pasted text #3 +6 lines]\n3\n4\n5\n{}",
        "q".repeat(10)
    );
    app.event(Event::Paste("prefix ".into()));
    app.event(Event::Paste(self_ref_body.clone()));
    app.event(ctrl('g'));
    assert!(app.run_pending_external_edit_with(|initial| {
        assert_eq!(initial, format!("prefix {self_ref_body}"));
        Ok("edited external draft".to_owned())
    }));
    assert_eq!(app.entries[0].editor.lines(), &["edited external draft"]);
    assert!(app.entries[0].paste_store.is_empty());
    app.entries[0].editor = crate::input::editor();

    // 6. Submit expands chip losslessly in single pass (never double-expanding literal chip text).
    let chunk1_body = "first\n[Pasted text #4 +6 lines]\n3\n4\n5\n6";
    let chunk2_body = "second\n2\n3\n4\n5\n6";
    app.event(Event::Paste(chunk1_body.into()));
    app.event(Event::Paste(" + ".into()));
    app.event(Event::Paste(chunk2_body.into()));
    app.event(key(KeyCode::Enter));
    until(&mut app, |_| server.requests.lock().unwrap().len() == 1).await;
    {
        let reqs = server.requests.lock().unwrap();
        let content = reqs[0]["messages"].as_array().unwrap().last().unwrap()["content"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(content, format!("{chunk1_body} + {chunk2_body}"));
    }
    assert!(app.entries[0].paste_store.is_empty());

    // 7. While turn 1 is running, /queue enqueue expands chip into QueuedPrompt.text and clears store.
    let queued_body = "queued1\n2\n3\n4\n5\n6";
    app.event(Event::Paste(queued_body.into()));
    app.event(key(KeyCode::Enter));
    assert_eq!(app.entries[0].queued_prompts.len(), 1);
    assert_eq!(app.entries[0].queued_prompts[0].text, queued_body);
    assert!(app.entries[0].paste_store.is_empty());
    app.entries[0].queued_prompts.clear();

    server.release.add_permits(1);
    until(&mut app, |a| a.entries[0].execution == "Completed").await;

    // 8. History navigation saves/clears/restores paste_store without leaking stale chunks.
    let draft_body = "draft1\n2\n3\n4\n5\n6";
    app.event(Event::Paste(draft_body.into()));
    assert!(!app.entries[0].paste_store.is_empty());
    app.event(key(KeyCode::Up));
    assert!(app.entries[0].paste_store.is_empty());
    assert_eq!(app.entries[0].editor.lines().join("\n"), queued_body);
    app.event(key(KeyCode::Up));
    assert!(app.entries[0].paste_store.is_empty());
    assert_eq!(
        app.entries[0].editor.lines().join("\n"),
        format!("{chunk1_body} + {chunk2_body}")
    );
    // Navigate to bottom line of the multiline history entry, then step down through queued_body back to draft.
    while app.entries[0].editor.cursor().0 + 1 < app.entries[0].editor.lines().len() {
        app.event(key(KeyCode::Down));
    }
    app.event(key(KeyCode::Down));
    assert_eq!(app.entries[0].editor.lines().join("\n"), queued_body);
    while app.entries[0].editor.cursor().0 + 1 < app.entries[0].editor.lines().len() {
        app.event(key(KeyCode::Down));
    }
    app.event(key(KeyCode::Down));
    assert!(!app.entries[0].paste_store.is_empty());
    assert_eq!(
        app.entries[0]
            .paste_store
            .expand(&app.entries[0].editor.lines().join("\n")),
        draft_body
    );

    app.quitting = true;
    until(&mut app, |a| a.done).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn du10_tui_clipboard_image_paste_ctrl_v_alt_v_validation_and_limits() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app(dir.path());
    let server = Server::new().await;
    create(&mut app, &server.endpoint).await;

    // 1. Empty clipboard sets friendly notice and keeps draft clean.
    app.clipboard_image_reader = Arc::new(|| Ok(None));
    app.event(ctrl('v'));
    until(&mut app, |a| a.jobs.is_empty()).await;
    assert!(app.entries[0].pending_images.is_empty());
    assert_eq!(
        app.entries[0].notice,
        "Clipboard does not contain text or an image."
    );

    // 2. Ctrl+V attaches valid PNG as clipboard-1.png.
    app.clipboard_image_reader = Arc::new(|| Ok(Some(minimal_png())));
    app.event(ctrl('v'));
    until(&mut app, |a| a.jobs.is_empty()).await;
    assert_eq!(app.entries[0].pending_images.len(), 1);
    assert_eq!(
        app.entries[0].pending_images[0].name.as_deref(),
        Some("clipboard-1.png")
    );
    assert!(
        app.entries[0].notice.contains("Attached clipboard-1.png"),
        "{}",
        app.entries[0].notice
    );

    // 3. Alt+V attaches second valid PNG as clipboard-2.png.
    app.event(alt('v'));
    until(&mut app, |a| a.jobs.is_empty()).await;
    assert_eq!(app.entries[0].pending_images.len(), 2);
    assert_eq!(
        app.entries[0].pending_images[1].name.as_deref(),
        Some("clipboard-2.png")
    );

    // 4. Non-image bytes, oversize bytes, and reader errors reject cleanly without corrupting draft/images.
    app.event(Event::Paste("keep my draft".into()));
    app.clipboard_image_reader = Arc::new(|| Ok(Some(b"not an image".to_vec())));
    app.event(ctrl('v'));
    until(&mut app, |a| a.jobs.is_empty()).await;
    assert_eq!(app.entries[0].pending_images.len(), 2);
    assert_eq!(app.entries[0].editor.lines(), &["keep my draft"]);
    assert!(
        app.entries[0].notice.contains("Clipboard image rejected:"),
        "{}",
        app.entries[0].notice
    );

    app.clipboard_image_reader =
        Arc::new(|| Ok(Some(vec![0x89; tars_core::media::MAX_IMAGE_BYTES + 1])));
    app.event(ctrl('v'));
    until(&mut app, |a| a.jobs.is_empty()).await;
    assert_eq!(app.entries[0].pending_images.len(), 2);
    assert!(
        app.entries[0].notice.contains("Clipboard image rejected:"),
        "{}",
        app.entries[0].notice
    );

    app.clipboard_image_reader = Arc::new(|| Err("Clipboard image read timed out after 3s".into()));
    app.event(alt('v'));
    until(&mut app, |a| a.jobs.is_empty()).await;
    assert_eq!(app.entries[0].pending_images.len(), 2);
    assert!(
        app.entries[0]
            .notice
            .contains("Clipboard image failed: Clipboard image read timed out after 3s"),
        "{}",
        app.entries[0].notice
    );

    // 5. Reach MAX_IMAGES_PER_MESSAGE (8) and verify 9th is rejected.
    app.clipboard_image_reader = Arc::new(|| Ok(Some(minimal_png())));
    while app.entries[0].pending_images.len() < tars_core::media::MAX_IMAGES_PER_MESSAGE {
        app.event(ctrl('v'));
        until(&mut app, |a| a.jobs.is_empty()).await;
    }
    assert_eq!(
        app.entries[0].pending_images.len(),
        tars_core::media::MAX_IMAGES_PER_MESSAGE
    );
    app.event(ctrl('v'));
    until(&mut app, |a| a.jobs.is_empty()).await;
    assert_eq!(
        app.entries[0].pending_images.len(),
        tars_core::media::MAX_IMAGES_PER_MESSAGE
    );
    assert!(
        app.entries[0].notice.contains("max 8 images per message"),
        "{}",
        app.entries[0].notice
    );

    app.quitting = true;
    until(&mut app, |a| a.done).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn du11_tui_notifications_approval_trust_duration_cancel_wakeup_and_slash_notify() {
    use crate::terminal::{NotificationMode, NotificationProtocol};

    let dir = tempfile::tempdir().unwrap();
    let mut app = app(dir.path());
    let server = Server::new().await;
    create(&mut app, &server.endpoint).await;

    let captured: Arc<Mutex<Vec<(NotificationProtocol, String, String)>>> =
        Arc::new(Mutex::new(Vec::new()));
    let sink_log = captured.clone();
    app.notification_sink = Some(Box::new(move |proto, title, body| {
        sink_log
            .lock()
            .unwrap()
            .push((proto, title.to_owned(), body.to_owned()));
        Ok(())
    }));

    // Force deterministic protocol for sink assertions regardless of outer env vars.
    app.event(Event::Paste("/notify osc9".into()));
    app.event(key(KeyCode::Enter));
    assert_eq!(app.notification_mode, NotificationMode::Osc9);

    // Tab completion on `/notify ` + Phase 2 polish notice clearing (`Effort:`, `Thinking:`, `Notify:`).
    app.event(Event::Paste("/notify o".into()));
    app.event(key(KeyCode::Tab));
    assert!(
        app.entries[0].notice.contains("Notify: osc9, osc777, off"),
        "{}",
        app.entries[0].notice
    );
    app.entries[0].editor = crate::input::editor();
    app.event(Event::Paste("/notify a".into()));
    app.event(key(KeyCode::Tab));
    assert_eq!(app.entries[0].editor.lines(), &["/notify auto"]);
    assert!(
        app.entries[0].notice.is_empty(),
        "stale Notify: notice must clear on unambiguous Tab: {}",
        app.entries[0].notice
    );
    app.entries[0].editor = crate::input::editor();

    // Check Effort: and Thinking: notices clear on unambiguous Tab too!
    app.entries[0].notice = "Effort: off, low".into();
    app.event(Event::Paste("/effort h".into()));
    app.event(key(KeyCode::Tab));
    assert_eq!(app.entries[0].editor.lines(), &["/effort high"]);
    assert!(app.entries[0].notice.is_empty());
    app.entries[0].editor = crate::input::editor();
    app.entries[0].notice = "Thinking: on, off".into();
    app.event(Event::Paste("/thinking of".into()));
    app.event(key(KeyCode::Tab));
    assert_eq!(app.entries[0].editor.lines(), &["/thinking off"]);
    assert!(app.entries[0].notice.is_empty());
    app.entries[0].editor = crate::input::editor();

    app.event(Event::Paste("/notify osc777".into()));
    app.event(key(KeyCode::Enter));
    assert_eq!(app.notification_mode, NotificationMode::Osc777);

    // 1. Approval card activation fires once; repeated poll() does not duplicate.
    let (tx, _rx) = tokio::sync::oneshot::channel();
    app.entries[0]
        .approval_queue
        .push_back(crate::app::state::PendingApproval::mock(
            "bash".into(),
            tars_core::permission::PermissionMode::Ask,
            tars_core::permission::ApprovalSubject::Command {
                command: "echo hi".into(),
                workdir: ".".into(),
                timeout_secs: 30,
                target: tars_core::permission::CommandTarget::Sandboxed {
                    network: tars_core::definition::CommandNetwork::None,
                },
                suggested_prefixes: vec![],
                can_save_workspace_rule: false,
            },
            move |d| {
                let _ = tx.send(d);
            },
        ));
    app.poll();
    app.poll();
    {
        let log = captured.lock().unwrap();
        assert_eq!(log.len(), 1);
        assert_eq!(
            log[0],
            (
                NotificationProtocol::Osc777,
                "TARS".to_owned(),
                "Approval needed".to_owned()
            )
        );
    }
    captured.lock().unwrap().clear();
    app.entries[0].approval_queue.clear();
    app.update_approval_guard();

    // 2. Trust card activation fires once; repeated update does not duplicate.
    app.entries[0].workspace_rules_trust = Some(crate::app::state::WorkspaceRulesTrustPrompt {
        file_path: dir.path().join(".tars/permissions.toml"),
        has_outside_sandbox: false,
        body_lines: vec![],
        scroll: 0,
    });
    app.update_workspace_trust_guard();
    app.update_workspace_trust_guard();
    {
        let log = captured.lock().unwrap();
        assert_eq!(log.len(), 1);
        assert_eq!(log[0].2, "Approval needed");
    }
    captured.lock().unwrap().clear();
    app.entries[0].workspace_rules_trust = None;
    app.update_workspace_trust_guard();

    // 3. Turn < 5s suppresses notification.
    app.event(Event::Paste("quick turn".into()));
    app.event(key(KeyCode::Enter));
    until(&mut app, |_| server.requests.lock().unwrap().len() == 1).await;
    app.advance_clock(std::time::Duration::from_secs(4));
    server.release.add_permits(1);
    until(&mut app, |a| {
        a.entries[0].execution == "Completed" && !a.entries[0].is_turn_running()
    })
    .await;
    assert!(captured.lock().unwrap().is_empty());

    // 4. Turn >= 5s emits "Turn completed".
    app.event(Event::Paste("long turn".into()));
    app.event(key(KeyCode::Enter));
    until(&mut app, |_| server.requests.lock().unwrap().len() == 2).await;
    app.advance_clock(crate::app::state::NOTIFY_MIN_TURN_DURATION);
    server.release.add_permits(1);
    until(&mut app, |a| {
        a.entries[0].execution == "Completed" && !a.entries[0].is_turn_running()
    })
    .await;
    {
        let log = captured.lock().unwrap();
        assert_eq!(log.len(), 1);
        assert_eq!(
            log[0],
            (
                NotificationProtocol::Osc777,
                "TARS".to_owned(),
                "Turn completed".to_owned()
            )
        );
    }
    captured.lock().unwrap().clear();

    // 5. User-cancelled turn >= 5s does NOT emit notification.
    app.event(Event::Paste("cancelled turn".into()));
    app.event(key(KeyCode::Enter));
    until(&mut app, |_| server.requests.lock().unwrap().len() == 3).await;
    app.advance_clock(std::time::Duration::from_secs(10));
    app.event(key(KeyCode::Esc));
    server.release.add_permits(1);
    until(&mut app, |a| {
        a.entries[0].execution == "Cancelled" && !a.entries[0].is_turn_running()
    })
    .await;
    assert!(captured.lock().unwrap().is_empty());

    // 6. Failed turn >= 5s emits "Turn failed", and timed out turn >= 5s emits "Turn timed out".
    let entry_key = app.entries[0].key.clone();
    let work = app.entries[0].work.clone().unwrap();
    app.entries[0].turn_in_flight = true;
    app.entries[0].turn_started_at = Some(app.clock.now());
    app.advance_clock(std::time::Duration::from_secs(6));
    app.complete(crate::app::jobs::Message::Finished(
        entry_key.clone(),
        work.clone(),
        Err("model error".into()),
    ));
    {
        let log = captured.lock().unwrap();
        assert_eq!(log.len(), 1);
        assert_eq!(log[0].2, "Turn failed");
    }
    captured.lock().unwrap().clear();

    app.entries[0].turn_in_flight = true;
    app.entries[0].turn_started_at = Some(app.clock.now());
    app.advance_clock(std::time::Duration::from_secs(6));
    app.complete(crate::app::jobs::Message::Finished(
        entry_key,
        work,
        Ok((
            Arc::new(tars_core::session::WorkResult::StoppedBeforeRun(
                causa::kernel::ControlError::TimedOut,
            )),
            Arc::new(tars_core::session::ToolProgressSnapshot::default()),
        )),
    ));
    {
        let log = captured.lock().unwrap();
        assert_eq!(log.len(), 1);
        assert_eq!(log[0].2, "Turn timed out");
    }
    captured.lock().unwrap().clear();

    // 7. `/notify off` suppresses all notifications.
    app.event(Event::Paste("/notify off".into()));
    app.event(key(KeyCode::Enter));
    assert_eq!(app.notification_mode, NotificationMode::Off);
    let entry_key = app.entries[0].key.clone();
    let work = app.entries[0].work.clone().unwrap();
    app.entries[0].turn_in_flight = true;
    app.entries[0].turn_started_at = Some(app.clock.now());
    app.advance_clock(std::time::Duration::from_secs(6));
    app.complete(crate::app::jobs::Message::Finished(
        entry_key,
        work,
        Err("ignored".into()),
    ));
    assert!(captured.lock().unwrap().is_empty());

    app.quitting = true;
    until(&mut app, |a| a.done).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn phase2_polish_switch_or_open_entry_refreshes_custom_commands() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_dir = dir.path().join("cfg");
    let ws1 = dir.path().join("ws1");
    let ws2 = dir.path().join("ws2");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    std::fs::create_dir_all(ws1.join(".tars/commands")).unwrap();
    std::fs::create_dir_all(ws2.join(".tars/commands")).unwrap();
    std::fs::write(ws1.join(".tars/commands/one.md"), "From ws1").unwrap();
    std::fs::write(ws2.join(".tars/commands/two.md"), "From ws2").unwrap();

    let server = Server::new().await;
    let cfg_file = cfg_dir.join("config.toml");
    std::fs::write(
        &cfg_file,
        format!(
            "version = 1\ndefault_profile = 'local'\n[profiles.local]\nprovider = 'openai-chat'\nmodel = 'fixture-model'\nendpoint = '{}'\napi_key_env = 'PATH'\n",
            server.endpoint
        ),
    )
    .unwrap();
    let loaded_config = Arc::new(
        tars_core::config::Config::load(tars_core::config::ConfigSource::File(cfg_file)).unwrap(),
    );
    let mut app = crate::app::App::new(crate::options::Options {
        store: dir.path().join("store"),
        recovery_dir: dir.path().to_path_buf(),
        config: Arc::clone(&loaded_config),
        profile: None,
        preset: None,
        config_path: None,
        credentials_path: None,
        workspace: Some(ws1.clone()),
        code_execution_enabled: None,
        no_config: false,
        check_folder_trust: false,
        startup_action: crate::options::StartupAction::Default,
    });

    let mut def1 = fixture_definition("openai-chat", &server.endpoint);
    def1.workspace_root = Some(ws1.clone());
    create_with_definition(&mut app, def1).await;

    let mut def2 = fixture_definition("openai-chat", &server.endpoint);
    def2.workspace_root = Some(ws2.clone());
    create_with_definition(&mut app, def2).await;

    // Trust ws1, select ws2 (selected=1), then `/resume <ws1_id>` switches to already-open entry 0
    // and refreshes custom_commands to ws1's commands!
    let canon_ws1 = std::fs::canonicalize(&ws1).unwrap();
    app.trusted_workspace = Some(canon_ws1);
    app.trusted_workspace_raw = Some(ws1.clone());
    app.refresh_custom_commands();
    assert!(!app.custom_commands.commands.contains_key("one"));

    let ws1_id = app.entries[0].id().to_owned();
    app.event(Event::Paste(format!("/resume {ws1_id}")));
    app.event(key(KeyCode::Enter));
    until(&mut app, |a| a.selected == 0).await;
    assert!(app.custom_commands.commands.contains_key("one"));

    app.quitting = true;
    until(&mut app, |a| a.done).await;
}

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
        config: loaded_config,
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
    until(&mut app, |a| a.entries[a.selected].execution == "Completed").await;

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
    until(&mut app, |a| a.entries[a.selected].execution == "Completed").await;

    app.quitting = true;
    until(&mut app, |a| a.done).await;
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
    assert!(screen(&app).contains("effort:high"), "{}", screen(&app));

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
    app.event(Event::Paste("hello".into()));
    app.event(key(KeyCode::Enter));
    until(&mut app, |a| a.entries[0].execution == "Completed").await;
    {
        let reqs = requests.lock().unwrap();
        assert_eq!(reqs[0]["thinking"], json!({"type": "adaptive"}));
        assert_eq!(reqs[0]["output_config"]["effort"], json!("high"));
    }

    // `/effort off` -> wire JSON has thinking: {"type": "disabled"} and no output_config.effort.
    app.event(Event::Paste("/effort off".into()));
    app.event(key(KeyCode::Enter));
    assert!(screen(&app).contains("effort:off"), "{}", screen(&app));
    app.event(Event::Paste("hello 2".into()));
    app.event(key(KeyCode::Enter));
    until(&mut app, |_a| requests.lock().unwrap().len() == 2).await;
    until(&mut app, |a| a.entries[0].execution == "Completed").await;
    {
        let reqs = requests.lock().unwrap();
        assert_eq!(reqs[1]["thinking"], json!({"type": "disabled"}));
        assert!(reqs[1].get("output_config").is_none());
    }

    // `/effort default` clears override -> badge disappears.
    app.event(Event::Paste("/effort default".into()));
    app.event(key(KeyCode::Enter));
    assert_eq!(
        app.entries[0].session.as_ref().unwrap().reasoning_effort(),
        None
    );
    assert!(!screen(&app).contains("effort:"), "{}", screen(&app));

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
    // Default (`show_thinking == false`): clamped to 6 rows when no body text.
    assert!(!preview.is_reasoning_collapsed());
    assert_eq!(preview.reasoning_tail_window(), (2, 6));
    // Body text arrives -> auto-collapses when `show_thinking == false`.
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

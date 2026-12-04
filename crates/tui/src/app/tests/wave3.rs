//! Wave 3 TUI tests: in-session `/model` switching and rounded wireframe composer.

use super::support::{Server, app, key, until};
use crate::{
    app::App,
    options::{self, StartupAction},
    render,
};
use crossterm::event::{Event, KeyCode};
use ratatui::{Terminal, backend::TestBackend, buffer::Buffer, style::Color};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tars_core::{
    application::{ClosePolicy, SaveStatus},
    definition::Provider,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

fn render_buf(app: &App, width: u16, height: u16) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| render::draw(frame, app)).unwrap();
    terminal.backend().buffer().clone()
}

fn row_text(buf: &Buffer, y: u16) -> String {
    (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect()
}

fn buf_text(buf: &Buffer) -> String {
    (0..buf.area.height)
        .map(|y| row_text(buf, y))
        .collect::<Vec<_>>()
        .join("\n")
}

fn run_command(app: &mut App, text: &str) {
    app.event(key(KeyCode::F(1)));
    for ch in text.chars() {
        app.event(key(KeyCode::Char(ch)));
    }
    app.event(key(KeyCode::Enter));
}

fn find_prompt_row(buf: &Buffer) -> Option<(u16, u16)> {
    for y in (0..buf.area.height).rev() {
        for x in 0..buf.area.width {
            if buf[(x, y)].symbol() == "❯" {
                return Some((x, y));
            }
        }
    }
    None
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
                        json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"anthropic-reply"}})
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
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    sse.len(),
                    sse
                );
                let _ = socket.write_all(resp.as_bytes()).await;
            });
        }
    });
    (endpoint, requests, handle)
}

fn app_from_args(args: &[&str]) -> App {
    let mut parsed = options::parse(args.iter().map(|s| (*s).to_owned()))
        .unwrap()
        .expect("options");
    parsed.check_folder_trust = false;
    let mut app = App::new(parsed);
    app.clock = crate::app::Clock::manual(std::time::Instant::now());
    app
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn w3_in_session_model_switch_preserves_conversation_updates_surfaces_and_persists() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();

    let openai_server = Server::new().await;
    let (anthropic_endpoint, anthropic_requests, anthropic_task) =
        spawn_anthropic_wire_server().await;

    let cfg_path = dir.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        format!(
            r#"
version = 1
store = "store"
default_profile = "chat"

[profiles.chat]
provider = "openai-chat"
model = "chat-model"
endpoint = {:?}
api_key_env = "PATH"
workspace_root = {:?}
tools = ["read_file"]
prompt_cache = true
context_window = 32000
reasoning_effort = "low"

[profiles.claude]
provider = "anthropic"
model = "claude-sonnet"
endpoint = {:?}
api_key_env = "PATH"
max_tokens = 2048
prompt_cache = false
context_window = 200000
reasoning_effort = "high"

[profiles.broken]
provider = "openai-chat"
model = "broken-model"
endpoint = {:?}
api_key_env = "TARS_WAVE3_MISSING_SECRET_ENV"
"#,
            openai_server.endpoint, ws, anthropic_endpoint, openai_server.endpoint
        ),
    )
    .unwrap();

    let mut app = app_from_args(&[
        "--config",
        cfg_path.to_str().unwrap(),
        "--workspace",
        ws.to_str().unwrap(),
    ]);
    app.list();
    until(&mut app, |a| {
        !a.listing && a.entries.len() == 1 && a.entries[0].session.is_some()
    })
    .await;

    let entry_id = app.entries[0].id().to_owned();
    let orig_def = app.entries[0].session.as_ref().unwrap().definition();
    assert_eq!(orig_def.model, "chat-model");
    assert_eq!(app.entries[0].profile(), Some("chat"));

    // Run a turn on `chat` so the conversation has committed user + assistant messages.
    app.event(Event::Paste("hello wave3".into()));
    app.event(key(KeyCode::Enter));
    openai_server.release.add_permits(1);
    until(&mut app, |a| {
        !a.entries[0].turn_in_flight
            && a.entries[0].busy.is_none()
            && !a.entries[0].transcript.text.is_empty()
            && a.entries[0].session.as_ref().is_some_and(|s| {
                let st = s.status();
                st.active_work.is_none() && matches!(st.save, SaveStatus::Saved { .. })
            })
    })
    .await;
    let initial_transcript_text = app.entries[0].transcript.text.clone();
    assert!(initial_transcript_text.contains("hello wave3"));

    // Baseline `/effort` reports `low (default)`.
    run_command(&mut app, "effort");
    assert!(
        app.entries[0].notice.contains("low (default)"),
        "{}",
        app.entries[0].notice
    );

    // Switch in-session to `claude` (Anthropic) via `/model claude`.
    run_command(&mut app, "model claude");
    assert_eq!(app.entries.len(), 1);
    assert_eq!(app.selected, 0);
    assert_eq!(app.entries[0].id(), entry_id);
    assert!(app.notice.is_empty(), "{}", app.notice);
    assert_eq!(app.entries[0].model(), "claude-sonnet");
    assert_eq!(app.entries[0].profile(), Some("claude"));
    assert!(!app.entries[0].prompt_cache());
    assert_eq!(app.entries[0].transcript.text, initial_transcript_text);

    // `session.definition()` remains immutable while `effective_definition()` reflects `claude`.
    let session = app.entries[0].session.as_ref().unwrap();
    assert_eq!(session.definition(), orig_def);
    let eff = session.effective_definition().unwrap();
    assert_eq!(eff.provider, Provider::Anthropic);
    assert_eq!(eff.model, "claude-sonnet");
    assert!(!eff.prompt_cache);
    assert_eq!(eff.context_window, Some(200_000));
    assert_eq!(eff.reasoning_effort.as_deref(), Some("high"));
    assert_eq!(session.active_profile().as_deref(), Some("claude"));

    // Header & composer legend reflect `ask · claude-sonnet · high` without `effort:` in footer.
    let main_screen = buf_text(&render_buf(&app, 110, 30));
    assert!(
        main_screen.contains("ask · claude-sonnet · high"),
        "{main_screen}"
    );
    assert!(!main_screen.contains("effort:"), "{main_screen}");
    assert!(!main_screen.contains("Switched"), "{main_screen}");

    // `/effort` reflects `high (default)` (not override!).
    run_command(&mut app, "effort");
    assert!(
        app.entries[0].notice.contains("high (default)"),
        "{}",
        app.entries[0].notice
    );

    // `/status` reflects `claude-sonnet` and `Prompt cache: off`.
    run_command(&mut app, "status");
    let status_screen = buf_text(&render_buf(&app, 110, 30));
    assert!(
        status_screen.contains("Model: claude-sonnet"),
        "{status_screen}"
    );
    assert!(
        status_screen.contains("Prompt cache: off"),
        "{status_screen}"
    );
    app.event(key(KeyCode::Esc));

    // `/context` reflects the switched 200k context window.
    run_command(&mut app, "context");
    let ctx_screen = buf_text(&render_buf(&app, 110, 30));
    assert!(ctx_screen.contains("200000 tokens"), "{ctx_screen}");
    app.event(key(KeyCode::Esc));

    // `Panel::Models` marks ONLY `claude · claude-sonnet  [active]`.
    run_command(&mut app, "model");
    let models_screen = buf_text(&render_buf(&app, 110, 30));
    assert!(
        models_screen.contains("claude · claude-sonnet  [active]"),
        "{models_screen}"
    );
    assert!(
        !models_screen.contains("chat · chat-model  [active]"),
        "{models_screen}"
    );
    assert!(
        models_screen.contains("Enter switch · Esc back"),
        "{models_screen}"
    );
    app.event(key(KeyCode::Esc));

    // Switching to the same target again reports no-op notice cleanly.
    run_command(&mut app, "model claude");
    assert!(
        app.notice
            .contains("Already using profile claude (claude-sonnet) in current session"),
        "{}",
        app.notice
    );

    // Failing switch (missing credential env) leaves session and entry untouched.
    run_command(&mut app, "model broken");
    assert!(
        app.notice.contains("Could not switch to profile broken"),
        "{}",
        app.notice
    );
    assert_eq!(app.entries[0].model(), "claude-sonnet");
    assert_eq!(app.entries[0].profile(), Some("claude"));

    // Next turn actually executes against the new Anthropic endpoint!
    app.event(Event::Paste("ping anthropic".into()));
    app.event(key(KeyCode::Enter));
    until(&mut app, |a| {
        !a.entries[0].turn_in_flight
            && a.entries[0].busy.is_none()
            && a.entries[0].transcript.text.contains("anthropic-reply")
            && a.entries[0].session.as_ref().is_some_and(|s| {
                let st = s.status();
                st.active_work.is_none() && matches!(st.save, SaveStatus::Saved { .. })
            })
    })
    .await;
    assert_eq!(anthropic_requests.lock().unwrap().len(), 1);
    assert_eq!(
        anthropic_requests.lock().unwrap()[0]["model"],
        "claude-sonnet"
    );

    // `/new` inherits the switched `claude` profile & model into a fresh entry.
    run_command(&mut app, "new");
    until(&mut app, |a| {
        a.entries.len() == 2 && a.entries[1].session.is_some()
    })
    .await;
    assert_eq!(app.entries[1].model(), "claude-sonnet");
    assert_eq!(app.entries[1].profile(), Some("claude"));
    let welcome_claude = buf_text(&render_buf(&app, 110, 30));
    assert!(
        welcome_claude.contains("Model: claude-sonnet · ctx window: 200k"),
        "{welcome_claude}"
    );

    // Switching the empty open entry 1 updates the `welcome` card model and context window in place.
    run_command(&mut app, "model chat");
    let welcome_chat = buf_text(&render_buf(&app, 110, 30));
    assert!(
        welcome_chat.contains("Model: chat-model · ctx window: 32k"),
        "{welcome_chat}"
    );
    run_command(&mut app, "model claude");

    // Close entry 0 cleanly, then reopen from disk in a fresh App (`-r <id>`) and verify persistence!
    app.close(0, ClosePolicy::Save);
    app.close(1, ClosePolicy::Save);
    until(&mut app, |a| {
        a.entries[0].session.is_none() && a.entries[1].session.is_none() && a.jobs.is_empty()
    })
    .await;

    let mut reopened = app_from_args(&[
        "--config",
        cfg_path.to_str().unwrap(),
        "--workspace",
        ws.to_str().unwrap(),
    ]);
    reopened.options.startup_action = StartupAction::Resume(entry_id.clone());
    reopened.startup_action_pending = true;
    reopened.list();
    until(&mut reopened, |a| {
        !a.listing
            && a.entries
                .iter()
                .any(|e| e.id() == entry_id && e.session.is_some())
    })
    .await;
    let pos = reopened
        .entries
        .iter()
        .position(|e| e.id() == entry_id)
        .unwrap();
    reopened.selected = pos;
    let reopened_entry = &reopened.entries[pos];
    assert_eq!(reopened_entry.model(), "claude-sonnet");
    assert_eq!(reopened_entry.profile(), Some("claude"));
    assert!(!reopened_entry.prompt_cache());
    let reopened_session = reopened_entry.session.as_ref().unwrap();
    assert_eq!(reopened_session.definition().model, "chat-model");
    assert_eq!(
        reopened_session.effective_definition().unwrap().model,
        "claude-sonnet"
    );

    anthropic_task.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn w3_busy_turn_rejects_model_switch_and_multi_entry_active_markers() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();

    let server = Server::new().await;
    let cfg_path = dir.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        format!(
            r#"
version = 1
store = "store"
default_profile = "alpha"

[profiles.alpha]
provider = "openai-chat"
model = "alpha-model"
endpoint = {:?}
api_key_env = "PATH"
workspace_root = {:?}
tools = ["read_file"]

[profiles.beta]
provider = "openai-chat"
model = "beta-model"
endpoint = {:?}
api_key_env = "PATH"
workspace_root = {:?}
tools = ["read_file"]
"#,
            server.endpoint, ws, server.endpoint, ws
        ),
    )
    .unwrap();

    let mut app = app_from_args(&[
        "--config",
        cfg_path.to_str().unwrap(),
        "--workspace",
        ws.to_str().unwrap(),
    ]);
    app.list();
    until(&mut app, |a| {
        !a.listing && a.entries.len() == 1 && a.entries[0].session.is_some()
    })
    .await;

    // Create entry 1 via `/new` and switch ONLY entry 1 to `beta`.
    run_command(&mut app, "new");
    until(&mut app, |a| {
        a.entries.len() == 2 && a.entries[1].session.is_some()
    })
    .await;
    run_command(&mut app, "model beta");
    assert_eq!(app.entries[0].model(), "alpha-model");
    assert_eq!(app.entries[0].profile(), Some("alpha"));
    assert_eq!(app.entries[1].model(), "beta-model");
    assert_eq!(app.entries[1].profile(), Some("beta"));

    // Tab 1 (`beta`) shows ONLY `beta · beta-model  [active]`.
    run_command(&mut app, "model");
    let view_tab1 = buf_text(&render_buf(&app, 100, 30));
    assert!(
        view_tab1.contains("beta · beta-model  [active]"),
        "{view_tab1}"
    );
    assert!(
        !view_tab1.contains("alpha · alpha-model  [active]"),
        "{view_tab1}"
    );
    app.event(key(KeyCode::Esc));

    // Switch back to Tab 0 (`F4`) -> shows ONLY `alpha · alpha-model  [active]`.
    app.event(key(KeyCode::F(4)));
    assert_eq!(app.selected, 0);
    run_command(&mut app, "model");
    let view_tab0 = buf_text(&render_buf(&app, 100, 30));
    assert!(
        view_tab0.contains("alpha · alpha-model  [active]"),
        "{view_tab0}"
    );
    assert!(
        !view_tab0.contains("beta · beta-model  [active]"),
        "{view_tab0}"
    );
    app.event(key(KeyCode::Esc));

    // Start an in-flight turn on Tab 0 (blocked on `server.release`).
    app.event(Event::Paste("busy turn".into()));
    app.event(key(KeyCode::Enter));
    until(&mut app, |a| a.entries[0].turn_in_flight).await;

    // Direct `/model beta` while busy is rejected cleanly without mutating entry or session.
    run_command(&mut app, "model beta");
    assert!(
        app.notice
            .contains("Cannot switch models while a turn is running"),
        "{}",
        app.notice
    );
    assert_eq!(app.entries[0].model(), "alpha-model");
    assert_eq!(app.entries[0].profile(), Some("alpha"));

    // Selecting from `Panel::Models` while busy closes panel and shows rejection notice.
    run_command(&mut app, "model");
    app.event(Event::Paste("beta".into()));
    app.event(key(KeyCode::Enter));
    assert!(app.panel.is_none());
    assert!(
        app.notice
            .contains("Cannot switch models while a turn is running"),
        "{}",
        app.notice
    );
    assert_eq!(app.entries[0].model(), "alpha-model");
    assert_eq!(app.entries[0].profile(), Some("alpha"));

    // Unblock turn and verify it completes cleanly.
    server.release.add_permits(1);
    until(&mut app, |a| {
        !a.entries[0].turn_in_flight
            && a.entries[0].busy.is_none()
            && a.entries[0].session.as_ref().is_some_and(|s| {
                let st = s.status();
                st.active_work.is_none() && matches!(st.save, SaveStatus::Saved { .. })
            })
    })
    .await;
}

#[tokio::test]
async fn w3_rounded_wireframe_composer_borders_padding_wrap_and_popups() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(ws.join("src")).unwrap();
    std::fs::write(ws.join("src/main.rs"), "fn main() {}\n").unwrap();

    let server = Server::new().await;
    let mut app = app(dir.path());
    let mut def = super::support::fixture_definition("openai-chat", &server.endpoint);
    def.workspace_root = Some(ws.canonicalize().unwrap());
    super::support::create_with_definition(&mut app, def).await;

    // 1. Normal mode: rounded corners `╭`, `╮`, `╰`, `╯`, `│`, `─` with `theme.accent` border
    //    and symmetric 1-column left/right inner padding (`│ ❯ <editor> │`).
    let theme = app.theme();
    let normal_buf = render_buf(&app, 40, 14);
    let (prompt_x, prompt_y) = find_prompt_row(&normal_buf).expect("prompt row");
    assert_eq!(prompt_x, 4); // x=2 border `│`, x=3 padding `' '`, x=4 `❯`
    let top_y = prompt_y - 1;
    let bot_y = prompt_y + 1;
    assert_eq!(normal_buf[(2, top_y)].symbol(), "╭");
    assert_eq!(normal_buf[(37, top_y)].symbol(), "╮");
    assert_eq!(normal_buf[(2, bot_y)].symbol(), "╰");
    assert_eq!(normal_buf[(37, bot_y)].symbol(), "╯");
    assert_eq!(normal_buf[(2, prompt_y)].symbol(), "│");
    assert_eq!(normal_buf[(3, prompt_y)].symbol(), " ");
    assert_eq!(normal_buf[(5, prompt_y)].symbol(), " ");
    assert_eq!(normal_buf[(36, prompt_y)].symbol(), " ");
    assert_eq!(normal_buf[(37, prompt_y)].symbol(), "│");
    assert_eq!(normal_buf[(2, top_y)].fg, theme.accent);
    assert_eq!(normal_buf[(10, top_y)].symbol(), "─");
    assert_eq!(normal_buf[(10, top_y)].fg, theme.accent);

    // 2. `/` commands mode uses `theme.accent` rounded border.
    app.event(key(KeyCode::Char('/')));
    let slash_buf = render_buf(&app, 40, 14);
    let (_, slash_y) = find_prompt_row(&slash_buf).unwrap();
    assert_eq!(slash_buf[(2, slash_y - 1)].symbol(), "╭");
    assert_eq!(slash_buf[(2, slash_y - 1)].fg, theme.accent);
    assert_eq!(slash_buf[(2, slash_y)].fg, theme.accent);
    assert_eq!(slash_buf[(37, slash_y + 1)].symbol(), "╯");
    assert_eq!(slash_buf[(37, slash_y + 1)].fg, theme.accent);
    app.event(key(KeyCode::Esc));

    // 3. `!` shell mode uses `theme.warn` rounded border (and light theme never emits Color::Yellow).
    app.event(key(KeyCode::Char('!')));
    assert!(app.shell_mode);
    let shell_buf = render_buf(&app, 40, 14);
    let shell_bang_pos = (0..shell_buf.area.height)
        .find_map(|y| {
            (0..shell_buf.area.width)
                .find_map(|x| (shell_buf[(x, y)].symbol() == "!").then_some((x, y)))
        })
        .expect("shell ! prompt");
    assert_eq!(shell_bang_pos.0, 4);
    assert_eq!(shell_buf[(2, shell_bang_pos.1 - 1)].symbol(), "╭");
    assert_eq!(shell_buf[(2, shell_bang_pos.1 - 1)].fg, theme.warn);
    assert_eq!(shell_buf[(37, shell_bang_pos.1 + 1)].symbol(), "╯");
    assert_eq!(shell_buf[(37, shell_bang_pos.1 + 1)].fg, theme.warn);

    app.theme_mode = crate::render::theme::ThemeMode::Light;
    let light_shell_buf = render_buf(&app, 40, 14);
    assert!(
        !light_shell_buf
            .content()
            .iter()
            .any(|c| c.fg == Color::Yellow),
        "light theme rounded shell border must never emit Color::Yellow"
    );
    app.theme_mode = crate::render::theme::ThemeMode::Dark;
    app.event(key(KeyCode::Esc));
    assert!(!app.shell_mode);

    // 4. `layout_heights` wrapping width (`width - 10`) matches `editor_area.width` (`width - 10`).
    // At width = 30, editor_area.width = 20.
    app.entries[0].editor = crate::input::editor();
    app.entries[0].editor.insert_str("12345678901234567890");
    let fit_buf = render_buf(&app, 30, 14);
    let (_, fit_y) = find_prompt_row(&fit_buf).unwrap();
    assert_eq!(fit_buf[(2, fit_y - 1)].symbol(), "╭");
    assert_eq!(fit_buf[(2, fit_y + 1)].symbol(), "╰");

    // 21 chars wraps to 2 rows -> composer grows to 4 rows (top border, 2 editor rows, bottom border).
    app.entries[0].editor.insert_char('x');
    let wrap_buf = render_buf(&app, 30, 14);
    let (_, wrap_y) = find_prompt_row(&wrap_buf).unwrap();
    assert_eq!(wrap_buf[(2, wrap_y - 1)].symbol(), "╭");
    assert_eq!(wrap_buf[(2, wrap_y + 1)].symbol(), "│");
    assert_eq!(wrap_buf[(2, wrap_y + 2)].symbol(), "╰");
    app.entries[0].editor = crate::input::editor();

    // 5. `30x12` renders cleanly with `@` popup flush above the rounded top border.
    app.event(Event::Paste("@sr".into()));
    assert!(app.at_popup.is_some());
    let at_buf = render_buf(&app, 30, 12);
    let (_, at_prompt_y) = find_prompt_row(&at_buf).unwrap();
    let top_border_y = at_prompt_y - 1;
    assert_eq!(at_buf[(2, top_border_y)].symbol(), "╭");
    assert_eq!(at_buf[(27, top_border_y)].symbol(), "╮");
    assert!(
        row_text(&at_buf, top_border_y - 1).contains("src/"),
        "expected @ popup candidate flush above top border: {}",
        row_text(&at_buf, top_border_y - 1)
    );
    let above_at: String = (0..top_border_y).map(|y| row_text(&at_buf, y)).collect();
    assert!(above_at.contains("Files"), "{above_at}");
}

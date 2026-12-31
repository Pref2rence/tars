use super::support::{Server, app, create_with_definition, fixture_definition, key, until};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use super::support::{app_with_folder_trust, ctrl};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use crate::app::TRUST_PANEL_TITLE;
use crate::app::{CONFIRM_GUARD_WINDOW, Panel};
use crate::render;
use crossterm::event::{Event, KeyCode};
use ratatui::{Terminal, backend::TestBackend};
use std::collections::BTreeMap;
use std::path::Path;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::path::PathBuf;
use tars_app::application::ClosePolicy;
use tars_kernel::definition::{McpApproval, McpServerConfig};

fn screen(app: &crate::app::App) -> String {
    screen_size(app, 100, 30)
}

fn screen_size(app: &crate::app::App, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| render::draw(frame, app)).unwrap();
    terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect()
}

fn run_slash(app: &mut crate::app::App, command: &str) {
    app.event(key(KeyCode::Char('/')));
    for ch in command.chars() {
        app.event(key(KeyCode::Char(ch)));
    }
    app.event(key(KeyCode::Enter));
}

fn type_str(app: &mut crate::app::App, text: &str) {
    for ch in text.chars() {
        app.event(key(KeyCode::Char(ch)));
    }
}

#[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
fn paste(text: &str) -> Event {
    Event::Paste(text.to_owned())
}

#[cfg(unix)]
fn write_stdio_mcp_script(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let script_path = dir.join("mcp_mock.sh");
    let script = r#"#!/bin/sh
if [ -n "$TARS_MOCK_SPAWN_MARKER" ]; then
    printf '%s\n' "$$" > "$TARS_MOCK_SPAWN_MARKER"
fi
if [ "$TARS_MOCK_ROLE" = "fail" ]; then
    printf '%s\n' "mock failure: refused connection" >&2
    exit 2
fi
while IFS= read -r line; do
    id=$(printf '%s\n' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
    case "$line" in
        *'"method":"initialize"'*)
            printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2024-11-05","capabilities":{"tools":{}},"serverInfo":{"name":"mock","version":"0.1.0"}}}\n' "$id"
            ;;
        *'"method":"notifications/initialized"'*)
            ;;
        *'"method":"tools/list"'*)
            printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"echo","description":"Echo note","inputSchema":{"type":"object"}}]}}\n' "$id"
            ;;
        *'"method":"tools/call"'*)
            printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"ok"}]}}\n' "$id"
            ;;
        *)
            if [ -n "$id" ]; then
                printf '{"jsonrpc":"2.0","id":%s,"result":{}}\n' "$id"
            fi
            ;;
    esac
done
"#;
    std::fs::write(&script_path, script).unwrap();
    let mut perms = std::fs::metadata(&script_path).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script_path, perms).unwrap();
    script_path
}

fn stdio_server_cfg(id: &str, script: &Path, role: &str, marker: Option<&Path>) -> McpServerConfig {
    let mut env = BTreeMap::from([("TARS_MOCK_ROLE".to_owned(), role.to_owned())]);
    if let Some(marker) = marker {
        env.insert(
            "TARS_MOCK_SPAWN_MARKER".to_owned(),
            marker.display().to_string(),
        );
    }
    McpServerConfig {
        id: id.into(),
        command: Some(script.display().to_string()),
        args: Vec::new(),
        url: None,
        env,
        headers: BTreeMap::new(),
        startup_timeout_sec: 10,
        tool_timeout_sec: 10,
        enabled_tools: None,
        disabled_tools: None,
        approval: McpApproval::Prompt,
        tools: BTreeMap::new(),
        required: false,
        defer: None,
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn workspace_mcp_trust_card_guard_size_decline_confirm_diff_and_folder_isolation() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("workspace");
    std::fs::create_dir_all(ws.join(".tars")).unwrap();
    let ws = ws.canonicalize().unwrap();
    let script = write_stdio_mcp_script(dir.path());
    let spawn_marker = dir.path().join("ws_spawned.marker");

    let initial_mcp = serde_json::json!({
        "mcpServers": {
            "ws": {
                "type": "stdio",
                "command": script.display().to_string(),
                "env": {
                    "TARS_MOCK_ROLE": "serve",
                    "TARS_MOCK_SPAWN_MARKER": spawn_marker.display().to_string(),
                    "WS_TOKEN": "${CARGO_PKG_NAME}"
                }
            }
        }
    });
    std::fs::write(
        ws.join(".tars/mcp.json"),
        serde_json::to_string_pretty(&initial_mcp).unwrap(),
    )
    .unwrap();

    let server = Server::new().await;
    let cfg_path = dir.path().join("config.toml");
    let store_dir = dir.path().join("store");
    std::fs::write(
        &cfg_path,
        format!(
            "version = 1\nstore = '{}'\ndefault_profile = 'fx'\n[profiles.fx]\nprovider = 'openai-chat'\nmodel = 'fixture-model'\nendpoint = '{}'\napi_key_env = 'PATH'\n",
            store_dir.display(),
            server.endpoint
        ),
    )
    .unwrap();

    // 1. FolderTrustWizard must NEVER auto-trust .tars/mcp.json!
    let config = std::sync::Arc::new(
        tars_config::Config::load(tars_config::ConfigSource::File(cfg_path)).unwrap(),
    );
    let mut app_inst = app_with_folder_trust(dir.path(), Some(ws.clone()));
    app_inst.options.config = config.clone();
    app_inst.options.preset = config.preset(None).unwrap();
    app_inst.options.store = store_dir.clone();
    app_inst.host = tars_app::application::SessionHost::new(Some(store_dir))
        .with_model_profiles(config.model_profiles());
    app_inst.list();
    until(&mut app_inst, |a| !a.listing && a.folder_trust.is_some()).await;
    app_inst.advance_clock(CONFIRM_GUARD_WINDOW);
    app_inst.event(key(KeyCode::Char('y')));
    until(&mut app_inst, |a| {
        a.folder_trust.is_none() && a.entries.len() == 1 && a.entries[0].session.is_some()
    })
    .await;

    assert!(app_inst.entries[0].workspace_mcp_trust.is_some());
    assert!(
        !app_inst.entries[0]
            .session
            .as_ref()
            .unwrap()
            .workspace_mcp_trusted()
    );
    assert!(
        !spawn_marker.exists(),
        "untrusted .tars/mcp.json must spawn zero processes"
    );

    // 2. Size check (< 30x19) blocks decision.
    app_inst.event(Event::Resize(29, 18));
    let small_screen = screen_size(&app_inst, 29, 18);
    assert!(
        small_screen.contains("Resize to at least 30 x 19"),
        "{small_screen}"
    );
    app_inst.advance_clock(CONFIRM_GUARD_WINDOW);
    app_inst.event(key(KeyCode::Char('y')));
    assert!(app_inst.entries[0].workspace_mcp_trust.is_some());

    // Resize back to 100x30 -> guard re-arms on visible transition, renders server info & unexpanded ${VAR}.
    app_inst.event(Event::Resize(100, 30));
    let card_screen = screen(&app_inst);
    assert!(
        card_screen.contains("Trust workspace MCP servers?"),
        "{card_screen}"
    );
    assert!(card_screen.contains("server: ws (stdio)"), "{card_screen}");
    let pkg_name = std::env::var("CARGO_PKG_NAME").unwrap();
    assert!(
        !card_screen.contains(&pkg_name),
        "template variable must not expand before trust"
    );

    // 3. 500ms guard drops y/n/Enter immediately after card becomes visible.
    app_inst.event(key(KeyCode::Char('y')));
    assert!(app_inst.entries[0].workspace_mcp_trust.is_some());
    app_inst.event(key(KeyCode::Char('n')));
    assert!(app_inst.entries[0].workspace_mcp_trust.is_some());
    app_inst.event(key(KeyCode::Enter));
    assert!(app_inst.entries[0].workspace_mcp_trust.is_some());

    // 4. Advance past guard and decline (`n`) -> clears prompt, leaves zero servers started, /trust reports Not trusted.
    app_inst.advance_clock(CONFIRM_GUARD_WINDOW);
    app_inst.event(key(KeyCode::Char('n')));
    assert!(app_inst.entries[0].workspace_mcp_trust.is_none());
    assert!(!spawn_marker.exists());
    assert!(app_inst.entries[0].mcp_servers.is_empty());
    assert!(
        !app_inst.entries[0]
            .session
            .as_ref()
            .unwrap()
            .workspace_mcp_trusted()
    );

    run_slash(&mut app_inst, "trust");
    until(&mut app_inst, |a| {
        matches!(
            &a.panel,
            Some(Panel::Info { title, lines, .. })
                if title == TRUST_PANEL_TITLE && lines.iter().any(|l| l.contains(".tars/mcp.json"))
        )
    })
    .await;
    let trust_screen = screen(&app_inst);
    assert!(
        trust_screen.contains(".tars/mcp.json") && trust_screen.contains("Not trusted"),
        "{trust_screen}"
    );
    app_inst.event(key(KeyCode::Esc));

    // 5. Reopen and confirm (`Enter`) -> persists trust, spawns server, updates entry.mcp_servers & /trust.
    let target = app_inst.entries[0].session.as_ref().unwrap().target();
    app_inst
        .host
        .close(&target, ClosePolicy::Save)
        .await
        .unwrap();
    app_inst.entries[0].session = None;
    app_inst.open();
    until(&mut app_inst, |a| a.entries[0].session.is_some()).await;
    assert!(app_inst.entries[0].workspace_mcp_trust.is_some());
    app_inst.advance_clock(CONFIRM_GUARD_WINDOW);
    app_inst.event(key(KeyCode::Enter));
    until(&mut app_inst, |a| {
        a.entries[0].workspace_mcp_trust.is_none() && a.entries[0].busy.is_none()
    })
    .await;

    assert!(spawn_marker.exists(), "trusted server must spawn");
    assert!(
        app_inst.entries[0]
            .session
            .as_ref()
            .unwrap()
            .workspace_mcp_trusted()
    );
    assert_eq!(app_inst.entries[0].mcp_servers.len(), 1);
    assert_eq!(app_inst.entries[0].mcp_servers[0].id, "ws");
    assert!(app_inst.entries[0].mcp_servers[0].ready);

    run_slash(&mut app_inst, "trust");
    until(&mut app_inst, |a| {
        matches!(
            &a.panel,
            Some(Panel::Info { title, lines, .. })
                if title == TRUST_PANEL_TITLE && lines.iter().any(|l| l.contains(".tars/mcp.json"))
        )
    })
    .await;
    let trusted_screen = screen(&app_inst);
    assert!(
        trusted_screen.contains(".tars/mcp.json") && trusted_screen.contains("Trusted"),
        "{trusted_screen}"
    );
    app_inst.event(key(KeyCode::Esc));

    // 6. Modify .tars/mcp.json and reopen -> unified diff shown in prompt.
    let target = app_inst.entries[0].session.as_ref().unwrap().target();
    app_inst
        .host
        .close(&target, ClosePolicy::Save)
        .await
        .unwrap();
    app_inst.entries[0].session = None;
    let updated_mcp = serde_json::json!({
        "mcpServers": {
            "ws": {
                "type": "stdio",
                "command": script.display().to_string(),
                "args": ["--verbose"],
                "env": {
                    "TARS_MOCK_ROLE": "serve"
                }
            }
        }
    });
    std::fs::write(
        ws.join(".tars/mcp.json"),
        serde_json::to_string_pretty(&updated_mcp).unwrap(),
    )
    .unwrap();
    app_inst.open();
    until(&mut app_inst, |a| a.entries[0].session.is_some()).await;
    assert!(app_inst.entries[0].workspace_mcp_trust.is_some());
    let diff_screen = screen(&app_inst);
    assert!(
        diff_screen.contains("Changes since last trusted version:"),
        "{diff_screen}"
    );

    // Ctrl-C declines trust prompt without quitting.
    app_inst.event(ctrl('c'));
    assert!(app_inst.entries[0].workspace_mcp_trust.is_none());
    assert!(!app_inst.quitting);

    let target = app_inst.entries[0].session.as_ref().unwrap().target();
    app_inst
        .host
        .close(&target, ClosePolicy::DiscardLocal)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn malformed_workspace_mcp_shows_warning_card_without_echoing_secret() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("workspace");
    std::fs::create_dir_all(ws.join(".tars")).unwrap();
    let ws = ws.canonicalize().unwrap();
    let secret = "sk-workspace-secret-never-echo";
    std::fs::write(
        ws.join(".tars/mcp.json"),
        format!(
            "{{\"mcpServers\":{{\"bad\":{{\"type\":\"stdio\",\"command\":\"echo\",\"env\":{{\"API_KEY\":\"{secret}\"}}}}}}}}"
        ),
    )
    .unwrap();

    let server = Server::new().await;
    let mut app_inst = app(dir.path());
    let mut def = fixture_definition("openai-chat", &server.endpoint);
    def.workspace_root = Some(ws);
    create_with_definition(&mut app_inst, def).await;

    assert!(app_inst.entries[0].workspace_mcp_trust.is_some());
    let card = screen(&app_inst);
    assert!(card.contains("Invalid workspace .tars/mcp.json"), "{card}");
    assert!(card.contains("Invalid JSON"), "{card}");
    assert!(!card.contains("Enter / y trust"), "{card}");
    assert!(!card.contains(secret), "secret leaked into trust card");

    // Confirming fails closed cleanly without trusting or crashing.
    app_inst.advance_clock(CONFIRM_GUARD_WINDOW);
    app_inst.event(key(KeyCode::Char('y')));
    until(&mut app_inst, |a| a.entries[0].busy.is_none()).await;
    assert!(
        !app_inst.entries[0]
            .session
            .as_ref()
            .unwrap()
            .workspace_mcp_trusted()
    );
    assert!(
        app_inst.entries[0]
            .notice
            .contains("Failed to trust workspace MCP"),
        "notice: {}",
        app_inst.entries[0].notice
    );
    assert!(!app_inst.entries[0].notice.contains(secret));

    let target = app_inst.entries[0].session.as_ref().unwrap().target();
    app_inst
        .host
        .close(&target, ClosePolicy::DiscardLocal)
        .await
        .unwrap();
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_panel_lists_expands_toggles_reconnects_and_adds_servers_safely() {
    let dir = tempfile::tempdir().unwrap();
    let script = write_stdio_mcp_script(dir.path());
    let cfg_path = dir.path().join("config.toml");
    let mcp_path = dir.path().join("mcp.json");
    std::fs::write(&cfg_path, "version = 1\n").unwrap();
    std::fs::write(
        &mcp_path,
        serde_json::to_string_pretty(&serde_json::json!({
            "mcpServers": {
                "extra": {
                    "type": "http",
                    "url": "https://example.invalid/mcp"
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let config =
        tars_config::Config::load(tars_config::ConfigSource::File(cfg_path.clone())).unwrap();

    let server = Server::new().await;
    let mut app_inst = app(dir.path());
    app_inst.options.config = std::sync::Arc::new(config);
    app_inst.options.config_path = Some(cfg_path);

    let mut def = fixture_definition("openai-chat", &server.endpoint);
    def.mcp_servers = vec![
        stdio_server_cfg("ok", &script, "serve", None),
        stdio_server_cfg("fail", &script, "fail", None),
    ];
    create_with_definition(&mut app_inst, def).await;

    run_slash(&mut app_inst, "mcp");
    assert!(matches!(app_inst.panel, Some(Panel::Mcp(_))));
    let list_view = screen(&app_inst);
    assert!(
        list_view.contains("ok") && list_view.contains("[connected]"),
        "{list_view}"
    );
    assert!(
        list_view.contains("fail") && list_view.contains("[failed]"),
        "{list_view}"
    );
    assert!(
        list_view.contains("extra") && list_view.contains("[configured (not in session)]"),
        "{list_view}"
    );

    // Enter expands details for `ok` showing ready tool + approval level.
    app_inst.event(key(KeyCode::Enter));
    let expanded_view = screen(&app_inst);
    assert!(expanded_view.contains("Details"), "{expanded_view}");
    assert!(
        expanded_view.contains("mcp_ok_echo [prompt]"),
        "{expanded_view}"
    );
    app_inst.event(key(KeyCode::PageDown));
    app_inst.event(key(KeyCode::PageUp));
    app_inst.event(key(KeyCode::Enter));

    // Space disables `ok` in session, keeping `fail` untouched.
    app_inst.event(key(KeyCode::Char(' ')));
    until(
        &mut app_inst,
        |a| matches!(&a.panel, Some(Panel::Mcp(p)) if p.busy.is_none()),
    )
    .await;
    let disabled_view = screen(&app_inst);
    assert!(disabled_view.contains("[disabled]"), "{disabled_view}");
    assert!(!app_inst.entries[0].mcp_servers[0].enabled);

    // Space re-enables `ok`.
    app_inst.event(key(KeyCode::Char(' ')));
    until(
        &mut app_inst,
        |a| matches!(&a.panel, Some(Panel::Mcp(p)) if p.busy.is_none()),
    )
    .await;
    assert!(app_inst.entries[0].mcp_servers[0].ready);

    // Select `fail` with `j` and press `r` -> reconnect fails gracefully, `ok` & session stay alive!
    app_inst.event(key(KeyCode::Char('j')));
    app_inst.event(key(KeyCode::Char('r')));
    until(
        &mut app_inst,
        |a| matches!(&a.panel, Some(Panel::Mcp(p)) if p.busy.is_none()),
    )
    .await;
    assert!(app_inst.entries[0].mcp_servers[0].ready);
    assert!(!app_inst.entries[0].mcp_servers[1].ready);
    assert!(app_inst.entries[0].session.is_some());

    // Press `a` -> inline add-server sub-form: reject plaintext secret without crashing or echoing.
    app_inst.event(key(KeyCode::Char('a')));
    let secret = "sk-tui-secret-never-echo";
    type_str(&mut app_inst, "added");
    app_inst.event(key(KeyCode::Tab)); // Transport (stdio)
    app_inst.event(key(KeyCode::Tab)); // Command
    type_str(&mut app_inst, "echo");
    app_inst.event(key(KeyCode::Tab)); // Args
    app_inst.event(key(KeyCode::Tab)); // Env
    app_inst.event(paste(&format!("API_KEY={secret}")));
    app_inst.event(key(KeyCode::Enter));
    until(&mut app_inst, |a| {
        matches!(&a.panel, Some(Panel::Mcp(p)) if p.add_form.as_ref().is_some_and(|f| !f.saving))
    })
    .await;
    let err_view = screen(&app_inst);
    assert!(err_view.contains("must be a single '${VAR}'"), "{err_view}");
    assert!(!err_view.contains(secret), "plaintext secret leaked!");

    // Replace with ${MY_API_KEY} and save -> writes mcp.json atomically, never mutates SessionDefinition.
    if let Some(Panel::Mcp(panel)) = &mut app_inst.panel
        && let Some(form) = &mut panel.add_form
    {
        form.env = "API_KEY=${MY_API_KEY}".to_owned();
    }
    app_inst.event(key(KeyCode::Enter));
    until(
        &mut app_inst,
        |a| matches!(&a.panel, Some(Panel::Mcp(p)) if p.add_form.is_none()),
    )
    .await;

    let saved_view = screen(&app_inst);
    assert!(saved_view.contains("added"), "{saved_view}");
    assert_eq!(
        app_inst.entries[0]
            .session
            .as_ref()
            .unwrap()
            .definition()
            .mcp_servers
            .len(),
        2,
        "saving mcp.json must not mutate existing SessionDefinition"
    );
    let mcp_disk = std::fs::read_to_string(&mcp_path).unwrap();
    assert!(mcp_disk.contains("\"added\"") && mcp_disk.contains("${MY_API_KEY}"));

    // Esc closes Panel::Mcp cleanly.
    app_inst.event(key(KeyCode::Esc));
    assert!(app_inst.panel.is_none());

    let target = app_inst.entries[0].session.as_ref().unwrap().target();
    app_inst
        .host
        .close(&target, ClosePolicy::DiscardLocal)
        .await
        .unwrap();
}

#[test]
fn mcp_panel_add_form_rejects_no_config_and_esc_returns_to_list() {
    let dir = tempfile::tempdir().unwrap();
    let mut app_inst = app(dir.path());
    app_inst.options.no_config = true;

    run_slash(&mut app_inst, "mcp");
    assert!(matches!(app_inst.panel, Some(Panel::Mcp(_))));
    app_inst.event(key(KeyCode::Char('a')));
    type_str(&mut app_inst, "local");
    app_inst.event(key(KeyCode::Tab));
    app_inst.event(key(KeyCode::Tab));
    type_str(&mut app_inst, "echo");
    app_inst.event(key(KeyCode::Enter));

    let form_screen = screen(&app_inst);
    assert!(form_screen.contains("--no-config"), "{form_screen}");
    assert!(matches!(
        &app_inst.panel,
        Some(Panel::Mcp(p)) if p.add_form.is_some()
    ));

    // Esc in add-form returns to server list; second Esc closes Panel::Mcp.
    app_inst.event(key(KeyCode::Esc));
    assert!(matches!(
        &app_inst.panel,
        Some(Panel::Mcp(p)) if p.add_form.is_none()
    ));
    app_inst.event(key(KeyCode::Esc));
    assert!(app_inst.panel.is_none());
}

#[test]
fn mcp_panel_rows_and_details_show_deferred_and_eager_indicators() {
    use crate::app::mcp::{McpPanelState, build_detail_lines};
    use tars_extensions::mcp::{McpServerStatus, McpTransport};

    let dir = tempfile::tempdir().unwrap();
    let cfg_deferred = stdio_server_cfg("alpha", dir.path(), "serve", None);
    let mut cfg_eager = stdio_server_cfg("beta", dir.path(), "serve", None);
    cfg_eager.defer = Some(false);

    let state = McpPanelState {
        session_key: None,
        config_path: None,
        config_path_error: None,
        selected_ids: vec!["alpha".into(), "beta".into()],
        session_statuses: vec![
            McpServerStatus {
                id: "alpha".into(),
                transport: McpTransport::Stdio,
                enabled: true,
                ready: true,
                reason: None,
                ready_tools: Vec::new(),
                skipped_tools: Vec::new(),
            },
            McpServerStatus {
                id: "beta".into(),
                transport: McpTransport::Stdio,
                enabled: true,
                ready: true,
                reason: None,
                ready_tools: Vec::new(),
                skipped_tools: Vec::new(),
            },
        ],
        deferred_ids: vec!["alpha".into()],
        session_definitions: vec![cfg_deferred, cfg_eager],
        configured_entries: Vec::new(),
        workspace_report: None,
        workspace_pending_servers: Vec::new(),
        selected: 0,
        expanded: false,
        detail_scroll: 0,
        busy: None,
        error: None,
        notice: None,
        add_form: None,
    };

    let rows = state.rows();
    assert_eq!(rows[0].is_deferred, Some(true));
    assert_eq!(rows[1].is_deferred, Some(false));

    let alpha_details: String = build_detail_lines(&rows[0])
        .into_iter()
        .map(|l| l.text)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(alpha_details.contains("deferred (on demand via tool_search)"));

    let beta_details: String = build_detail_lines(&rows[1])
        .into_iter()
        .map(|l| l.text)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(beta_details.contains("eager (bound upfront)"));
    assert!(beta_details.contains("defer=false"));
}

use super::support::*;
use crate::{
    app::{
        App, COMMANDS, Panel, SessionSearchSetting, WebSearchCredentialMode, WebSearchField,
        WebSearchStep, matching_commands,
    },
    options::{Options, StartupAction},
    render,
};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Terminal, backend::TestBackend};
use std::sync::Arc;
use tars_app::application::{ClosePolicy, PreparedCreate};
use tars_config::{Config, CredentialsStore};
use tars_kernel::definition::{CredentialRef, Provider};

fn render_buffer(app: &App, width: u16, height: u16) -> ratatui::buffer::Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| render::draw(frame, app)).unwrap();
    terminal.backend().buffer().clone()
}

fn buffer_lines(buf: &ratatui::buffer::Buffer) -> Vec<String> {
    (0..buf.area.height)
        .map(|y| {
            (0..buf.area.width)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
        })
        .collect()
}

fn screen_sized(app: &App, width: u16, height: u16) -> String {
    buffer_lines(&render_buffer(app, width, height)).join("\n")
}

fn assert_substring_fg(
    buf: &ratatui::buffer::Buffer,
    line_needle: &str,
    token: &str,
    expected_fg: ratatui::style::Color,
) {
    let lines = buffer_lines(buf);
    for (y, line) in lines.iter().enumerate() {
        if let Some(outer_idx) = line.find(line_needle)
            && let Some(inner_offset) = line_needle.find(token)
        {
            let start_x = line[..outer_idx + inner_offset].chars().count() as u16;
            let len = token.chars().count() as u16;
            for dx in 0..len {
                let cell = &buf[(start_x + dx, y as u16)];
                assert_eq!(
                    cell.fg,
                    expected_fg,
                    "expected amber fg {expected_fg:?} for '{token}' in '{line_needle}' (char {:?}) at ({}, {}), got {:?}",
                    cell.symbol(),
                    start_x + dx,
                    y,
                    cell.fg
                );
            }
            return;
        }
    }
    panic!(
        "needle '{line_needle}' (token '{token}') not found in screen:\n{}",
        lines.join("\n")
    );
}

fn app_with_paths(dir: &std::path::Path) -> App {
    let cfg_path = dir.join("config.toml");
    let creds_path = dir.join("credentials.toml");
    let mut app = App::new(Options {
        store: dir.join("store"),
        recovery_dir: dir.to_path_buf(),
        config: Arc::new(Config::default()),
        profile: None,
        preset: None,
        config_path: Some(cfg_path),
        credentials_path: Some(creds_path),
        workspace: None,
        code_execution_enabled: None,
        web_search_enabled: None,
        no_config: false,
        check_folder_trust: false,
        startup_action: StartupAction::Default,
    });
    app.clock = crate::app::Clock::manual(std::time::Instant::now());
    app
}

fn run_slash(app: &mut App, text: &str) {
    app.event(key(KeyCode::F(1)));
    for ch in text.chars() {
        app.event(key(KeyCode::Char(ch)));
    }
    app.event(key(KeyCode::Enter));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn web_search_wizard_status_row_and_provider_api_key_flow() {
    assert!(COMMANDS.iter().any(|(name, _)| *name == "web_search"));
    assert_eq!(COMMANDS[matching_commands("web_s")[0]].0, "web_search");

    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        "version = 1\ndefault_profile = \"openai\"\n\n[profiles.openai]\nprovider = \"openai-responses\"\nmodel = \"gpt-5.4\"\ncredential = \"openai\"\n",
    )
    .unwrap();
    let creds_path = dir.path().join("credentials.toml");
    CredentialsStore::set(&creds_path, "openai", "sk-openai-test").unwrap();

    let config = Arc::new(Config::load(tars_config::ConfigSource::File(cfg_path.clone())).unwrap());
    let mut app = app_with_paths(dir.path());
    app.options.config = config;
    app.options.credentials_path = Some(creds_path.clone());
    app.credentials_path = Some(creds_path.clone());

    let mut def = history_definition(None);
    def.provider = Provider::OpenAiResponses;
    def.model = "gpt-5.4".into();
    def.credential = CredentialRef::Store("openai".into());
    let session = app
        .host
        .create(PreparedCreate::persistent(
            def,
            causa::kernel::Context::new(),
        ))
        .await
        .unwrap();
    let mut entry = crate::app::Entry::new(
        session.target().conversation_id().as_str().into(),
        "gpt-5.4".into(),
    );
    entry.profile = Some("openai".into());
    entry.session = Some(session.clone());
    app.entries.push(entry);
    app.selected = 0;

    // 1. Direct `/web_search on` / `off` works without touching config.toml.
    let before_cfg = std::fs::read_to_string(&cfg_path).unwrap();
    app.web_search_command("on");
    session.wait_saved().await.unwrap();
    assert_eq!(
        session.effective_definition().unwrap().web_search,
        Some(true)
    );
    assert!(
        session
            .effective_definition()
            .unwrap()
            .has_native_web_search()
    );
    assert_eq!(std::fs::read_to_string(&cfg_path).unwrap(), before_cfg);

    run_slash(&mut app, "status");
    let Some(Panel::Info { lines, .. }) = &app.panel else {
        panic!("expected Panel::Info for /status");
    };
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("Web search: native server search")),
        "expected Web search line in /status: {lines:?}"
    );
    app.event(key(KeyCode::Esc));

    // 2. Open `/web_search`: renders single amber `Status: on`, spacing gap, and amber `Current web search backend: DeepSeek Search`.
    app.web_search_command("");
    let theme = app.theme();
    let buf_on = render_buffer(&app, 100, 30);
    let lines_on = buffer_lines(&buf_on);
    let rendered = lines_on.join("\n");
    assert!(rendered.contains("Status: on"), "{rendered}");
    assert!(!rendered.contains("Status: on / off / auto"), "{rendered}");
    assert!(
        rendered.contains("Current web search backend: DeepSeek Search"),
        "{rendered}"
    );
    assert_substring_fg(&buf_on, "Status: on", "on", theme.amber);
    assert_substring_fg(
        &buf_on,
        "Current web search backend: DeepSeek Search",
        "DeepSeek Search",
        theme.amber,
    );
    let status_y = lines_on
        .iter()
        .position(|l| l.contains("Status: on"))
        .expect("status row");
    let backend_y = lines_on
        .iter()
        .position(|l| l.contains("Current web search backend: DeepSeek Search"))
        .expect("backend row");
    assert!(
        backend_y >= status_y + 4,
        "expected visible vertical gap between Status (row {status_y}) and Current web search backend (row {backend_y}):\n{rendered}"
    );
    let _ = screen_sized(&app, 44, 11);

    // Toggle Status row with Left/Right -> cycles On -> Off -> Auto -> Off, always single amber status.
    app.event(key(KeyCode::Right)); // On -> Off
    if let Some(Panel::WebSearch(ws)) = &app.panel {
        assert_eq!(ws.step, WebSearchStep::Overview);
        assert_eq!(ws.overview_cursor, 0);
        assert_eq!(ws.session_setting, SessionSearchSetting::Off);
    } else {
        panic!("expected Overview step");
    }
    let buf_off = render_buffer(&app, 100, 30);
    assert!(buffer_lines(&buf_off).join("\n").contains("Status: off"));
    assert_substring_fg(&buf_off, "Status: off", "off", theme.amber);

    app.event(key(KeyCode::Right)); // Off -> Auto
    let buf_auto = render_buffer(&app, 100, 30);
    assert!(buffer_lines(&buf_auto).join("\n").contains("Status: auto"));
    assert_substring_fg(&buf_auto, "Status: auto", "auto", theme.amber);

    app.event(key(KeyCode::Left)); // Auto -> Off
    assert_eq!(
        match &app.panel {
            Some(Panel::WebSearch(ws)) => ws.session_setting,
            _ => panic!("expected panel"),
        },
        SessionSearchSetting::Off
    );
    app.event(key(KeyCode::Enter));
    assert!(app.panel.is_none());
    session.wait_saved().await.unwrap();
    assert_eq!(
        session.effective_definition().unwrap().web_search,
        Some(false)
    );
    assert_eq!(std::fs::read_to_string(&cfg_path).unwrap(), before_cfg);

    // 3. Enter `Current web search backend` -> SelectBackend -> DeepSeek Search highlighted in amber -> sets API key directly!
    app.web_search_command("");
    app.event(key(KeyCode::Down)); // Current web search backend row
    app.event(key(KeyCode::Enter));
    if let Some(Panel::WebSearch(ws)) = &app.panel {
        assert_eq!(ws.step, WebSearchStep::SelectBackend);
    } else {
        panic!("expected SelectBackend step");
    }
    let select_buf = render_buffer(&app, 100, 30);
    let select_screen = buffer_lines(&select_buf).join("\n");
    assert!(
        select_screen.contains("DeepSeek Search  [enabled]"),
        "{select_screen}"
    );
    assert_substring_fg(
        &select_buf,
        "DeepSeek Search  [enabled]",
        "DeepSeek Search  [enabled]",
        theme.amber,
    );
    assert!(
        select_screen.contains("+ Add custom search provider"),
        "{select_screen}"
    );

    // Pick DeepSeek Search -> Configure lands directly with credentials.toml + ApiKey focused!
    app.event(key(KeyCode::Enter));
    if let Some(Panel::WebSearch(ws)) = &app.panel {
        assert_eq!(ws.step, WebSearchStep::Configure);
        assert_eq!(ws.cred_mode, WebSearchCredentialMode::Store);
        assert_eq!(ws.fields()[ws.active_field], WebSearchField::ApiKey);
    } else {
        panic!("expected Configure step with ApiKey focused");
    }
    let cfg_screen = screen_sized(&app, 100, 30);
    assert!(
        cfg_screen.contains("Configure DeepSeek Search"),
        "{cfg_screen}"
    );
    assert!(cfg_screen.contains("API Key"), "{cfg_screen}");

    app.event(Event::Paste("sk-deepseek-search-secret".into()));
    app.event(Event::Key(KeyEvent::new(
        KeyCode::Char('s'),
        KeyModifiers::CONTROL,
    )));
    until(&mut app, |a| a.panel.is_none() && a.jobs.is_empty()).await;

    let saved_cfg_text = std::fs::read_to_string(&cfg_path).unwrap();
    assert!(
        !saved_cfg_text.contains("sk-deepseek-search-secret"),
        "{saved_cfg_text}"
    );
    assert!(saved_cfg_text.contains("[web_search]"), "{saved_cfg_text}");
    assert!(
        saved_cfg_text.contains("credential = \"deepseek\""),
        "{saved_cfg_text}"
    );
    let cred_names = CredentialsStore::load_optional(&creds_path)
        .unwrap()
        .unwrap()
        .list_names();
    assert!(cred_names.contains(&"deepseek".to_owned()));

    let live_ws = app
        .host
        .web_search_config()
        .expect("live host web_search updated");
    assert_eq!(live_ws.enabled, Some(true));
    assert_eq!(
        live_ws.effective_deepseek_endpoint(),
        "https://api.deepseek.com/v1/tools/search"
    );

    // 4. Add custom search provider flow (`+ Add custom search provider`) -> saves & appears in SelectBackend.
    app.web_search_command("");
    app.event(key(KeyCode::Down)); // Current web search backend row
    app.event(key(KeyCode::Enter)); // SelectBackend
    app.event(key(KeyCode::Down)); // + Add custom search provider
    app.event(key(KeyCode::Enter)); // Configure custom
    if let Some(Panel::WebSearch(ws)) = &app.panel {
        assert_eq!(ws.step, WebSearchStep::Configure);
        assert!(ws.is_custom);
        assert_eq!(ws.fields()[ws.active_field], WebSearchField::Endpoint);
    } else {
        panic!("expected Configure step for custom provider");
    }
    app.event(Event::Paste(
        "https://custom-search.example.com/v1/tools".into(),
    ));
    app.event(key(KeyCode::Down)); // CredentialMode
    app.event(key(KeyCode::Down)); // CredentialTarget (`web_search`)
    app.event(key(KeyCode::Down)); // ApiKey
    app.event(Event::Paste("sk-custom-key".into()));
    app.event(key(KeyCode::Enter));
    until(&mut app, |a| a.panel.is_none() && a.jobs.is_empty()).await;

    let live_custom = app.host.web_search_config().unwrap();
    assert_eq!(
        live_custom.effective_deepseek_endpoint(),
        "https://custom-search.example.com/v1/tools/search"
    );

    // Overview now displays `Current web search backend: Custom (...)` highlighted in amber
    app.web_search_command("");
    let custom_buf = render_buffer(&app, 100, 30);
    let overview_custom = buffer_lines(&custom_buf).join("\n");
    assert!(
        overview_custom.contains(
            "Current web search backend: Custom (https://custom-search.example.com/v1/tools)"
        ),
        "{overview_custom}"
    );
    assert_substring_fg(
        &custom_buf,
        "Current web search backend: Custom (https://custom-search.example.com/v1/tools)",
        "Custom (https://custom-search.example.com/v1/tools)",
        theme.amber,
    );
    app.event(key(KeyCode::Esc));

    let target = session.target();
    drop(session);
    for e in &mut app.entries {
        e.session.take();
    }
    app.host.close(&target, ClosePolicy::Save).await.unwrap();
}

#[test]
fn web_search_wizard_esc_unwinds_and_no_config_refuses_backend_edits() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_with_paths(dir.path());
    app.options.no_config = true;

    app.web_search_command("");
    app.event(key(KeyCode::Down)); // Current web search backend
    app.event(key(KeyCode::Enter));
    if let Some(Panel::WebSearch(ws)) = &app.panel {
        assert_eq!(ws.step, WebSearchStep::Overview);
        assert!(ws.error.contains("--no-config"));
    } else {
        panic!("expected Overview refusal under --no-config");
    }
    app.event(key(KeyCode::Esc));
    assert!(app.panel.is_none());

    app.options.no_config = false;
    app.web_search_command("");
    app.event(key(KeyCode::Down));
    app.event(key(KeyCode::Enter));
    assert!(matches!(
        &app.panel,
        Some(Panel::WebSearch(ws)) if ws.step == WebSearchStep::SelectBackend
    ));
    app.event(key(KeyCode::Enter));
    assert!(matches!(
        &app.panel,
        Some(Panel::WebSearch(ws)) if ws.step == WebSearchStep::Configure
    ));
    app.event(key(KeyCode::Esc));
    assert!(matches!(
        &app.panel,
        Some(Panel::WebSearch(ws)) if ws.step == WebSearchStep::SelectBackend
    ));
    app.event(key(KeyCode::Esc));
    assert!(matches!(
        &app.panel,
        Some(Panel::WebSearch(ws)) if ws.step == WebSearchStep::Overview
    ));
    app.event(key(KeyCode::Esc));
    assert!(app.panel.is_none());
}

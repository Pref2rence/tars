use super::support::*;
use crate::{
    app::{
        App, COMMANDS, CONFIRM_GUARD_WINDOW, Panel, matching_commands,
        provider::{ModelFetchStatus, ProviderFieldKind, ProviderWizardStep},
    },
    options::{Options, StartupAction},
    render,
};
use crossterm::event::{Event, KeyCode};
use ratatui::{Terminal, backend::TestBackend};
use std::path::PathBuf;
use std::sync::Arc;
use tars_app::application::ClosePolicy;
use tars_config::{Config, CredentialsStore};
use tars_kernel::definition::{CredentialRef, Provider};

fn render_buf(app: &App, width: u16, height: u16) -> ratatui::buffer::Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| render::draw(frame, app)).unwrap();
    terminal.backend().buffer().clone()
}

fn screen_sized(app: &App, width: u16, height: u16) -> String {
    render_buf(app, width, height)
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect()
}

fn screen(app: &App) -> String {
    screen_sized(app, 100, 50)
}

fn run_command(app: &mut App, name: &str) {
    app.event(key(KeyCode::F(1)));
    for ch in name.chars() {
        app.event(key(KeyCode::Char(ch)));
    }
    app.event(key(KeyCode::Enter));
}

fn app_with_config(dir: &std::path::Path, workspace: Option<PathBuf>) -> App {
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
        workspace,
        code_execution_enabled: None,
        web_search_enabled: None,
        no_config: false,
        check_folder_trust: false,
        startup_action: StartupAction::Default,
    });
    app.clock = crate::app::Clock::manual(std::time::Instant::now());
    app
}

#[test]
fn cr10_provider_command_registered_and_no_config_refused() {
    assert!(COMMANDS.iter().any(|(name, _)| *name == "provider"));
    assert_eq!(COMMANDS[matching_commands("prov")[0]].0, "provider");

    let dir = tempfile::tempdir().unwrap();
    let mut app = app(dir.path());
    app.options.no_config = true;
    app.options.config_path = Some(dir.path().join("config.toml"));
    app.options.credentials_path = Some(dir.path().join("credentials.toml"));

    run_command(&mut app, "provider");
    assert!(app.panel.is_none());
    assert_eq!(
        app.notice,
        "Disabled under --no-config; omit --no-config or pass --config FILE"
    );
    assert!(!dir.path().join("config.toml").exists());
    assert!(!dir.path().join("credentials.toml").exists());

    // Empty `/model` under `--no-config` shows disabled notice instead of opening wizard.
    run_command(&mut app, "model");
    assert!(app.panel.is_none());
    assert_eq!(
        app.notice,
        "No model profiles configured (--no-config); omit --no-config or pass --config FILE"
    );

    // `/help` documents `/provider`.
    run_command(&mut app, "help");
    let help_view = screen(&app);
    assert!(help_view.contains("/provider"), "{help_view}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cr10_provider_save_hot_reloads_host_preserving_open_sessions_and_saves_0600() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.toml");
    let creds_path = dir.path().join("credentials.toml");
    let server = Server::new().await;

    let mut app = app_with_config(dir.path(), None);
    // Open an existing session A BEFORE running `/provider`.
    create(&mut app, &server.endpoint).await;
    let existing_id = app.entries[0].id().to_owned();
    assert!(app.host.lookup(&existing_id.clone().into()).is_some());

    // Open `/provider`, select `+ Add model provider`, choose Custom (index 7), configure protocol & fields in Step 2.
    run_command(&mut app, "provider");
    app.event(key(KeyCode::Enter)); // ConfiguredProviders -> SelectPreset
    for _ in 0..7 {
        app.event(key(KeyCode::Down));
    }
    app.event(key(KeyCode::Enter));
    if let Some(Panel::Provider(wizard)) = &app.panel {
        assert!(wizard.is_custom);
        assert_eq!(
            wizard.fields(),
            vec![
                ProviderFieldKind::Protocol,
                ProviderFieldKind::Endpoint,
                ProviderFieldKind::ProfileName,
                ProviderFieldKind::ApiKey,
            ]
        );
        assert_eq!(wizard.active_field, 0);
        assert_eq!(wizard.current_field(), Some(ProviderFieldKind::Protocol));
    } else {
        panic!("expected Custom Step 2");
    }

    // Paste on Protocol field is ignored.
    app.event(Event::Paste("ignored-on-protocol".into()));
    if let Some(Panel::Provider(wizard)) = &app.panel {
        assert_eq!(wizard.provider, Provider::OpenAiChat);
    }

    // Cycle Protocol: OpenAiChat -> OpenAiResponses -> Anthropic -> OpenAiChat.
    app.event(key(KeyCode::Right));
    app.event(key(KeyCode::Char(' ')));
    if let Some(Panel::Provider(wizard)) = &app.panel {
        assert_eq!(wizard.provider, Provider::Anthropic);
    }
    app.event(key(KeyCode::Right));
    if let Some(Panel::Provider(wizard)) = &app.panel {
        assert_eq!(wizard.provider, Provider::OpenAiChat);
    }

    // Enter custom endpoint, profile name, and API key via paste.
    app.event(key(KeyCode::Tab)); // Endpoint
    app.event(Event::Paste(server.endpoint.clone()));
    app.event(key(KeyCode::Tab)); // ProfileName ("custom" -> append "-gw")
    app.event(Event::Paste("-gw".into()));
    app.event(key(KeyCode::Tab)); // ApiKey
    let secret = "sk-custom-store-secret-4242";
    app.event(Event::Paste(secret.into()));

    // Ctrl+S on Custom with no model selected yet advances to Step 3 (SelectModels) instead of saving empty model.
    app.event(ctrl('s'));
    if let Some(Panel::Provider(wizard)) = &app.panel {
        assert_eq!(wizard.step, ProviderWizardStep::SelectModels);
        assert_eq!(wizard.api_key, secret);
    } else {
        panic!("expected Step 3 SelectModels");
    }
    until(
        &mut app,
        |a| matches!(&a.panel, Some(Panel::Provider(w)) if !matches!(w.model_fetch_status, ModelFetchStatus::Fetching)),
    )
    .await;

    // Type custom model in Step 3 -> Enter advances to Step 4 (`ConfigureModels`), then Enter saves.
    app.event(Event::Paste("custom-model-1".into()));
    app.event(key(KeyCode::Enter));
    if let Some(Panel::Provider(wizard)) = &app.panel {
        assert_eq!(wizard.step, ProviderWizardStep::ConfigureModels);
        assert_eq!(wizard.pending_models, vec!["custom-model-1"]);
    } else {
        panic!("expected Step 4 ConfigureModels");
    }
    app.event(key(KeyCode::Enter)); // Step 4 -> save
    until(&mut app, |a| a.panel.is_none() && a.jobs.is_empty()).await;

    // 1. Existing open session A was NOT auto-replaced and STILL exists in HostInner.entries!
    assert_eq!(app.entries.len(), 1);
    assert_eq!(app.entries[0].id(), existing_id);
    assert!(
        app.host.lookup(&existing_id.clone().into()).is_some(),
        "host must be updated in place via update_runtime_config without losing open entries"
    );
    assert_eq!(
        app.notice,
        "Saved provider custom-gw · ready for /new or /model"
    );

    // 2. credentials.toml exists with 0600 permissions and secret; config.toml has NO plaintext secret and omits `models` for single model.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&creds_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
    assert_eq!(
        CredentialsStore::load(&creds_path)
            .unwrap()
            .get("custom-gw"),
        Some(secret)
    );
    let config_raw = std::fs::read_to_string(&cfg_path).unwrap();
    assert!(
        config_raw.contains("credential = \"custom-gw\""),
        "{config_raw}"
    );
    assert!(
        !config_raw.contains("models ="),
        "single-model profile must omit models key: {config_raw}"
    );
    assert!(
        !config_raw.contains(secret),
        "config.toml leaked plaintext secret!"
    );

    // 3. Switching via `/model` works using the hot-reloaded `credentials_path`, and closing old session works.
    run_command(&mut app, "model");
    let models_view = screen(&app);
    assert!(
        models_view.contains("custom-gw · custom-model-1"),
        "{models_view}"
    );
    assert!(
        models_view.contains("+ Add / configure model provider (/provider)"),
        "{models_view}"
    );
    assert!(!models_view.contains("Custom settings (/new)..."));
    // Select `+ Add / configure model provider (/provider)` (index 1) from Panel::Models jumps to Panel::Provider.
    app.event(key(KeyCode::Down));
    app.event(key(KeyCode::Enter));
    assert!(matches!(app.panel, Some(Panel::Provider(_))));
    app.event(key(KeyCode::Esc));

    // Close original session A cleanly (proves HostInner.entries stayed intact!).
    app.close(0, ClosePolicy::Save);
    until(&mut app, |a| {
        a.entries[0].session.is_none() && a.jobs.is_empty()
    })
    .await;
    assert!(
        app.entries[0].notice.contains("saved r"),
        "{}",
        app.entries[0].notice
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cr10_provider_saved_respects_folder_trust_and_never_bypasses_wizard() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    std::fs::create_dir(&ws).unwrap();
    let canonical_ws = ws.canonicalize().unwrap();

    // 1. Untrusted workspace with FolderTrustWizard pending: ProviderSaved MUST NOT auto-open session.
    let mut untrusted = app_with_config(dir.path(), Some(ws.clone()));
    untrusted.options.check_folder_trust = true;
    untrusted.list();
    until(&mut untrusted, |a| !a.listing && a.folder_trust.is_some()).await;
    // Even if ProviderSaved arrives while folder_trust is pending, no session is opened.
    untrusted.open_provider_wizard();
    untrusted.event(key(KeyCode::Enter)); // ConfiguredProviders -> SelectPreset
    untrusted.event(key(KeyCode::Enter)); // openai
    untrusted.event(Event::Paste("sk-untrusted-test".into()));
    untrusted.event(key(KeyCode::Enter)); // Step 2 -> Step 3
    until(
        &mut untrusted,
        |a| matches!(&a.panel, Some(Panel::Provider(w)) if w.step == ProviderWizardStep::SelectModels && !matches!(w.model_fetch_status, ModelFetchStatus::Fetching)),
    )
    .await;
    untrusted.event(key(KeyCode::Enter)); // Step 3 -> Step 4
    untrusted.event(key(KeyCode::Enter)); // Step 4 -> save
    until(&mut untrusted, |a| a.panel.is_none() && a.jobs.is_empty()).await;
    assert!(untrusted.entries.is_empty());
    assert!(untrusted.folder_trust.is_some());

    // 2. Trusted workspace with no open session: ProviderSaved auto-creates & opens session
    //    bound to `trusted_workspace` with `default_workspace_tools()`.
    let dir2 = tempfile::tempdir().unwrap();
    let mut trusted = app_with_config(dir2.path(), Some(ws.clone()));
    trusted.options.check_folder_trust = true;
    trusted.list();
    until(&mut trusted, |a| !a.listing && a.folder_trust.is_some()).await;
    trusted.advance_clock(CONFIRM_GUARD_WINDOW);
    trusted.event(key(KeyCode::Char('y')));
    until(&mut trusted, |a| {
        a.folder_trust.is_none() && a.jobs.is_empty()
    })
    .await;
    assert_eq!(trusted.trusted_workspace.as_ref(), Some(&canonical_ws));

    trusted.open_provider_wizard();
    trusted.event(key(KeyCode::Enter)); // ConfiguredProviders -> SelectPreset
    for _ in 0..6 {
        trusted.event(key(KeyCode::Down)); // ollama (prefills "ollama")
    }
    trusted.event(key(KeyCode::Enter));
    trusted.event(key(KeyCode::Enter)); // Step 2 -> Step 3
    until(
        &mut trusted,
        |a| matches!(&a.panel, Some(Panel::Provider(w)) if w.step == ProviderWizardStep::SelectModels && !matches!(w.model_fetch_status, ModelFetchStatus::Fetching)),
    )
    .await;
    trusted.event(key(KeyCode::Enter)); // Step 3 -> Step 4
    trusted.event(key(KeyCode::Enter)); // Step 4 -> save
    until(&mut trusted, |a| {
        a.panel.is_none() && !a.entries.is_empty() && a.entries[0].session.is_some()
    })
    .await;

    let def = trusted.entries[0].session.as_ref().unwrap().definition();
    assert_eq!(def.workspace_root.as_ref(), Some(&canonical_ws));
    assert_eq!(def.credential, CredentialRef::Store("ollama".into()));
    assert_eq!(def.tools, trusted.default_workspace_tools());

    // 3. Counterexample: symlink config.toml fails closed, keeps Panel::Provider open, never leaks secret.
    #[cfg(unix)]
    {
        let dir3 = tempfile::tempdir().unwrap();
        let target = dir3.path().join("real.toml");
        std::fs::write(&target, "version = 1\n").unwrap();
        std::os::unix::fs::symlink(&target, dir3.path().join("config.toml")).unwrap();
        let mut sym_app = app_with_config(dir3.path(), None);
        sym_app.open_provider_wizard();
        sym_app.event(key(KeyCode::Enter)); // ConfiguredProviders -> SelectPreset
        sym_app.event(key(KeyCode::Enter));
        let secret = "sk-symlink-must-not-leak-999";
        sym_app.event(Event::Paste(secret.into()));
        sym_app.event(key(KeyCode::Enter)); // Step 2 -> Step 3
        until(
            &mut sym_app,
            |a| matches!(&a.panel, Some(Panel::Provider(w)) if w.step == ProviderWizardStep::SelectModels && !matches!(w.model_fetch_status, ModelFetchStatus::Fetching)),
        )
        .await;
        sym_app.event(key(KeyCode::Enter)); // Step 3 -> Step 4
        sym_app.event(key(KeyCode::Enter)); // Step 4 -> fails closed on symlink
        until(
            &mut sym_app,
            |a| matches!(&a.panel, Some(Panel::Provider(w)) if !w.saving && !w.error.is_empty()),
        )
        .await;
        if let Some(Panel::Provider(wizard)) = &sym_app.panel {
            assert!(!wizard.error.contains(secret));
            assert!(wizard.api_key.is_empty());
        } else {
            panic!("panel must remain open on error");
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn provider_and_panels_route_ctrl_v_and_alt_v_clipboard_without_composer_leak() {
    use crossterm::event::{KeyEvent, KeyModifiers};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};

    let dir = tempfile::tempdir().unwrap();
    let mut app = app_with_config(dir.path(), None);

    let clip_text: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let image_called = Arc::new(AtomicBool::new(false));
    {
        let clip_text = Arc::clone(&clip_text);
        app.clipboard_text_reader = Arc::new(move || Ok(clip_text.lock().unwrap().clone()));
    }
    {
        let image_called = Arc::clone(&image_called);
        app.clipboard_image_reader = Arc::new(move || {
            image_called.store(true, Ordering::SeqCst);
            Ok(Some(vec![1, 2, 3]))
        });
    }

    // 1. Open `/provider` -> `+ Add model provider` -> Custom (index 7).
    run_command(&mut app, "provider");
    app.event(key(KeyCode::Enter));
    for _ in 0..7 {
        app.event(key(KeyCode::Down));
    }
    app.event(key(KeyCode::Enter));

    // Drain setup jobs so the assertion below only measures Ctrl-V.
    until(&mut app, |a| a.jobs.is_empty()).await;
    // Ctrl-V on Protocol field is ignored and never spawns a clipboard job.
    *clip_text.lock().unwrap() = Some("should-not-paste".into());
    app.event(ctrl('v'));
    assert!(app.jobs.is_empty());

    // Move to Endpoint -> Ctrl-V pastes URL; Alt-V on ApiKey pastes secret; empty clipboard shows inline error without calling image reader.
    app.event(key(KeyCode::Tab)); // Endpoint
    *clip_text.lock().unwrap() = Some("https://example.test/v1/chat/completions".into());
    app.event(ctrl('v'));
    until(&mut app, |a| a.jobs.is_empty()).await;
    if let Some(Panel::Provider(w)) = &app.panel {
        assert_eq!(w.endpoint, "https://example.test/v1/chat/completions");
    } else {
        panic!("expected Panel::Provider");
    }

    app.event(key(KeyCode::Tab)); // ProfileName
    app.event(key(KeyCode::Tab)); // ApiKey
    *clip_text.lock().unwrap() = None;
    app.event(ctrl('v'));
    until(&mut app, |a| a.jobs.is_empty()).await;
    assert!(
        !image_called.load(Ordering::SeqCst),
        "panel paste must never fall back to image clipboard extraction"
    );
    if let Some(Panel::Provider(w)) = &app.panel {
        assert_eq!(w.error, "Clipboard does not contain text.");
    }

    let alt_v = Event::Key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::ALT));
    *clip_text.lock().unwrap() = Some("sk-clipboard-key-123\n".into());
    app.event(alt_v);
    until(&mut app, |a| a.jobs.is_empty()).await;
    if let Some(Panel::Provider(w)) = &app.panel {
        assert_eq!(w.api_key, "sk-clipboard-key-123");
        assert!(w.error.is_empty(), "successful paste should clear error");
    }

    // 2. Race guard: press Ctrl-V in `/provider` ApiKey, then close `/provider` BEFORE job completes.
    //    Secret MUST NOT leak into `scratch_editor` or composer!
    *clip_text.lock().unwrap() = Some("sk-race-never-leak".into());
    app.event(ctrl('v'));
    assert!(!app.jobs.is_empty());
    app.event(key(KeyCode::Esc)); // Configure -> SelectPreset
    app.event(key(KeyCode::Esc)); // SelectPreset -> ConfiguredProviders
    app.event(key(KeyCode::Esc)); // Close Panel::Provider
    assert!(app.panel.is_none());
    until(&mut app, |a| a.jobs.is_empty()).await;
    assert_eq!(app.scratch_editor.lines().join("\n"), "");

    // 3. Ctrl-V also routes into `/web_search` and `/mcp` add form and `/sessions` filter.
    run_command(&mut app, "sessions");
    *clip_text.lock().unwrap() = Some("demo-filter".into());
    app.event(ctrl('v'));
    until(&mut app, |a| a.jobs.is_empty()).await;
    if let Some(Panel::Sessions { query, .. }) = &app.panel {
        assert_eq!(query, "demo-filter");
    } else {
        panic!("expected Panel::Sessions");
    }
    app.event(key(KeyCode::Esc));

    run_command(&mut app, "mcp");
    app.event(key(KeyCode::Char('a')));
    *clip_text.lock().unwrap() = Some("local-mcp".into());
    app.event(ctrl('v'));
    until(&mut app, |a| a.jobs.is_empty()).await;
    if let Some(Panel::Mcp(mcp)) = &app.panel {
        assert_eq!(mcp.add_form.as_ref().unwrap().id, "local-mcp");
    } else {
        panic!("expected Panel::Mcp");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn provider_step3_displays_and_step4_prefills_discovered_context_window_and_anthropic_max_tokens()
 {
    use tars_config::DiscoveredModel;

    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.toml");
    let mut app = app_with_config(dir.path(), None);

    // 1. Anthropic preset: Step 3 renders discovered context window (`200k ctx` / `1M ctx`),
    //    and Step 4 auto-prefills both `context_window` and Anthropic `max_output_tokens` ("8192").
    app.open_provider_wizard();
    app.event(key(KeyCode::Enter)); // ConfiguredProviders -> SelectPreset
    app.event(key(KeyCode::Down)); // Anthropic (index 1)
    app.event(key(KeyCode::Enter)); // Step 2
    app.event(Event::Paste("sk-ant-test".into()));

    if let Some(Panel::Provider(w)) = &mut app.panel {
        assert_eq!(w.provider, Provider::Anthropic);
        w.enter_step_3();
        let generation = w.fetch_generation;
        app.provider_models_fetched(
            generation,
            Ok(vec![
                DiscoveredModel {
                    id: "claude-sonnet-4-6".into(),
                    display_name: Some("Claude Sonnet 4.6".into()),
                    owned_by: Some("anthropic".into()),
                    context_window: Some(200_000),
                },
                DiscoveredModel {
                    id: "claude-opus-4-6".into(),
                    display_name: None,
                    owned_by: None,
                    context_window: Some(1_000_000),
                },
            ]),
        );
    }

    let step3_view = screen(&app);
    assert!(
        step3_view.contains("Claude Sonnet 4.6 · anthropic · 200k ctx"),
        "{step3_view}"
    );
    assert!(step3_view.contains("1M ctx"), "{step3_view}");

    // Toggle second model too (`claude-opus-4-6`), then advance to Step 4.
    app.event(key(KeyCode::Down));
    app.event(key(KeyCode::Char(' ')));
    app.event(key(KeyCode::Enter));

    if let Some(Panel::Provider(w)) = &app.panel {
        assert_eq!(w.step, ProviderWizardStep::ConfigureModels);
        let sonnet = w.model_limit_drafts.get("claude-sonnet-4-6").unwrap();
        assert_eq!(sonnet.max_output_tokens, "8192");
        assert_eq!(sonnet.context_window, "200000");
        let opus = w.model_limit_drafts.get("claude-opus-4-6").unwrap();
        assert_eq!(opus.max_output_tokens, "8192");
        assert_eq!(opus.context_window, "1000000");
    } else {
        panic!("expected Step 4 ConfigureModels");
    }

    // If user manually clears `context_window` on `claude-sonnet-4-6`, backs up to Step 3,
    // and re-enters Step 4, the explicit user clear is preserved (not overwritten).
    app.event(key(KeyCode::Tab)); // slot 1: context_window of claude-sonnet-4-6
    for _ in 0..6 {
        app.event(key(KeyCode::Backspace));
    }
    app.event(key(KeyCode::Esc)); // Step 4 -> Step 3
    app.event(key(KeyCode::Enter)); // Step 3 -> Step 4
    if let Some(Panel::Provider(w)) = &app.panel {
        let sonnet = w.model_limit_drafts.get("claude-sonnet-4-6").unwrap();
        assert_eq!(sonnet.context_window, "");
        assert_eq!(sonnet.max_output_tokens, "8192");
    }

    // Save directly with Enter (succeeds immediately thanks to prefilled 8192!).
    app.event(key(KeyCode::Enter));
    until(&mut app, |a| a.panel.is_none() && a.jobs.is_empty()).await;

    let saved_toml = std::fs::read_to_string(&cfg_path).unwrap();
    assert!(
        saved_toml.contains("max_output_tokens = 8192"),
        "{saved_toml}"
    );
    assert!(
        saved_toml.contains("context_window = 1000000"),
        "{saved_toml}"
    );

    // 2. Switching a Custom provider from Anthropic -> OpenAiChat clears untouched auto-prefilled 8192.
    app.open_provider_wizard();
    app.event(key(KeyCode::Down)); // `+ Add model provider` (index 1, after `anthropic`)
    app.event(key(KeyCode::Enter));
    for _ in 0..7 {
        app.event(key(KeyCode::Down)); // Custom
    }
    app.event(key(KeyCode::Enter));
    // Cycle Protocol: OpenAiChat -> OpenAiResponses -> Anthropic
    app.event(key(KeyCode::Right));
    app.event(key(KeyCode::Right));
    if let Some(Panel::Provider(w)) = &mut app.panel {
        assert_eq!(w.provider, Provider::Anthropic);
        w.enter_step_4(vec!["demo-model".into()]);
        assert_eq!(
            w.model_limit_drafts
                .get("demo-model")
                .unwrap()
                .max_output_tokens,
            "8192"
        );
        w.back_to_step_2();
        w.cycle_protocol(true); // Anthropic -> OpenAiChat
        assert_eq!(w.provider, Provider::OpenAiChat);
        w.enter_step_4(vec!["demo-model".into()]);
        assert_eq!(
            w.model_limit_drafts
                .get("demo-model")
                .unwrap()
                .max_output_tokens,
            ""
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn provider_wizard_preserves_input_modalities_when_editing_existing_profile() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.toml");
    let creds_path = dir.path().join("credentials.toml");
    std::fs::write(
        &cfg_path,
        r#"version = 1
store = "data"
recovery_dir = "."
default_profile = "work"

[profiles.work]
provider = "openai-responses"
model = "vision-model"
credential = "work"

[profiles.work.model_limits."vision-model"]
max_output_tokens = 4096
input_modalities = ["text", "image"]
"#,
    )
    .unwrap();
    tars_config::CredentialsStore::set(&creds_path, "work", "sk-test").unwrap();

    let cfg = tars_config::Config::load(tars_config::ConfigSource::File(cfg_path.clone())).unwrap();
    let mut app = app_with_config(dir.path(), None);
    app.options.config = Arc::new(cfg);
    app.credential_store_cache =
        crate::app::provider::CredentialStoreCache::Loaded(vec!["work".into()]);
    app.open_provider_wizard();
    app.event(key(KeyCode::Enter)); // ConfiguredProviders -> edit existing `work`
    if let Some(Panel::Provider(w)) = &mut app.panel {
        assert_eq!(
            w.model_limit_drafts
                .get("vision-model")
                .and_then(|d| d.input_modalities.clone()),
            Some(vec!["text".to_owned(), "image".to_owned()])
        );
        w.enter_step_4(vec!["vision-model".into()]);
    } else {
        panic!("expected Step 2 Configure");
    }
    app.event(key(KeyCode::Enter)); // Save Step 4
    until(&mut app, |a| a.panel.is_none() && a.jobs.is_empty()).await;

    let saved_toml = std::fs::read_to_string(&cfg_path).unwrap();
    assert!(
        saved_toml.contains("input_modalities = [\"text\", \"image\"]"),
        "{saved_toml}"
    );
    assert!(
        saved_toml.contains("max_output_tokens = 4096"),
        "{saved_toml}"
    );
}

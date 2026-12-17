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

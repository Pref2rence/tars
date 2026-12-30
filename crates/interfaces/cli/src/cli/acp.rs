//! Local ACP agent. Only the protocol transport owns stdin and stdout.
mod agents;
mod commands;
mod context;
mod elicitation;
mod history;
mod lifecycle;
mod runtime;
mod settings;
mod tools;
mod turn;
mod workspace;

use super::configuration::{self, CliError, ResolvedCliConfig};
use agent_client_protocol::{
    Agent, Client, Error, Result, Stdio,
    v1::{ConnectionTo, schema as s},
};
use settings::{MODES, Settings};
use std::{
    collections::HashMap,
    ffi::OsString,
    process::ExitCode,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};
use tars_app::application::{
    ClosePolicy, HostOptions, ManagedSession, PreparedCreate, SessionHost,
};
use tars_extensions::mcp::{ClientMcp, ClientToolBudget};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

type Connection = ConnectionTo<Client>;

const HELP: &str = "Serve an ACP v1 editor over stdio (preview)

Usage: tars acp [--config FILE | --no-config] [--profile NAME] [--store DIR] [--tools LIST]
  --no-config requires --store. Model options: --provider, --model, --endpoint,
  --credential, --api-key-env, --max-output-tokens, --max-model-attempts, --timeout-secs.
  New sessions resolve <cwd>/.tars/workspace.toml and default_profile per cwd using
  content-pinned workspace_trust (inactive until trusted), platform tools and ask permissions.
  --trust-workspace-config / --trust-workspace-agents explicitly trust on new session (off by default).
  Editors can list workspace sessions in the store and reopen saved settings.
  --allow-client-mcp trusts the editor to launch arbitrary local stdio servers
  outside the sandbox for this process. Disabled by default.
  --allow-client-http-mcp separately permits editor-selected HTTP endpoints.
  Use --store to isolate editor history.
";

pub(super) fn run(args: &[OsString]) -> ExitCode {
    if matches!(args, [arg] if arg == "--help" || arg == "-h") {
        return super::io::output(HELP);
    }
    let server = match Server::parse(args) {
        Ok(server) => Arc::new(server),
        Err(e) => {
            eprintln!("TARS: {}", e.message());
            return e.exit_code();
        }
    };
    let Ok(runtime) = tokio::runtime::Runtime::new() else {
        eprintln!("TARS: cannot start ACP runtime");
        return ExitCode::FAILURE;
    };
    let result = runtime.block_on(serve(server));
    runtime.shutdown_timeout(Duration::from_secs(2));
    if result.is_err() {
        eprintln!("TARS: ACP connection or session shutdown failed");
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

struct Server {
    config: ResolvedCliConfig,
    flags: HashMap<&'static str, OsString>,
    store: std::path::PathBuf,
    host: OnceLock<(SessionHost, context::Capabilities)>,
    allow_client_mcp: bool,
    allow_client_http_mcp: bool,
    trust_workspace_config: bool,
    trust_workspace_agents: bool,
    default_tools: OsString,
    sessions: Mutex<HashMap<s::SessionId, Arc<Session>>>,
    tasks: TaskTracker,
    shutdown: CancellationToken,
}

struct Session {
    managed: ManagedSession,
    settings: Settings,
    clients: Vec<ClientMcp>,
    active: Mutex<Option<CancellationToken>>,
    closing: CancellationToken,
    idle: tokio::sync::Notify,
    close_gate: tokio::sync::Mutex<()>,
    last_work: Mutex<Option<tars_execution::session::WorkRef>>,
}

fn invalid(reason: &str) -> Error {
    Error::invalid_params().data(serde_json::json!(reason))
}
fn failed(reason: &str) -> Error {
    Error::internal_error().data(serde_json::json!(reason))
}

impl Server {
    fn parse(args: &[OsString]) -> std::result::Result<Self, CliError> {
        let mut values = HashMap::new();
        let mut seen = HashMap::new();
        let mut args = args.iter();
        let mut allow_client_mcp = false;
        let mut allow_client_http_mcp = false;
        let mut trust_workspace_config = false;
        let mut trust_workspace_agents = false;
        let mut disabled = false;
        while let Some(arg) = args.next() {
            let key = arg.to_str().ok_or("option must be UTF-8")?;
            match key {
                "--allow-client-mcp" if !allow_client_mcp => allow_client_mcp = true,
                "--allow-client-http-mcp" if !allow_client_http_mcp => allow_client_http_mcp = true,
                "--trust-workspace-config" if !trust_workspace_config => {
                    trust_workspace_config = true
                }
                "--trust-workspace-agents" if !trust_workspace_agents => {
                    trust_workspace_agents = true
                }
                "--no-config" if !disabled => disabled = true,
                "--config"
                | "--store"
                | "--profile"
                | "--tools"
                | "--provider"
                | "--model"
                | "--endpoint"
                | "--credential"
                | "--api-key-env"
                | "--max-output-tokens"
                | "--max-model-attempts"
                | "--timeout-secs" => {
                    let (canonical, raw) =
                        configuration::canonical_and_raw_flag(key).ok_or("unknown option")?;
                    configuration::insert_option_value(
                        &mut values,
                        &mut seen,
                        canonical,
                        raw,
                        &mut args,
                    )?;
                }
                _ => return Err(CliError::argument(format!("invalid ACP option: {key}"))),
            }
        }
        let config = ResolvedCliConfig::load(&values, disabled)?;
        let store = config.store_dir(&values, true)?;
        let mut flags: HashMap<_, _> = values.into_iter().map(|(k, v)| (k, v.clone())).collect();
        let default_tools = tars_config::default_tools_for_current_platform()
            .into_iter()
            .map(|t| t.name())
            .collect::<Vec<_>>()
            .join(",")
            .into();
        flags.insert("--permission-mode", "ask".into());
        Ok(Self {
            store,
            host: OnceLock::new(),
            config,
            flags,
            allow_client_mcp,
            allow_client_http_mcp,
            trust_workspace_config,
            trust_workspace_agents,
            default_tools,
            sessions: Mutex::default(),
            tasks: TaskTracker::new(),
            shutdown: CancellationToken::new(),
        })
    }

    fn initialize(&self, capabilities: s::ClientCapabilities) -> Result<()> {
        let mut caps = context::Capabilities::from(capabilities.session);
        caps.runtime = capabilities
            .meta
            .as_ref()
            .and_then(|m| m.get(runtime::KEY))
            .is_some_and(|v| v == 1);
        caps.activity = capabilities
            .meta
            .as_ref()
            .and_then(|m| m.get(runtime::ACTIVITY))
            .is_some_and(|v| v == 1);
        caps.agents = capabilities
            .meta
            .as_ref()
            .and_then(|m| m.get(agents::KEY))
            .is_some_and(|v| v == 1);
        caps.workspace_trust = capabilities
            .meta
            .as_ref()
            .and_then(|m| m.get(workspace::KEY))
            .is_some_and(|v| v == 1);
        let ask_user_enabled = capabilities
            .elicitation
            .is_some_and(|cap| cap.supports_form());
        let config = &self.config;
        let host = SessionHost::with_options(
            Some(self.store.clone()),
            HostOptions {
                ask_user_enabled,
                coordinator: config.coordinator,
                web_search: config.web_search.clone(),
                session_id_header: config.session_id_header.clone(),
                model_profiles: config.model_profiles.clone(),
                credentials_path: config.credentials_path.clone(),
                user_rules_path: config.user_rules_path.clone(),
                trust_workspace_config: self.trust_workspace_config,
                ..Default::default()
            },
        )
        .map_err(|_| failed("invalid session host configuration"))?
        .with_external_tools(config.external_tools());
        self.host
            .set((host, caps))
            .map_err(|_| Error::invalid_request())
    }

    fn host(&self) -> Result<&SessionHost> {
        self.host
            .get()
            .map(|(host, _)| host)
            .ok_or_else(Error::invalid_request)
    }

    fn session(&self, id: &s::SessionId) -> Result<Arc<Session>> {
        self.sessions
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .ok_or_else(|| s::Error::session_not_found(id.clone()).into())
    }

    fn clients(&self, servers: Vec<s::McpServer>) -> Result<Vec<ClientMcp>> {
        let budget = |meta: Option<s::Meta>| -> Result<Option<ClientToolBudget>> {
            let Some(value) = meta.and_then(|mut m| m.remove("tars.dev/toolBudget")) else {
                return Ok(None);
            };
            let value: ClientToolBudget = serde_json::from_value(value)
                .map_err(|_| invalid("invalid client MCP tool budget"))?;
            value.validate().map_err(invalid)?;
            Ok(Some(value))
        };
        servers
            .into_iter()
            .map(|server| match server {
                s::McpServer::Stdio(server) => {
                    if !self.allow_client_mcp {
                        return Err(invalid("client MCP launch requires --allow-client-mcp"));
                    }
                    let mut env = std::collections::BTreeMap::new();
                    for var in server.env {
                        if env.insert(var.name, var.value).is_some() {
                            return Err(invalid("duplicate MCP environment variable"));
                        }
                    }
                    Ok(ClientMcp::Stdio {
                        budget: budget(server.meta)?,
                        id: server.name,
                        command: server.command,
                        args: server.args,
                        env,
                    })
                }
                s::McpServer::Http(server) => {
                    if !self.allow_client_http_mcp {
                        return Err(invalid("client HTTP MCP requires --allow-client-http-mcp"));
                    }
                    let mut headers = std::collections::BTreeMap::new();
                    for header in server.headers {
                        if headers
                            .insert(header.name.to_ascii_lowercase(), header.value)
                            .is_some()
                        {
                            return Err(invalid("duplicate MCP HTTP header"));
                        }
                    }
                    Ok(ClientMcp::Http {
                        budget: budget(server.meta)?,
                        id: server.name,
                        url: server.url,
                        headers,
                    })
                }
                _ => Err(invalid("unsupported MCP transport")),
            })
            .collect()
    }

    async fn create(&self, req: s::NewSessionRequest) -> Result<s::NewSessionResponse> {
        if !req.additional_directories.is_empty() || req.system_prompt.is_some() {
            return Err(invalid(
                "additional roots and system prompts are unsupported",
            ));
        }
        if !req.cwd.is_absolute() || !req.cwd.is_dir() {
            return Err(invalid("cwd must be an absolute directory"));
        }
        let cwd_path = req
            .cwd
            .canonicalize()
            .map_err(|_| invalid("inaccessible cwd"))?;
        if self.trust_workspace_config || self.trust_workspace_agents {
            tars_app::workspace_profile::pre_trust_workspace_artifacts(
                &self.store,
                &cwd_path,
                self.trust_workspace_config,
                self.trust_workspace_agents,
            )
            .map_err(|err| invalid(&err.to_string()))?;
        }
        let ws_agent_dirs = self
            .config
            .config
            .prelude_agent_dirs()
            .map_or(&[][..], |dirs| dirs);
        let include_ws_agents = self
            .config
            .config
            .prelude_include_workspace_agents()
            .unwrap_or(true);
        let ws_resolution = tars_app::workspace_profile::resolve_workspace_profile(
            &tars_app::workspace_profile::WorkspaceProfileInput {
                workspace_root: Some(&cwd_path),
                store_dir: Some(&self.store),
                config_dir: self.config.config.config_dir(),
                agent_dirs: ws_agent_dirs,
                config_disabled: self.config.no_config(),
                explicit_cli_profile: self.flags.contains_key("--profile"),
                explicit_cli_system: false,
                include_workspace_agents: include_ws_agents,
            },
        );
        if ws_resolution.config_trust
            == Some(tars_app::workspace_profile::ArtifactTrustState::Trusted)
            && let Some(profile_name) = ws_resolution
                .workspace_config
                .as_ref()
                .and_then(|c| c.default_profile.as_deref())
            && ws_resolution.active_agent_profile.is_none()
            && !ws_resolution
                .diagnostics
                .iter()
                .any(|d| d.contains("both workspace_config and workspace_agents must be trusted"))
        {
            let msg = format!(
                "workspace default_profile '{profile_name}' not found in built-in, user, or trusted workspace Agent Profiles"
            );
            eprintln!("TARS: {msg}");
            return Err(invalid(&msg));
        }
        for diag in &ws_resolution.diagnostics {
            eprintln!("TARS: {diag}");
        }
        let cwd = cwd_path.into_os_string();
        let mut values: configuration::Values = self.flags.iter().map(|(k, v)| (*k, v)).collect();
        values.insert("--workspace", &cwd);
        // Only fall back to platform default tools when neither --tools nor an active
        // trusted workspace Agent Profile explicitly specified a tools list.
        if !values.contains_key("--tools")
            && ws_resolution
                .active_agent_profile
                .as_ref()
                .and_then(|p| p.tools.as_ref())
                .is_none()
        {
            values.insert("--tools", &self.default_tools);
        }
        let definition = self
            .config
            .build_definition(&values, Default::default(), None, None, true)
            .map_err(|e| {
                let msg = e.message().to_owned();
                eprintln!("TARS: {msg}");
                if msg.to_ascii_lowercase().contains("profile") {
                    invalid(&msg)
                } else {
                    invalid("check TARS profile and tool settings")
                }
            })?;
        let clients = self.clients(req.mcp_servers)?;
        ClientMcp::preflight(&clients, &definition.mcp_servers, &[]).map_err(invalid)?;
        let prepared = PreparedCreate::prepare_persistent(definition, None)
            .map_err(|_| failed("session preparation failed"))?
            .with_client_mcp(clients.clone());
        let id = prepared.conversation_id().clone();
        let managed = match self.host()?.create(prepared).await {
            Ok(session) => session,
            Err(_) => {
                if let Some(state) = self.host()?.lookup(&id) {
                    let _ = self
                        .host()?
                        .close(&state.target, ClosePolicy::DiscardLocal)
                        .await;
                }
                return Err(failed("session creation failed"));
            }
        };
        let sid = s::SessionId::new(id.as_str());
        let settings = Settings::new(&self.config, &managed);
        let options = settings.options(&managed, "ask");
        self.sessions.lock().unwrap().insert(
            sid.clone(),
            Arc::new(Session::new(managed, settings, clients)),
        );
        Ok(s::NewSessionResponse::new(sid)
            .modes(history::modes("ask"))
            .config_options(options))
    }

    fn reserve(&self, id: &s::SessionId) -> Result<(Arc<Session>, CancellationToken)> {
        let session = self.session(id)?;
        let token = self.shutdown.child_token();
        {
            let mut active = session.active.lock().unwrap();
            if session.closing.is_cancelled() {
                return Err(s::Error::session_not_found(id.clone()).into());
            }
            if active.is_some() {
                return Err(invalid("session busy"));
            }
            *active = Some(token.clone());
        }
        Ok((session, token))
    }

    async fn close(&self) -> Result<()> {
        self.shutdown.cancel();
        self.tasks.close();
        self.tasks.wait().await;
        let sessions = std::mem::take(&mut *self.sessions.lock().unwrap());
        let mut result = Ok(());
        for session in sessions.into_values() {
            if session.managed.wait_saved().await.is_err()
                && session.managed.retry_save().await.is_err()
            {
                result = Err(failed("session save failed"));
            }
            if self
                .host()?
                .close(&session.managed.target(), ClosePolicy::Save)
                .await
                .is_err()
            {
                result = Err(failed("session close failed"));
            }
        }
        result
    }
}

async fn serve(server: Arc<Server>) -> Result<()> {
    let init = server.clone();
    let runtime = server.clone();
    let workspace_trust = server.clone();
    let agent_cancel = server.clone();
    let new = server.clone();
    let prompt = server.clone();
    let cancel = server.clone();
    let mode = server.clone();
    let config = server.clone();
    let load = server.clone();
    let resume = server.clone();
    let list = server.clone();
    let title = server.clone();
    let close = server.clone();
    let delete = server.clone();
    let driver = Agent
        .v1()
        .name("tars")
        .on_receive_request(
            async move |req: s::InitializeRequest, r, _| {
                if let Err(error) = init.initialize(req.client_capabilities) {
                    return r.respond_with_error(error);
                }
                r.respond(
                    s::InitializeResponse::new(agent_client_protocol::schema::ProtocolVersion::V1)
                        .agent_info(s::Implementation::new("tars", env!("CARGO_PKG_VERSION")))
                        .agent_capabilities(
                            s::AgentCapabilities::new()
                                .meta(
                                    init.host
                                        .get()
                                        .and_then(|(_, caps)| runtime::metadata(*caps)),
                                )
                                .load_session(true)
                                .mcp_capabilities(
                                    s::McpCapabilities::new().http(init.allow_client_http_mcp),
                                )
                                .session_capabilities(
                                    s::SessionCapabilities::new()
                                        .list(s::SessionListCapabilities::new())
                                        .close(s::SessionCloseCapabilities::new())
                                        .delete(s::SessionDeleteCapabilities::new())
                                        .resume(s::SessionResumeCapabilities::new())
                                        .title(s::SessionTitleCapabilities::new()),
                                )
                                .prompt_capabilities(
                                    s::PromptCapabilities::new()
                                        .image(true)
                                        .embedded_context(true),
                                ),
                        ),
                )
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |req: runtime::Request, r, _| {
                let Some((_, caps)) = runtime.host.get() else {
                    return r.respond_with_error(Error::invalid_request());
                };
                if !caps.runtime {
                    return r.respond_with_error(Error::method_not_found());
                }
                let trust_store = caps.workspace_trust.then(|| runtime.store.clone());
                let (session, _) = match runtime.reserve(&req.0) {
                    Ok(v) => v,
                    Err(e) => return r.respond_with_error(e),
                };
                runtime.tasks.spawn(async move {
                    let value = runtime::snapshot(&req.0, &session.managed, trust_store.as_deref());
                    session.release(|| r.respond(value));
                });
                Ok(())
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |req: workspace::TrustRequest, r, _| {
                if !workspace_trust
                    .host
                    .get()
                    .is_some_and(|(_, caps)| caps.workspace_trust)
                {
                    return r.respond_with_error(Error::method_not_found());
                }
                let (session, _) = match workspace_trust.reserve(&req.session_id) {
                    Ok(v) => v,
                    Err(e) => return r.respond_with_error(e),
                };
                let store_dir = workspace_trust.store.clone();
                workspace_trust.tasks.spawn(async move {
                    let result = workspace::confirm(&store_dir, &session.managed, &req);
                    session.release(|| r.respond_with_result(result));
                });
                Ok(())
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |req: agents::CancelRequest, r, _| {
                if !agent_cancel.host.get().is_some_and(|(_, caps)| caps.agents) {
                    return r.respond_with_error(Error::method_not_found());
                }
                let session = match agent_cancel.session(&req.session_id) {
                    Ok(v) => v,
                    Err(e) => return r.respond_with_error(e),
                };
                if session.closing.is_cancelled() {
                    return r
                        .respond_with_error(s::Error::session_not_found(req.session_id).into());
                }
                agent_cancel.tasks.spawn(async move {
                    let result = session
                        .managed
                        .cancel_agent_operation(&req.operation_id)
                        .await
                        .map(|cancelled| serde_json::json!({ "cancelled": cancelled }))
                        .map_err(|err| match err {
                            tars_app::application::ApplicationError::UnknownOperation(_) => {
                                invalid("unknown child operation")
                            }
                            _ => failed("failed to cancel child operation"),
                        });
                    let _ = r.respond_with_result(result);
                });
                Ok(())
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |req: s::NewSessionRequest, r, cx| {
                if new.host.get().is_none() {
                    return r.respond_with_error(Error::invalid_request());
                }
                let state = new.clone();
                new.tasks.spawn(async move {
                    let result = state.create(req).await;
                    let id = result.as_ref().ok().map(|r| r.session_id.clone());
                    if r.respond_with_result(result).is_ok()
                        && let Some(id) = id
                    {
                        state.ready(id, cx).await;
                    }
                });
                Ok(())
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |req: s::PromptRequest, r, cx| {
                let (session, token) = match prompt.reserve(&req.session_id) {
                    Ok(v) => v,
                    Err(e) => return r.respond_with_error(e),
                };
                let state = prompt.clone();
                prompt.tasks.spawn(async move {
                    let id = req.session_id.clone();
                    let run = turn::run(&state, &session, req, cx.clone(), token);
                    let result = if state.host.get().is_some_and(|(_, caps)| caps.activity) {
                        runtime::report(&id, &session.managed, cx, run).await
                    } else {
                        run.await
                    };
                    session.release(|| r.respond_with_result(result));
                });
                Ok(())
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_notification(
            async move |req: s::CancelNotification, _| {
                if let Ok(session) = cancel.session(&req.session_id)
                    && let Some(token) = session.active.lock().unwrap().as_ref()
                {
                    token.cancel();
                }
                Ok(())
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .on_receive_request(
            async move |req: s::SetSessionModeRequest, r, cx| {
                mode.configure(req.session_id, "mode", &req.mode_id.0, cx, move |result| {
                    r.respond_with_result(result.map(|_| s::SetSessionModeResponse::new()))
                })
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |req: s::SetSessionConfigOptionRequest, r, cx| match req.value {
                s::SessionConfigOptionValue::ValueId { value } => config.configure(
                    req.session_id,
                    &req.config_id.0,
                    &value.0,
                    cx,
                    move |result| {
                        r.respond_with_result(result.map(s::SetSessionConfigOptionResponse::new))
                    },
                ),
                _ => r.respond_with_error(invalid("invalid configuration option")),
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |req: s::CloseSessionRequest, r, _| {
                if close.host.get().is_none() {
                    return r.respond_with_error(Error::invalid_request());
                }
                let Ok(session) = close.session(&req.session_id) else {
                    return r.respond(s::CloseSessionResponse::new());
                };
                session.begin_close();
                let state = close.clone();
                close.tasks.spawn(async move {
                    let _ =
                        r.respond_with_result(state.close_session(req.session_id, session).await);
                });
                Ok(())
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |req: s::DeleteSessionRequest, r, _| {
                if delete.host.get().is_none() {
                    return r.respond_with_error(Error::invalid_request());
                }
                let state = delete.clone();
                delete.tasks.spawn(async move {
                    let _ = r.respond_with_result(state.delete_session(req.session_id).await);
                });
                Ok(())
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |req: s::ListSessionsRequest, r, _| {
                if list.host.get().is_none() {
                    return r.respond_with_error(Error::invalid_request());
                }

                let state = list.clone();
                list.tasks.spawn(async move {
                    let _ = r.respond_with_result(state.list(req).await);
                });
                Ok(())
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |req: s::SetSessionTitleRequest, r, _| {
                if title.host.get().is_none() {
                    return r.respond_with_error(Error::invalid_request());
                }

                let state = title.clone();
                title.tasks.spawn(async move {
                    let _ = r.respond_with_result(state.rename(req).await);
                });
                Ok(())
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |req: s::LoadSessionRequest, r, cx| {
                if load.host.get().is_none() {
                    return r.respond_with_error(Error::invalid_request());
                }
                if !req.additional_directories.is_empty() || req.system_prompt.is_some() {
                    return r.respond_with_error(invalid(
                        "additional roots and system prompts are unsupported",
                    ));
                }
                let state = load.clone();
                load.tasks.spawn(async move {
                    let id = req.session_id.clone();
                    let result = state
                        .restore(req.session_id, req.cwd, req.mcp_servers, Some(cx.clone()))
                        .await
                        .map(|(mode, options)| {
                            s::LoadSessionResponse::new()
                                .modes(history::modes(mode))
                                .config_options(options)
                        });
                    let ready = result.is_ok();
                    if r.respond_with_result(result).is_ok() && ready {
                        state.ready(id, cx).await;
                    }
                });
                Ok(())
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |req: s::ResumeSessionRequest, r, cx| {
                if resume.host.get().is_none() {
                    return r.respond_with_error(Error::invalid_request());
                }
                if !req.additional_directories.is_empty() || req.system_prompt.is_some() {
                    return r.respond_with_error(invalid(
                        "additional roots and system prompts are unsupported",
                    ));
                }
                let state = resume.clone();
                resume.tasks.spawn(async move {
                    let id = req.session_id.clone();
                    let result = state
                        .restore(req.session_id, req.cwd, req.mcp_servers, None)
                        .await
                        .map(|(mode, options)| {
                            s::ResumeSessionResponse::new()
                                .modes(history::modes(mode))
                                .config_options(options)
                        });
                    let ready = result.is_ok();
                    if r.respond_with_result(result).is_ok() && ready {
                        state.ready(id, cx).await;
                    }
                });
                Ok(())
            },
            agent_client_protocol::on_receive_request!(),
        )
        .connect_to(Stdio::new());
    let result = tokio::select! {
        res = driver => res,
        _ = tokio::signal::ctrl_c() => Ok(()),
    };
    tokio::time::timeout(Duration::from_secs(15), server.close())
        .await
        .map_err(|_| failed("shutdown timeout"))??;
    result
}

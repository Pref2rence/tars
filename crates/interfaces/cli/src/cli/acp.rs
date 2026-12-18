//! Local ACP agent. Only the protocol transport owns stdin and stdout.
mod elicitation;
mod history;
mod tools;
mod turn;

use super::configuration::{self, CliError, ResolvedCliConfig};
use agent_client_protocol::{
    Agent, Client, Error, Result, Stdio,
    v1::{ConnectionTo, schema as s},
};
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
use tars_extensions::mcp::ClientStdio;
use tars_governance::PermissionMode;
use tokio_util::{sync::CancellationToken, task::TaskTracker};

type Connection = ConnectionTo<Client>;

const HELP: &str = "Serve an ACP v1 editor over stdio (preview)

Usage: tars acp [--config FILE | --no-config] [--profile NAME] [--store DIR] [--tools LIST]
  --no-config requires --store. Model options: --provider, --model, --endpoint,
  --credential, --api-key-env, --max-output-tokens, --max-model-attempts, --timeout-secs.
  New sessions use the editor's absolute cwd, platform tools and ask permissions.
  Editors can list workspace sessions in the store and reopen saved settings.
  --allow-client-mcp trusts the editor to launch arbitrary local stdio servers
  outside the sandbox for this process. Disabled by default.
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
    host: OnceLock<SessionHost>,
    allow_client_mcp: bool,
    sessions: Mutex<HashMap<s::SessionId, Arc<Session>>>,
    tasks: TaskTracker,
    shutdown: CancellationToken,
}

struct Session {
    managed: ManagedSession,
    clients: Vec<ClientStdio>,
    active: Mutex<Option<CancellationToken>>,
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
        let mut disabled = false;
        while let Some(arg) = args.next() {
            let key = arg.to_str().ok_or("option must be UTF-8")?;
            match key {
                "--allow-client-mcp" if !allow_client_mcp => allow_client_mcp = true,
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
        flags.entry("--tools").or_insert_with(|| {
            tars_config::default_tools_for_current_platform()
                .into_iter()
                .map(|t| t.name())
                .collect::<Vec<_>>()
                .join(",")
                .into()
        });
        flags.insert("--permission-mode", "ask".into());
        Ok(Self {
            store,
            host: OnceLock::new(),
            config,
            flags,
            allow_client_mcp,
            sessions: Mutex::default(),
            tasks: TaskTracker::new(),
            shutdown: CancellationToken::new(),
        })
    }

    fn initialize(&self, capabilities: s::ClientCapabilities) -> Result<()> {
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
                model_profiles: config.model_profiles.clone(),
                credentials_path: config.credentials_path.clone(),
                user_rules_path: config.user_rules_path.clone(),
                ..Default::default()
            },
        )
        .map_err(|_| failed("invalid session host configuration"))?
        .with_external_tools(config.external_tools());
        self.host.set(host).map_err(|_| Error::invalid_request())
    }

    fn host(&self) -> Result<&SessionHost> {
        self.host.get().ok_or_else(Error::invalid_request)
    }

    fn session(&self, id: &s::SessionId) -> Result<Arc<Session>> {
        self.sessions
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .ok_or_else(|| s::Error::session_not_found(id.clone()).into())
    }

    fn clients(&self, servers: Vec<s::McpServer>) -> Result<Vec<ClientStdio>> {
        if !servers.is_empty() && !self.allow_client_mcp {
            return Err(invalid("client MCP launch requires --allow-client-mcp"));
        }
        servers.into_iter().map(client_stdio).collect()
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
        let cwd = req
            .cwd
            .canonicalize()
            .map_err(|_| invalid("inaccessible cwd"))?
            .into_os_string();
        let mut values: configuration::Values = self.flags.iter().map(|(k, v)| (*k, v)).collect();
        values.insert("--workspace", &cwd);
        let definition = self
            .config
            .build_definition(&values, Default::default(), None, None, true)
            .map_err(|e| {
                eprintln!("TARS: {}", e.message());
                invalid("check TARS profile and tool settings")
            })?;
        let clients = self.clients(req.mcp_servers)?;
        ClientStdio::preflight(&clients, &definition.mcp_servers, &[]).map_err(invalid)?;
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
        self.sessions.lock().unwrap().insert(
            sid.clone(),
            Arc::new(Session {
                managed,
                clients,
                active: Mutex::default(),
                last_work: Mutex::default(),
            }),
        );
        Ok(s::NewSessionResponse::new(sid)
            .modes(history::modes("ask"))
            .config_options(options("ask")))
    }

    fn reserve(&self, id: &s::SessionId) -> Result<(Arc<Session>, CancellationToken)> {
        let session = self.session(id)?;
        let token = self.shutdown.child_token();
        {
            let mut active = session.active.lock().unwrap();
            if active.is_some() {
                return Err(invalid("session busy"));
            }
            *active = Some(token.clone());
        }
        Ok((session, token))
    }

    fn mode(
        &self,
        id: s::SessionId,
        value: &str,
        cx: Connection,
        respond: impl FnOnce(Result<Vec<s::SessionConfigOption>>) -> Result<()> + Send + 'static,
    ) -> Result<()> {
        let Ok(mode) = value.parse::<PermissionMode>() else {
            return respond(Err(invalid("invalid permission mode")));
        };
        if value != mode.as_str() {
            return respond(Err(invalid("invalid permission mode")));
        }
        let (session, _) = match self.reserve(&id) {
            Ok(v) => v,
            Err(e) => return respond(Err(e)),
        };
        self.tasks.spawn(async move {
            let result = Self::change_mode(&session, id, mode, cx).await;
            let mut active = session.active.lock().unwrap();
            *active = None;
            let _ = respond(result);
        });
        Ok(())
    }

    async fn change_mode(
        session: &Session,
        id: s::SessionId,
        mode: PermissionMode,
        cx: Connection,
    ) -> Result<Vec<s::SessionConfigOption>> {
        session
            .managed
            .set_permission_mode(mode)
            .map_err(|_| failed("cannot change mode"))?;
        session
            .managed
            .wait_saved()
            .await
            .map_err(|_| failed("mode save failed"))?;
        let options = options(mode.as_str());
        cx.send_notification(s::SessionNotification::new(
            id.clone(),
            s::SessionUpdate::CurrentModeUpdate(s::CurrentModeUpdate::new(mode.as_str())),
        ))?;
        cx.send_notification(s::SessionNotification::new(
            id,
            s::SessionUpdate::ConfigOptionUpdate(s::ConfigOptionUpdate::new(options.clone())),
        ))?;
        Ok(options)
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

fn client_stdio(server: s::McpServer) -> Result<ClientStdio> {
    let s::McpServer::Stdio(server) = server else {
        return Err(invalid("only stdio MCP servers are supported"));
    };
    let mut env = std::collections::BTreeMap::new();
    for var in server.env {
        if env.insert(var.name, var.value).is_some() {
            return Err(invalid("duplicate MCP environment variable"));
        }
    }
    Ok(ClientStdio {
        id: server.name,
        command: server.command,
        args: server.args,
        env,
    })
}

const MODES: [(&str, &str); 4] = [
    ("read-only", "Read only"),
    ("ask", "Ask"),
    ("workspace-access", "Workspace access"),
    ("full-access", "Full access (no approvals)"),
];
fn options(current: &'static str) -> Vec<s::SessionConfigOption> {
    let choices = MODES
        .iter()
        .map(|&(id, label)| s::SessionConfigSelectOption::new(id, label))
        .collect::<Vec<_>>();
    vec![
        s::SessionConfigOption::new(
            "mode",
            "Permissions",
            s::SessionConfigKind::Select(s::SessionConfigSelect::new(current, choices)),
        )
        .category(s::SessionConfigOptionCategory::Mode),
    ]
}

async fn serve(server: Arc<Server>) -> Result<()> {
    let init = server.clone();
    let new = server.clone();
    let prompt = server.clone();
    let cancel = server.clone();
    let mode = server.clone();
    let config = server.clone();
    let load = server.clone();
    let resume = server.clone();
    let list = server.clone();
    let title = server.clone();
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
                                .load_session(true)
                                .session_capabilities(
                                    s::SessionCapabilities::new()
                                        .list(s::SessionListCapabilities::new())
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
            async move |req: s::NewSessionRequest, r, _| {
                if new.host.get().is_none() {
                    return r.respond_with_error(Error::invalid_request());
                }
                let state = new.clone();
                new.tasks.spawn(async move {
                    let _ = r.respond_with_result(state.create(req).await);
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
                prompt.tasks.spawn(async move {
                    let result = turn::run(&session, req, cx, token).await;
                    let mut active = session.active.lock().unwrap();
                    *active = None;
                    let _ = r.respond_with_result(result);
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
                mode.mode(req.session_id, &req.mode_id.0, cx, move |result| {
                    r.respond_with_result(result.map(|_| s::SetSessionModeResponse::new()))
                })
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |req: s::SetSessionConfigOptionRequest, r, cx| match req.value {
                s::SessionConfigOptionValue::ValueId { value } if &*req.config_id.0 == "mode" => {
                    config.mode(req.session_id, &value.0, cx, move |result| {
                        r.respond_with_result(result.map(s::SetSessionConfigOptionResponse::new))
                    })
                }
                _ => r.respond_with_error(invalid("invalid configuration option")),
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
                    let _ = r.respond_with_result(
                        state
                            .restore(req.session_id, req.cwd, req.mcp_servers, Some(cx))
                            .await
                            .map(|mode| {
                                s::LoadSessionResponse::new()
                                    .modes(history::modes(mode))
                                    .config_options(options(mode))
                            }),
                    );
                });
                Ok(())
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |req: s::ResumeSessionRequest, r, _| {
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
                    let _ = r.respond_with_result(
                        state
                            .restore(req.session_id, req.cwd, req.mcp_servers, None)
                            .await
                            .map(|mode| {
                                s::ResumeSessionResponse::new()
                                    .modes(history::modes(mode))
                                    .config_options(options(mode))
                            }),
                    );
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

//! Stdio and HTTP MCP server transport connection and template redaction helpers.

use super::permissions::McpPermissionTable;
use super::source::McpServerSource;
use super::status::{McpServerStatus, bounded_reason};
use super::stderr::StderrCapture;
use causa::extension::McpToolSource;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tars_kernel::definition::{
    McpServerConfig, expand_template_recording, redact_substitutions, valid_http_endpoint,
};

/// Bounded wait for the stderr reader to reach end of file after a failure.
const STDERR_WAIT: Duration = Duration::from_secs(1);

/// Test a single MCP server configuration with an isolated one-shot connection,
/// discovering its tools and cleanly shutting down before returning.
pub async fn test_mcp_server_connection(
    config: &McpServerConfig,
    workspace_root: Option<&Path>,
) -> Result<McpServerStatus, String> {
    config
        .validate()
        .map_err(|_| "invalid MCP server configuration".to_owned())?;
    let permission_table = Arc::new(McpPermissionTable::new());
    let source = connect_server(config, workspace_root, &permission_table).await?;
    let status = source.status();
    source.shutdown().await;
    Ok(status)
}

pub(crate) async fn connect_server(
    config: &McpServerConfig,
    workspace_root: Option<&Path>,
    permission_table: &Arc<McpPermissionTable>,
) -> Result<McpServerSource, String> {
    let startup = Duration::from_secs(config.startup_timeout_sec);
    let mut capture = None;
    let mut substitutions = Vec::new();
    let attempt = if let Some(program) = config.command.as_deref() {
        match std::io::pipe() {
            Ok((reader, writer)) => {
                let sink = StderrCapture::start(reader);
                capture = Some(sink.clone());
                match stdio_command(program, config, workspace_root, &mut substitutions) {
                    Ok(command) => {
                        match tokio::time::timeout(
                            startup,
                            connect_stdio(
                                config,
                                command,
                                writer,
                                sink,
                                substitutions.clone(),
                                false,
                                permission_table.clone(),
                            ),
                        )
                        .await
                        {
                            Ok(result) => result,
                            Err(_) => Err(format!(
                                "startup timed out after {}s",
                                config.startup_timeout_sec
                            )),
                        }
                    }
                    Err(reason) => Err(reason),
                }
            }
            Err(error) => Err(format!("could not create a stderr pipe: {error}")),
        }
    } else {
        match tokio::time::timeout(
            startup,
            connect_http(config, &mut substitutions, permission_table.clone()),
        )
        .await
        {
            Ok(result) => result,
            Err(_) => Err(format!(
                "startup timed out after {}s",
                config.startup_timeout_sec
            )),
        }
    };
    match attempt {
        Ok(source) => Ok(source),
        Err(reason) => {
            let stderr = match &capture {
                Some(capture) => capture.text(STDERR_WAIT).await,
                None => None,
            };
            Err(failure_reason(&reason, stderr.as_deref(), &substitutions))
        }
    }
}

pub(super) async fn connect_client(
    client: &super::ClientMcp,
    config: &McpServerConfig,
    workspace_root: Option<&Path>,
    permission_table: Arc<McpPermissionTable>,
) -> Result<McpServerSource, String> {
    let connect = async {
        let mut secrets = Vec::new();
        let mut protect = |value: &str| secrets.push(("[redacted]".to_owned(), value.to_owned()));
        match client {
            super::ClientMcp::Stdio {
                command: program,
                args,
                env,
                ..
            } => {
                // The policy contains no arguments or environment templates.
                let mut command = stdio_command(program, config, workspace_root, &mut Vec::new())?;
                command.args(args).envs(env);
                let (reader, writer) =
                    std::io::pipe().map_err(|_| "cannot capture client MCP stderr")?;
                for value in env.values() {
                    protect(value);
                }
                connect_stdio(
                    config,
                    command,
                    writer,
                    StderrCapture::start(reader),
                    secrets,
                    true,
                    permission_table,
                )
                .await
            }
            super::ClientMcp::Http {
                url,
                headers,
                images,
                ..
            } => {
                for (name, value) in headers {
                    protect(value);
                    if name == "authorization"
                        && let Some((_, token)) = value.split_once(' ')
                    {
                        protect(token.trim());
                    }
                }
                open_http(config, url, headers, secrets, true, permission_table)
                    .await
                    .map(|mut source| {
                        source.client_images = *images;
                        source
                    })
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(config.startup_timeout_sec), connect)
        .await
        .map_err(|_| "client MCP startup timed out")?
        .map_err(|_| "client MCP startup failed".to_owned())
}

async fn connect_stdio(
    config: &McpServerConfig,
    command: tokio::process::Command,
    writer: std::io::PipeWriter,
    stderr: Arc<StderrCapture>,
    substitutions: Vec<(String, String)>,
    client: bool,
    permission_table: Arc<McpPermissionTable>,
) -> Result<McpServerSource, String> {
    let inner = McpToolSource::connect_stdio_with_stderr(&config.id, command, writer)
        .await
        .map_err(|error| error.to_string())?;
    let source = McpServerSource::new(
        config.clone(),
        inner,
        Some(stderr),
        substitutions,
        client,
        permission_table,
    );
    if let Err(err) = source.refresh().await {
        source.shutdown().await;
        return Err(err);
    }
    Ok(source)
}

async fn connect_http(
    config: &McpServerConfig,
    substitutions: &mut Vec<(String, String)>,
    permission_table: Arc<McpPermissionTable>,
) -> Result<McpServerSource, String> {
    let url_template = config
        .url
        .as_deref()
        .ok_or_else(|| "missing server URL".to_owned())?;
    let mut url_substitutions = Vec::new();
    let url = expand_template_recording(url_template, &mut url_substitutions)?;
    // Connection errors quote the URL after percent-encoding and host
    // normalization, so a value changed that way would escape redaction.
    if url_substitutions
        .iter()
        .any(|(_, value)| !value.bytes().all(url_safe_byte))
    {
        return Err(
            "a variable in the URL expands to characters that are not allowed there".to_string(),
        );
    }
    substitutions.extend(url_substitutions);
    if !valid_http_endpoint(&url) {
        return Err("expanded URL is not a valid HTTP endpoint".to_string());
    }
    let mut headers = Vec::new();
    for (name, val_template) in &config.headers {
        let val = expand_template_recording(val_template, substitutions)?;
        headers.push((name.as_str(), val));
    }
    open_http(
        config,
        &url,
        headers,
        substitutions.clone(),
        false,
        permission_table,
    )
    .await
}

async fn open_http(
    config: &McpServerConfig,
    url: &str,
    headers: impl IntoIterator<Item = (impl AsRef<str>, impl AsRef<str>)>,
    substitutions: Vec<(String, String)>,
    client: bool,
    permission_table: Arc<McpPermissionTable>,
) -> Result<McpServerSource, String> {
    let inner = McpToolSource::connect_http_with_headers(&config.id, url, headers)
        .await
        .map_err(|error| error.to_string())?;
    let source = McpServerSource::new(
        config.clone(),
        inner,
        None,
        substitutions,
        client,
        permission_table,
    );
    if let Err(err) = source.refresh().await {
        source.shutdown().await;
        return Err(err);
    }
    Ok(source)
}

/// Printable ASCII that the URL parser keeps as written in every component
/// a valid endpoint can have.
fn url_safe_byte(byte: u8) -> bool {
    byte.is_ascii_graphic()
        && !matches!(
            byte,
            b'"' | b'<' | b'>' | b'`' | b'{' | b'}' | b'\'' | b'\\'
        )
}

/// A child gets only the minimal inherited environment plus the configured
/// literals and expanded variable values. Everything else stays with TARS.
fn stdio_command(
    program: impl AsRef<std::ffi::OsStr>,
    config: &McpServerConfig,
    workspace_root: Option<&Path>,
    substitutions: &mut Vec<(String, String)>,
) -> Result<tokio::process::Command, String> {
    let mut command = tokio::process::Command::new(program);
    // Causa bounds its close at two seconds; rmcp may still drain in-flight
    // responses for up to two seconds, close stdin, then wait three seconds
    // before killing the child. `kill_on_drop` covers a runtime that ends
    // before that kill runs.
    command.kill_on_drop(true);
    let mut expanded_args = Vec::with_capacity(config.args.len());
    for arg in &config.args {
        expanded_args.push(expand_template_recording(arg, substitutions)?);
    }
    command.args(&expanded_args);
    command.env_clear();
    for name in base_stdio_env_vars() {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    for (name, value_template) in &config.env {
        let value = expand_template_recording(value_template, substitutions)?;
        command.env(name, value);
    }
    if let Some(root) = workspace_root {
        command.current_dir(root);
    }
    Ok(command)
}

/// Minimal inherited environment variables kept after `env_clear()` for stdio MCP servers.
///
/// On Windows, clearing the OS runtime variables breaks WinSock/DLL loading
/// (`SystemRoot`, `WINDIR`), `.cmd`/`.bat` shim resolution (`COMSPEC`, `PATHEXT`),
/// package caches (`USERPROFILE`, `APPDATA`, `LOCALAPPDATA`), and temp storage
/// (`TEMP`, `TMP`).
const fn base_stdio_env_vars() -> &'static [&'static str] {
    #[cfg(windows)]
    {
        &[
            "PATH",
            "HOME",
            "LANG",
            "SystemRoot",
            "WINDIR",
            "COMSPEC",
            "PATHEXT",
            "USERPROFILE",
            "APPDATA",
            "LOCALAPPDATA",
            "TEMP",
            "TMP",
        ]
    }
    #[cfg(not(windows))]
    {
        &["PATH", "HOME", "LANG"]
    }
}

fn failure_reason(base: &str, stderr: Option<&str>, substitutions: &[(String, String)]) -> String {
    let text = match stderr.map(str::trim).filter(|text| !text.is_empty()) {
        Some(stderr) => format!("{base}: {stderr}"),
        None => base.to_owned(),
    };
    let redacted = redact_substitutions(&text, substitutions);
    bounded_reason(&redacted)
}

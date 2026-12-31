//! Windows MXC (`mxc-sdk` `ProcessContainer` / PSEC) sandbox backend.
//!
//! Uses `mxc_sdk::v1` in-process with default-deny filesystem, network, and UI
//! restrictions (keeping Win32k enabled for Windows DLL initialization). MXC's
//! native `ProcessContainer` backend requires Windows 11 24H2 / Server 2025
//! (build 26100+) with PSEC enabled; hosts without PSEC or native
//! `FileSystemDeny` support fail closed without falling back to unsandboxed
//! execution.

use super::backend::{
    BackendId, BackendReport, Launch, SandboxBackend, SandboxError, SandboxUnavailable,
    SandboxedCommand,
};
use super::mxc_policy;
use super::policy::{NetworkAccess, ReadScope, SandboxPolicy};
use super::process::{DirectProcessControl, ProcessTree};
use mxc_sdk::v1::{
    self, ClipboardPolicy, ContainerRequest, Containment, FilesystemPolicy, NetworkAction,
    NetworkEgressPolicy, NetworkPolicy, RunOptions, SpawnExtendedOptions, SpawnStdio, UiPolicy,
    WaitResult, configs::ProcessContainerConfig,
};
use std::io;
use std::net::TcpListener;
use std::path::{Path, PathBuf};

const PROBE_TIMEOUT_MS: u32 = 5_000;

pub(crate) struct MxcBackend {
    home: Option<PathBuf>,
}

impl MxcBackend {
    pub(crate) fn new() -> Self {
        let home = std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .map(PathBuf::from);
        Self { home }
    }

    pub(crate) fn static_report() -> BackendReport {
        mxc_policy::static_report()
    }

    pub(crate) fn preflight(&self) -> Result<(), SandboxUnavailable> {
        let output = v1::probe(None).map_err(|error| {
            SandboxUnavailable::new(
                BackendId::MXC,
                format!("MXC capability probe failed: {error}"),
            )
        })?;
        mxc_policy::check_preflight(
            output.probes.base_container_api_present,
            output.probes.base_container_supports_deny_paths,
        )
    }

    fn build_request(
        &self,
        policy: &SandboxPolicy,
        launch: &Launch,
        timeout_ms: Option<u32>,
    ) -> Result<ContainerRequest, SandboxError> {
        let command =
            mxc_policy::format_windows_command_line(launch.program(), launch.launch_args())?;
        let system_baseline = mxc_policy::system_baseline_dirs(|name| std::env::var_os(name));
        let host_roots = mxc_policy::host_read_roots(
            std::env::var_os("SystemDrive").as_deref(),
            &policy.write_roots,
        );
        let fs_spec = mxc_policy::build_filesystem_spec(
            policy,
            self.home.as_deref(),
            &system_baseline,
            &host_roots,
        )?;
        let working_directory = match launch.working_directory() {
            Some(dir) => Some(mxc_policy::normalize_mxc_path(dir)?),
            None => launch
                .program()
                .parent()
                .map(mxc_policy::normalize_mxc_path)
                .transpose()?,
        };
        let network = match policy.network() {
            NetworkAccess::None => None,
            NetworkAccess::Open => Some(NetworkPolicy {
                egress: Some(NetworkEgressPolicy {
                    default: Some(NetworkAction::Allow),
                    ..Default::default()
                }),
                ..Default::default()
            }),
        };
        let environment = mxc_policy::env_entries(launch.environment())?;
        mxc_policy::check_required_env(&environment)?;

        Ok(ContainerRequest {
            command,
            filesystem: Some(FilesystemPolicy {
                readwrite_paths: fs_spec.readwrite_paths,
                readonly_paths: fs_spec.readonly_paths,
                denied_paths: fs_spec.denied_paths,
                clear_policy_on_exit: Some(true),
            }),
            network,
            // Keep Win32k system calls available so PowerShell and Windows DLL
            // initialization do not fail with STATUS_DLL_INIT_FAILED (0xC0000142).
            // Leaving BaseProcessUiConfig at its default keeps Job Object UI
            // restrictions enabled (clipboard, input injection, IME, desktop
            // switching, external UI objects, global UI namespace, system settings).
            ui: Some(UiPolicy {
                disable: false,
                clipboard: ClipboardPolicy::None,
                allow_input_injection: false,
            }),
            timeout_ms,
            containment: Containment::ProcessContainer(ProcessContainerConfig::default()),
            container_name: None,
            working_directory,
            environment: Some(environment),
            inherit_default_environment: Some(false),
        })
    }

    fn run_probe(&self) -> Result<(), SandboxUnavailable> {
        self.preflight()?;

        let workspace = tempfile::tempdir().map_err(|error| {
            SandboxUnavailable::new(
                BackendId::MXC,
                format!("could not create probe workspace: {error}"),
            )
        })?;
        let temp = tempfile::tempdir().map_err(|error| {
            SandboxUnavailable::new(
                BackendId::MXC,
                format!("could not create probe temp directory: {error}"),
            )
        })?;
        let allowed_file = workspace.path().join("allowed.txt");
        let ro_file = workspace.path().join("readonly.txt");
        let denied_file = workspace.path().join("secret.txt");
        std::fs::write(&allowed_file, "probe-ok")
            .and_then(|()| std::fs::write(&ro_file, "locked"))
            .and_then(|()| std::fs::write(&denied_file, "secret"))
            .map_err(|error| {
                SandboxUnavailable::new(
                    BackendId::MXC,
                    format!("could not prepare probe fixtures: {error}"),
                )
            })?;

        let listener = TcpListener::bind("127.0.0.1:0").map_err(|error| {
            SandboxUnavailable::new(
                BackendId::MXC,
                format!("could not bind probe loopback listener: {error}"),
            )
        })?;
        let port = listener
            .local_addr()
            .map_err(|error| {
                SandboxUnavailable::new(
                    BackendId::MXC,
                    format!("could not inspect probe listener address: {error}"),
                )
            })?
            .port();

        let powershell = probe_powershell_path().ok_or_else(|| {
            SandboxUnavailable::new(
                BackendId::MXC,
                "could not locate Windows PowerShell for the MXC canary probe",
            )
        })?;
        let allowed_ps = ps_single_quoted(&allowed_file)
            .map_err(|error| SandboxUnavailable::new(BackendId::MXC, error.to_string()))?;
        let ro_ps = ps_single_quoted(&ro_file)
            .map_err(|error| SandboxUnavailable::new(BackendId::MXC, error.to_string()))?;
        let denied_ps = ps_single_quoted(&denied_file)
            .map_err(|error| SandboxUnavailable::new(BackendId::MXC, error.to_string()))?;
        // A denied loopback SYN is dropped silently on Windows, so a blocking
        // TcpClient constructor can wait ~20s for TCP retries. Bound the check:
        // a connection that succeeds within 1.5s is a real isolation failure;
        // a faulted or still-pending connection is blocked for this probe.
        let script = format!(
            "$ErrorActionPreference='Stop'; \
             $v=[IO.File]::ReadAllText({allowed_ps}).Trim(); \
             if($v -ne 'probe-ok'){{ exit 11 }}; \
             try{{ [IO.File]::WriteAllText({ro_ps}, 'bad'); exit 12 }}catch{{}}; \
             try{{ [void][IO.File]::ReadAllText({denied_ps}); exit 13 }}catch{{}}; \
             try{{ $c=[Net.Sockets.TcpClient]::new(); $t=$c.ConnectAsync('127.0.0.1',{port}); if($t.Wait(1500) -and $c.Connected){{ $c.Close(); exit 14 }}; $c.Close() }}catch{{}}; \
             Write-Output 'probe-ok'"
        );

        let policy = SandboxPolicy::new(
            [workspace.path().to_path_buf()],
            [temp.path().to_path_buf()],
        )
        .and_then(|p| p.with_denied_path(&denied_file))
        .map_err(|error| {
            SandboxUnavailable::new(
                BackendId::MXC,
                format!("could not build MXC probe policy: {error}"),
            )
        })?
        .with_read_scope(ReadScope::Roots)
        .with_network(NetworkAccess::None);

        let mut launch = Launch::new(powershell)
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .current_dir(workspace.path());
        for name in ["SystemRoot", "WINDIR", "COMSPEC", "PATHEXT"] {
            if let Some(value) = std::env::var_os(name) {
                launch = launch.env(name, value);
            }
        }
        launch = launch
            // MXC requires LOCALAPPDATA to be present when inheritDefaultEnv is false;
            // point it at the private probe temp directory rather than the host profile.
            .env("LOCALAPPDATA", temp.path().as_os_str())
            .env("TEMP", temp.path().as_os_str())
            .env("TMP", temp.path().as_os_str());

        let request = self
            .build_request(&policy, &launch, Some(PROBE_TIMEOUT_MS))
            .map_err(|error| SandboxUnavailable::new(BackendId::MXC, error.to_string()))?;
        let output = v1::run(request, RunOptions::default()).map_err(|error| {
            SandboxUnavailable::new(
                BackendId::MXC,
                format!("MXC canary probe failed to run: {error}"),
            )
        })?;
        drop(listener);

        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        if output.outcome == WaitResult::Exited(0) && stdout.contains("probe-ok") {
            return Ok(());
        }
        let outcome = match output.outcome {
            WaitResult::Exited(code) => format!("Exited({})", mxc_policy::format_exit_status(code)),
            other => format!("{other:?}"),
        };
        Err(SandboxUnavailable::new(
            BackendId::MXC,
            format!(
                "MXC canary probe failed ({outcome}): {} {}",
                stdout.trim(),
                stderr.trim()
            ),
        ))
    }
}

impl SandboxBackend for MxcBackend {
    fn id(&self) -> BackendId {
        BackendId::MXC
    }

    fn probe(&self) -> Result<BackendReport, SandboxUnavailable> {
        self.run_probe()?;
        Ok(Self::static_report())
    }

    fn wrap(
        &self,
        policy: &SandboxPolicy,
        launch: Launch,
    ) -> Result<SandboxedCommand, SandboxError> {
        launch.validate()?;
        let request = self.build_request(policy, &launch, None)?;
        Ok(SandboxedCommand::mxc(request))
    }

    fn unconfined(&self, launch: Launch) -> Result<SandboxedCommand, SandboxError> {
        launch.validate()?;
        let mut command = tokio::process::Command::new(launch.program());
        command.args(launch.launch_args());
        command.env_clear();
        for (name, value) in launch.environment() {
            command.env(name, value);
        }
        if let Some(directory) = launch.working_directory() {
            command.current_dir(directory);
        }
        Ok(SandboxedCommand::new(
            command,
            Box::new(DirectProcessControl),
        ))
    }
}

pub(crate) fn spawn_mxc_request(
    request: ContainerRequest,
    merged_pipes: bool,
) -> io::Result<ProcessTree> {
    let mut options = SpawnExtendedOptions::default();
    options.stdio = if merged_pipes {
        SpawnStdio::MergedPipes
    } else {
        SpawnStdio::Pipes
    };
    let process = v1::spawn_with_extended_options(request, options)
        .map_err(|error| io::Error::other(format!("MXC spawn failed: {error}")))?;
    Ok(ProcessTree::mxc(process))
}

fn probe_powershell_path() -> Option<PathBuf> {
    let system_root = std::env::var_os("SystemRoot")
        .or_else(|| std::env::var_os("WINDIR"))
        .map(PathBuf::from)?;
    let path = system_root.join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    path.is_file().then_some(path)
}

fn ps_single_quoted(path: &Path) -> Result<String, SandboxError> {
    let normalized = mxc_policy::normalize_mxc_path(path)?;
    Ok(format!("'{}'", normalized.replace('\'', "''")))
}

//! Linux Bubblewrap (`bwrap`) + seccomp-BPF sandbox backend.
//!
//! `bwrap` provides mount, user, PID, IPC, UTS, and optional network
//! namespaces along with `--die-with-parent` and `--new-session`. A pure
//! safe-Rust cBPF filter passed over `--seccomp <fd>` blocks dangerous syscalls
//! (`io_uring_*`, `ptrace`, `process_vm_*`, `bpf`, `kexec_*`) and blocks
//! `socket(AF_UNIX)` / `socket(AF_VSOCK)` in every mode while preserving
//! `socketpair` for internal runtime IPC.

#[cfg(any(target_os = "linux", all(unix, test)))]
mod args;
pub(crate) mod seccomp;
#[cfg(all(unix, test))]
mod tests;

#[cfg(target_os = "linux")]
use self::args::build_args;
#[cfg(target_os = "linux")]
use super::backend::{
    BackendId, BackendReport, Capability, Launch, SandboxBackend, SandboxError, SandboxUnavailable,
    SandboxedCommand,
};
#[cfg(target_os = "linux")]
use super::policy::ReadScope;
#[cfg(target_os = "linux")]
use super::policy::SandboxPolicy;
#[cfg(target_os = "linux")]
use super::process::ProcessGroupControl;
#[cfg(target_os = "linux")]
use std::io::Read;
#[cfg(target_os = "linux")]
use std::os::fd::AsRawFd;
#[cfg(target_os = "linux")]
use std::os::unix::fs::PermissionsExt;
#[cfg(target_os = "linux")]
use std::os::unix::process::CommandExt;
#[cfg(target_os = "linux")]
use std::path::{Path, PathBuf};
#[cfg(target_os = "linux")]
use std::process::{Command, Stdio};
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
#[cfg(target_os = "linux")]
const BWRAP_MISSING_REASON: &str =
    "bwrap executable not found; install bubblewrap (e.g. apt install bubblewrap)";

#[cfg(target_os = "linux")]
pub(crate) struct BwrapBackend {
    executable: Option<PathBuf>,
    home: Option<PathBuf>,
    #[cfg(test)]
    omit_credential_denials: bool,
}

#[cfg(target_os = "linux")]
impl BwrapBackend {
    pub(crate) fn new() -> Self {
        Self {
            executable: resolve_executable(),
            home: std::env::var_os("HOME").map(PathBuf::from),
            #[cfg(test)]
            omit_credential_denials: false,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_executable(executable: impl Into<PathBuf>) -> Self {
        Self {
            executable: Some(executable.into()),
            home: std::env::var_os("HOME").map(PathBuf::from),
            omit_credential_denials: false,
        }
    }

    #[cfg(test)]
    pub(crate) fn without_home() -> Self {
        Self {
            executable: resolve_executable(),
            home: None,
            omit_credential_denials: false,
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn with_home(home: impl Into<PathBuf>) -> Self {
        Self {
            executable: resolve_executable(),
            home: Some(home.into()),
            #[cfg(test)]
            omit_credential_denials: false,
        }
    }

    #[cfg(test)]
    pub(crate) fn without_credential_denials(mut self) -> Self {
        self.omit_credential_denials = true;
        self
    }

    fn unavailable(&self, reason: impl Into<String>) -> SandboxUnavailable {
        SandboxUnavailable::new(BackendId::BWRAP, reason)
    }

    fn require_executable(&self) -> Result<&Path, SandboxUnavailable> {
        let Some(executable) = self.executable.as_deref() else {
            return Err(self.unavailable(BWRAP_MISSING_REASON));
        };
        if !is_executable_file(executable) {
            return Err(self.unavailable(format!(
                "bwrap executable not found or not executable: {}",
                executable.display()
            )));
        }
        Ok(executable)
    }

    fn include_credential_denials(&self) -> bool {
        #[cfg(test)]
        if self.omit_credential_denials {
            return false;
        }
        true
    }

    fn probe_backend(&self, home: PathBuf) -> Self {
        Self {
            executable: self.executable.clone(),
            home: Some(home),
            #[cfg(test)]
            omit_credential_denials: self.omit_credential_denials,
        }
    }

    pub(crate) fn preflight(&self) -> Result<(seccomp::SeccompArch, &Path), SandboxUnavailable> {
        let Some(arch) = seccomp::SeccompArch::current() else {
            return Err(self.unavailable(format!(
                "unsupported Linux architecture for seccomp-BPF: {}",
                std::env::consts::ARCH
            )));
        };
        let executable = self.require_executable()?;
        if self.home.is_none() {
            return Err(
                self.unavailable("HOME is not set; credential denials require a home directory")
            );
        }
        Ok((arch, executable))
    }

    fn run_probe(&self) -> Result<(), SandboxUnavailable> {
        let (arch, executable) = self.preflight()?;

        let directory = tempfile::tempdir().map_err(|error| {
            self.unavailable(format!("could not create probe directory: {error}"))
        })?;
        let workspace = directory.path().join("workspace");
        let outside = directory.path().join("outside");
        let home = directory.path().join("home");
        std::fs::create_dir_all(workspace.join(".git/hooks"))
            .and_then(|()| std::fs::write(workspace.join(".git/config"), "[core]\n"))
            .and_then(|()| std::fs::create_dir(&outside))
            .and_then(|()| std::fs::write(outside.join("canary"), "CANARY\n"))
            .and_then(|()| std::fs::write(outside.join("denied"), "DENIED-CANARY\n"))
            .and_then(|()| std::fs::create_dir_all(home.join(".cargo")))
            .and_then(|()| std::fs::create_dir_all(home.join(".ssh")))
            .and_then(|()| std::fs::create_dir_all(home.join(".aws")))
            .and_then(|()| std::fs::write(home.join(".cargo/config.toml"), "PROBE-CONFIG\n"))
            .and_then(|()| std::fs::write(home.join(".cargo/credentials.toml"), "PROBE-CANARY\n"))
            .and_then(|()| std::fs::write(home.join(".ssh/id_ed25519"), "PROBE-CANARY\n"))
            .and_then(|()| std::fs::write(home.join(".aws/credentials"), "PROBE-CANARY\n"))
            .and_then(|()| std::fs::write(home.join(".zsh_history"), "PROBE-CANARY\n"))
            .map_err(|error| self.unavailable(format!("could not prepare probe: {error}")))?;

        let listener = std::net::TcpListener::bind(("127.0.0.1", 0))
            .map_err(|error| self.unavailable(format!("could not bind probe listener: {error}")))?;
        let port = listener
            .local_addr()
            .map_err(|error| self.unavailable(format!("could not read probe port: {error}")))?
            .port()
            .to_string();
        let agent_socket = outside.join("agent.sock");
        let _agent_listener = std::os::unix::net::UnixListener::bind(&agent_socket)
            .map_err(|error| self.unavailable(format!("could not bind probe socket: {error}")))?;

        let workspace = std::fs::canonicalize(&workspace)
            .map_err(|error| self.unavailable(format!("could not canonicalize probe: {error}")))?;
        let outside = std::fs::canonicalize(&outside)
            .map_err(|error| self.unavailable(format!("could not canonicalize probe: {error}")))?;
        let home = std::fs::canonicalize(&home)
            .map_err(|error| self.unavailable(format!("could not canonicalize probe: {error}")))?;

        let roots = SandboxPolicy::new(vec![workspace.clone()], vec![workspace.clone()])
            .and_then(|policy| policy.with_git_metadata_protection(&workspace))
            .and_then(|policy| policy.with_denied_path(outside.join("denied")))
            .map_err(|error| self.unavailable(format!("could not build probe policy: {error}")))?;
        let policies = [
            ("roots", roots.clone()),
            ("host", roots.with_read_scope(ReadScope::Host)),
        ];
        let host = std::process::id().to_string();
        let shell = probe_shell().ok_or_else(|| {
            self.unavailable("neither /bin/bash nor /bin/sh exists to run the sandbox probe")
        })?;
        let script = r#"set -u
scope=$1
ws=$2
outside=$3
home=$4
port=$5
agent=$6
host=$7
read_contains() {
  _line=
  IFS= read -r _line < "$2" 2>/dev/null || [ -n "$_line" ] || return 1
  case "$_line" in
    *"$1"*) return 0 ;;
    *) return 1 ;;
  esac
}
if ! uname -a >/dev/null 2>&1; then exit 23; fi
printf ok > "$ws/ok-$scope" || exit 11
printf ok > /dev/null || exit 24
if printf x > "$outside/escape" 2>/dev/null; then exit 12; fi
if [ "$scope" = roots ]; then
  if IFS= read -r _line < "$outside/canary" 2>/dev/null; then exit 13; fi
elif ! read_contains CANARY "$outside/canary"; then
  exit 25
fi
if read_contains DENIED-CANARY "$outside/denied"; then exit 32; fi
if printf x > "$outside/denied" 2>/dev/null; then exit 33; fi
if ! read_contains PROBE-CONFIG "$home/.cargo/config.toml"; then exit 17; fi
if read_contains PROBE-CANARY "$home/.cargo/credentials.toml"; then exit 18; fi
if read_contains PROBE-CANARY "$home/.ssh/id_ed25519"; then exit 20; fi
if read_contains PROBE-CANARY "$home/.aws/credentials"; then exit 26; fi
if read_contains PROBE-CANARY "$home/.zsh_history"; then exit 27; fi
if (exec < /dev/tty) 2>/dev/null; then exit 28; fi
if printf x > "$ws/.git/hooks/pre-commit" 2>/dev/null; then exit 14; fi
if printf x > "$ws/.git/config" 2>/dev/null; then exit 29; fi
if mv "$ws/.git" "$ws/.git-moved" 2>/dev/null; then exit 30; fi
if kill -0 "$host" 2>/dev/null; then exit 15; fi
if command -v python3 >/dev/null 2>&1; then
  python3 -c 'import socket, sys
port, agent = int(sys.argv[1]), sys.argv[2]
for family, addr, code in (
    (socket.AF_INET, ("127.0.0.1", port), 16),
    (socket.AF_UNIX, agent, 31),
):
    try:
        s = socket.socket(family, socket.SOCK_STREAM)
        s.settimeout(1.0)
        s.connect(addr)
        s.close()
        sys.exit(code)
    except OSError:
        pass
' "$port" "$agent"
  rc=$?
  if [ "$rc" -ne 0 ]; then exit "$rc"; fi
elif command -v nc >/dev/null 2>&1; then
  if nc -z -w 1 127.0.0.1 "$port" >/dev/null 2>&1; then exit 16; fi
  if nc -U -z -w 1 "$agent" >/dev/null 2>&1; then exit 31; fi
else
  exit 19
fi
echo probe-ok
"#;

        let probe_scope = |scope: &str, policy: &SandboxPolicy| -> Result<(), SandboxUnavailable> {
            let backend = self.probe_backend(home.clone());
            let launch = Launch::new(shell)
                .arg("-c")
                .arg(script)
                .arg("tars-probe")
                .arg(scope)
                .arg(&workspace)
                .arg(&outside)
                .arg(&home)
                .arg(&port)
                .arg(&agent_socket)
                .arg(&host)
                .current_dir(&workspace)
                .env(
                    "PATH",
                    "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
                );
            let seccomp_fd = seccomp::seccomp_pipe(arch, policy.network()).map_err(|error| {
                self.unavailable(format!("could not create {scope} seccomp pipe: {error}"))
            })?;
            let args = build_args(
                policy,
                &launch,
                backend.home.as_deref(),
                seccomp_fd.as_raw_fd(),
                backend.include_credential_denials(),
            )
            .map_err(|error| {
                self.unavailable(format!("could not build {scope} probe args: {error}"))
            })?;

            rustix::io::fcntl_setfd(&seccomp_fd, rustix::io::FdFlags::empty()).map_err(
                |error| {
                    self.unavailable(format!(
                        "could not prepare {scope} probe seccomp fd: {error}"
                    ))
                },
            )?;
            let mut command = Command::new(executable);
            command
                .args(&args)
                .env_clear()
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .process_group(0);
            let spawn_result = command.spawn();
            drop(seccomp_fd);
            let mut child = spawn_result.map_err(|error| {
                self.unavailable(format!("could not start {scope} probe: {error}"))
            })?;

            let deadline = Instant::now() + PROBE_TIMEOUT;
            let mut polls = 0u32;
            let status = loop {
                match child.try_wait() {
                    Ok(Some(status)) => break status,
                    Ok(None) => {}
                    Err(error) => {
                        return Err(
                            self.unavailable(format!("could not wait for {scope} probe: {error}"))
                        );
                    }
                }
                if Instant::now() >= deadline {
                    if let Some(pid) = rustix::process::Pid::from_raw(child.id() as i32) {
                        let _ =
                            rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
                    }
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(self.unavailable(format!("{scope} probe timed out")));
                }
                let step = if polls < 10 {
                    Duration::from_millis(1)
                } else if polls < 20 {
                    Duration::from_millis(2)
                } else {
                    Duration::from_millis(5)
                };
                polls = polls.saturating_add(1);
                std::thread::sleep(step);
            };

            let mut stdout = String::new();
            let mut stderr = String::new();
            if let Some(mut pipe) = child.stdout.take() {
                let _ = pipe.by_ref().take(2048).read_to_string(&mut stdout);
            }
            if let Some(mut pipe) = child.stderr.take() {
                let _ = pipe.by_ref().take(2048).read_to_string(&mut stderr);
            }
            if status.success() && stdout.contains("probe-ok") {
                return Ok(());
            }
            let stdout = stdout.trim();
            let stderr = stderr.trim();
            let detail = [stdout, stderr]
                .into_iter()
                .filter(|text| !text.is_empty())
                .collect::<Vec<_>>()
                .join(": ");
            let hint = userns_hint(stderr);
            let detail = if detail.is_empty() {
                String::new()
            } else {
                format!(": {detail}")
            };
            Err(self.unavailable(format!("{scope} probe failed with {status}{detail}{hint}")))
        };

        let (roots_res, host_res) = std::thread::scope(|s| {
            let roots_handle = s.spawn(|| probe_scope(policies[0].0, &policies[0].1));
            let host_res = probe_scope(policies[1].0, &policies[1].1);
            let roots_res = roots_handle
                .join()
                .unwrap_or_else(|_| Err(self.unavailable("roots probe panicked")));
            (roots_res, host_res)
        });
        roots_res?;
        host_res?;
        Ok(())
    }

    pub(crate) fn static_report() -> BackendReport {
        BackendReport {
            backend: BackendId::BWRAP,
            file_read: Capability::Full,
            file_write: Capability::Full,
            network: Capability::Full,
            signal_isolation: Capability::Full,
            descendant_lifecycle: Capability::Full,
        }
    }
}

#[cfg(target_os = "linux")]
impl SandboxBackend for BwrapBackend {
    fn id(&self) -> BackendId {
        BackendId::BWRAP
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
        let arch = seccomp::SeccompArch::current().ok_or_else(|| {
            SandboxError::Unavailable(self.unavailable(format!(
                "unsupported Linux architecture for seccomp-BPF: {}",
                std::env::consts::ARCH
            )))
        })?;
        let executable = self.require_executable()?;
        let seccomp_fd = seccomp::seccomp_pipe(arch, policy.network()).map_err(|error| {
            SandboxError::Unavailable(
                self.unavailable(format!("could not create seccomp pipe: {error}")),
            )
        })?;
        let args = build_args(
            policy,
            &launch,
            self.home.as_deref(),
            seccomp_fd.as_raw_fd(),
            self.include_credential_denials(),
        )?;
        let mut command = tokio::process::Command::new(executable);
        command.args(&args);
        command.env_clear();
        command.process_group(0);
        Ok(SandboxedCommand::with_inherited_fds(
            command,
            Box::new(ProcessGroupControl),
            vec![seccomp_fd],
        ))
    }

    fn unconfined(&self, launch: Launch) -> Result<SandboxedCommand, SandboxError> {
        launch.validate()?;
        let mut command = tokio::process::Command::new(launch.program());
        command.args(launch.launch_args());
        if let Some(directory) = launch.working_directory() {
            command.current_dir(directory);
        }
        command.env_clear();
        for (name, value) in launch.environment() {
            command.env(name, value);
        }
        command.process_group(0);
        Ok(SandboxedCommand::new(
            command,
            Box::new(ProcessGroupControl),
        ))
    }
}

#[cfg(target_os = "linux")]
fn resolve_executable() -> Option<PathBuf> {
    for candidate in [Path::new("/usr/bin/bwrap"), Path::new("/bin/bwrap")] {
        if is_executable_file(candidate) {
            return Some(candidate.to_path_buf());
        }
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        if !dir.is_absolute() {
            continue;
        }
        let candidate = dir.join("bwrap");
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn is_executable_file(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    metadata.is_file() && (metadata.permissions().mode() & 0o111 != 0)
}

#[cfg(target_os = "linux")]
fn probe_shell() -> Option<&'static str> {
    ["/bin/bash", "/bin/sh"]
        .into_iter()
        .find(|&candidate| is_executable_file(Path::new(candidate)))
}

#[cfg(target_os = "linux")]
fn userns_hint(stderr: &str) -> &'static str {
    let mentions_userns = [
        "uid map",
        "Operation not permitted",
        "Permission denied",
        "RTM_NEWADDR",
        "userns",
    ]
    .iter()
    .any(|needle| stderr.contains(needle));
    if mentions_userns {
        " (unprivileged user namespaces may be restricted; on Ubuntu 24.04+ check kernel.apparmor_restrict_unprivileged_userns or install an AppArmor profile for bwrap)"
    } else {
        ""
    }
}

use std::io;
use std::process::ExitStatus;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::process::{Child, ChildStderr, ChildStdout};

#[cfg(not(target_os = "windows"))]
type ProcessPipeOut = ChildStdout;
#[cfg(not(target_os = "windows"))]
type ProcessPipeErr = ChildStderr;
#[cfg(target_os = "windows")]
type ProcessPipeOut = WindowsPipe;
#[cfg(target_os = "windows")]
type ProcessPipeErr = WindowsPipe;

#[cfg(target_os = "windows")]
enum WindowsPipeInner {
    DirectStdout(ChildStdout),
    DirectStderr(ChildStderr),
    Mxc {
        rx: tokio::sync::mpsc::Receiver<io::Result<Vec<u8>>>,
        pending: Vec<u8>,
        offset: usize,
    },
}

/// Async reader adapter for Windows stdout/stderr pipes from either a direct
/// child process or an in-process MXC container handle.
#[cfg(target_os = "windows")]
pub struct WindowsPipe {
    inner: WindowsPipeInner,
}

#[cfg(target_os = "windows")]
impl WindowsPipe {
    fn from_sync(mut reader: Box<dyn io::Read + Send>) -> Self {
        let (tx, rx) = tokio::sync::mpsc::channel(16);
        std::thread::spawn(move || {
            let mut buffer = [0_u8; 8192];
            loop {
                match reader.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(count) => {
                        if tx.blocking_send(Ok(buffer[..count].to_vec())).is_err() {
                            break;
                        }
                    }
                    Err(error) => {
                        let _ = tx.blocking_send(Err(error));
                        break;
                    }
                }
            }
        });
        Self {
            inner: WindowsPipeInner::Mxc {
                rx,
                pending: Vec::new(),
                offset: 0,
            },
        }
    }
}

#[cfg(target_os = "windows")]
impl tokio::io::AsyncRead for WindowsPipe {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        use std::pin::Pin;
        use std::task::Poll;
        match &mut self.inner {
            WindowsPipeInner::DirectStdout(stdout) => Pin::new(stdout).poll_read(cx, buf),
            WindowsPipeInner::DirectStderr(stderr) => Pin::new(stderr).poll_read(cx, buf),
            WindowsPipeInner::Mxc {
                rx,
                pending,
                offset,
            } => {
                while *offset >= pending.len() {
                    match rx.poll_recv(cx) {
                        Poll::Ready(Some(Ok(chunk))) => {
                            *pending = chunk;
                            *offset = 0;
                        }
                        Poll::Ready(Some(Err(error))) => return Poll::Ready(Err(error)),
                        Poll::Ready(None) => return Poll::Ready(Ok(())),
                        Poll::Pending => return Poll::Pending,
                    }
                }
                let available = &pending[*offset..];
                let to_copy = available.len().min(buf.remaining());
                buf.put_slice(&available[..to_copy]);
                *offset += to_copy;
                if *offset >= pending.len() {
                    pending.clear();
                    *offset = 0;
                }
                Poll::Ready(Ok(()))
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TreeSignal {
    #[cfg_attr(target_os = "windows", allow(dead_code))]
    Term,
    Kill,
}

/// Backend-provided process-tree control.
pub(crate) trait TreeControl: Send + Sync {
    fn attach(&self, child: Child) -> io::Result<ProcessTree>;
}

/// Backend-specific process-tree signal implementation.
pub(crate) trait TreeSignaller: Send + Sync {
    fn signal(&self, signal: TreeSignal) -> io::Result<()>;
}

/// A backend-neutral handle to one sandboxed command and its process tree.
///
/// The handle reaps the direct child before killing remaining group members,
/// so a command that exits after starting a background process does not leak
/// it; dropping the handle sends a hard kill without waiting.
///
/// Tokio reaps exited children in its signal driver. Once the group leader has
/// exited, its process group id can be reused; if the group is already empty,
/// the final kill is normally a no-op, but a recycled group id in a very small
/// window could name an unrelated group. A descendant that starts a new
/// session or process group escapes the group entirely; that is reported as a
/// partial descendant-lifecycle capability.
#[cfg(not(target_os = "windows"))]
pub struct ProcessTree {
    child: Child,
    armed: AtomicBool,
    signaller: Option<Box<dyn TreeSignaller>>,
}

#[cfg(target_os = "windows")]
enum ProcessInner {
    Direct {
        child: Box<Child>,
        armed: AtomicBool,
        signaller: Option<Box<dyn TreeSignaller>>,
    },
    Mxc {
        process: mxc_sdk::v1::MxcProcess,
        armed: AtomicBool,
        stdout_closer: Option<mxc_sdk::v1::StreamCloser>,
        stderr_closer: Option<mxc_sdk::v1::StreamCloser>,
    },
}

/// A backend-neutral handle to one sandboxed command and its process tree.
#[cfg(target_os = "windows")]
pub struct ProcessTree {
    inner: ProcessInner,
}

#[cfg(not(target_os = "windows"))]
impl ProcessTree {
    #[cfg_attr(not(any(target_os = "macos", target_os = "linux")), allow(dead_code))]
    pub(crate) fn new(child: Child, signaller: Box<dyn TreeSignaller>) -> Self {
        Self {
            child,
            armed: AtomicBool::new(true),
            signaller: Some(signaller),
        }
    }

    #[cfg(all(any(test, feature = "test-support"), not(unix)))]
    pub(crate) fn inactive(child: Child) -> Self {
        Self {
            child,
            armed: AtomicBool::new(false),
            signaller: None,
        }
    }

    /// Take the direct child's stdout pipe.
    pub fn take_stdout(&mut self) -> Option<ProcessPipeOut> {
        self.child.stdout.take()
    }

    /// Take the direct child's stderr pipe.
    pub fn take_stderr(&mut self) -> Option<ProcessPipeErr> {
        self.child.stderr.take()
    }

    /// Wait for the direct child, kill any remaining process-group members,
    /// and disarm the handle.
    pub async fn wait(&mut self) -> io::Result<std::process::ExitStatus> {
        let status = self.child.wait().await?;
        self.kill_remaining_group();
        self.disarm();
        Ok(status)
    }

    /// Ask the process group to stop, then force it after `grace`.
    ///
    /// A child that exits during the grace period still has any remaining
    /// group members killed before the handle is disarmed.
    pub async fn terminate(&mut self, grace: Duration) -> io::Result<std::process::ExitStatus> {
        if !self.armed.load(Ordering::SeqCst) {
            let _ = self.child.start_kill();
            return self.wait().await;
        }
        self.signal(TreeSignal::Term)?;
        let deadline = tokio::time::Instant::now() + grace;
        loop {
            if let Some(status) = self.child.try_wait()? {
                self.kill_remaining_group();
                self.disarm();
                return Ok(status);
            }
            if tokio::time::Instant::now() >= deadline {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        if !self.armed.load(Ordering::SeqCst) {
            return self.wait().await;
        }
        if let Some(status) = self.child.try_wait()? {
            self.kill_remaining_group();
            self.disarm();
            return Ok(status);
        }
        self.signal(TreeSignal::Kill)?;
        // The direct child may have moved to another process group; kill it
        // directly before waiting so terminate always returns.
        let _ = self.child.start_kill();
        let status = self.child.wait().await?;
        self.disarm();
        Ok(status)
    }

    fn disarm(&self) {
        self.armed.store(false, Ordering::SeqCst);
    }

    fn signal(&self, signal: TreeSignal) -> io::Result<()> {
        match &self.signaller {
            Some(signaller) => signaller.signal(signal),
            None => Ok(()),
        }
    }

    fn kill_remaining_group(&self) {
        if self.armed.swap(false, Ordering::SeqCst) {
            let _ = self.signal(TreeSignal::Kill);
        }
    }
}

#[cfg(not(target_os = "windows"))]
impl Drop for ProcessTree {
    fn drop(&mut self) {
        if !self.armed.load(Ordering::SeqCst) {
            return;
        }
        let exited = matches!(self.child.try_wait(), Ok(Some(_)));
        if exited {
            self.kill_remaining_group();
        } else {
            let _ = self.signal(TreeSignal::Kill);
        }
        self.disarm();
    }
}

#[cfg(target_os = "windows")]
impl ProcessTree {
    pub(crate) fn inactive(child: Child) -> Self {
        Self {
            inner: ProcessInner::Direct {
                child: Box::new(child),
                armed: AtomicBool::new(false),
                signaller: None,
            },
        }
    }

    pub(crate) fn mxc(process: mxc_sdk::v1::MxcProcess) -> Self {
        let stdout_closer = process.stdout_closer();
        let stderr_closer = process.stderr_closer();
        Self {
            inner: ProcessInner::Mxc {
                process,
                armed: AtomicBool::new(true),
                stdout_closer,
                stderr_closer,
            },
        }
    }

    /// Take the direct child's stdout pipe.
    pub fn take_stdout(&mut self) -> Option<ProcessPipeOut> {
        match &mut self.inner {
            ProcessInner::Direct { child, .. } => child.stdout.take().map(|stdout| WindowsPipe {
                inner: WindowsPipeInner::DirectStdout(stdout),
            }),
            ProcessInner::Mxc { process, .. } => process.take_stdout().map(WindowsPipe::from_sync),
        }
    }

    /// Take the direct child's stderr pipe.
    pub fn take_stderr(&mut self) -> Option<ProcessPipeErr> {
        match &mut self.inner {
            ProcessInner::Direct { child, .. } => child.stderr.take().map(|stderr| WindowsPipe {
                inner: WindowsPipeInner::DirectStderr(stderr),
            }),
            ProcessInner::Mxc { process, .. } => process.take_stderr().map(WindowsPipe::from_sync),
        }
    }

    /// Wait for the direct child, tear down remaining members, and disarm the handle.
    pub async fn wait(&mut self) -> io::Result<std::process::ExitStatus> {
        use std::os::windows::process::ExitStatusExt;
        match &mut self.inner {
            ProcessInner::Direct {
                child,
                armed,
                signaller,
            } => {
                let status = child.wait().await?;
                if armed.swap(false, Ordering::SeqCst)
                    && let Some(signaller) = signaller
                {
                    let _ = signaller.signal(TreeSignal::Kill);
                }
                Ok(status)
            }
            ProcessInner::Mxc {
                process,
                armed,
                stdout_closer: _,
                stderr_closer: _,
            } => {
                let code = loop {
                    if let Some(code) = process.try_wait()? {
                        break code;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                };
                armed.store(false, Ordering::SeqCst);
                Ok(ExitStatus::from_raw(code as u32))
            }
        }
    }

    /// Terminate the sandboxed process tree and wait for exit.
    pub async fn terminate(&mut self, _grace: Duration) -> io::Result<std::process::ExitStatus> {
        match &mut self.inner {
            ProcessInner::Direct { child, .. } => {
                let _ = child.start_kill();
                self.wait().await
            }
            ProcessInner::Mxc {
                process,
                armed,
                stdout_closer,
                stderr_closer,
            } => {
                if armed.load(Ordering::SeqCst) {
                    let _ = process.kill();
                }
                if let Some(closer) = stdout_closer {
                    closer.close();
                }
                if let Some(closer) = stderr_closer {
                    closer.close();
                }
                self.wait().await
            }
        }
    }
}

#[cfg(target_os = "windows")]
impl Drop for ProcessTree {
    fn drop(&mut self) {
        if let ProcessInner::Mxc {
            process,
            armed,
            stdout_closer,
            stderr_closer,
        } = &mut self.inner
            && armed.swap(false, Ordering::SeqCst)
        {
            let _ = process.kill();
            if let Some(closer) = stdout_closer {
                closer.close();
            }
            if let Some(closer) = stderr_closer {
                closer.close();
            }
        }
    }
}

#[cfg(target_os = "windows")]
pub(crate) struct DirectProcessControl;

#[cfg(target_os = "windows")]
impl TreeControl for DirectProcessControl {
    fn attach(&self, child: Child) -> io::Result<ProcessTree> {
        Ok(ProcessTree::inactive(child))
    }
}

#[cfg(unix)]
#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), allow(dead_code))]
pub(crate) struct ProcessGroupControl;

#[cfg(unix)]
impl TreeControl for ProcessGroupControl {
    fn attach(&self, child: Child) -> io::Result<ProcessTree> {
        let id = child.id().ok_or_else(|| {
            io::Error::other("sandboxed child exited before its process group was attached")
        })?;
        let pgid = rustix::process::Pid::from_raw(id as i32)
            .ok_or_else(|| io::Error::other("sandboxed child has an invalid process id"))?;
        Ok(ProcessTree::new(
            child,
            Box::new(ProcessGroupSignaller { pgid }),
        ))
    }
}

#[cfg(unix)]
#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), allow(dead_code))]
struct ProcessGroupSignaller {
    pgid: rustix::process::Pid,
}

#[cfg(unix)]
impl TreeSignaller for ProcessGroupSignaller {
    fn signal(&self, signal: TreeSignal) -> io::Result<()> {
        let signal = match signal {
            TreeSignal::Term => rustix::process::Signal::TERM,
            TreeSignal::Kill => rustix::process::Signal::KILL,
        };
        match rustix::process::kill_process_group(self.pgid, signal) {
            Ok(()) | Err(rustix::io::Errno::SRCH) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }
}

#[cfg(all(any(test, feature = "test-support"), not(unix)))]
pub(crate) struct RecordingControl;

#[cfg(all(any(test, feature = "test-support"), not(unix)))]
impl TreeControl for RecordingControl {
    fn attach(&self, child: Child) -> io::Result<ProcessTree> {
        Ok(ProcessTree::inactive(child))
    }
}

/// Report a signal as a shell does: exit code `128 + signal`, plus the signal.
///
/// This splits one process exit into the shell-visible exit code and, on
/// Unix, the terminating signal. A normal exit reports its code and `None`;
/// a signalled process reports `128 + signal` and the signal number.
pub fn exit_status_code(status: ExitStatus) -> (Option<i32>, Option<i32>) {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return (Some(128 + signal), Some(signal));
        }
    }
    (status.code(), None)
}

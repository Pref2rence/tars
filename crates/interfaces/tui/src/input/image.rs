use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

const CLIPBOARD_READ_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_CLIPBOARD_STDERR_BYTES: usize = 4096;
const MAX_CLIPBOARD_TEXT_BYTES: usize = 1024 * 1024;

/// Injectable reader seam returning `Ok(Some(bytes))`, `Ok(None)` (empty clipboard),
/// or `Err(message)` without requiring a real desktop clipboard in tests.
pub(crate) type ClipboardImageReader =
    Arc<dyn Fn() -> Result<Option<Vec<u8>>, String> + Send + Sync>;

/// Injectable reader seam returning `Ok(Some(text))`, `Ok(None)` (no text on clipboard),
/// or `Err(message)` without requiring a real desktop clipboard in tests.
pub(crate) type ClipboardTextReader = Arc<dyn Fn() -> Result<Option<String>, String> + Send + Sync>;

/// Structured error returned by system clipboard image reading.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ClipboardImageError {
    Unsupported(String),
    Timeout,
    TooLarge,
    Failed(String),
}

impl std::fmt::Display for ClipboardImageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unsupported(msg) | Self::Failed(msg) => f.write_str(msg),
            Self::Timeout => f.write_str("Clipboard image read timed out after 3s"),
            Self::TooLarge => f.write_str("Clipboard image exceeds 5 MiB limit"),
        }
    }
}

/// Structured outcome of reading a raster image from the system clipboard.
#[allow(dead_code)]
pub(crate) type ClipboardImageResult = Result<Option<Vec<u8>>, ClipboardImageError>;

/// Build the default platform system clipboard image reader.
pub(crate) fn default_clipboard_image_reader() -> ClipboardImageReader {
    Arc::new(|| read_system_clipboard_image().map_err(|err| err.to_string()))
}

/// Build the default platform system clipboard text reader.
pub(crate) fn default_clipboard_text_reader() -> ClipboardTextReader {
    Arc::new(read_system_clipboard_text)
}

/// Write UTF-8 text to the host clipboard with a 3-second timeout.
pub(crate) fn write_system_clipboard_text(bytes: &[u8]) -> Result<(), String> {
    if bytes.len() > MAX_CLIPBOARD_TEXT_BYTES {
        return Err("Clipboard text exceeds 1 MiB limit".into());
    }
    #[cfg(target_os = "macos")]
    {
        write_macos_clipboard_text(bytes)
    }
    #[cfg(target_os = "linux")]
    {
        write_linux_clipboard_text(bytes)
    }
    #[cfg(target_os = "windows")]
    {
        write_windows_clipboard_text(bytes)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let _ = bytes;
        Err("System clipboard write is unsupported on this platform".into())
    }
}

#[cfg(target_os = "windows")]
fn write_windows_clipboard_text(bytes: &[u8]) -> Result<(), String> {
    let script = "[Console]::InputEncoding = [System.Text.Encoding]::UTF8; \
                  $text = [Console]::In.ReadToEnd(); \
                  Set-Clipboard -Value $text";
    run_clipboard_write_with_timeout(
        "powershell.exe",
        &["-NoProfile", "-NonInteractive", "-Command", script],
        bytes,
        CLIPBOARD_READ_TIMEOUT,
    )
    .map_err(|err| err.to_string())
}

#[cfg(target_os = "macos")]
fn write_macos_clipboard_text(bytes: &[u8]) -> Result<(), String> {
    run_clipboard_write_with_timeout("pbcopy", &[], bytes, CLIPBOARD_READ_TIMEOUT)
        .map_err(|err| err.to_string())
}

#[cfg(target_os = "linux")]
fn write_linux_clipboard_text(bytes: &[u8]) -> Result<(), String> {
    match run_clipboard_write_with_timeout("wl-copy", &[], bytes, CLIPBOARD_READ_TIMEOUT) {
        Ok(()) => Ok(()),
        Err(ClipboardImageError::Timeout) => Err("Clipboard text write timed out after 3s".into()),
        Err(wl_err) => {
            match run_clipboard_write_with_timeout(
                "xclip",
                &["-selection", "clipboard", "-i"],
                bytes,
                CLIPBOARD_READ_TIMEOUT,
            ) {
                Ok(()) => Ok(()),
                Err(ClipboardImageError::Timeout) => {
                    Err("Clipboard text write timed out after 3s".into())
                }
                Err(xclip_err) => match (&wl_err, &xclip_err) {
                    (ClipboardImageError::Unsupported(_), err)
                    | (err, ClipboardImageError::Unsupported(_)) => Err(err.to_string()),
                    (_, err) => Err(err.to_string()),
                },
            }
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
fn run_clipboard_write_with_timeout(
    program: &str,
    args: &[&str],
    stdin_bytes: &[u8],
    timeout: Duration,
) -> Result<(), ClipboardImageError> {
    use std::io::Write;

    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                ClipboardImageError::Unsupported(format!(
                    "Clipboard tool '{program}' is not available"
                ))
            } else {
                ClipboardImageError::Failed(format!("Failed to start {program}: {err}"))
            }
        })?;

    let mut stdin_pipe = child
        .stdin
        .take()
        .ok_or_else(|| ClipboardImageError::Failed("Failed to open clipboard stdin".into()))?;
    let mut stderr_pipe = child
        .stderr
        .take()
        .ok_or_else(|| ClipboardImageError::Failed("Failed to capture clipboard stderr".into()))?;

    let payload = stdin_bytes.to_vec();
    let writer_thread = std::thread::spawn(move || {
        let _ = stdin_pipe.write_all(&payload);
    });
    let stderr_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 1024];
        loop {
            match stderr_pipe.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    let remaining = MAX_CLIPBOARD_STDERR_BYTES.saturating_sub(buf.len());
                    buf.extend_from_slice(&chunk[..n.min(remaining)]);
                    if buf.len() >= MAX_CLIPBOARD_STDERR_BYTES {
                        break;
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        buf
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = writer_thread.join();
                    let _ = stderr_thread.join();
                    return Err(ClipboardImageError::Timeout);
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = writer_thread.join();
                let _ = stderr_thread.join();
                return Err(ClipboardImageError::Failed(format!(
                    "Failed waiting for {program}: {err}"
                )));
            }
        }
    };

    let _ = writer_thread.join();
    let stderr_bytes = stderr_thread.join().unwrap_or_default();
    if !status.success() {
        let detail = String::from_utf8_lossy(&stderr_bytes);
        let single = crate::text::display_single_line(detail.trim());
        let msg = if single.is_empty() {
            format!("{program} exited with status {status}")
        } else {
            single
        };
        return Err(ClipboardImageError::Failed(msg));
    }
    Ok(())
}

/// Read UTF-8 text from the host clipboard with a 3-second timeout and 1 MiB cap.
pub(crate) fn read_system_clipboard_text() -> Result<Option<String>, String> {
    #[cfg(target_os = "macos")]
    {
        read_macos_clipboard_text()
    }
    #[cfg(target_os = "linux")]
    {
        read_linux_clipboard_text()
    }
    #[cfg(target_os = "windows")]
    {
        read_windows_clipboard_text()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        Ok(None)
    }
}

#[cfg(target_os = "windows")]
fn read_windows_clipboard_text() -> Result<Option<String>, String> {
    let script = "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; \
                  $text = Get-Clipboard -Raw; \
                  if ($null -ne $text) { [Console]::Out.Write($text) }";
    match run_clipboard_command_with_timeout(
        "powershell.exe",
        &["-NoProfile", "-NonInteractive", "-Command", script],
        MAX_CLIPBOARD_TEXT_BYTES + 1,
        CLIPBOARD_READ_TIMEOUT,
    ) {
        Ok(bytes) => {
            if bytes.is_empty() {
                return Ok(None);
            }
            let text = String::from_utf8(bytes)
                .map_err(|_| "Clipboard text is not valid UTF-8".to_owned())?;
            Ok((!text.is_empty()).then_some(text))
        }
        Err(ClipboardImageError::Timeout) => Err("Clipboard text read timed out after 3s".into()),
        Err(ClipboardImageError::TooLarge) => Err("Clipboard text exceeds 1 MiB limit".into()),
        Err(ClipboardImageError::Unsupported(_)) => Ok(None),
        Err(ClipboardImageError::Failed(msg)) => Err(msg),
    }
}

#[cfg(target_os = "macos")]
fn read_macos_clipboard_text() -> Result<Option<String>, String> {
    match run_clipboard_command_with_timeout(
        "pbpaste",
        &[],
        MAX_CLIPBOARD_TEXT_BYTES + 1,
        CLIPBOARD_READ_TIMEOUT,
    ) {
        Ok(bytes) => {
            if bytes.is_empty() {
                return Ok(None);
            }
            let text = String::from_utf8(bytes)
                .map_err(|_| "Clipboard text is not valid UTF-8".to_owned())?;
            Ok((!text.is_empty()).then_some(text))
        }
        Err(ClipboardImageError::Timeout) => Err("Clipboard text read timed out after 3s".into()),
        Err(ClipboardImageError::TooLarge) => Err("Clipboard text exceeds 1 MiB limit".into()),
        Err(ClipboardImageError::Unsupported(_)) => Ok(None),
        Err(ClipboardImageError::Failed(msg)) => Err(msg),
    }
}

#[cfg(target_os = "linux")]
fn read_linux_clipboard_text() -> Result<Option<String>, String> {
    let max_bytes = MAX_CLIPBOARD_TEXT_BYTES + 1;
    let map_text = |bytes: Vec<u8>| -> Result<Option<String>, String> {
        if bytes.is_empty() {
            return Ok(None);
        }
        let text =
            String::from_utf8(bytes).map_err(|_| "Clipboard text is not valid UTF-8".to_owned())?;
        Ok((!text.is_empty()).then_some(text))
    };
    let wl_res = run_clipboard_command_with_timeout(
        "wl-paste",
        &["--no-newline"],
        max_bytes,
        CLIPBOARD_READ_TIMEOUT,
    );
    match wl_res {
        Ok(bytes) => map_text(bytes),
        Err(ClipboardImageError::Timeout) => Err("Clipboard text read timed out after 3s".into()),
        Err(ClipboardImageError::TooLarge) => Err("Clipboard text exceeds 1 MiB limit".into()),
        Err(wl_err) => {
            let xclip_res = run_clipboard_command_with_timeout(
                "xclip",
                &["-selection", "clipboard", "-o"],
                max_bytes,
                CLIPBOARD_READ_TIMEOUT,
            );
            match xclip_res {
                Ok(bytes) => map_text(bytes),
                Err(ClipboardImageError::Timeout) => {
                    Err("Clipboard text read timed out after 3s".into())
                }
                Err(ClipboardImageError::TooLarge) => {
                    Err("Clipboard text exceeds 1 MiB limit".into())
                }
                Err(xclip_err) => {
                    if is_linux_empty_clipboard_error(&wl_err)
                        || is_linux_empty_clipboard_error(&xclip_err)
                    {
                        return Ok(None);
                    }
                    match (&wl_err, &xclip_err) {
                        (
                            ClipboardImageError::Unsupported(_),
                            ClipboardImageError::Unsupported(_),
                        ) => Ok(None),
                        (ClipboardImageError::Unsupported(_), err)
                        | (err, ClipboardImageError::Unsupported(_)) => Err(err.to_string()),
                        (_, err) => Err(err.to_string()),
                    }
                }
            }
        }
    }
}

/// Read raw image bytes from the host clipboard with a 3-second timeout and 5 MiB cap.
pub(crate) fn read_system_clipboard_image() -> ClipboardImageResult {
    #[cfg(target_os = "macos")]
    {
        read_macos_clipboard_image()
    }
    #[cfg(target_os = "linux")]
    {
        read_linux_clipboard_image()
    }
    #[cfg(target_os = "windows")]
    {
        read_windows_clipboard_image()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        Err(ClipboardImageError::Unsupported(
            "Clipboard image paste is not supported on this platform".into(),
        ))
    }
}

#[cfg(target_os = "windows")]
fn read_windows_clipboard_image() -> ClipboardImageResult {
    let script = "Add-Type -AssemblyName System.Windows.Forms; \
                  Add-Type -AssemblyName System.Drawing; \
                  $img = [System.Windows.Forms.Clipboard]::GetImage(); \
                  if ($null -eq $img) { exit 0 }; \
                  $ms = New-Object System.IO.MemoryStream; \
                  try { \
                      $img.Save($ms, [System.Drawing.Imaging.ImageFormat]::Png); \
                      [Console]::Out.Write([Convert]::ToBase64String($ms.ToArray())) \
                  } finally { \
                      $ms.Dispose(); \
                      $img.Dispose() \
                  }";
    let max_b64_bytes = (tars_app::media::MAX_IMAGE_BYTES + 1).div_ceil(3) * 4 + 64;
    let output = run_clipboard_command_with_timeout(
        "powershell.exe",
        &["-NoProfile", "-NonInteractive", "-STA", "-Command", script],
        max_b64_bytes,
        CLIPBOARD_READ_TIMEOUT,
    )?;
    let trimmed = String::from_utf8(output)
        .map_err(|_| ClipboardImageError::Failed("Clipboard output is not valid UTF-8".into()))?;
    let trimmed = trimmed.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let decoded = decode_base64(trimmed, tars_app::media::MAX_IMAGE_BYTES)?;
    if decoded.is_empty() {
        return Ok(None);
    }
    Ok(Some(decoded))
}

#[cfg(target_os = "macos")]
fn read_macos_clipboard_image() -> ClipboardImageResult {
    const JXA_SCRIPT: &str = r#"
ObjC.import("AppKit");
const pb = $.NSPasteboard.generalPasteboard;
let data = pb.dataForType($("public.png"));
if (!data || data.isNil()) {
    data = pb.dataForType($("public.jpeg"));
}
if (!data || data.isNil()) {
    const tiff = pb.dataForType($("public.tiff"));
    if (tiff && !tiff.isNil()) {
        const rep = $.NSBitmapImageRep.imageRepWithData(tiff);
        if (rep && !rep.isNil()) {
            data = rep.representationUsingTypeProperties($.NSBitmapImageFileTypePNG, $.NSDictionary.dictionary);
        }
    }
}
if (data && !data.isNil()) {
    const b64 = data.base64EncodedStringWithOptions(0);
    if (b64 && !b64.isNil()) {
        ObjC.unwrap(b64);
    } else {
        "";
    }
} else {
    "";
}
"#;
    let max_b64_bytes = (tars_app::media::MAX_IMAGE_BYTES + 1).div_ceil(3) * 4 + 64;
    let stdout = run_clipboard_command_with_timeout(
        "osascript",
        &["-l", "JavaScript", "-e", JXA_SCRIPT],
        max_b64_bytes,
        CLIPBOARD_READ_TIMEOUT,
    )?;
    let encoded = std::str::from_utf8(&stdout)
        .map_err(|_| ClipboardImageError::Failed("Clipboard returned non-UTF-8 output".into()))?;
    let trimmed = encoded.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let decoded = decode_base64(trimmed, tars_app::media::MAX_IMAGE_BYTES)?;
    if decoded.is_empty() {
        Ok(None)
    } else {
        Ok(Some(decoded))
    }
}

#[cfg(target_os = "linux")]
fn read_linux_clipboard_image() -> ClipboardImageResult {
    let max_bytes = tars_app::media::MAX_IMAGE_BYTES + 1;
    let wl_res = run_clipboard_command_with_timeout(
        "wl-paste",
        &["--no-newline", "--type", "image/png"],
        max_bytes,
        CLIPBOARD_READ_TIMEOUT,
    );
    match wl_res {
        Ok(bytes) => Ok((!bytes.is_empty()).then_some(bytes)),
        Err(err @ (ClipboardImageError::Timeout | ClipboardImageError::TooLarge)) => Err(err),
        Err(wl_err) => {
            let xclip_res = run_clipboard_command_with_timeout(
                "xclip",
                &["-selection", "clipboard", "-t", "image/png", "-o"],
                max_bytes,
                CLIPBOARD_READ_TIMEOUT,
            );
            match xclip_res {
                Ok(bytes) => Ok((!bytes.is_empty()).then_some(bytes)),
                Err(err @ (ClipboardImageError::Timeout | ClipboardImageError::TooLarge)) => {
                    Err(err)
                }
                Err(xclip_err) => {
                    if is_linux_empty_clipboard_error(&wl_err)
                        || is_linux_empty_clipboard_error(&xclip_err)
                    {
                        return Ok(None);
                    }
                    match (&wl_err, &xclip_err) {
                        (
                            ClipboardImageError::Unsupported(_),
                            ClipboardImageError::Unsupported(_),
                        ) => Err(ClipboardImageError::Unsupported(
                            "Clipboard image paste requires wl-paste or xclip on Linux".into(),
                        )),
                        (ClipboardImageError::Unsupported(_), err)
                        | (err, ClipboardImageError::Unsupported(_)) => Err(err.clone()),
                        (_, err) => Err(err.clone()),
                    }
                }
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn is_linux_empty_clipboard_error(err: &ClipboardImageError) -> bool {
    let ClipboardImageError::Failed(msg) = err else {
        return false;
    };
    let lower = msg.to_ascii_lowercase();
    lower.contains("no suitable type")
        || lower.contains("nothing is copied")
        || lower.contains("not available")
        || lower.contains("clipboard is empty")
}

#[cfg_attr(
    not(any(target_os = "macos", target_os = "linux", target_os = "windows")),
    allow(dead_code)
)]
fn run_clipboard_command_with_timeout(
    program: &str,
    args: &[&str],
    max_stdout_bytes: usize,
    timeout: Duration,
) -> Result<Vec<u8>, ClipboardImageError> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                ClipboardImageError::Unsupported(format!(
                    "Clipboard tool '{program}' is not available"
                ))
            } else {
                ClipboardImageError::Failed(format!("Failed to start {program}: {err}"))
            }
        })?;

    let mut stdout_pipe = child
        .stdout
        .take()
        .ok_or_else(|| ClipboardImageError::Failed("Failed to capture clipboard stdout".into()))?;
    let mut stderr_pipe = child
        .stderr
        .take()
        .ok_or_else(|| ClipboardImageError::Failed("Failed to capture clipboard stderr".into()))?;

    let too_large = Arc::new(AtomicBool::new(false));
    let too_large_flag = too_large.clone();
    let stdout_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            match stdout_pipe.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    let remaining = max_stdout_bytes.saturating_sub(buf.len());
                    let take = n.min(remaining);
                    buf.extend_from_slice(&chunk[..take]);
                    if buf.len() >= max_stdout_bytes {
                        too_large_flag.store(true, Ordering::Relaxed);
                        break;
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        buf
    });
    let stderr_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 1024];
        loop {
            match stderr_pipe.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    let remaining = MAX_CLIPBOARD_STDERR_BYTES.saturating_sub(buf.len());
                    buf.extend_from_slice(&chunk[..n.min(remaining)]);
                    if buf.len() >= MAX_CLIPBOARD_STDERR_BYTES {
                        break;
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        buf
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        if too_large.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            let _ = stdout_thread.join();
            let _ = stderr_thread.join();
            return Err(ClipboardImageError::TooLarge);
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = stdout_thread.join();
                    let _ = stderr_thread.join();
                    return Err(ClipboardImageError::Timeout);
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stdout_thread.join();
                let _ = stderr_thread.join();
                return Err(ClipboardImageError::Failed(format!(
                    "Failed waiting for {program}: {err}"
                )));
            }
        }
    };

    let stdout_bytes = stdout_thread.join().unwrap_or_default();
    let stderr_bytes = stderr_thread.join().unwrap_or_default();
    if too_large.load(Ordering::Relaxed) || stdout_bytes.len() >= max_stdout_bytes {
        return Err(ClipboardImageError::TooLarge);
    }
    if !status.success() {
        let detail = String::from_utf8_lossy(&stderr_bytes);
        let single = crate::text::display_single_line(detail.trim());
        let msg = if single.is_empty() {
            format!("{program} exited with status {status}")
        } else {
            single
        };
        return Err(ClipboardImageError::Failed(msg));
    }
    Ok(stdout_bytes)
}

/// Pure-Rust RFC 4648 standard Base64 decoder enforcing `max_decoded_bytes`.
#[cfg_attr(not(any(target_os = "macos", target_os = "windows")), allow(dead_code))]
pub(crate) fn decode_base64(
    input: &str,
    max_decoded_bytes: usize,
) -> Result<Vec<u8>, ClipboardImageError> {
    fn val(byte: u8) -> Option<u8> {
        match byte {
            b'A'..=b'Z' => Some(byte - b'A'),
            b'a'..=b'z' => Some(byte - b'a' + 26),
            b'0'..=b'9' => Some(byte - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }

    let clean: Vec<u8> = input
        .bytes()
        .filter(|b| !matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
        .collect();
    if clean.is_empty() {
        return Ok(Vec::new());
    }
    if !clean.len().is_multiple_of(4) {
        return Err(ClipboardImageError::Failed(
            "Clipboard returned invalid base64 length".into(),
        ));
    }

    let mut out = Vec::with_capacity((clean.len() / 4) * 3);
    let total_groups = clean.len() / 4;
    for (group_idx, chunk) in clean.chunks_exact(4).enumerate() {
        let is_last = group_idx + 1 == total_groups;
        let (a, b, c, d) = (chunk[0], chunk[1], chunk[2], chunk[3]);
        let va = val(a).ok_or_else(|| {
            ClipboardImageError::Failed("Clipboard returned invalid base64 character".into())
        })?;
        let vb = val(b).ok_or_else(|| {
            ClipboardImageError::Failed("Clipboard returned invalid base64 character".into())
        })?;

        if c == b'=' {
            if !is_last || d != b'=' {
                return Err(ClipboardImageError::Failed(
                    "Clipboard returned malformed base64 padding".into(),
                ));
            }
            if out.len() + 1 > max_decoded_bytes {
                return Err(ClipboardImageError::TooLarge);
            }
            out.push((va << 2) | (vb >> 4));
        } else if d == b'=' {
            if !is_last {
                return Err(ClipboardImageError::Failed(
                    "Clipboard returned malformed base64 padding".into(),
                ));
            }
            let vc = val(c).ok_or_else(|| {
                ClipboardImageError::Failed("Clipboard returned invalid base64 character".into())
            })?;
            if out.len() + 2 > max_decoded_bytes {
                return Err(ClipboardImageError::TooLarge);
            }
            out.push((va << 2) | (vb >> 4));
            out.push((vb << 4) | (vc >> 2));
        } else {
            let vc = val(c).ok_or_else(|| {
                ClipboardImageError::Failed("Clipboard returned invalid base64 character".into())
            })?;
            let vd = val(d).ok_or_else(|| {
                ClipboardImageError::Failed("Clipboard returned invalid base64 character".into())
            })?;
            if out.len() + 3 > max_decoded_bytes {
                return Err(ClipboardImageError::TooLarge);
            }
            out.push((va << 2) | (vb >> 4));
            out.push((vb << 4) | (vc >> 2));
            out.push((vc << 6) | vd);
        }
    }
    Ok(out)
}

mod path_completion;
#[cfg(test)]
mod tests;

#[cfg(test)]
use path_completion::home_dir;
pub(crate) use path_completion::{
    ImageArgCompletion, complete_image_arg, complete_local_path_arg, format_human_size,
    parse_pasted_path_tokens, parse_single_image_path, resolve_local_path,
};

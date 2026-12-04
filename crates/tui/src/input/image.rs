use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};
use tars_core::permission::escape_untrusted_text;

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
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = bytes;
        Err("System clipboard write is unsupported on this platform".into())
    }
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

#[cfg(any(target_os = "macos", target_os = "linux"))]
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
        let single = crate::transcript::display_single_line(detail.trim());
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
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        Ok(None)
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
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        Err(ClipboardImageError::Unsupported(
            "Clipboard image paste is not supported on this platform".into(),
        ))
    }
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
    let max_b64_bytes = (tars_core::media::MAX_IMAGE_BYTES + 1).div_ceil(3) * 4 + 64;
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
    let decoded = decode_base64(trimmed, tars_core::media::MAX_IMAGE_BYTES)?;
    if decoded.is_empty() {
        Ok(None)
    } else {
        Ok(Some(decoded))
    }
}

#[cfg(target_os = "linux")]
fn read_linux_clipboard_image() -> ClipboardImageResult {
    let max_bytes = tars_core::media::MAX_IMAGE_BYTES + 1;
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

#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), allow(dead_code))]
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
        let single = crate::transcript::display_single_line(detail.trim());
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
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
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

const MAX_DIR_SCAN_ENTRIES: usize = 1024;
const MAX_PATH_CANDIDATES: usize = 64;
const MAX_NOTICE_CANDIDATES: usize = 6;
const IMAGE_SUBCOMMANDS: [&str; 2] = ["clear", "remove"];

/// Result of completing the arguments after `/image `.
pub(crate) enum ImageArgCompletion {
    None,
    Modified {
        replacement: String,
        notice: Option<String>,
    },
    Notice(String),
}

/// Format a byte length in compact binary units (`B`, `KiB`, `MiB`).
pub(crate) fn format_human_size(bytes: usize) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        let kib = bytes / 1024;
        let rem = (bytes % 1024) * 10 / 1024;
        if rem == 0 {
            format!("{kib} KiB")
        } else {
            format!("{kib}.{rem} KiB")
        }
    } else {
        let mib = bytes / (1024 * 1024);
        let rem = (bytes % (1024 * 1024)) * 10 / (1024 * 1024);
        if rem == 0 {
            format!("{mib} MiB")
        } else {
            format!("{mib}.{rem} MiB")
        }
    }
}

/// Tokenize shell-style path lists (drag-and-drop or pasted paths).
///
/// Supports single quotes (`'...'`), double quotes (`"..."` with `\"` / `\\`),
/// backslash-escaped characters outside quotes (e.g. `\ `), and arbitrary
/// whitespace/newline separators. Returns `None` on empty input, unclosed quotes,
/// or a trailing dangling backslash so callers can fall back losslessly.
pub(crate) fn parse_pasted_path_tokens(raw: &str) -> Option<Vec<String>> {
    let mut tokens = Vec::new();
    let mut chars = raw.chars().peekable();

    loop {
        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        if chars.peek().is_none() {
            break;
        }

        let mut token = String::new();
        while let Some(&ch) = chars.peek() {
            if ch.is_whitespace() {
                break;
            }
            match ch {
                '\'' => {
                    chars.next();
                    let mut closed = false;
                    for inner in chars.by_ref() {
                        if inner == '\'' {
                            closed = true;
                            break;
                        }
                        token.push(inner);
                    }
                    if !closed {
                        return None;
                    }
                }
                '"' => {
                    chars.next();
                    let mut closed = false;
                    while let Some(inner) = chars.next() {
                        if inner == '"' {
                            closed = true;
                            break;
                        }
                        if inner == '\\' {
                            match chars.peek().copied() {
                                Some(esc @ ('"' | '\\' | '$' | '`')) => {
                                    chars.next();
                                    token.push(esc);
                                }
                                Some('\n') => {
                                    chars.next();
                                }
                                Some(_) => token.push('\\'),
                                None => return None,
                            }
                        } else {
                            token.push(inner);
                        }
                    }
                    if !closed {
                        return None;
                    }
                }
                '\\' => {
                    chars.next();
                    let next = chars.next()?;
                    token.push(next);
                }
                other => {
                    chars.next();
                    token.push(other);
                }
            }
        }
        if token.is_empty() {
            return None;
        }
        tokens.push(token);
    }

    if tokens.is_empty() {
        None
    } else {
        Some(tokens)
    }
}

/// Parse a single path argument for `/image <path>`, accepting quotes and escapes.
pub(crate) fn parse_single_image_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    match parse_pasted_path_tokens(trimmed) {
        Some(mut tokens) if tokens.len() == 1 => Some(tokens.remove(0)),
        Some(tokens) if tokens.len() > 1 => Some(trimmed.to_owned()),
        _ => None,
    }
}

/// Resolve a parsed path token (`file://`, `~`, `~/...`, absolute, or relative)
/// against `base_dir` (usually the session workspace root) or the current directory.
pub(crate) fn resolve_local_path(token: &str, base_dir: Option<&Path>) -> Option<PathBuf> {
    if token.is_empty() || token.contains('\0') {
        return None;
    }

    let expanded = if let Some(rest) = token.strip_prefix("file://") {
        decode_file_url_path(rest)?
    } else if token.contains("://") {
        // Reject non-file URLs such as https:// or http://.
        return None;
    } else if token == "~" {
        home_dir()?
    } else if let Some(rest) = token.strip_prefix("~/") {
        home_dir()?.join(rest)
    } else {
        PathBuf::from(token)
    };

    if expanded.is_absolute() {
        Some(expanded)
    } else if let Some(base) = base_dir {
        Some(base.join(expanded))
    } else {
        std::env::current_dir().ok().map(|cwd| cwd.join(expanded))
    }
}

fn decode_file_url_path(after_scheme: &str) -> Option<PathBuf> {
    let raw_path = if after_scheme.starts_with('/') {
        after_scheme
    } else if let Some(rest) = after_scheme.strip_prefix("localhost/") {
        // Keep the leading `/` when stripping `localhost`.
        &after_scheme["localhost".len()..("localhost".len() + 1 + rest.len())]
    } else {
        return None;
    };
    let decoded = percent_decode(raw_path)?;
    if decoded.contains('\0') {
        return None;
    }
    Some(PathBuf::from(decoded))
}

fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = hex_val(bytes[i + 1])?;
            let lo = hex_val(bytes[i + 2])?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn hex_val(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()))
        .map(PathBuf::from)
}

/// Escape spaces and shell-special characters with backslashes for completed paths.
pub(crate) fn escape_shell_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for ch in path.chars() {
        match ch {
            ' ' | '\\' | '\'' | '"' => {
                out.push('\\');
                out.push(ch);
            }
            other => out.push(other),
        }
    }
    out
}

/// Complete `/image` subcommands (`remove`, `clear`) or filesystem paths.
pub(crate) fn complete_image_arg(arg_prefix: &str, base_dir: Option<&Path>) -> ImageArgCompletion {
    let lower = arg_prefix.to_lowercase();
    if lower == "remove" {
        return ImageArgCompletion::Modified {
            replacement: "remove ".into(),
            notice: None,
        };
    }
    if lower.starts_with("remove ") || lower.starts_with("remove\t") {
        return ImageArgCompletion::Notice("Usage: /image remove <n> (1-based index)".into());
    }
    if lower == "clear" || lower.starts_with("clear ") || lower.starts_with("clear\t") {
        return ImageArgCompletion::None;
    }

    let allow_subcommands = !arg_prefix.contains('/')
        && !arg_prefix.contains('\\')
        && !arg_prefix.starts_with('.')
        && !arg_prefix.starts_with('~')
        && !arg_prefix.starts_with('\'')
        && !arg_prefix.starts_with('"');

    let sub_matches: Vec<&str> = if allow_subcommands {
        IMAGE_SUBCOMMANDS
            .iter()
            .copied()
            .filter(|cmd| cmd.starts_with(&lower))
            .collect()
    } else {
        Vec::new()
    };

    let (quote, unescaped_partial) = match parse_partial_path(arg_prefix) {
        Some(parsed) => parsed,
        None => return ImageArgCompletion::None,
    };

    if quote.is_none() && unescaped_partial == "~" {
        return ImageArgCompletion::Modified {
            replacement: "~/".into(),
            notice: None,
        };
    }

    let path_candidates = list_path_candidates(&unescaped_partial, base_dir);

    if allow_subcommands && !sub_matches.is_empty() && path_candidates.is_empty() {
        return match sub_matches.as_slice() {
            ["remove"] => ImageArgCompletion::Modified {
                replacement: "remove ".into(),
                notice: None,
            },
            ["clear"] => ImageArgCompletion::Modified {
                replacement: "clear".into(),
                notice: None,
            },
            many => ImageArgCompletion::Notice(format_candidate_notice(
                "Subcommands",
                many.iter().copied().map(str::to_owned),
            )),
        };
    }

    if arg_prefix.is_empty() {
        let mut items: Vec<String> = IMAGE_SUBCOMMANDS
            .iter()
            .map(|cmd| (*cmd).to_owned())
            .collect();
        items.extend(
            path_candidates
                .iter()
                .map(|c| escape_untrusted_text(&c.display_name)),
        );
        return ImageArgCompletion::Notice(format_candidate_notice("Image", items));
    }

    if sub_matches.is_empty() {
        return complete_path_candidates(
            &path_candidates,
            &unescaped_partial,
            arg_prefix,
            quote,
            "image path",
        );
    }

    match path_candidates.as_slice() {
        [] => ImageArgCompletion::Notice(format_candidate_notice(
            "Subcommands",
            sub_matches.into_iter().map(str::to_owned),
        )),
        many => {
            let mut all_labels: Vec<String> = sub_matches.iter().map(|s| (*s).to_owned()).collect();
            all_labels.extend(many.iter().map(|c| escape_untrusted_text(&c.display_name)));
            ImageArgCompletion::Notice(format_candidate_notice("Paths", all_labels))
        }
    }
}

/// Complete a local or workspace-relative file/directory path (for `/export-md`, etc.).
pub(crate) fn complete_local_path_arg(
    arg_prefix: &str,
    base_dir: Option<&Path>,
) -> ImageArgCompletion {
    let (quote, unescaped_partial) = match parse_partial_path(arg_prefix) {
        Some(parsed) => parsed,
        None => return ImageArgCompletion::None,
    };

    if quote.is_none() && unescaped_partial == "~" {
        return ImageArgCompletion::Modified {
            replacement: "~/".into(),
            notice: None,
        };
    }

    let path_candidates = list_path_candidates(&unescaped_partial, base_dir);
    complete_path_candidates(
        &path_candidates,
        &unescaped_partial,
        arg_prefix,
        quote,
        "path",
    )
}

fn complete_path_candidates(
    path_candidates: &[PathCandidate],
    unescaped_partial: &str,
    arg_prefix: &str,
    quote: Option<char>,
    no_match_subject: &str,
) -> ImageArgCompletion {
    match path_candidates {
        [] => ImageArgCompletion::Notice(format!(
            "No matching {no_match_subject} '{}'",
            escape_untrusted_text(arg_prefix)
        )),
        [single] => {
            let replacement = format_completed_path(&single.full_path, single.is_dir, quote);
            ImageArgCompletion::Modified {
                replacement,
                notice: None,
            }
        }
        many => {
            let notice = format_candidate_notice(
                "Paths",
                many.iter().map(|c| escape_untrusted_text(&c.display_name)),
            );
            let raw_paths: Vec<&str> = many.iter().map(|c| c.full_path.as_str()).collect();
            let lcp = longest_common_prefix(&raw_paths);
            if lcp.len() > unescaped_partial.len() {
                let replacement = format_completed_path(&lcp, true, quote);
                ImageArgCompletion::Modified {
                    replacement,
                    notice: Some(notice),
                }
            } else {
                ImageArgCompletion::Notice(notice)
            }
        }
    }
}

struct PathCandidate {
    full_path: String,
    display_name: String,
    is_dir: bool,
}

fn parse_partial_path(raw: &str) -> Option<(Option<char>, String)> {
    let mut chars = raw.chars().peekable();
    let quote = match chars.peek().copied() {
        Some(q @ ('\'' | '"')) => {
            chars.next();
            Some(q)
        }
        _ => None,
    };
    let mut out = String::new();
    while let Some(ch) = chars.next() {
        match quote {
            Some('\'') => {
                if ch == '\'' {
                    return None;
                }
                out.push(ch);
            }
            Some('"') => {
                if ch == '"' {
                    return None;
                }
                if ch == '\\' {
                    match chars.peek().copied() {
                        Some(esc @ ('"' | '\\')) => {
                            chars.next();
                            out.push(esc);
                        }
                        Some(_) => out.push('\\'),
                        None => out.push('\\'),
                    }
                } else {
                    out.push(ch);
                }
            }
            _ => {
                if ch == '\\' {
                    if let Some(next) = chars.next() {
                        out.push(next);
                    }
                } else {
                    out.push(ch);
                }
            }
        }
    }
    if out.contains('\0') {
        return None;
    }
    Some((quote, out))
}

fn format_completed_path(raw_path: &str, is_dir: bool, quote: Option<char>) -> String {
    match quote {
        Some(q) => {
            let escaped = if q == '"' {
                raw_path.replace('\\', "\\\\").replace('"', "\\\"")
            } else {
                raw_path.to_owned()
            };
            if is_dir {
                format!("{q}{escaped}")
            } else {
                format!("{q}{escaped}{q}")
            }
        }
        None => escape_shell_path(raw_path),
    }
}

fn list_path_candidates(partial: &str, base_dir: Option<&Path>) -> Vec<PathCandidate> {
    let (dir_display, file_prefix) = match partial.rfind('/') {
        Some(pos) => (&partial[..=pos], &partial[pos + 1..]),
        None => ("", partial),
    };

    let search_dir = if dir_display.is_empty() {
        match base_dir {
            Some(dir) => dir.to_path_buf(),
            None => match std::env::current_dir() {
                Ok(cwd) => cwd,
                Err(_) => return Vec::new(),
            },
        }
    } else if dir_display == "~/" {
        match home_dir() {
            Some(home) => home,
            None => return Vec::new(),
        }
    } else if let Some(rest) = dir_display.strip_prefix("~/") {
        match home_dir() {
            Some(home) => home.join(rest),
            None => return Vec::new(),
        }
    } else {
        let dir_path = Path::new(dir_display);
        if dir_path.is_absolute() {
            dir_path.to_path_buf()
        } else if let Some(base) = base_dir {
            base.join(dir_path)
        } else {
            match std::env::current_dir() {
                Ok(cwd) => cwd.join(dir_path),
                Err(_) => return Vec::new(),
            }
        }
    };

    let Ok(entries) = std::fs::read_dir(&search_dir) else {
        return Vec::new();
    };

    let show_hidden = file_prefix.starts_with('.');
    let mut exact = Vec::new();
    let mut case_insensitive = Vec::new();
    let lower_prefix = file_prefix.to_lowercase();

    for entry in entries.take(MAX_DIR_SCAN_ENTRIES).flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if !show_hidden && name.starts_with('.') {
            continue;
        }
        let is_dir = entry
            .file_type()
            .map(|ft| ft.is_dir() || (ft.is_symlink() && entry.path().is_dir()))
            .unwrap_or(false);
        let display_name = if is_dir {
            format!("{name}/")
        } else {
            name.clone()
        };
        let full_path = format!("{dir_display}{display_name}");
        if name.starts_with(file_prefix) {
            exact.push(PathCandidate {
                full_path,
                display_name,
                is_dir,
            });
        } else if exact.is_empty() && name.to_lowercase().starts_with(&lower_prefix) {
            case_insensitive.push(PathCandidate {
                full_path,
                display_name,
                is_dir,
            });
        }
    }

    let mut out = if exact.is_empty() {
        case_insensitive
    } else {
        exact
    };
    out.sort_by(|a, b| a.full_path.cmp(&b.full_path));
    out.truncate(MAX_PATH_CANDIDATES);
    out
}

fn format_candidate_notice(label: &str, items: impl IntoIterator<Item = String>) -> String {
    let all: Vec<String> = items.into_iter().collect();
    let shown: Vec<&str> = all
        .iter()
        .take(MAX_NOTICE_CANDIDATES)
        .map(String::as_str)
        .collect();
    if all.len() > MAX_NOTICE_CANDIDATES {
        format!(
            "{label}: {} (+{} more)",
            shown.join(", "),
            all.len() - MAX_NOTICE_CANDIDATES
        )
    } else {
        format!("{label}: {}", shown.join(", "))
    }
}

fn longest_common_prefix(items: &[&str]) -> String {
    let Some((first, rest)) = items.split_first() else {
        return String::new();
    };
    let mut prefix_end = first.len();
    for other in rest {
        let mut matched = 0;
        for (a, b) in first.chars().zip(other.chars()) {
            if a != b {
                break;
            }
            matched += a.len_utf8();
        }
        prefix_end = prefix_end.min(matched);
    }
    first[..prefix_end].to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_tokenizer_handles_quotes_escapes_and_fallbacks() {
        assert_eq!(
            parse_pasted_path_tokens("'/tmp/my shot.png' \"/tmp/two\\n.jpg\""),
            Some(vec!["/tmp/my shot.png".into(), "/tmp/two\\n.jpg".into()])
        );
        assert_eq!(
            parse_pasted_path_tokens("/tmp/a\\ b.png  /tmp/c.webp\n"),
            Some(vec!["/tmp/a b.png".into(), "/tmp/c.webp".into()])
        );
        assert_eq!(parse_pasted_path_tokens("'/tmp/unclosed.png"), None);
        assert_eq!(parse_pasted_path_tokens("\"/tmp/unclosed.png"), None);
        assert_eq!(parse_pasted_path_tokens("/tmp/dangling\\"), None);
        assert_eq!(parse_pasted_path_tokens("   \n  "), None);
    }

    #[test]
    fn resolve_local_path_handles_tilde_file_urls_and_rejects_remote_urls() {
        if let Some(home) = home_dir() {
            assert_eq!(resolve_local_path("~", None), Some(home.clone()));
            assert_eq!(
                resolve_local_path("~/pics/a.png", None),
                Some(home.join("pics/a.png"))
            );
        }
        assert_eq!(
            resolve_local_path("file:///tmp/my%20shot.png", None),
            Some(PathBuf::from("/tmp/my shot.png"))
        );
        assert_eq!(
            resolve_local_path("file://localhost/tmp/a.png", None),
            Some(PathBuf::from("/tmp/a.png"))
        );
        assert_eq!(
            resolve_local_path("file://remotehost/tmp/a.png", None),
            None
        );
        assert_eq!(resolve_local_path("https://example.com/a.png", None), None);
        assert_eq!(resolve_local_path("/tmp/\0bad.png", None), None);
    }

    #[test]
    fn human_size_formats_compactly() {
        assert_eq!(format_human_size(0), "0 B");
        assert_eq!(format_human_size(512), "512 B");
        assert_eq!(format_human_size(42 * 1024), "42 KiB");
        assert_eq!(format_human_size(1536), "1.5 KiB");
        assert_eq!(format_human_size(5 * 1024 * 1024), "5 MiB");
    }

    #[test]
    fn decode_base64_round_trips_and_enforces_limits() {
        for payload in [
            b"".as_slice(),
            b"f",
            b"fo",
            b"foo",
            b"foob",
            b"fooba",
            b"foobar",
            &[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a],
            "你好png".as_bytes(),
        ] {
            let encoded = crate::terminal::encode_base64(payload);
            let with_ws = format!("  {encoded}\n");
            let decoded = decode_base64(&with_ws, 64).unwrap();
            assert_eq!(decoded, payload);
        }

        let big = crate::terminal::encode_base64(&[1u8, 2, 3, 4, 5]);
        assert_eq!(decode_base64(&big, 4), Err(ClipboardImageError::TooLarge));
        assert!(matches!(
            decode_base64("abc", 64),
            Err(ClipboardImageError::Failed(_))
        ));
        assert!(matches!(
            decode_base64("ab=d", 64),
            Err(ClipboardImageError::Failed(_))
        ));
        assert!(matches!(
            decode_base64("ab$d", 64),
            Err(ClipboardImageError::Failed(_))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn clipboard_subprocess_enforces_timeout_size_cap_and_missing_binary() {
        let missing = run_clipboard_command_with_timeout(
            "tars-nonexistent-clipboard-tool-xyz",
            &[],
            1024,
            Duration::from_millis(200),
        );
        assert!(matches!(missing, Err(ClipboardImageError::Unsupported(_))));

        let timed_out = run_clipboard_command_with_timeout(
            "sh",
            &["-c", "sleep 2"],
            1024,
            Duration::from_millis(80),
        );
        assert_eq!(timed_out, Err(ClipboardImageError::Timeout));

        let oversized = run_clipboard_command_with_timeout(
            "sh",
            &["-c", "head -c 64 /dev/zero"],
            32,
            Duration::from_secs(2),
        );
        assert_eq!(oversized, Err(ClipboardImageError::TooLarge));

        let ok = run_clipboard_command_with_timeout(
            "sh",
            &["-c", "printf 'abc'"],
            32,
            Duration::from_secs(2),
        )
        .unwrap();
        assert_eq!(ok, b"abc");
    }
}

use crossterm::{
    cursor::Show,
    event::{DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture},
    execute,
};
use ratatui::DefaultTerminal;
use std::cell::Cell;
use std::io;

pub(crate) struct Screen {
    pub terminal: DefaultTerminal,
}

thread_local! {
    // Set only while a UI adapter future is being polled. A panic there is
    // caught and reported in the interface, so terminal restoration must wait
    // for the normal event-loop exit instead of tearing down raw mode.
    static SUPPRESS_TERMINAL_RESTORE: Cell<bool> = const { Cell::new(false) };
}

pub(crate) struct SuppressTerminalRestore {
    previous: bool,
}

impl SuppressTerminalRestore {
    pub(crate) fn enter() -> Self {
        let previous = SUPPRESS_TERMINAL_RESTORE.with(|flag| flag.replace(true));
        Self { previous }
    }
}

impl Drop for SuppressTerminalRestore {
    fn drop(&mut self) {
        SUPPRESS_TERMINAL_RESTORE.with(|flag| flag.set(self.previous));
    }
}

pub(crate) fn terminal_restore_allowed() -> bool {
    !SUPPRESS_TERMINAL_RESTORE.with(Cell::get)
}

fn restore() {
    let _ = execute!(
        io::stdout(),
        DisableBracketedPaste,
        DisableMouseCapture,
        Show
    );
    let _ = ratatui::try_restore();
}

pub(crate) fn suspend_for_external_editor() -> io::Result<()> {
    use std::io::Write;
    execute!(
        io::stdout(),
        DisableBracketedPaste,
        DisableMouseCapture,
        crossterm::terminal::LeaveAlternateScreen,
        Show
    )?;
    crossterm::terminal::disable_raw_mode()?;
    io::stdout().flush()
}

pub(crate) fn resume_after_external_editor(terminal: &mut DefaultTerminal) -> io::Result<()> {
    use std::io::Write;
    let raw = crossterm::terminal::enable_raw_mode();
    let screen = execute!(
        io::stdout(),
        crossterm::terminal::EnterAlternateScreen,
        EnableBracketedPaste,
        EnableMouseCapture,
        crossterm::cursor::Hide
    );
    let flush = io::stdout().flush();
    let clear = terminal.clear();
    raw.and(screen).and(flush).and(clear)
}

struct RestoreTerminalOnDrop<'a> {
    terminal: Option<&'a mut DefaultTerminal>,
}

impl RestoreTerminalOnDrop<'_> {
    fn restore_now(&mut self) -> io::Result<()> {
        if let Some(terminal) = self.terminal.take() {
            resume_after_external_editor(terminal)
        } else {
            Ok(())
        }
    }
}

impl Drop for RestoreTerminalOnDrop<'_> {
    fn drop(&mut self) {
        if let Some(terminal) = self.terminal.take() {
            let _ = resume_after_external_editor(terminal);
        }
    }
}

pub(crate) fn run_with_suspended_terminal<T>(
    terminal: &mut DefaultTerminal,
    f: impl FnOnce() -> T,
) -> io::Result<T> {
    let mut guard = RestoreTerminalOnDrop {
        terminal: Some(terminal),
    };
    suspend_for_external_editor()?;
    let result = f();
    guard.restore_now()?;
    Ok(result)
}

impl Screen {
    pub fn enter() -> io::Result<Self> {
        let terminal = match ratatui::try_init() {
            Ok(terminal) => terminal,
            Err(error) => {
                restore();
                return Err(error);
            }
        };
        let screen = Self { terminal };
        execute!(io::stdout(), EnableBracketedPaste, EnableMouseCapture)?;
        let original = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if terminal_restore_allowed() {
                restore();
                original(info);
            }
        }));
        Ok(screen)
    }
}
impl Drop for Screen {
    fn drop(&mut self) {
        restore();
    }
}

/// Maximum raw clipboard payload accepted by OSC 52 (`1 MiB`).
pub(crate) const MAX_OSC52_RAW_BYTES: usize = 1024 * 1024;

/// Encode bytes with RFC 4648 standard Base64 (`+`, `/`, `=` padding).
pub(crate) fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let mut chunks = input.chunks_exact(3);
    for chunk in &mut chunks {
        let n = (u32::from(chunk[0]) << 16) | (u32::from(chunk[1]) << 8) | u32::from(chunk[2]);
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
        out.push(TABLE[(n & 0x3f) as usize] as char);
    }
    match chunks.remainder() {
        [a] => {
            let n = u32::from(*a) << 16;
            out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
            out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
            out.push('=');
            out.push('=');
        }
        [a, b] => {
            let n = (u32::from(*a) << 16) | (u32::from(*b) << 8);
            out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
            out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
            out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
            out.push('=');
        }
        _ => {}
    }
    out
}

/// Write an OSC 52 clipboard sequence (`c` selection) to `writer`, wrapping in
/// a tmux DCS passthrough envelope when `in_tmux` is true.
pub(crate) fn write_osc52_clipboard_with_tmux(
    writer: &mut impl io::Write,
    bytes: &[u8],
    in_tmux: bool,
) -> io::Result<()> {
    if bytes.len() > MAX_OSC52_RAW_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "clipboard payload exceeds 1 MiB limit",
        ));
    }
    let encoded = encode_base64(bytes);
    if in_tmux {
        write!(writer, "\x1bPtmux;\x1b\x1b]52;c;{encoded}\x07\x1b\\")?;
    } else {
        write!(writer, "\x1b]52;c;{encoded}\x07")?;
    }
    writer.flush()
}

/// Write an OSC 52 clipboard sequence to `stdout`, detecting `$TMUX` automatically.
pub(crate) fn write_osc52_clipboard(bytes: &[u8]) -> io::Result<()> {
    let in_tmux = std::env::var_os("TMUX").is_some_and(|v| !v.is_empty());
    let mut stdout = io::stdout().lock();
    write_osc52_clipboard_with_tmux(&mut stdout, bytes, in_tmux)
}

/// User-configurable terminal desktop notification mode (`/notify`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum NotificationMode {
    #[default]
    Auto,
    Osc9,
    Osc777,
    Bel,
    Off,
}

impl NotificationMode {
    /// Initialize from `TARS_NOTIFY` environment variable value (`Some("0")` -> `Off`).
    pub(crate) fn from_env_value(val: Option<&str>) -> Self {
        if val.is_some_and(|v| v.trim() == "0") {
            Self::Off
        } else {
            Self::Auto
        }
    }

    /// Initialize from the process `TARS_NOTIFY` environment variable.
    pub(crate) fn from_env() -> Self {
        Self::from_env_value(std::env::var("TARS_NOTIFY").ok().as_deref())
    }

    /// Parse a `/notify` argument (`auto`, `osc9`, `osc777`, `bel`, `off`).
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "osc9" => Some(Self::Osc9),
            "osc777" => Some(Self::Osc777),
            "bel" => Some(Self::Bel),
            "off" => Some(Self::Off),
            _ => None,
        }
    }

    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Osc9 => "osc9",
            Self::Osc777 => "osc777",
            Self::Bel => "bel",
            Self::Off => "off",
        }
    }

    /// Resolve to a concrete terminal protocol, or `None` when disabled.
    pub(crate) fn resolve(self) -> Option<NotificationProtocol> {
        match self {
            Self::Auto => Some(NotificationProtocol::detect()),
            Self::Osc9 => Some(NotificationProtocol::Osc9),
            Self::Osc777 => Some(NotificationProtocol::Osc777),
            Self::Bel => Some(NotificationProtocol::Bel),
            Self::Off => None,
        }
    }
}

/// Concrete terminal escape protocol used for desktop notifications.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NotificationProtocol {
    Osc9,
    Osc777,
    Bel,
}

impl NotificationProtocol {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Osc9 => "osc9",
            Self::Osc777 => "osc777",
            Self::Bel => "bel",
        }
    }

    /// Detect the best terminal notification protocol from terminal environment variables.
    pub(crate) fn detect_from_env(
        term_program: Option<&str>,
        kitty_window_id: Option<&str>,
        vte_version: Option<&str>,
    ) -> Self {
        if let Some(tp) = term_program.map(str::trim)
            && (tp.eq_ignore_ascii_case("iTerm.app")
                || tp.eq_ignore_ascii_case("WezTerm")
                || tp.eq_ignore_ascii_case("ghostty"))
        {
            return Self::Osc9;
        }
        if kitty_window_id.is_some_and(|v| !v.trim().is_empty())
            || vte_version.is_some_and(|v| !v.trim().is_empty())
        {
            return Self::Osc777;
        }
        Self::Bel
    }

    /// Detect the notification protocol from the current process environment.
    pub(crate) fn detect() -> Self {
        let term_program = std::env::var("TERM_PROGRAM").ok();
        let kitty_window_id = std::env::var("KITTY_WINDOW_ID").ok();
        let vte_version = std::env::var("VTE_VERSION").ok();
        Self::detect_from_env(
            term_program.as_deref(),
            kitty_window_id.as_deref(),
            vte_version.as_deref(),
        )
    }
}

/// Strip all control characters (`\x1b`, `\x07`, `\r`, `\n`, C0/C1) and clamp to `max_chars`.
pub(crate) fn sanitize_notification_text(raw: &str, max_chars: usize) -> String {
    raw.chars()
        .filter(|c| !c.is_control())
        .take(max_chars)
        .collect()
}

/// Write a terminal desktop notification sequence to `writer`, wrapping OSC payloads
/// in a `$TMUX` DCS passthrough envelope when `in_tmux` is true.
pub(crate) fn write_terminal_notification_with_tmux(
    writer: &mut impl io::Write,
    protocol: NotificationProtocol,
    title: &str,
    body: &str,
    in_tmux: bool,
) -> io::Result<()> {
    const MAX_TITLE_CHARS: usize = 64;
    const MAX_BODY_CHARS: usize = 200;

    match protocol {
        NotificationProtocol::Osc9 => {
            let clean_title = sanitize_notification_text(title, MAX_TITLE_CHARS);
            let clean_body = sanitize_notification_text(body, MAX_BODY_CHARS);
            if in_tmux {
                write!(
                    writer,
                    "\x1bPtmux;\x1b\x1b]9;{clean_title}: {clean_body}\x07\x1b\\"
                )?;
            } else {
                write!(writer, "\x1b]9;{clean_title}: {clean_body}\x07")?;
            }
        }
        NotificationProtocol::Osc777 => {
            let clean_title = sanitize_notification_text(title, MAX_TITLE_CHARS).replace(';', ":");
            let clean_body = sanitize_notification_text(body, MAX_BODY_CHARS);
            if in_tmux {
                write!(
                    writer,
                    "\x1bPtmux;\x1b\x1b]777;notify;{clean_title};{clean_body}\x07\x1b\\"
                )?;
            } else {
                write!(writer, "\x1b]777;notify;{clean_title};{clean_body}\x07")?;
            }
        }
        NotificationProtocol::Bel => {
            writer.write_all(b"\x07")?;
        }
    }
    writer.flush()
}

/// Emit a terminal desktop notification to `stdout` when running in a non-test TTY.
#[cfg_attr(test, allow(dead_code, unused_variables))]
pub(crate) fn write_terminal_notification(
    protocol: NotificationProtocol,
    title: &str,
    body: &str,
) -> io::Result<()> {
    #[cfg(not(test))]
    {
        use std::io::IsTerminal;
        if !io::stdout().is_terminal() {
            return Ok(());
        }
        let in_tmux = std::env::var_os("TMUX").is_some_and(|v| !v.is_empty());
        let mut stdout = io::stdout().lock();
        write_terminal_notification_with_tmux(&mut stdout, protocol, title, body, in_tmux)
    }
    #[cfg(test)]
    {
        Ok(())
    }
}

struct RawModeGuard {
    restore: bool,
}

impl RawModeGuard {
    fn enter() -> io::Result<Self> {
        let was_raw = crossterm::terminal::is_raw_mode_enabled().unwrap_or(false);
        if !was_raw {
            crossterm::terminal::enable_raw_mode()?;
        }
        Ok(Self { restore: !was_raw })
    }
}

impl Drop for RawModeGuard {
    fn drop(&mut self) {
        if self.restore {
            let _ = crossterm::terminal::disable_raw_mode();
        }
    }
}

fn read_secret_loop(
    mut next_event: impl FnMut() -> io::Result<crossterm::event::Event>,
) -> io::Result<String> {
    use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};

    let mut secret = String::new();
    loop {
        let event = match next_event() {
            Ok(event) => event,
            Err(err) => {
                secret.clear();
                return Err(err);
            }
        };
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => match key.code {
                KeyCode::Enter => return Ok(secret),
                KeyCode::Esc => {
                    secret.clear();
                    return Err(io::Error::new(
                        io::ErrorKind::Interrupted,
                        "secret entry cancelled",
                    ));
                }
                KeyCode::Char('c' | 'C') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    secret.clear();
                    return Err(io::Error::new(
                        io::ErrorKind::Interrupted,
                        "secret entry cancelled",
                    ));
                }
                KeyCode::Char('\u{0003}') => {
                    secret.clear();
                    return Err(io::Error::new(
                        io::ErrorKind::Interrupted,
                        "secret entry cancelled",
                    ));
                }
                KeyCode::Backspace => {
                    secret.pop();
                }
                KeyCode::Char(ch)
                    if !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                        && !ch.is_control() =>
                {
                    secret.push(ch);
                }
                _ => {}
            },
            Event::Paste(text) => {
                secret.extend(text.chars().filter(|ch| !matches!(ch, '\r' | '\n')));
            }
            _ => {}
        }
    }
}

pub(crate) fn read_secret_from_tty(prompt: &str) -> io::Result<String> {
    use std::io::{IsTerminal, Write};
    if !io::stdin().is_terminal() {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "interactive terminal is required to read a secret",
        ));
    }
    let result = {
        let _raw_guard = RawModeGuard::enter()?;
        {
            let mut stderr = io::stderr().lock();
            stderr.write_all(prompt.as_bytes())?;
            stderr.flush()?;
        }
        read_secret_loop(crossterm::event::read)
    };
    let mut stderr = io::stderr().lock();
    let _ = stderr.write_all(b"\n");
    let _ = stderr.flush();
    result
}

/// Parse an OSC 11 terminal background color response (`\x1b]11;rgb:RRRR/GGGG/BBBB\x07`
/// or `\x1b]11;rgb:RR/GG/BB\x1b\\`), returning `Some(true)` for dark backgrounds,
/// `Some(false)` for light backgrounds, and `None` for invalid or incomplete sequences.
pub(crate) fn parse_osc11_luminance(response: &[u8]) -> Option<bool> {
    let prefix = b"\x1b]11;";
    let start = response.windows(prefix.len()).position(|w| w == prefix)?;
    let after = &response[start + prefix.len()..];
    let bel_pos = after.iter().position(|&b| b == b'\x07');
    let st_pos = after.windows(2).position(|w| w == b"\x1b\\");
    let end = match (bel_pos, st_pos) {
        (Some(a), Some(b)) => a.min(b),
        (Some(a), None) => a,
        (None, Some(b)) => b,
        (None, None) => return None,
    };
    let payload = std::str::from_utf8(&after[..end]).ok()?;
    let rgb = payload
        .strip_prefix("rgb:")
        .or_else(|| payload.strip_prefix("RGB:"))?;
    let mut parts = rgb.split('/');
    let r = parse_osc11_component(parts.next()?)?;
    let g = parse_osc11_component(parts.next()?)?;
    let b = parse_osc11_component(parts.next()?)?;
    if parts.next().is_some() {
        return None;
    }
    let luminance = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    Some(luminance < 0.5)
}

fn parse_osc11_component(hex: &str) -> Option<f64> {
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    match hex.len() {
        2 => u8::from_str_radix(hex, 16)
            .ok()
            .map(|v| f64::from(v) / 255.0),
        4 => u16::from_str_radix(hex, 16)
            .ok()
            .map(|v| f64::from(v) / 65535.0),
        _ => None,
    }
}

#[cfg_attr(not(test), allow(dead_code))]
fn append_probe_event_bytes(buf: &mut Vec<u8>, event: &crossterm::event::Event) {
    use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};

    let Event::Key(key) = event else {
        return;
    };
    if key.kind == KeyEventKind::Release {
        return;
    }
    match key.code {
        KeyCode::Esc => buf.push(b'\x1b'),
        KeyCode::Char(c) if key.modifiers.contains(KeyModifiers::ALT) => {
            buf.push(b'\x1b');
            let mut tmp = [0u8; 4];
            buf.extend_from_slice(c.encode_utf8(&mut tmp).as_bytes());
        }
        KeyCode::Char('g' | 'G') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            buf.push(b'\x07');
        }
        KeyCode::Char(c)
            if !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
        {
            let mut tmp = [0u8; 4];
            buf.extend_from_slice(c.encode_utf8(&mut tmp).as_bytes());
        }
        _ => {}
    }
}

/// Parse `COLORFGBG` (`"fg;bg"` or `"fg;...;bg"`) returning `Some(true)` for dark
/// backgrounds (`0..=6` or `8`), `Some(false)` for light (`7` or `9..=15`), else `None`.
#[cfg_attr(test, allow(dead_code))]
pub(crate) fn parse_colorfgbg_dark(value: &str) -> Option<bool> {
    let bg: u8 = value.trim().rsplit(';').next()?.trim().parse().ok()?;
    match bg {
        0..=6 | 8 => Some(true),
        7 | 9..=15 => Some(false),
        _ => None,
    }
}

/// Probe the terminal background polarity via OSC 11 (`\x1b]11;?\x07`) with a
/// bounded `timeout` and `COLORFGBG` fallback, returning `Some(true)` for dark,
/// `Some(false)` for light, or `None` on non-TTY, test environments, timeout, or I/O error.
#[cfg_attr(test, allow(dead_code, unused_variables))]
pub(crate) fn probe_terminal_dark(timeout: std::time::Duration) -> Option<bool> {
    #[cfg(test)]
    {
        None
    }
    #[cfg(not(test))]
    {
        use std::io::{IsTerminal, Write};
        use std::time::{Duration, Instant};

        if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
            return None;
        }
        let mut parsed = None;
        if let Ok(_raw_guard) = RawModeGuard::enter() {
            let sent = {
                let mut stdout = io::stdout().lock();
                stdout.write_all(b"\x1b]11;?\x07").is_ok() && stdout.flush().is_ok()
            };
            if sent {
                let deadline = Instant::now() + timeout;
                let mut buf = Vec::with_capacity(64);

                loop {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        break;
                    }
                    match crossterm::event::poll(remaining) {
                        Ok(true) => match crossterm::event::read() {
                            Ok(event) => {
                                append_probe_event_bytes(&mut buf, &event);
                                if let Some(is_dark) = parse_osc11_luminance(&buf) {
                                    parsed = Some(is_dark);
                                    break;
                                }
                                if buf.len() >= 256 {
                                    break;
                                }
                            }
                            Err(_) => break,
                        },
                        Ok(false) | Err(_) => break,
                    }
                }

                // Drain residual or late-arriving OSC bytes so EventStream never treats them as keys.
                let drain_window = if parsed.is_some() {
                    Duration::from_millis(2)
                } else {
                    Duration::from_millis(10)
                };
                let drain_deadline = Instant::now() + drain_window;
                loop {
                    let rem = drain_deadline.saturating_duration_since(Instant::now());
                    if rem.is_zero() {
                        break;
                    }
                    match crossterm::event::poll(rem) {
                        Ok(true) => {
                            if crossterm::event::read().is_err() {
                                break;
                            }
                        }
                        _ => break,
                    }
                }
            }
        }

        parsed.or_else(|| {
            std::env::var("COLORFGBG")
                .ok()
                .and_then(|val| parse_colorfgbg_dark(&val))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{
        MAX_OSC52_RAW_BYTES, Screen, SuppressTerminalRestore, encode_base64,
        terminal_restore_allowed, write_osc52_clipboard_with_tmux,
    };
    use std::io;

    #[test]
    fn suppression_guard_toggles_only_for_its_scope() {
        assert!(terminal_restore_allowed());
        {
            let _guard = SuppressTerminalRestore::enter();
            assert!(!terminal_restore_allowed());
        }
        assert!(terminal_restore_allowed());
    }

    #[test]
    #[ignore = "requires a real PTY; run with --test-threads=1"]
    fn caught_job_panic_keeps_raw_mode_until_normal_exit() {
        let _screen = Screen::enter().unwrap();
        let result = std::panic::catch_unwind(|| {
            let _guard = SuppressTerminalRestore::enter();
            panic!("controlled job panic");
        });
        assert!(result.is_err());
        assert!(
            crossterm::terminal::is_raw_mode_enabled().unwrap(),
            "a caught job panic must not restore the terminal"
        );
    }

    #[test]
    #[ignore = "requires a real PTY; run with --test-threads=1"]
    fn restore_after_unwind_and_error() {
        let result = std::panic::catch_unwind(|| {
            let _screen = Screen::enter().unwrap();
            assert!(crossterm::terminal::is_raw_mode_enabled().unwrap());
            panic!("controlled terminal unwind");
        });
        assert!(result.is_err());
        assert!(!crossterm::terminal::is_raw_mode_enabled().unwrap());
        let result: std::io::Result<()> = (|| {
            let _screen = Screen::enter()?;
            Err(std::io::Error::other("controlled terminal error"))
        })();
        assert!(result.is_err());
        assert!(!crossterm::terminal::is_raw_mode_enabled().unwrap());
    }

    #[test]
    fn encode_base64_matches_rfc4648_test_vectors_and_utf8() {
        assert_eq!(encode_base64(b""), "");
        assert_eq!(encode_base64(b"f"), "Zg==");
        assert_eq!(encode_base64(b"fo"), "Zm8=");
        assert_eq!(encode_base64(b"foo"), "Zm9v");
        assert_eq!(encode_base64(b"foob"), "Zm9vYg==");
        assert_eq!(encode_base64(b"fooba"), "Zm9vYmE=");
        assert_eq!(encode_base64(b"foobar"), "Zm9vYmFy");
        assert_eq!(encode_base64(&[0x00, 0xff, 0x80, 0x7f]), "AP+Afw==");
        // UTF-8 CJK + emoji ("你好")
        assert_eq!(encode_base64("你好".as_bytes()), "5L2g5aW9");
    }

    #[test]
    fn write_osc52_clipboard_formats_standard_and_tmux_sequences() {
        let mut std_out = Vec::new();
        write_osc52_clipboard_with_tmux(&mut std_out, b"hello", false).unwrap();
        assert_eq!(std_out, b"\x1b]52;c;aGVsbG8=\x07");

        let mut tmux_out = Vec::new();
        write_osc52_clipboard_with_tmux(&mut tmux_out, b"hello", true).unwrap();
        assert_eq!(tmux_out, b"\x1bPtmux;\x1b\x1b]52;c;aGVsbG8=\x07\x1b\\");
    }

    #[test]
    fn write_osc52_clipboard_rejects_payload_exceeding_one_mib() {
        let exact = vec![b'a'; MAX_OSC52_RAW_BYTES];
        let mut ok_buf = Vec::new();
        write_osc52_clipboard_with_tmux(&mut ok_buf, &exact, false).unwrap();
        assert!(ok_buf.starts_with(b"\x1b]52;c;"));
        assert!(ok_buf.ends_with(b"\x07"));

        let oversized = vec![b'a'; MAX_OSC52_RAW_BYTES + 1];
        let mut err_buf = Vec::new();
        let err = write_osc52_clipboard_with_tmux(&mut err_buf, &oversized, false).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(err.to_string().contains("1 MiB"));
        assert!(err_buf.is_empty());
    }

    #[test]
    fn read_secret_loop_collects_keystrokes_paste_and_backspace_until_enter() {
        use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
        use std::collections::VecDeque;

        let mut events = VecDeque::from([
            Ok(Event::Key(KeyEvent::new(
                KeyCode::Char('s'),
                KeyModifiers::NONE,
            ))),
            Ok(Event::Key(KeyEvent::new_with_kind(
                KeyCode::Char('x'),
                KeyModifiers::NONE,
                KeyEventKind::Release,
            ))),
            Ok(Event::Key(KeyEvent::new(
                KeyCode::Char('k'),
                KeyModifiers::NONE,
            ))),
            Ok(Event::Key(KeyEvent::new(
                KeyCode::Char('z'),
                KeyModifiers::NONE,
            ))),
            Ok(Event::Key(KeyEvent::new(
                KeyCode::Backspace,
                KeyModifiers::NONE,
            ))),
            Ok(Event::Key(KeyEvent::new(
                KeyCode::Char('-'),
                KeyModifiers::NONE,
            ))),
            Ok(Event::Paste("abc\r\ndef\n".to_owned())),
            Ok(Event::Key(KeyEvent::new(
                KeyCode::Char('A'),
                KeyModifiers::SHIFT,
            ))),
            Ok(Event::Key(KeyEvent::new(
                KeyCode::Char('l'),
                KeyModifiers::CONTROL,
            ))),
            Ok(Event::Key(KeyEvent::new(
                KeyCode::Enter,
                KeyModifiers::NONE,
            ))),
        ]);

        let secret = super::read_secret_loop(|| {
            events
                .pop_front()
                .unwrap_or_else(|| Err(io::Error::other("eof")))
        })
        .unwrap();
        assert_eq!(secret, "sk-abcdefA");
    }

    #[test]
    fn read_secret_loop_returns_interrupted_on_ctrl_c_and_esc() {
        use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
        use std::collections::VecDeque;

        let mut ctrl_c_events = VecDeque::from([
            Ok(Event::Key(KeyEvent::new(
                KeyCode::Char('s'),
                KeyModifiers::NONE,
            ))),
            Ok(Event::Key(KeyEvent::new(
                KeyCode::Char('c'),
                KeyModifiers::CONTROL,
            ))),
        ]);
        let err = super::read_secret_loop(|| ctrl_c_events.pop_front().unwrap()).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);

        let mut esc_events = VecDeque::from([
            Ok(Event::Key(KeyEvent::new(
                KeyCode::Char('s'),
                KeyModifiers::NONE,
            ))),
            Ok(Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))),
        ]);
        let err = super::read_secret_loop(|| esc_events.pop_front().unwrap()).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);
    }

    #[test]
    fn read_secret_from_tty_rejects_non_terminal_without_hanging() {
        if !std::io::IsTerminal::is_terminal(&io::stdin()) {
            let err = super::read_secret_from_tty("Key: ").unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::Unsupported);
        }
    }

    #[test]
    fn notification_protocol_detection_matches_supported_terminals() {
        use super::{NotificationMode, NotificationProtocol};

        assert_eq!(
            NotificationProtocol::detect_from_env(Some("iTerm.app"), None, None),
            NotificationProtocol::Osc9
        );
        assert_eq!(
            NotificationProtocol::detect_from_env(Some("wezterm"), Some("1"), None),
            NotificationProtocol::Osc9
        );
        assert_eq!(
            NotificationProtocol::detect_from_env(Some("Ghostty"), None, Some("7000")),
            NotificationProtocol::Osc9
        );
        assert_eq!(
            NotificationProtocol::detect_from_env(None, Some("42"), None),
            NotificationProtocol::Osc777
        );
        assert_eq!(
            NotificationProtocol::detect_from_env(Some("Apple_Terminal"), None, Some("6800")),
            NotificationProtocol::Osc777
        );
        assert_eq!(
            NotificationProtocol::detect_from_env(Some("Apple_Terminal"), Some(""), Some(" ")),
            NotificationProtocol::Bel
        );
        assert_eq!(
            NotificationProtocol::detect_from_env(None, None, None),
            NotificationProtocol::Bel
        );

        assert_eq!(
            NotificationMode::from_env_value(Some("0")),
            NotificationMode::Off
        );
        assert_eq!(
            NotificationMode::from_env_value(Some("1")),
            NotificationMode::Auto
        );
        assert_eq!(
            NotificationMode::from_env_value(None),
            NotificationMode::Auto
        );
    }

    #[test]
    fn terminal_notification_sanitizes_controls_and_wraps_tmux_dcs() {
        use super::{
            NotificationProtocol, sanitize_notification_text, write_terminal_notification_with_tmux,
        };

        assert_eq!(
            sanitize_notification_text("hi\x1b]9;pwn\x07\r\nthere", 50),
            "hi]9;pwnthere"
        );
        assert_eq!(sanitize_notification_text("abcdef", 3), "abc");

        let mut buf = Vec::new();
        write_terminal_notification_with_tmux(
            &mut buf,
            NotificationProtocol::Osc9,
            "TA\x1bRS",
            "Done\x07\nnow",
            false,
        )
        .unwrap();
        assert_eq!(buf, b"\x1b]9;TARS: Donenow\x07");

        buf.clear();
        write_terminal_notification_with_tmux(
            &mut buf,
            NotificationProtocol::Osc9,
            "TARS",
            "Approval needed",
            true,
        )
        .unwrap();
        assert_eq!(buf, b"\x1bPtmux;\x1b\x1b]9;TARS: Approval needed\x07\x1b\\");

        buf.clear();
        write_terminal_notification_with_tmux(
            &mut buf,
            NotificationProtocol::Osc777,
            "TARS;x",
            "Turn\x1b[31m completed\x07",
            false,
        )
        .unwrap();
        assert_eq!(buf, b"\x1b]777;notify;TARS:x;Turn[31m completed\x07");

        buf.clear();
        write_terminal_notification_with_tmux(
            &mut buf,
            NotificationProtocol::Osc777,
            "TARS",
            "Turn completed",
            true,
        )
        .unwrap();
        assert_eq!(
            buf,
            b"\x1bPtmux;\x1b\x1b]777;notify;TARS;Turn completed\x07\x1b\\"
        );

        buf.clear();
        write_terminal_notification_with_tmux(
            &mut buf,
            NotificationProtocol::Bel,
            "TARS",
            "Turn completed",
            true,
        )
        .unwrap();
        assert_eq!(buf, b"\x07");
    }

    #[test]
    fn parse_osc11_luminance_parses_dark_light_hex_and_terminators() {
        use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};

        // 4-hex dark & light with BEL and ST terminators.
        assert_eq!(
            super::parse_osc11_luminance(b"\x1b]11;rgb:1e1e/1e1e/2e2e\x07"),
            Some(true)
        );
        assert_eq!(
            super::parse_osc11_luminance(b"\x1b]11;rgb:ffff/ffff/ffff\x1b\\"),
            Some(false)
        );
        // 2-hex dark & light, plus prefix noise before OSC 11.
        assert_eq!(
            super::parse_osc11_luminance(b"noise\x1b]11;rgb:00/00/00\x07"),
            Some(true)
        );
        assert_eq!(
            super::parse_osc11_luminance(b"\x1b]11;rgb:f5/f0/e6\x1b\\"),
            Some(false)
        );
        // Incomplete, wrong OSC, or malformed RGB.
        assert_eq!(
            super::parse_osc11_luminance(b"\x1b]11;rgb:1e1e/1e1e/2e2e"),
            None
        );
        assert_eq!(
            super::parse_osc11_luminance(b"\x1b]10;rgb:0000/0000/0000\x07"),
            None
        );
        assert_eq!(
            super::parse_osc11_luminance(b"\x1b]11;rgb:zzzz/0000/0000\x07"),
            None
        );
        assert_eq!(
            super::parse_osc11_luminance(b"\x1b]11;rgb:123/456/789\x07"),
            None
        );

        // Reconstruct OSC 11 payload from crossterm key chunks (`Alt+]`, chars, `Ctrl+g`).
        let mut reconstructed = Vec::new();
        super::append_probe_event_bytes(
            &mut reconstructed,
            &Event::Key(KeyEvent::new(KeyCode::Char(']'), KeyModifiers::ALT)),
        );
        for ch in "11;rgb:fa/fa/fa".chars() {
            super::append_probe_event_bytes(
                &mut reconstructed,
                &Event::Key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE)),
            );
        }
        super::append_probe_event_bytes(
            &mut reconstructed,
            &Event::Key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL)),
        );
        assert_eq!(super::parse_osc11_luminance(&reconstructed), Some(false));

        let mut st_reconstructed = Vec::new();
        super::append_probe_event_bytes(
            &mut st_reconstructed,
            &Event::Key(KeyEvent::new(KeyCode::Char(']'), KeyModifiers::ALT)),
        );
        for ch in "11;rgb:1010/1212/1414".chars() {
            super::append_probe_event_bytes(
                &mut st_reconstructed,
                &Event::Key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE)),
            );
        }
        super::append_probe_event_bytes(
            &mut st_reconstructed,
            &Event::Key(KeyEvent::new(KeyCode::Char('\\'), KeyModifiers::ALT)),
        );
        assert_eq!(super::parse_osc11_luminance(&st_reconstructed), Some(true));
    }

    #[test]
    fn parse_colorfgbg_dark_handles_light_dark_and_invalid_values() {
        assert_eq!(super::parse_colorfgbg_dark("0;15"), Some(false));
        assert_eq!(super::parse_colorfgbg_dark("15;7"), Some(false));
        assert_eq!(super::parse_colorfgbg_dark("0;default;15"), Some(false));
        assert_eq!(super::parse_colorfgbg_dark("15;0"), Some(true));
        assert_eq!(super::parse_colorfgbg_dark("7;8"), Some(true));
        assert_eq!(super::parse_colorfgbg_dark("invalid"), None);
    }
}

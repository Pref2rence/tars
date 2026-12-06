use super::{
    MAX_OSC52_RAW_BYTES, Screen, SuppressTerminalRestore, encode_base64, terminal_restore_allowed,
    write_osc52_clipboard_with_tmux,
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

use super::*;
use std::path::PathBuf;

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
    assert_eq!(
        parse_pasted_path_tokens(r"C:\Users\demo\shot.png  \\server\share\two.webp"),
        Some(vec![
            r"C:\Users\demo\shot.png".into(),
            r"\\server\share\two.webp".into(),
        ])
    );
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
    #[cfg(unix)]
    {
        assert_eq!(
            resolve_local_path("file:///tmp/my%20shot.png", None),
            Some(PathBuf::from("/tmp/my shot.png"))
        );
        assert_eq!(
            resolve_local_path("file://localhost/tmp/a.png", None),
            Some(PathBuf::from("/tmp/a.png"))
        );
    }
    #[cfg(windows)]
    {
        assert_eq!(
            resolve_local_path("file:///C:/tmp/my%20shot.png", None),
            Some(PathBuf::from("C:/tmp/my shot.png"))
        );
        assert_eq!(
            resolve_local_path("file://localhost/C:/tmp/a.png", None),
            Some(PathBuf::from("C:/tmp/a.png"))
        );
    }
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

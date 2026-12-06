use super::{
    PreparedPrintInput, PrintCommand, PrintInputError, is_print_invocation, prepare_print_input,
};
use std::ffi::OsString;
use std::io::Cursor;

fn os(args: &[&str]) -> Vec<OsString> {
    args.iter().map(OsString::from).collect()
}

#[test]
fn print_routing_respects_value_flags_and_double_dash() {
    assert!(is_print_invocation(&os(&["-p", "hi"])));
    assert!(is_print_invocation(&os(&["--profile", "fast", "-p", "hi"])));
    assert!(is_print_invocation(&os(&["--print", "--help"])));
    assert!(is_print_invocation(&os(&["-p", "--", "-leading"])));

    // `-p` consumed as a flag value or after `--` does not trigger print mode.
    assert!(!is_print_invocation(&os(&["demo", "--save", "-p"])));
    assert!(!is_print_invocation(&os(&["--config", "-p"])));
    assert!(!is_print_invocation(&os(&["--", "-p"])));
    assert!(!is_print_invocation(&os(&["--profile", "fast"])));
}

#[test]
fn print_parser_handles_transient_resume_double_dash_and_rejections() {
    // Double-dash allows leading-dash positional prompt.
    let cmd = PrintCommand::parse(&os(&[
        "--no-config",
        "--provider",
        "openai-chat",
        "--model",
        "m",
        "-p",
        "--",
        "-leading-dash",
    ]))
    .unwrap();
    match cmd {
        PrintCommand::Transient(opts) => {
            assert_eq!(opts.positional.as_deref(), Some("-leading-dash"));
        }
        _ => panic!("expected transient"),
    }

    // `-p -- --help` treats `--help` as positional prompt, not help flag.
    let cmd = PrintCommand::parse(&os(&[
        "--no-config",
        "--provider",
        "openai-chat",
        "--model",
        "m",
        "-p",
        "--",
        "--help",
    ]))
    .unwrap();
    assert!(matches!(cmd, PrintCommand::Transient(_)));

    // `-p --help` returns Help.
    assert!(matches!(
        PrintCommand::parse(&os(&["-p", "--help"])).unwrap(),
        PrintCommand::Help
    ));

    // Counterexamples (exit 2):
    for (args, expected) in [
        (vec!["-p", "a", "b"], "unexpected positional argument: b"),
        (
            vec!["-p", "a", "--input", "b"],
            "positional prompt and --input are mutually exclusive",
        ),
        (
            vec!["-p", "a", "--stdin"],
            "positional prompt and --stdin are mutually exclusive",
        ),
        (
            vec!["-p", "-c", "--resume", "abc"],
            "-c and --resume are mutually exclusive",
        ),
        (
            vec!["-p", "--no-config", "-c"],
            "--store is required with --no-config",
        ),
        (
            vec!["-p", "--store", "/tmp/s", "hi"],
            "option --store can only be used with --continue or --resume",
        ),
        (
            vec!["-p", "--trust-workspace-rules", "hi"],
            "option --trust-workspace-rules can only be used with --continue or --resume",
        ),
        (
            vec!["-p", "-c", "--store", "/tmp/s", "--provider", "openai-chat"],
            "option --provider cannot be used with --continue/--resume",
        ),
        (
            vec![
                "-p",
                "--resume",
                "abc",
                "--store",
                "/tmp/s",
                "--workspace",
                ".",
            ],
            "option --workspace cannot be used with --continue/--resume",
        ),
        (vec!["-p", "-p"], "duplicate option: -p"),
        (vec!["-p", "--bogus"], "unknown option: --bogus"),
    ] {
        let err = PrintCommand::parse(&os(&args)).err().expect("must fail");
        assert!(err.is_argument());
        assert!(
            err.message().contains(expected),
            "args={args:?}: expected '{expected}' in '{}'",
            err.message()
        );
    }
}

#[test]
fn prepare_print_input_combines_piped_stdin_and_rejects_blank() {
    // Piped stdin without positional -> uses stdin, disables stdio approvals.
    let mut r = Cursor::new(b"hello\n");
    assert_eq!(
        prepare_print_input(None, None, false, false, false, &mut r),
        Ok(PreparedPrintInput {
            input: Some("hello\n".into()),
            used_stdin_input: true,
        })
    );

    // Piped stdin + positional -> "<prompt>\n\n<stdin>".
    let mut r = Cursor::new(b"diff");
    assert_eq!(
        prepare_print_input(Some("review".into()), None, false, false, false, &mut r),
        Ok(PreparedPrintInput {
            input: Some("review\n\ndiff".into()),
            used_stdin_input: true,
        })
    );

    // Blank piped stdin + positional -> positional only, still marks used_stdin_input = true.
    let mut r = Cursor::new(b"   \n");
    assert_eq!(
        prepare_print_input(Some("review".into()), None, false, false, false, &mut r),
        Ok(PreparedPrintInput {
            input: Some("review".into()),
            used_stdin_input: true,
        })
    );

    // Empty piped stdin + no positional + no image -> Argument error (exit 2).
    let mut r = Cursor::new(b"   ");
    assert_eq!(
        prepare_print_input(None, None, false, false, false, &mut r),
        Err(PrintInputError::Argument("input must not be blank"))
    );

    // Empty piped stdin + image -> allowed.
    let mut r = Cursor::new(b"");
    assert_eq!(
        prepare_print_input(None, None, false, true, false, &mut r),
        Ok(PreparedPrintInput {
            input: None,
            used_stdin_input: true,
        })
    );

    // TTY with nothing -> Argument error (exit 2).
    let mut r = Cursor::new(b"");
    assert_eq!(
        prepare_print_input(None, None, false, false, true, &mut r),
        Err(PrintInputError::Argument(
            "provide a prompt argument, --input, --stdin, or --image"
        ))
    );

    // Non-UTF-8 piped stdin -> Io error (exit 1).
    let mut r = Cursor::new([0xff, 0xfe]);
    assert_eq!(
        prepare_print_input(None, None, false, false, false, &mut r),
        Err(PrintInputError::Io("cannot read UTF-8 stdin"))
    );
}

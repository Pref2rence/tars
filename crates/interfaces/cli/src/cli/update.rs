//! Consent-gated self-upgrade command (`tars update [--yes]`).
//!
//! Version discovery, checksum verification, archive extraction, and atomic
//! binary replacement live in [`engine`]; this module handles CLI argument
//! parsing, terminal confirmation, and output formatting.

mod engine;

use super::configuration::CliError;
use super::io::output;
use engine::{
    DownloadProgress, SelfUpdateError, UpdateCheck, UpdateOutcome, apply_update_with_progress,
    check_for_update, verify_install_target_writable,
};
use std::ffi::OsString;
use std::future::Future;
use std::io::{self, BufRead, IsTerminal, Write};
use std::process::ExitCode;
use std::time::{Duration, Instant};
use tars_governance::escape_untrusted_text;

pub(super) const HELP: &str = "Update tars to the latest release

Usage: tars update [--yes]

Options:
  --yes          Confirm download and installation without prompting
  -h, --help     Show this help

Checks the latest release redirect from github.com/Pref2rence/tars, verifies
SHA256SUMS.txt, validates the extracted binary with --version, and atomically
replaces the current tars executable. Never reads config.toml or credentials.
A non-interactive run without --yes refuses before downloading the archive.
";

pub(super) struct UpdateCommand {
    pub(super) yes: bool,
}

impl UpdateCommand {
    pub(super) fn parse(args: &[OsString]) -> Result<Self, CliError> {
        let mut yes = false;
        for arg in args {
            let flag = arg.to_str().ok_or("option must be UTF-8")?;
            match flag {
                "--yes" => {
                    if yes {
                        return Err(CliError::argument("duplicate option: --yes"));
                    }
                    yes = true;
                }
                other if other.starts_with('-') => {
                    return Err(CliError::argument(format!(
                        "unknown option: {}",
                        escape_untrusted_text(other)
                    )));
                }
                other => {
                    return Err(CliError::argument(format!(
                        "unexpected argument: {}",
                        escape_untrusted_text(other)
                    )));
                }
            }
        }
        Ok(Self { yes })
    }
}

pub(super) fn run(command: UpdateCommand) -> ExitCode {
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            return command_failure(CliError::configuration(format!(
                "could not start the update runtime: {error}"
            )));
        }
    };
    let interactive = io::stdin().is_terminal();
    let stderr_tty = io::stderr().is_terminal();
    let result = runtime.block_on(execute_update(
        command.yes,
        interactive,
        check_for_update,
        verify_install_target_writable,
        confirm,
        |check| async move {
            let mut progress = ProgressPrinter::new(&check.latest_tag, check.target, stderr_tty);
            if !stderr_tty {
                let _ = writeln!(
                    io::stderr().lock(),
                    "Downloading tars {} ({})...",
                    check.latest_tag,
                    check.target
                );
            }
            let result = apply_update_with_progress(&check, |snapshot| {
                progress.update(snapshot);
            })
            .await;
            progress.finish();
            result
        },
    ));
    match result {
        Ok(message) => output(&message),
        Err(error) => command_failure(error),
    }
}

async fn execute_update<FCheck, CheckFut, FWritable, FConfirm, FApply, ApplyFut>(
    yes: bool,
    interactive: bool,
    check_fn: FCheck,
    writable_fn: FWritable,
    confirm_fn: FConfirm,
    apply_fn: FApply,
) -> Result<String, CliError>
where
    FCheck: FnOnce() -> CheckFut,
    CheckFut: Future<Output = Result<UpdateCheck, SelfUpdateError>>,
    FWritable: FnOnce(&std::path::Path) -> Result<(), SelfUpdateError>,
    FConfirm: FnOnce(&str) -> io::Result<bool>,
    FApply: FnOnce(UpdateCheck) -> ApplyFut,
    ApplyFut: Future<Output = Result<UpdateOutcome, SelfUpdateError>>,
{
    let check = check_fn().await.map_err(update_failure)?;
    if !check.update_available {
        return Ok(format!(
            "tars {} is already up to date (latest: {}).\n",
            check.current_version, check.latest_tag
        ));
    }

    writable_fn(&check.install_path).map_err(update_failure)?;

    if !yes {
        if !interactive {
            return Err(CliError::configuration(
                "the update must be confirmed in a terminal; re-run with --yes to update without a prompt",
            ));
        }
        match confirm_fn(&format!(
            "Update tars from v{} to {}? [y/N] ",
            check.current_version, check.latest_tag
        )) {
            Ok(true) => {}
            Ok(false) => return Ok("Cancelled; nothing was changed.\n".to_owned()),
            Err(error) => {
                return Err(CliError::configuration(format!(
                    "could not read the confirmation: {error}"
                )));
            }
        }
    }

    let outcome = apply_fn(check).await.map_err(update_failure)?;
    Ok(format!(
        "Updated tars from {} to {}\nRestart any running tars sessions to use the new version.\n",
        outcome.previous_version, outcome.new_version
    ))
}

const PROGRESS_BAR_WIDTH: usize = 20;
const PROGRESS_REDRAW_INTERVAL: Duration = Duration::from_millis(80);

struct ProgressPrinter {
    tag: String,
    target: &'static str,
    tty: bool,
    last_percent: Option<u8>,
    last_draw: Option<Instant>,
    active_line: bool,
}

impl ProgressPrinter {
    fn new(tag: &str, target: &'static str, tty: bool) -> Self {
        Self {
            tag: tag.to_owned(),
            target,
            tty,
            last_percent: None,
            last_draw: None,
            active_line: false,
        }
    }

    fn update(&mut self, progress: DownloadProgress) {
        if !self.tty {
            return;
        }
        let now = Instant::now();
        let percent = progress.total_bytes.and_then(|total| {
            (total > 0).then(|| {
                u8::try_from((progress.downloaded_bytes.saturating_mul(100) / total).min(100))
                    .unwrap_or(100)
            })
        });
        let is_complete = progress
            .total_bytes
            .is_some_and(|total| total > 0 && progress.downloaded_bytes >= total);
        let should_draw = self.last_draw.is_none()
            || is_complete
            || (percent != self.last_percent
                && self
                    .last_draw
                    .is_some_and(|prev| now.duration_since(prev) >= PROGRESS_REDRAW_INTERVAL))
            || (percent.is_none()
                && self
                    .last_draw
                    .is_some_and(|prev| now.duration_since(prev) >= PROGRESS_REDRAW_INTERVAL));
        if !should_draw {
            return;
        }
        let line = format_progress_line(&self.tag, self.target, progress);
        let mut stderr = io::stderr().lock();
        let _ = write!(stderr, "\r\x1b[2K{line}");
        let _ = stderr.flush();
        self.last_percent = percent;
        self.last_draw = Some(now);
        self.active_line = true;
    }

    fn finish(&mut self) {
        if self.active_line {
            let mut stderr = io::stderr().lock();
            let _ = writeln!(stderr);
            let _ = stderr.flush();
            self.active_line = false;
        }
    }
}

fn format_progress_line(tag: &str, target: &str, progress: DownloadProgress) -> String {
    match progress.total_bytes {
        Some(total) if total > 0 => {
            let clamped = progress.downloaded_bytes.min(total);
            let percent = (clamped.saturating_mul(100) / total).min(100);
            let filled = usize::try_from(clamped.saturating_mul(PROGRESS_BAR_WIDTH as u64) / total)
                .unwrap_or(PROGRESS_BAR_WIDTH)
                .min(PROGRESS_BAR_WIDTH);
            let empty = PROGRESS_BAR_WIDTH - filled;
            format!(
                "Downloading tars {tag} ({target}) [{}{}] {percent:>3}% ({} / {})",
                "█".repeat(filled),
                "░".repeat(empty),
                format_bytes(clamped),
                format_bytes(total),
            )
        }
        _ => format!(
            "Downloading tars {tag} ({target}): {}",
            format_bytes(progress.downloaded_bytes)
        ),
    }
}

fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    let val = bytes as f64;
    if bytes < 1024 {
        format!("{bytes} B")
    } else if val < MIB {
        format!("{:.1} KiB", val / KIB)
    } else {
        format!("{:.1} MiB", val / MIB)
    }
}

fn confirm(prompt: &str) -> io::Result<bool> {
    let mut stderr = io::stderr().lock();
    write!(stderr, "{prompt}")?;
    stderr.flush()?;
    let mut answer = String::new();
    io::stdin().lock().read_line(&mut answer)?;
    Ok(matches!(
        answer.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

fn update_failure(error: SelfUpdateError) -> CliError {
    CliError::configuration(error.to_string())
}

fn command_failure(error: CliError) -> ExitCode {
    let hint = if error.is_argument() {
        ". Use tars update --help."
    } else {
        ""
    };
    let _ = writeln!(io::stderr().lock(), "TARS: {}{hint}", error.message());
    error.exit_code()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn os(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    fn sample_check(update_available: bool) -> UpdateCheck {
        UpdateCheck {
            current_version: "0.3.0".to_owned(),
            latest_tag: if update_available {
                "v0.4.0".to_owned()
            } else {
                "v0.3.0".to_owned()
            },
            latest_version: if update_available {
                "0.4.0".to_owned()
            } else {
                "0.3.0".to_owned()
            },
            target: "aarch64-apple-darwin",
            install_path: PathBuf::from("/tmp/tars"),
            update_available,
        }
    }

    #[test]
    fn parser_accepts_empty_and_yes_and_rejects_invalid_args() {
        assert!(HELP.contains("Usage: tars update [--yes]") && HELP.contains("SHA256SUMS.txt"));
        assert!(!UpdateCommand::parse(&os(&[])).unwrap().yes);
        assert!(UpdateCommand::parse(&os(&["--yes"])).unwrap().yes);

        for (args, expected) in [
            (vec!["--yes", "--yes"], "duplicate option: --yes"),
            (vec!["--check"], "unknown option: --check"),
            (vec!["--config", "a.toml"], "unknown option: --config"),
            (vec!["extra"], "unexpected argument: extra"),
        ] {
            let err = UpdateCommand::parse(&os(&args))
                .err()
                .expect("parse must fail");
            assert!(err.is_argument(), "{args:?}");
            assert!(
                err.message().contains(expected),
                "{args:?}: {}",
                err.message()
            );
        }
    }

    #[tokio::test]
    async fn up_to_date_skips_writability_confirm_and_apply() {
        let confirmed = AtomicBool::new(false);
        let applied = AtomicBool::new(false);
        let out = execute_update(
            false,
            false,
            || async { Ok(sample_check(false)) },
            |_| unreachable!("writability should not run when already up to date"),
            |_| {
                confirmed.store(true, Ordering::SeqCst);
                Ok(true)
            },
            |_| {
                applied.store(true, Ordering::SeqCst);
                async { unreachable!() }
            },
        )
        .await
        .unwrap();

        assert!(out.contains("already up to date"), "{out}");
        assert!(!confirmed.load(Ordering::SeqCst));
        assert!(!applied.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn non_tty_without_yes_refuses_before_apply() {
        let applied = AtomicBool::new(false);
        let err = execute_update(
            false,
            false,
            || async { Ok(sample_check(true)) },
            |_| Ok(()),
            |_| unreachable!("non-interactive run must not prompt"),
            |_| {
                applied.store(true, Ordering::SeqCst);
                async { unreachable!() }
            },
        )
        .await
        .unwrap_err();

        assert!(!err.is_argument());
        assert!(err.message().contains("--yes"), "{}", err.message());
        assert!(!applied.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn interactive_decline_cancels_without_applying() {
        let applied = AtomicBool::new(false);
        let out = execute_update(
            false,
            true,
            || async { Ok(sample_check(true)) },
            |_| Ok(()),
            |prompt| {
                assert!(prompt.contains("v0.3.0 to v0.4.0"), "{prompt}");
                Ok(false)
            },
            |_| {
                applied.store(true, Ordering::SeqCst);
                async { unreachable!() }
            },
        )
        .await
        .unwrap();

        assert!(out.contains("Cancelled"), "{out}");
        assert!(!applied.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn yes_or_interactive_confirm_runs_apply_and_reports_update() {
        for (yes, interactive) in [(true, false), (false, true)] {
            let out = execute_update(
                yes,
                interactive,
                || async { Ok(sample_check(true)) },
                |_| Ok(()),
                |_| Ok(true),
                |check| async move {
                    Ok(UpdateOutcome {
                        previous_version: check.current_version,
                        new_version: check.latest_version,
                        new_tag: check.latest_tag,
                        install_path: check.install_path,
                    })
                },
            )
            .await
            .unwrap();

            assert_eq!(
                out,
                "Updated tars from 0.3.0 to 0.4.0\nRestart any running tars sessions to use the new version.\n"
            );
        }
    }

    #[test]
    fn progress_line_formats_known_and_unknown_totals() {
        let half = format_progress_line(
            "v0.4.0",
            "aarch64-apple-darwin",
            DownloadProgress {
                downloaded_bytes: 5 * 1024 * 1024,
                total_bytes: Some(10 * 1024 * 1024),
            },
        );
        assert_eq!(
            half,
            "Downloading tars v0.4.0 (aarch64-apple-darwin) [██████████░░░░░░░░░░]  50% (5.0 MiB / 10.0 MiB)"
        );

        let unknown = format_progress_line(
            "v0.4.0",
            "aarch64-apple-darwin",
            DownloadProgress {
                downloaded_bytes: 1536,
                total_bytes: None,
            },
        );
        assert_eq!(
            unknown,
            "Downloading tars v0.4.0 (aarch64-apple-darwin): 1.5 KiB"
        );
    }

    #[tokio::test]
    async fn non_writable_target_fails_before_prompt_or_apply() {
        let err = execute_update(
            true,
            true,
            || async { Ok(sample_check(true)) },
            |path| {
                Err(SelfUpdateError::NotWritable {
                    path: path.to_path_buf(),
                    reason: "read-only".to_owned(),
                })
            },
            |_| unreachable!(),
            |_| async { unreachable!() },
        )
        .await
        .unwrap_err();

        assert!(!err.is_argument());
        assert!(err.message().contains("cannot update"), "{}", err.message());
    }
}

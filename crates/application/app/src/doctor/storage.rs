//! Read-only storage directory, SQLite store, legacy sessions, and recovery directory checks.

use super::types::{DoctorInput, DoctorItem, DoctorStatus, push_item};
use std::ffi::OsStr;
use std::fs;
use std::io;
use tars_store_sqlite::diagnostics::{SqliteProbeOutcome, probe_sqlite_store};

pub(super) fn check_storage(input: &DoctorInput<'_>, items: &mut Vec<DoctorItem>) {
    let store_exists_dir = match fs::metadata(input.store_dir) {
        Ok(meta) if meta.is_dir() => {
            push_item(
                items,
                "storage",
                "Store directory",
                DoctorStatus::Ok,
                format!("exists ({})", input.store_dir.display()),
                None,
            );
            true
        }
        Ok(_) => {
            push_item(
                items,
                "storage",
                "Store directory",
                DoctorStatus::Fail,
                format!("path is not a directory ({})", input.store_dir.display()),
                Some("set `store` to a writable directory path".into()),
            );
            false
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            push_item(
                items,
                "storage",
                "Store directory",
                DoctorStatus::Ok,
                format!(
                    "will be created on first session ({})",
                    input.store_dir.display()
                ),
                None,
            );
            false
        }
        Err(err) => {
            push_item(
                items,
                "storage",
                "Store directory",
                DoctorStatus::Fail,
                format!(
                    "cannot inspect {}: {}",
                    input.store_dir.display(),
                    err.kind()
                ),
                None,
            );
            false
        }
    };

    if store_exists_dir {
        let db_path = input.store_dir.join("tars.db");
        match fs::metadata(&db_path) {
            Ok(_) => match probe_sqlite_store(&db_path) {
                Ok(Some(SqliteProbeOutcome::Readable {
                    schema_version: ver,
                    session_count: count,
                })) => {
                    push_item(
                        items,
                        "storage",
                        "SQLite store",
                        DoctorStatus::Ok,
                        format!("readable (schema v{ver}, {count} session(s))"),
                        None,
                    );
                }
                Ok(Some(SqliteProbeOutcome::SessionsTableError(err))) => {
                    push_item(
                        items,
                        "storage",
                        "SQLite store",
                        DoctorStatus::Fail,
                        format!("sessions table check failed: {err}"),
                        Some("verify tars.db integrity and schema".into()),
                    );
                }
                Ok(None) => {}
                Err(err) => {
                    push_item(
                        items,
                        "storage",
                        "SQLite store",
                        DoctorStatus::Fail,
                        format!("unreadable or invalid database: {err}"),
                        Some("verify tars.db file permissions and integrity".into()),
                    );
                }
            },
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                push_item(
                    items,
                    "storage",
                    "SQLite store",
                    DoctorStatus::Ok,
                    "not initialized yet (tars.db absent)",
                    None,
                );
            }
            Err(err) => {
                push_item(
                    items,
                    "storage",
                    "SQLite store",
                    DoctorStatus::Fail,
                    format!("cannot inspect {}: {}", db_path.display(), err.kind()),
                    Some("verify store directory and tars.db permissions".into()),
                );
            }
        }

        let legacy_dir = input.store_dir.join("sessions");
        if let Ok(entries) = fs::read_dir(&legacy_dir) {
            let legacy_count = entries
                .filter_map(Result::ok)
                .filter(|entry| {
                    let path = entry.path();
                    path.extension().and_then(OsStr::to_str) == Some("json")
                        && entry.file_type().is_ok_and(|ft| ft.is_file())
                })
                .count();
            if legacy_count > 0 {
                push_item(
                    items,
                    "storage",
                    "Legacy sessions",
                    DoctorStatus::Warn,
                    format!(
                        "detected {legacy_count} legacy JSON file(s) in {}",
                        legacy_dir.display()
                    ),
                    Some("run `tars session import-legacy` to migrate v2.4 sessions".into()),
                );
            }
        }
    }

    match fs::metadata(input.recovery_dir) {
        Ok(meta) if meta.is_dir() => {
            push_item(
                items,
                "storage",
                "Recovery directory",
                DoctorStatus::Ok,
                format!("exists ({})", input.recovery_dir.display()),
                None,
            );
        }
        Ok(_) => {
            push_item(
                items,
                "storage",
                "Recovery directory",
                DoctorStatus::Warn,
                format!("path is not a directory ({})", input.recovery_dir.display()),
                Some("set `recovery_dir` to a valid directory".into()),
            );
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            push_item(
                items,
                "storage",
                "Recovery directory",
                DoctorStatus::Warn,
                format!("does not exist ({})", input.recovery_dir.display()),
                Some("create the directory or update `recovery_dir` in config.toml".into()),
            );
        }
        Err(err) => {
            push_item(
                items,
                "storage",
                "Recovery directory",
                DoctorStatus::Warn,
                format!(
                    "cannot inspect {}: {}",
                    input.recovery_dir.display(),
                    err.kind()
                ),
                None,
            );
        }
    }
}

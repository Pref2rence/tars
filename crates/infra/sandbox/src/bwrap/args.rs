#[cfg(any(target_os = "linux", all(unix, test)))]
use crate::backend::{Launch, SandboxError};
#[cfg(any(target_os = "linux", all(unix, test)))]
use crate::credentials;
#[cfg(any(target_os = "linux", all(unix, test)))]
use crate::policy::{NetworkAccess, ReadScope, SandboxPolicy};
#[cfg(any(target_os = "linux", all(unix, test)))]
use std::ffi::OsString;
#[cfg(any(target_os = "linux", all(unix, test)))]
use std::path::{Path, PathBuf};

#[cfg(any(target_os = "linux", all(unix, test)))]
const SYSTEM_READ_PATHS: &[&str] = &[
    "/usr", "/bin", "/sbin", "/lib", "/lib64", "/lib32", "/etc", "/opt", "/nix",
];
#[cfg(any(target_os = "linux", all(unix, test)))]
const HOME_TOOLCHAIN_READ_PATHS: &[&str] = &[".cargo", ".rustup"];
#[cfg(any(target_os = "linux", all(unix, test)))]
const HOME_PLATFORM_DENIED_DIRECTORIES: &[&str] = &[".local/share/keyrings", ".config/sops"];

#[cfg(any(target_os = "linux", all(unix, test)))]
pub(super) fn build_args(
    policy: &SandboxPolicy,
    launch: &Launch,
    home: Option<&Path>,
    seccomp_fd: i32,
    include_credential_denials: bool,
) -> Result<Vec<OsString>, SandboxError> {
    validate_absolute_path(launch.program())?;
    if let Some(directory) = launch.working_directory() {
        validate_absolute_path(directory)?;
    }

    let mut args = Vec::<OsString>::new();
    for flag in [
        "--unshare-user",
        "--unshare-pid",
        "--unshare-ipc",
        "--unshare-uts",
        "--die-with-parent",
        "--new-session",
    ] {
        args.push(OsString::from(flag));
    }
    if policy.network() == NetworkAccess::None {
        args.push(OsString::from("--unshare-net"));
    }

    let canonical_home =
        home.map(|path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf()));
    let mut visible_roots = Vec::<PathBuf>::new();
    let mut mounted_run_paths = Vec::<PathBuf>::new();
    let mut var_run_is_tmpfs = false;

    match policy.read_scope() {
        ReadScope::Host => {
            push_pair(&mut args, "--ro-bind", "/", "/");
            push_unary(&mut args, "--proc", "/proc");
            push_unary(&mut args, "--dev", "/dev");
            push_unary(&mut args, "--tmpfs", "/run");
            if std::fs::symlink_metadata("/var/run")
                .is_ok_and(|meta| !meta.file_type().is_symlink() && meta.is_dir())
            {
                push_unary(&mut args, "--tmpfs", "/var/run");
                var_run_is_tmpfs = true;
            }
            if policy.network() == NetworkAccess::Open {
                mount_open_network_dns(&mut args, &mut mounted_run_paths)?;
            }
        }
        ReadScope::Roots => {
            if policy.system_baseline() {
                for dir in SYSTEM_READ_PATHS {
                    let path = Path::new(dir);
                    let Ok(meta) = std::fs::symlink_metadata(path) else {
                        continue;
                    };
                    if meta.file_type().is_symlink() {
                        if let Ok(target) = std::fs::read_link(path) {
                            validate_path_text(&target)?;
                            validate_absolute_path(path)?;
                            args.push(OsString::from("--symlink"));
                            args.push(target.into_os_string());
                            args.push(path.as_os_str().to_os_string());
                        }
                    } else if meta.is_dir() {
                        push_path_pair(&mut args, "--ro-bind", path, path)?;
                        visible_roots.push(path.to_path_buf());
                    }
                }
            }
            push_unary(&mut args, "--proc", "/proc");
            push_unary(&mut args, "--dev", "/dev");
            push_unary(&mut args, "--tmpfs", "/tmp");
            push_unary(&mut args, "--tmpfs", "/run");
            if policy.system_baseline() {
                if policy.network() == NetworkAccess::Open {
                    mount_open_network_dns(&mut args, &mut mounted_run_paths)?;
                }
                if let Some(home_dir) = &canonical_home {
                    for relative in HOME_TOOLCHAIN_READ_PATHS {
                        let candidate = home_dir.join(relative);
                        if std::fs::metadata(&candidate).is_ok_and(|meta| meta.is_dir()) {
                            push_path_pair(&mut args, "--ro-bind", &candidate, &candidate)?;
                            visible_roots.push(candidate);
                        }
                    }
                }
            }

            for root in sorted_by_depth(&policy.read_roots) {
                validate_absolute_path(&root)?;
                if !policy.write_roots.contains(&root) {
                    push_path_pair(&mut args, "--ro-bind", &root, &root)?;
                }
                visible_roots.push(root);
            }
        }
    }

    for root in sorted_by_depth(&policy.write_roots) {
        validate_absolute_path(&root)?;
        push_path_pair(&mut args, "--bind", &root, &root)?;
        if policy.read_scope() == ReadScope::Roots {
            visible_roots.push(root);
        }
    }

    let (denied_directories, denied_files) = collect_denials(
        policy,
        canonical_home.as_deref(),
        include_credential_denials,
    );
    let existing_denied_dirs: Vec<PathBuf> = denied_directories
        .iter()
        .filter(|dir| std::fs::symlink_metadata(dir).is_ok_and(|meta| meta.is_dir()))
        .cloned()
        .collect();
    let existing_denied_files: Vec<PathBuf> = denied_files
        .iter()
        .filter(|file| std::fs::symlink_metadata(file).is_ok_and(|meta| meta.is_file()))
        .cloned()
        .collect();

    // Pin protected entries as independent mount points so `mv`/`rmdir`/`rm`
    // fails with `EBUSY`, while skipping symlinks (which cannot be pinned by
    // bind-mount without dereferencing) and entries already covered by
    // read-only or denied subtrees.
    for entry in sorted_by_depth(&policy.protected_entries) {
        if !policy
            .write_roots
            .iter()
            .any(|root| entry.starts_with(root))
        {
            continue;
        }
        if policy
            .read_only_subpaths
            .iter()
            .any(|ro| entry.starts_with(ro))
        {
            continue;
        }
        if existing_denied_dirs
            .iter()
            .any(|denied| entry.starts_with(denied))
        {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(&entry) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            push_path_pair(&mut args, "--bind", &entry, &entry)?;
        } else if meta.is_file() && !existing_denied_files.contains(&entry) {
            push_path_pair(&mut args, "--ro-bind", &entry, &entry)?;
        }
    }

    let mut mounted_ro_dirs = Vec::<PathBuf>::new();
    for path in sorted_by_depth(&policy.read_only_subpaths) {
        if mounted_ro_dirs
            .iter()
            .any(|parent| path.starts_with(parent))
        {
            continue;
        }
        if existing_denied_dirs
            .iter()
            .any(|denied| path.starts_with(denied))
        {
            continue;
        }
        // Skip symlinks: dereferencing via `--ro-bind` would mount an
        // outside target into the sandbox; `SandboxPolicy` already inserts
        // any in-root symlink targets as separate entries.
        if let Ok(meta) = std::fs::symlink_metadata(&path)
            && !meta.file_type().is_symlink()
        {
            push_path_pair(&mut args, "--ro-bind", &path, &path)?;
            if meta.is_dir() {
                mounted_ro_dirs.push(path);
            }
        }
    }

    let is_visible = |path: &Path| -> bool {
        match policy.read_scope() {
            ReadScope::Roots => {
                visible_roots.iter().any(|root| path.starts_with(root))
                    || mounted_run_paths
                        .iter()
                        .any(|mounted| path.starts_with(mounted))
            }
            ReadScope::Host => {
                if path.starts_with("/run") {
                    policy.write_roots.iter().any(|root| path.starts_with(root))
                        || mounted_run_paths
                            .iter()
                            .any(|mounted| path.starts_with(mounted))
                } else if var_run_is_tmpfs && path.starts_with("/var/run") {
                    policy.write_roots.iter().any(|root| path.starts_with(root))
                } else {
                    true
                }
            }
        }
    };

    // Emit denials last so they override both `ReadScope::Host` and
    // `write_roots` (including `workspace == HOME`), deduplicating ancestors so
    // we never mount inside an already `--tmpfs --chmod 0000` directory.
    let mut emitted_denied_dirs = Vec::<PathBuf>::new();
    for dir in sorted_by_depth(&denied_directories) {
        if !is_visible(&dir) {
            continue;
        }
        if emitted_denied_dirs
            .iter()
            .any(|parent| dir.starts_with(parent))
        {
            continue;
        }
        if !std::fs::symlink_metadata(&dir).is_ok_and(|meta| meta.is_dir()) {
            continue;
        }
        validate_absolute_path(&dir)?;
        args.push(OsString::from("--tmpfs"));
        args.push(dir.as_os_str().to_os_string());
        args.push(OsString::from("--chmod"));
        args.push(OsString::from("0000"));
        args.push(dir.as_os_str().to_os_string());
        emitted_denied_dirs.push(dir);
    }

    let mut sorted_files = denied_files;
    sorted_files.sort();
    sorted_files.dedup();
    for file in sorted_files {
        if !is_visible(&file) {
            continue;
        }
        if emitted_denied_dirs
            .iter()
            .any(|parent| file.starts_with(parent))
        {
            continue;
        }
        if !std::fs::symlink_metadata(&file).is_ok_and(|meta| meta.is_file()) {
            continue;
        }
        validate_absolute_path(&file)?;
        push_path_pair(&mut args, "--ro-bind", Path::new("/dev/null"), &file)?;
    }

    args.push(OsString::from("--seccomp"));
    args.push(OsString::from(seccomp_fd.to_string()));
    args.push(OsString::from("--clearenv"));
    for (name, value) in launch.environment() {
        args.push(OsString::from("--setenv"));
        args.push(name.clone());
        args.push(value.clone());
    }
    if let Some(directory) = launch.working_directory() {
        validate_absolute_path(directory)?;
        args.push(OsString::from("--chdir"));
        args.push(directory.as_os_str().to_os_string());
    }
    args.push(OsString::from("--"));
    args.push(launch.program().as_os_str().to_os_string());
    args.extend(launch.launch_args().iter().cloned());

    Ok(args)
}

#[cfg(any(target_os = "linux", all(unix, test)))]
fn mount_open_network_dns(
    args: &mut Vec<OsString>,
    mounted_run_paths: &mut Vec<PathBuf>,
) -> Result<(), SandboxError> {
    mount_open_network_dns_with(
        args,
        mounted_run_paths,
        Path::new("/run/systemd/resolve"),
        Path::new("/etc/resolv.conf"),
        Path::new("/run"),
    )
}

#[cfg(any(target_os = "linux", all(unix, test)))]
pub(super) fn mount_open_network_dns_with(
    args: &mut Vec<OsString>,
    mounted_run_paths: &mut Vec<PathBuf>,
    systemd_resolve: &Path,
    resolv_conf: &Path,
    run_prefix: &Path,
) -> Result<(), SandboxError> {
    if std::fs::metadata(systemd_resolve).is_ok_and(|meta| meta.is_dir()) {
        push_path_pair(args, "--ro-bind", systemd_resolve, systemd_resolve)?;
        mounted_run_paths.push(systemd_resolve.to_path_buf());
    }
    if std::fs::symlink_metadata(resolv_conf).is_ok_and(|meta| meta.file_type().is_symlink())
        && let Ok(target) = std::fs::canonicalize(resolv_conf)
        && target.starts_with(run_prefix)
        && !target.starts_with(systemd_resolve)
        && std::fs::metadata(&target).is_ok_and(|meta| meta.is_file())
    {
        push_path_pair(args, "--ro-bind", &target, &target)?;
        mounted_run_paths.push(target);
    }
    Ok(())
}

#[cfg(any(target_os = "linux", all(unix, test)))]
fn collect_denials(
    policy: &SandboxPolicy,
    home: Option<&Path>,
    include_credential_denials: bool,
) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let mut directories = Vec::new();
    let mut files = Vec::new();
    if include_credential_denials && let Some(home_dir) = home {
        let denials = credentials::home_denials(home_dir);
        directories.extend(denials.directories);
        files.extend(denials.files);
        for relative in HOME_PLATFORM_DENIED_DIRECTORIES {
            let path = home_dir.join(relative);
            if let Ok(resolved) = std::fs::canonicalize(&path) {
                directories.push(resolved);
            }
            directories.push(path);
        }
    }
    for path in &policy.denied_paths {
        if let Ok(meta) = std::fs::metadata(path) {
            if meta.is_dir() {
                directories.push(path.clone());
            } else if meta.is_file() {
                files.push(path.clone());
            }
        }
    }
    directories.sort();
    directories.dedup();
    files.sort();
    files.dedup();
    (directories, files)
}

#[cfg(any(target_os = "linux", all(unix, test)))]
fn sorted_by_depth(paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut sorted = paths.to_vec();
    sorted.sort_by(|left, right| {
        left.components()
            .count()
            .cmp(&right.components().count())
            .then_with(|| left.cmp(right))
    });
    sorted.dedup();
    sorted
}

#[cfg(any(target_os = "linux", all(unix, test)))]
fn validate_path_text(path: &Path) -> Result<(), SandboxError> {
    let Some(text) = path.to_str() else {
        return Err(SandboxError::UnrepresentablePath(path.to_path_buf()));
    };
    if text.chars().any(char::is_control) {
        return Err(SandboxError::UnrepresentablePath(path.to_path_buf()));
    }
    Ok(())
}

#[cfg(any(target_os = "linux", all(unix, test)))]
fn validate_absolute_path(path: &Path) -> Result<(), SandboxError> {
    if !path.is_absolute() {
        return Err(SandboxError::UnrepresentablePath(path.to_path_buf()));
    }
    validate_path_text(path)
}

#[cfg(any(target_os = "linux", all(unix, test)))]
fn push_unary(args: &mut Vec<OsString>, flag: &str, value: &str) {
    args.push(OsString::from(flag));
    args.push(OsString::from(value));
}

#[cfg(any(target_os = "linux", all(unix, test)))]
fn push_pair(args: &mut Vec<OsString>, flag: &str, src: &str, dst: &str) {
    args.push(OsString::from(flag));
    args.push(OsString::from(src));
    args.push(OsString::from(dst));
}

#[cfg(any(target_os = "linux", all(unix, test)))]
fn push_path_pair(
    args: &mut Vec<OsString>,
    flag: &str,
    src: &Path,
    dst: &Path,
) -> Result<(), SandboxError> {
    validate_absolute_path(src)?;
    validate_absolute_path(dst)?;
    args.push(OsString::from(flag));
    args.push(src.as_os_str().to_os_string());
    args.push(dst.as_os_str().to_os_string());
    Ok(())
}

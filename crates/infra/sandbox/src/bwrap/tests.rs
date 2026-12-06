use super::args::{build_args, mount_open_network_dns_with};
use crate::backend::Launch;
use crate::policy::{NetworkAccess, ReadScope, SandboxPolicy};
use std::ffi::OsString;

fn find_subslice(haystack: &[OsString], needle: &[&str]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window.iter().zip(needle).all(|(a, b)| a == *b))
}

#[test]
fn build_args_orders_mounts_and_deduplicates_nested_denials() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(home.join(".ssh")).unwrap();
    std::fs::create_dir_all(home.join(".cargo")).unwrap();
    std::fs::create_dir_all(home.join(".tars")).unwrap();
    std::fs::create_dir_all(home.join(".local/share/keyrings")).unwrap();
    std::fs::write(home.join(".ssh/id_ed25519"), "secret").unwrap();
    std::fs::write(home.join(".cargo/config.toml"), "[net]\n").unwrap();
    std::fs::write(home.join(".cargo/credentials.toml"), "secret").unwrap();
    std::fs::write(home.join(".tars/credentials.toml"), "tars-secret").unwrap();
    std::fs::create_dir_all(ws.join(".git/hooks")).unwrap();
    std::fs::write(ws.join(".git/config"), "[core]\n").unwrap();
    std::fs::create_dir_all(ws.join("sub/deep/store")).unwrap();

    let home = std::fs::canonicalize(&home).unwrap();
    let ws = std::fs::canonicalize(&ws).unwrap();

    let policy = SandboxPolicy::new(vec![ws.clone()], vec![ws.clone()])
        .unwrap()
        .with_git_metadata_protection(&ws)
        .unwrap()
        .with_protected_read_only_path(&ws, ws.join("sub/deep/store"))
        .unwrap()
        .with_protected_read_only_path(&ws, ws.join("missing/.tars"))
        .unwrap()
        .with_network(NetworkAccess::None);

    let launch = Launch::new("/bin/echo")
        .arg("hello")
        .current_dir(&ws)
        .env("FOO", "bar");

    // Roots scope: `$HOME/.ssh` is not mounted in Roots, so `--tmpfs $HOME/.ssh`
    // must NOT be emitted, while `$HOME/.cargo` IS mounted (system_baseline)
    // so `--ro-bind /dev/null $HOME/.cargo/credentials.toml` MUST be emitted.
    let roots_args = build_args(&policy, &launch, Some(&home), 7, true).unwrap();
    assert!(roots_args.iter().any(|arg| arg == "--unshare-net"));
    assert!(roots_args.iter().any(|arg| arg == "--new-session"));
    assert!(roots_args.iter().any(|arg| arg == "--die-with-parent"));
    assert!(find_subslice(&roots_args, &["--seccomp", "7"]));
    assert!(find_subslice(&roots_args, &["--setenv", "FOO", "bar"]));

    let ssh_dir = home.join(".ssh");
    let ssh_str = ssh_dir.to_str().unwrap();
    assert!(!find_subslice(&roots_args, &["--tmpfs", ssh_str]));
    let cargo_creds = home.join(".cargo/credentials.toml");
    assert!(find_subslice(
        &roots_args,
        &["--ro-bind", "/dev/null", cargo_creds.to_str().unwrap()]
    ));

    // Protected entries and read-only subpaths:
    // `ws/sub` and `ws/sub/deep` are `--bind`; `ws/sub/deep/store` is `--ro-bind` ONLY.
    let sub_str = ws.join("sub").to_str().unwrap().to_owned();
    let store_str = ws.join("sub/deep/store").to_str().unwrap().to_owned();
    assert!(find_subslice(&roots_args, &["--bind", &sub_str, &sub_str]));
    assert!(!find_subslice(
        &roots_args,
        &["--bind", &store_str, &store_str]
    ));
    assert!(find_subslice(
        &roots_args,
        &["--ro-bind", &store_str, &store_str]
    ));
    // Decision 1A: missing protected path must not be created on disk.
    assert!(!ws.join("missing").exists());

    // Host scope: `$HOME/.ssh` IS visible so `--tmpfs $HOME/.ssh --chmod 0000 $HOME/.ssh`
    // is emitted, and nested `$HOME/.ssh/id_ed25519` must NOT be mounted inside it.
    let host_policy = policy.with_read_scope(ReadScope::Host);
    let host_args = build_args(&host_policy, &launch, Some(&home), 8, true).unwrap();
    assert!(!find_subslice(&host_args, &["--tmpfs", "/tmp"]));
    assert!(find_subslice(
        &host_args,
        &["--tmpfs", ssh_str, "--chmod", "0000", ssh_str]
    ));
    let ssh_key = home.join(".ssh/id_ed25519");
    assert!(!find_subslice(
        &host_args,
        &["--ro-bind", "/dev/null", ssh_key.to_str().unwrap()]
    ));
    let tars_creds = home.join(".tars/credentials.toml");
    assert!(find_subslice(
        &host_args,
        &["--ro-bind", "/dev/null", tars_creds.to_str().unwrap()]
    ));
}

#[test]
fn build_args_mounts_tmpfs_tmp_before_home_toolchain_under_tmp() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let home = dir.path().join("home");
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(home.join(".cargo")).unwrap();
    std::fs::create_dir_all(&ws).unwrap();
    let home = std::fs::canonicalize(&home).unwrap();
    let ws = std::fs::canonicalize(&ws).unwrap();

    let policy = SandboxPolicy::new(vec![ws.clone()], vec![ws.clone()]).unwrap();
    let launch = Launch::new("/bin/true").current_dir(&ws);
    let args = build_args(&policy, &launch, Some(&home), 14, true).unwrap();

    let tmpfs_tmp_pos = args
        .windows(2)
        .position(|window| window[0] == "--tmpfs" && window[1] == "/tmp")
        .expect("ReadScope::Roots must mount --tmpfs /tmp");
    let cargo_dir = home.join(".cargo");
    let cargo_pos = args
        .windows(3)
        .position(|window| {
            window[0] == "--ro-bind"
                && window[1] == cargo_dir.as_os_str()
                && window[2] == cargo_dir.as_os_str()
        })
        .expect("home .cargo directory must be mounted");
    assert!(
        tmpfs_tmp_pos < cargo_pos,
        "--tmpfs /tmp must precede --ro-bind for $HOME/.cargo"
    );
}

#[test]
fn build_args_handles_workspace_equal_home_and_explicit_nested_denied_dir() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    std::fs::create_dir_all(home.join(".ssh")).unwrap();
    std::fs::create_dir_all(home.join("nested/inner")).unwrap();
    std::fs::write(home.join("nested/inner/secret"), "nope").unwrap();
    let home = std::fs::canonicalize(&home).unwrap();

    let policy = SandboxPolicy::new(vec![home.clone()], vec![home.clone()])
        .unwrap()
        .with_denied_path(home.join("nested"))
        .unwrap()
        .with_denied_path(home.join("nested/inner"))
        .unwrap()
        .with_denied_path(home.join("nested/inner/secret"))
        .unwrap()
        .with_network(NetworkAccess::Open);

    let launch = Launch::new("/bin/true").current_dir(&home);
    let args = build_args(&policy, &launch, Some(&home), 9, true).unwrap();
    assert!(!args.iter().any(|arg| arg == "--unshare-net"));

    let ssh_dir = home.join(".ssh");
    let ssh_str = ssh_dir.to_str().unwrap();
    assert!(find_subslice(
        &args,
        &["--tmpfs", ssh_str, "--chmod", "0000", ssh_str]
    ));
    let nested_dir = home.join("nested");
    let nested_str = nested_dir.to_str().unwrap();
    let inner_dir = home.join("nested/inner");
    let secret_file = home.join("nested/inner/secret");
    assert!(find_subslice(
        &args,
        &["--tmpfs", nested_str, "--chmod", "0000", nested_str]
    ));
    assert!(!find_subslice(
        &args,
        &["--tmpfs", inner_dir.to_str().unwrap()]
    ));
    assert!(!find_subslice(
        &args,
        &["--ro-bind", "/dev/null", secret_file.to_str().unwrap()]
    ));
}

#[test]
fn build_args_skips_outside_pointing_symlink_in_read_only_subpaths() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    let outside = dir.path().join("outside");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(outside.join("secret_dir")).unwrap();
    std::fs::write(outside.join("secret_dir/token"), "SECRET\n").unwrap();
    std::os::unix::fs::symlink(outside.join("secret_dir"), ws.join("ext_link")).unwrap();

    let ws = std::fs::canonicalize(&ws).unwrap();
    let policy = SandboxPolicy::new(vec![ws.clone()], vec![ws.clone()])
        .unwrap()
        .with_protected_read_only_path(&ws, ws.join("ext_link"))
        .unwrap();
    let launch = Launch::new("/bin/true").current_dir(&ws);
    let args = build_args(&policy, &launch, None, 10, true).unwrap();

    let ext_link = ws.join("ext_link");
    let ext_link_str = ext_link.to_str().unwrap();
    assert!(!find_subslice(
        &args,
        &["--ro-bind", ext_link_str, ext_link_str]
    ));
    assert!(!find_subslice(
        &args,
        &["--bind", ext_link_str, ext_link_str]
    ));
}

#[test]
fn build_args_pins_regular_file_protected_entry_such_as_git_worktree_file() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::write(ws.join(".git"), "gitdir: /tmp/worktree\n").unwrap();

    let ws = std::fs::canonicalize(&ws).unwrap();
    let policy = SandboxPolicy::new(vec![ws.clone()], vec![ws.clone()])
        .unwrap()
        .with_git_metadata_protection(&ws)
        .unwrap();
    let launch = Launch::new("/bin/true").current_dir(&ws);
    let args = build_args(&policy, &launch, None, 11, true).unwrap();

    let git_file = ws.join(".git");
    let git_str = git_file.to_str().unwrap();
    assert!(find_subslice(&args, &["--ro-bind", git_str, git_str]));
    assert!(!find_subslice(&args, &["--bind", git_str, git_str]));
}

#[test]
fn open_network_dns_mounts_work_after_tmpfs_run_in_roots_and_host_scopes() {
    let dir = tempfile::tempdir().unwrap();
    let fake_root = std::fs::canonicalize(dir.path()).unwrap();
    let fake_run = fake_root.join("run");
    let fake_systemd_resolve = fake_run.join("systemd/resolve");
    let fake_nm_run = fake_run.join("NetworkManager");
    let fake_etc = fake_root.join("etc");
    std::fs::create_dir_all(&fake_systemd_resolve).unwrap();
    std::fs::create_dir_all(&fake_nm_run).unwrap();
    std::fs::create_dir_all(&fake_etc).unwrap();
    let nm_resolv = fake_nm_run.join("resolv.conf");
    std::fs::write(&nm_resolv, "nameserver 1.1.1.1\n").unwrap();
    let etc_resolv = fake_etc.join("resolv.conf");
    std::fs::symlink_metadata(&etc_resolv).ok();
    std::os::unix::fs::symlink(&nm_resolv, &etc_resolv).unwrap();

    let mut args = Vec::new();
    let mut mounted_run_paths = Vec::new();
    mount_open_network_dns_with(
        &mut args,
        &mut mounted_run_paths,
        &fake_systemd_resolve,
        &etc_resolv,
        &fake_run,
    )
    .unwrap();

    let systemd_str = fake_systemd_resolve.to_str().unwrap();
    let nm_str = nm_resolv.to_str().unwrap();
    assert!(find_subslice(
        &args,
        &["--ro-bind", systemd_str, systemd_str]
    ));
    assert!(find_subslice(&args, &["--ro-bind", nm_str, nm_str]));
    assert_eq!(mounted_run_paths, vec![fake_systemd_resolve, nm_resolv]);

    // Verify `build_args` in ReadScope::Roots + NetworkAccess::Open emits
    // `--tmpfs /run` before any `/run/...` mounts, and omits `--unshare-net`.
    let ws = fake_root.join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let open_roots = SandboxPolicy::new(vec![ws.clone()], vec![ws.clone()])
        .unwrap()
        .with_read_scope(ReadScope::Roots)
        .with_network(NetworkAccess::Open);
    let launch = Launch::new("/bin/true").current_dir(&ws);
    let roots_args = build_args(&open_roots, &launch, None, 12, true).unwrap();
    assert!(!roots_args.iter().any(|arg| arg == "--unshare-net"));
    let tmpfs_run_pos = roots_args
        .windows(2)
        .position(|window| window[0] == "--tmpfs" && window[1] == "/run")
        .expect("ReadScope::Roots must mount --tmpfs /run");
    if let Some(resolve_pos) = roots_args
        .windows(3)
        .position(|window| window[0] == "--ro-bind" && window[1] == "/run/systemd/resolve")
    {
        assert!(
            tmpfs_run_pos < resolve_pos,
            "--tmpfs /run must precede /run/systemd/resolve bind"
        );
    }

    // With system_baseline disabled, `/run/systemd/resolve` must not be mounted.
    let no_baseline = open_roots.with_system_baseline(false);
    let no_baseline_args = build_args(&no_baseline, &launch, None, 13, true).unwrap();
    assert!(!no_baseline_args.iter().any(|arg| arg == "/etc"));
    assert!(
        !no_baseline_args
            .iter()
            .any(|arg| arg == "/run/systemd/resolve")
    );
}

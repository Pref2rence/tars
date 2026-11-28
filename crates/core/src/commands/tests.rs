use super::{
    CommandDiagnosticKind, CommandDiscovery, CommandScope, MAX_COMMAND_FILE_BYTES,
    MAX_CUSTOM_COMMANDS, expand_command_template,
};
use std::fs;
use tempfile::tempdir;

#[test]
fn discovers_user_and_trusted_workspace_with_override_and_namespaces() {
    let dir = tempdir().unwrap();
    let config_dir = dir.path().join("config");
    let workspace = dir.path().join("workspace");
    let user_cmds = config_dir.join("commands");
    let ws_cmds = workspace.join(".tars").join("commands");

    fs::create_dir_all(user_cmds.join("git")).unwrap();
    fs::create_dir_all(ws_cmds.join("git")).unwrap();

    fs::write(
        user_cmds.join("review.md"),
        "---\ndescription: \"User code review\"\nargument-hint: \"<target>\"\n---\nReview $1 carefully.\n",
    )
    .unwrap();
    fs::write(
        user_cmds.join("git").join("commit.md"),
        "User commit $ARGUMENTS",
    )
    .unwrap();
    fs::write(
        ws_cmds.join("review.md"),
        "---\ndescription: Workspace review\n---\nWorkspace review: $ARGUMENTS",
    )
    .unwrap();
    fs::write(ws_cmds.join("deploy-1_prod.md"), "Deploy $1 to $2").unwrap();

    // Untrusted workspace must ignore `.tars/commands/` completely.
    let untrusted = CommandDiscovery::discover(Some(&config_dir), Some(&workspace), false);
    assert!(untrusted.diagnostics.is_empty());
    assert_eq!(untrusted.commands.len(), 2);
    assert_eq!(untrusted.commands["review"].scope, CommandScope::User);
    assert_eq!(
        untrusted.commands["review"].description.as_deref(),
        Some("User code review")
    );
    assert_eq!(
        untrusted.commands["review"].argument_hint.as_deref(),
        Some("<target>")
    );
    assert_eq!(untrusted.commands["review"].body, "Review $1 carefully.\n");
    assert_eq!(untrusted.commands["git:commit"].scope, CommandScope::User);
    assert!(!untrusted.commands.contains_key("deploy-1_prod"));

    // Trusted workspace loads `.tars/commands/` and overrides matching user command.
    let trusted = CommandDiscovery::discover(Some(&config_dir), Some(&workspace), true);
    assert!(trusted.diagnostics.is_empty());
    assert_eq!(trusted.commands.len(), 3);
    assert_eq!(trusted.commands["review"].scope, CommandScope::Workspace);
    assert_eq!(
        trusted.commands["review"].description.as_deref(),
        Some("Workspace review")
    );
    assert_eq!(
        trusted.commands["review"].body,
        "Workspace review: $ARGUMENTS"
    );
    assert_eq!(trusted.commands["git:commit"].scope, CommandScope::User);
    assert_eq!(
        trusted.commands["deploy-1_prod"].scope,
        CommandScope::Workspace
    );
}

#[test]
fn rejects_invalid_names_nesting_utf8_size_and_frontmatter() {
    let dir = tempdir().unwrap();
    let config_dir = dir.path().join("config");
    let cmds = config_dir.join("commands");
    fs::create_dir_all(cmds.join("ns").join("deep")).unwrap();
    fs::create_dir_all(cmds.join(".hidden-dir")).unwrap();

    // Hidden files & directories are skipped silently without diagnostics.
    fs::write(cmds.join(".secret.md"), "hidden").unwrap();
    fs::write(cmds.join(".hidden-dir").join("foo.md"), "hidden").unwrap();
    fs::write(cmds.join("README.txt"), "ignored non-md").unwrap();

    // Invalid names & deeper nesting produce diagnostics.
    fs::write(cmds.join("UpperCase.md"), "bad").unwrap();
    fs::write(cmds.join("-leading-dash.md"), "bad").unwrap();
    fs::write(cmds.join("ns").join("BadChild.md"), "bad").unwrap();
    fs::write(cmds.join("ns").join("deep").join("leaf.md"), "too deep").unwrap();

    // Non-UTF-8 and oversized files.
    fs::write(cmds.join("badutf8.md"), [0xff, 0xfe, 0xfd]).unwrap();
    fs::write(
        cmds.join("toolarge.md"),
        "a".repeat(MAX_COMMAND_FILE_BYTES + 1),
    )
    .unwrap();
    fs::write(cmds.join("badfm.md"), "---\ndescription: unclosed\nbody").unwrap();

    // Valid command alongside invalid ones still loads.
    fs::write(cmds.join("ok.md"), "Valid $ARGUMENTS").unwrap();

    let discovery = CommandDiscovery::discover(Some(&config_dir), None, false);
    assert_eq!(discovery.commands.len(), 1);
    assert!(discovery.commands.contains_key("ok"));

    let kinds: Vec<CommandDiagnosticKind> = discovery.diagnostics.iter().map(|d| d.kind).collect();
    assert!(kinds.contains(&CommandDiagnosticKind::InvalidName));
    assert!(kinds.contains(&CommandDiagnosticKind::InvalidUtf8));
    assert!(kinds.contains(&CommandDiagnosticKind::TooLarge));
    assert!(kinds.contains(&CommandDiagnosticKind::InvalidFrontmatter));
}

#[test]
fn caps_total_commands_at_max_while_allowing_workspace_override() {
    let dir = tempdir().unwrap();
    let config_dir = dir.path().join("config");
    let workspace = dir.path().join("workspace");
    let user_cmds = config_dir.join("commands");
    let ws_cmds = workspace.join(".tars").join("commands");
    fs::create_dir_all(&user_cmds).unwrap();
    fs::create_dir_all(&ws_cmds).unwrap();

    for i in 0..MAX_CUSTOM_COMMANDS {
        fs::write(
            user_cmds.join(format!("cmd-{i:03}.md")),
            format!("body {i}"),
        )
        .unwrap();
    }
    fs::write(user_cmds.join("zzz-extra.md"), "extra").unwrap();
    fs::write(ws_cmds.join("cmd-000.md"), "ws override").unwrap();

    let discovery = CommandDiscovery::discover(Some(&config_dir), Some(&workspace), true);
    assert_eq!(discovery.commands.len(), MAX_CUSTOM_COMMANDS);
    assert_eq!(discovery.commands["cmd-000"].scope, CommandScope::Workspace);
    assert_eq!(discovery.commands["cmd-000"].body, "ws override");
    assert!(!discovery.commands.contains_key("zzz-extra"));
    assert!(
        discovery
            .diagnostics
            .iter()
            .any(|d| d.kind == CommandDiagnosticKind::LimitExceeded)
    );
}

#[cfg(unix)]
#[test]
fn rejects_symlink_escapes_and_non_regular_files() {
    use std::os::unix::fs::symlink;

    let dir = tempdir().unwrap();
    let config_dir = dir.path().join("config");
    let cmds = config_dir.join("commands");
    let outside = dir.path().join("outside");
    fs::create_dir_all(&cmds).unwrap();
    fs::create_dir_all(&outside).unwrap();

    let outside_file = outside.join("secret.md");
    fs::write(&outside_file, "secret prompt").unwrap();
    symlink(&outside_file, cmds.join("escape.md")).unwrap();
    symlink(&outside, cmds.join("escapens")).unwrap();

    // Symlink inside commands root remains allowed.
    fs::create_dir_all(cmds.join("shared")).unwrap();
    fs::write(cmds.join("shared").join("real.md"), "inside").unwrap();
    symlink(cmds.join("shared").join("real.md"), cmds.join("alias.md")).unwrap();

    // Non-regular file (directory named `dir.md` or FIFO) is rejected cleanly.
    fs::create_dir_all(cmds.join("dir.md")).unwrap();

    let discovery = CommandDiscovery::discover(Some(&config_dir), None, false);
    assert_eq!(discovery.commands.len(), 2);
    assert!(discovery.commands.contains_key("alias"));
    assert!(discovery.commands.contains_key("shared:real"));
    assert!(!discovery.commands.contains_key("escape"));
    assert!(!discovery.commands.contains_key("dir"));
    assert!(
        discovery
            .diagnostics
            .iter()
            .filter(|d| d.kind == CommandDiagnosticKind::SymlinkEscape)
            .count()
            >= 2
    );
}

#[test]
fn expand_handles_placeholders_quotes_single_pass_and_zero_shell_exec() {
    let tpl = "Cost: $$5 | All: [$ARGUMENTS] | 1=[$1] 2=[$2] 3=[$3] 4=[$4] | $10 $UNKNOWN !{rm -rf /} `id`";
    let args = "  'hello world' \"escaped \\\"quote\\\"\" plain\\ space  ";
    let expanded = expand_command_template(tpl, args);
    assert_eq!(
        expanded,
        "Cost: $5 | All: ['hello world' \"escaped \\\"quote\\\"\" plain\\ space] | 1=[hello world] 2=[escaped \"quote\"] 3=[plain space] 4=[] | $10 $UNKNOWN !{rm -rf /} `id`"
    );

    // Substituted argument containing placeholders MUST NOT be re-expanded.
    let single_pass = expand_command_template("$1 and $2", "\"$2 $ARGUMENTS\" second");
    assert_eq!(single_pass, "$2 $ARGUMENTS and second");

    // Unclosed quote falls back safely without panic.
    let unclosed = expand_command_template("[$1] [$2]", "\"unterminated arg");
    assert_eq!(unclosed, "[unterminated arg] []");
}

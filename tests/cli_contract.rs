use std::process::{Command, Output};

fn hat(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_hat"))
        .args(args)
        .env("NO_COLOR", "1")
        .env_remove(harness_hat::cli::HOSTDO_CHILD_ENV)
        .output()
        .expect("run hat")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn top_level_help_is_resource_first_and_labels_shortcuts() {
    let output = hat(&["--help"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let help = stdout(&output);

    for resource in [
        "config",
        "session",
        "workspaces",
        "template",
        "approval",
        "daemon",
    ] {
        assert!(
            help.contains(resource),
            "missing {resource} in help:\n{help}"
        );
    }
    assert!(
        help.contains("Shortcuts"),
        "missing shortcut heading:\n{help}"
    );
    for shortcut in [
        "ws",
        "workspace",
        "sh",
        "shell",
        "approvals",
        "rebuild",
        "restart",
        "install",
        "uninstall",
        "init",
    ] {
        assert!(
            help.contains(shortcut),
            "missing {shortcut} shortcut:\n{help}"
        );
    }
    assert!(
        !help.contains("__dialog"),
        "internal dialog leaked into help:\n{help}"
    );
}

#[test]
fn bare_resources_show_nested_action_help_without_running_handlers() {
    for resource in [
        "config",
        "session",
        "workspaces",
        "template",
        "approval",
        "daemon",
    ] {
        let output = hat(&[resource]);
        assert!(
            output.status.success(),
            "hat {resource} failed: {}",
            stderr(&output)
        );
        assert!(
            stderr(&output).is_empty(),
            "hat {resource} wrote stderr: {}",
            stderr(&output)
        );
        let help = stdout(&output);
        assert!(
            help.contains(&format!("Usage: hat {resource} <COMMAND>")),
            "{help}"
        );
        assert!(
            help.contains("Commands:"),
            "missing nested commands in {resource} help: {help}"
        );
        assert!(
            !help.contains("No running sessions."),
            "bare {resource} ran a handler: {help}"
        );
    }
}

#[test]
fn session_exec_requires_separator_and_dispatches_after_separator() {
    let missing = hat(&["session", "exec", "42", "echo", "hi"]);
    assert_eq!(missing.status.code(), Some(2), "{}", stdout(&missing));
    assert!(stderr(&missing).contains("--"), "{}", stderr(&missing));
    assert!(
        stderr(&missing).to_ascii_lowercase().contains("separator"),
        "{}",
        stderr(&missing)
    );

    let dispatched = hat(&["session", "exec", "42", "--", "echo", "hi"]);
    assert_ne!(dispatched.status.code(), Some(2), "{}", stderr(&dispatched));
    assert!(
        !stderr(&dispatched).contains("unexpected argument"),
        "{}",
        stderr(&dispatched)
    );
}

#[test]
fn template_build_requires_names_or_all_but_not_both() {
    let neither = hat(&["template", "build"]);
    assert_eq!(neither.status.code(), Some(2), "{}", stdout(&neither));

    let both = hat(&["template", "build", "rust", "--all"]);
    assert_eq!(both.status.code(), Some(2), "{}", stdout(&both));
}

#[test]
fn daemon_restart_is_rejected_in_favor_of_reload() {
    let output = hat(&["daemon", "restart"]);
    assert_eq!(output.status.code(), Some(2), "{}", stdout(&output));
    let error = stderr(&output);
    assert!(error.contains("daemon reload"), "{error}");
}

#[test]
fn json_is_limited_to_approved_read_commands() {
    let approved = [
        ["config", "path", "--help"].as_slice(),
        ["config", "validate", "--help"].as_slice(),
        ["session", "list", "--help"].as_slice(),
        ["session", "inspect", "42", "--help"].as_slice(),
        ["workspaces", "list", "--help"].as_slice(),
        ["workspaces", "inspect", "api", "--help"].as_slice(),
        ["template", "list", "--help"].as_slice(),
        ["template", "inspect", "rust", "--help"].as_slice(),
        ["approval", "list", "--help"].as_slice(),
        ["approval", "inspect", "42", "--help"].as_slice(),
        ["daemon", "status", "--help"].as_slice(),
    ];
    for args in approved {
        let output = hat(args);
        assert!(output.status.success(), "{args:?}: {}", stderr(&output));
        assert!(
            stdout(&output).contains("--json"),
            "{args:?}: {}",
            stdout(&output)
        );
    }

    let rejected = [
        ["config", "init", "--help"].as_slice(),
        ["session", "attach", "42", "--help"].as_slice(),
        ["session", "exec", "42", "--help"].as_slice(),
        ["session", "open", "42", "code", "--help"].as_slice(),
        ["session", "stop", "42", "--help"].as_slice(),
        ["session", "start", "api", "--help"].as_slice(),
        ["workspaces", "add", ".", "--help"].as_slice(),
        ["workspaces", "update", "api", "--help"].as_slice(),
        ["workspaces", "remove", "api", "--help"].as_slice(),
        ["template", "build", "--help"].as_slice(),
        ["approval", "allow", "42", "--help"].as_slice(),
        ["approval", "deny", "42", "--help"].as_slice(),
        ["approval", "trust", "42", "--help"].as_slice(),
        ["daemon", "install", "--help"].as_slice(),
        ["daemon", "uninstall", "--help"].as_slice(),
        ["daemon", "reload", "--help"].as_slice(),
    ];
    for args in rejected {
        let output = hat(args);
        assert!(output.status.success(), "{args:?}: {}", stderr(&output));
        assert!(
            !stdout(&output).contains("--json"),
            "{args:?}: {}",
            stdout(&output)
        );
    }
}

#[test]
fn hidden_dialog_remains_invocable_but_not_top_level_help() {
    let top = hat(&["--help"]);
    assert!(!stdout(&top).contains("__dialog"));

    let hidden = hat(&["__dialog", "--help"]);
    assert!(hidden.status.success(), "{}", stderr(&hidden));
    assert!(stdout(&hidden).contains("Usage: hat __dialog"));
}

use anyhow::{Context, Result};

// Multi-thread runtime so the control server and proxy stay responsive even
// when the TUI thread blocks (stalled terminal emulator, synchronous docker
// calls). The TUI itself runs on a dedicated thread with its own
// current-thread runtime (see `manager::run`) because ContainerSession
// contains Box<dyn MasterPty>, which is !Send and must stay on one thread.
#[tokio::main]
async fn main() -> Result<()> {
    use harness_hat::cli::Command;

    harness_hat::cli::ensure_not_hostdo_child()?;
    let cli = harness_hat::cli::parse()?;
    match cli.command {
        Some(Command::Dialog(dialog_cmd)) => {
            // Subprocess entry point — pop a native dialog, print the result
            // line to stdout, exit. Runs on the OS main thread (this whole
            // subprocess does nothing else) so AppKit/Win32 modal calls are
            // happy. Tokio is still spun up by `#[tokio::main]` but is idle.
            use harness_hat::cli::DialogCommand;
            let outcome = match dialog_cmd {
                DialogCommand::NetworkApproval {
                    host,
                    method,
                    path,
                    port,
                    workspace,
                } => {
                    let req = harness_hat::native_approval::ApprovalRequest {
                        host,
                        method,
                        path,
                        port,
                        workspace,
                    };
                    harness_hat::native_approval::run_network_approval(&req)
                }
                DialogCommand::HostdoApproval {
                    command,
                    reason,
                    image,
                    cwd,
                    timeout_secs,
                    workspace,
                } => {
                    let req = harness_hat::native_approval::HostdoApprovalRequest {
                        command,
                        reason,
                        cwd,
                        image,
                        timeout_secs,
                        workspace,
                    };
                    harness_hat::native_approval::run_hostdo_approval(&req)
                }
                DialogCommand::RulesChanged { path } => {
                    let req = harness_hat::native_approval::RulesChangedRequest { path };
                    harness_hat::native_approval::run_rules_changed_dialog(&req)
                }
            };
            println!("{}", outcome.encode());
            return Ok(());
        }
        Some(Command::Init { path }) => {
            let path = harness_hat::config_cli::write_config(path, true)?;
            println!("config written to: {}", path.display());
            println!("Run `hat install` to create and start the default background service.");
        }
        Some(Command::Config { command }) => {
            let json = matches!(
                &command,
                harness_hat::cli::ConfigCommand::Path { json: true }
                    | harness_hat::cli::ConfigCommand::Validate { json: true, .. }
            );
            match harness_hat::config_cli::run(command) {
                Ok(code) => {
                    if code != 0 {
                        std::process::exit(code);
                    }
                }
                Err(error) => {
                    harness_hat::command_output::print_error(
                        &harness_hat::command_output::CommandError::new(
                            "operation_failed",
                            error.to_string(),
                        ),
                        json,
                    );
                    std::process::exit(1);
                }
            }
        }
        Some(Command::Shell {
            id,
            path,
            kill,
            args,
            open,
        }) => {
            // Existing-session actions are a pure-Docker passthrough and
            // intentionally bypass manager initialization. The reserved
            // `new` action uses the workspace launcher to create a session.
            if id.as_deref() == Some("new") {
                let path = path.expect("cli validation requires sh new --path");
                let code = tokio::task::spawn_blocking(move || {
                    harness_hat::workspace::run(
                        Vec::new(),
                        false,
                        None,
                        None,
                        false,
                        true,
                        Some(path),
                        true,
                        None,
                        None,
                    )
                })
                .await
                .context("session launch task panicked")??;
                std::process::exit(code);
            }
            if let Some(editor) = open {
                let id = id.context("`sh ID open EDITOR` requires a session ID")?;
                harness_hat::shell::open(&id, editor)?;
                return Ok(());
            }
            let code = harness_hat::shell::run(id, kill, args)?;
            std::process::exit(code);
        }
        Some(Command::Session { command }) => {
            let json = matches!(
                &command,
                harness_hat::cli::SessionCommand::List { json: true }
                    | harness_hat::cli::SessionCommand::Inspect { json: true, .. }
            );
            let result = tokio::task::spawn_blocking(move || run_session(command))
                .await
                .context("session task panicked")?;
            match result {
                Ok(code) => std::process::exit(code),
                Err(error) => {
                    let command_error = session_command_error(&error);
                    harness_hat::command_output::print_error(&command_error, json);
                    std::process::exit(1);
                }
            }
        }
        Some(Command::Workspaces { command }) => {
            let json = matches!(
                &command,
                harness_hat::cli::WorkspacesCommand::List { json: true }
                    | harness_hat::cli::WorkspacesCommand::Inspect { json: true, .. }
            );
            let result = tokio::task::spawn_blocking(move || {
                harness_hat::workspaces::run(command)
            })
            .await
            .context("workspaces task panicked")?;
            match result {
                Ok(code) => std::process::exit(code),
                Err(error) => {
                    let command_error = workspaces_command_error(&error);
                    harness_hat::command_output::print_error(&command_error, json);
                    std::process::exit(1);
                }
            }
        }
        Some(Command::Workspace {
            list,
            template,
            name,
            rebuild,
            new,
            args,
            open,
        }) => {
            // `workspace::run` uses `reqwest::blocking`, which spins up an
            // inner tokio runtime and drops it on the way out. Doing that
            // from inside `#[tokio::main]`'s runtime context panics
            // ("Cannot drop a runtime in a context where blocking is not
            // allowed"), so move the whole synchronous flow onto the
            // blocking pool — the inner runtime drop happens off the main
            // runtime thread.
            let code = tokio::task::spawn_blocking(move || {
                harness_hat::workspace::run(
                    args, list, template, name, rebuild, new, None, false, open, None,
                )
            })
            .await
            .context("workspace task panicked")??;
            std::process::exit(code);
        }
        Some(Command::Rebuild {
            no_cache,
            templates,
        }) => {
            harness_hat::rebuild::run(templates, no_cache, None)?;
        }
        Some(Command::Template { command }) => {
            let json = matches!(
                &command,
                harness_hat::cli::TemplateCommand::List { json: true, .. }
                    | harness_hat::cli::TemplateCommand::Inspect { json: true, .. }
            );
            let result = tokio::task::spawn_blocking(move || harness_hat::templates::run(command))
                .await
                .context("template command task panicked")?;
            match result {
                Ok(code) => std::process::exit(code),
                Err(error) => {
                    let command_error = template_command_error(&error);
                    harness_hat::command_output::print_error(&command_error, json);
                    std::process::exit(1);
                }
            }
        }
        Some(Command::Daemon { command }) => {
            let json = matches!(
                &command,
                harness_hat::cli::DaemonCommand::Status { json: true }
            );
            let result = tokio::task::spawn_blocking(move || {
                harness_hat::daemon_client::run(command)
            })
            .await
            .context("daemon task panicked")?;
            match result {
                Ok(code) => std::process::exit(code),
                Err(error) => {
                    let command_error = daemon_command_error(&error);
                    harness_hat::command_output::print_error(&command_error, json);
                    std::process::exit(1);
                }
            }
        }
        Some(Command::Restart) => {
            tokio::task::spawn_blocking(harness_hat::workspace::restart)
                .await
                .context("restart task panicked")??;
        }
        Some(Command::Install { headless }) => {
            harness_hat::service::install(None, headless)?;
        }
        Some(Command::Approval { command }) => {
            let json = matches!(
                &command,
                harness_hat::cli::ApprovalCommand::List { json: true }
                    | harness_hat::cli::ApprovalCommand::Inspect { json: true, .. }
            );
            let result = tokio::task::spawn_blocking(move || {
                harness_hat::approvals::run_canonical(command)
            })
            .await
            .context("approval task panicked")?;
            match result {
                Ok(()) => {}
                Err(error) => {
                    let command_error = approval_command_error(&error);
                    harness_hat::command_output::print_error(&command_error, json);
                    std::process::exit(1);
                }
            }
        }
        Some(Command::Approvals { command }) => {
            tokio::task::spawn_blocking(move || harness_hat::approvals::run(command))
                .await
                .context("approvals task panicked")??;
        }
        Some(Command::Uninstall) => {
            harness_hat::service::uninstall()?;
        }
        None => harness_hat::manager::run().await?,
    }
    Ok(())
}
fn run_session(command: harness_hat::cli::SessionCommand) -> anyhow::Result<i32> {
    use harness_hat::command_output::{Envelope, print_json};
    use harness_hat::session::{SessionPayload, SessionsPayload};

    match command {
        harness_hat::cli::SessionCommand::List { json } => {
            let sessions = harness_hat::session::running()?;
            if json {
                let payload = SessionsPayload {
                    sessions: sessions.iter().map(|session| session.view()).collect(),
                };
                print_json(&Envelope::new(payload))?;
            } else {
                println!("{}", harness_hat::session::format_list(&sessions));
            }
            Ok(0)
        }
        harness_hat::cli::SessionCommand::Inspect { id, json } => {
            let view = harness_hat::session::inspect(&id)?;
            if json {
                print_json(&Envelope::new(SessionPayload { session: view }))?;
            } else {
                println!("{}", harness_hat::session::format_inspect(&view));
            }
            Ok(0)
        }
        harness_hat::cli::SessionCommand::Attach { id } => harness_hat::session::attach(&id),
        harness_hat::cli::SessionCommand::Exec { id, command } => {
            harness_hat::session::exec(&id, &command)
        }
        harness_hat::cli::SessionCommand::Open { id, editor } => {
            let editor = harness_hat::cli::OpenEditor::new(editor)?;
            harness_hat::session::open(&id, editor)?;
            Ok(0)
        }
        harness_hat::cli::SessionCommand::Stop { id } => {
            harness_hat::session::stop(&id)?;
            Ok(0)
        }
        harness_hat::cli::SessionCommand::Start { workspace, template } => {
            let started = harness_hat::session::start(workspace, template)?;
            println!("{}", started.id);
            Ok(0)
        }
    }
}

fn session_command_error(error: &anyhow::Error) -> harness_hat::command_output::CommandError {
    if let Some(failure) = error.downcast_ref::<harness_hat::workspace::StartSessionFailure>() {
        let code = match failure {
            harness_hat::workspace::StartSessionFailure::WorkspaceNotFound { .. }
            | harness_hat::workspace::StartSessionFailure::TemplateNotFound { .. } => "not_found",
            harness_hat::workspace::StartSessionFailure::DaemonUnavailable { .. } => {
                "daemon_unavailable"
            }
            harness_hat::workspace::StartSessionFailure::OperationFailed { .. } => {
                "operation_failed"
            }
        };
        return harness_hat::command_output::CommandError::new(code, failure.to_string());
    }
    if let Some(not_found) = error.downcast_ref::<harness_hat::session::SessionNotFound>() {
        return harness_hat::command_output::CommandError::new(
            "not_found",
            format!("session {} is not running", not_found.id),
        );
    }
    harness_hat::command_output::CommandError::new("operation_failed", error.to_string())
}

fn template_command_error(
    error: &anyhow::Error,
) -> harness_hat::command_output::CommandError {
    if let Some(error) = error.downcast_ref::<harness_hat::templates::TemplateError>() {
        return harness_hat::command_output::CommandError::new(error.code, error.message.clone());
    }
    harness_hat::command_output::CommandError::new("operation_failed", error.to_string())
}

fn workspaces_command_error(
    error: &anyhow::Error,
) -> harness_hat::command_output::CommandError {
    if let Some(error) = error.downcast_ref::<harness_hat::workspaces::WorkspaceError>() {
        return harness_hat::command_output::CommandError::new(error.code, error.message.clone());
    }
    harness_hat::command_output::CommandError::new("operation_failed", error.to_string())
}

fn daemon_command_error(
    error: &anyhow::Error,
) -> harness_hat::command_output::CommandError {
    harness_hat::command_output::CommandError::new("operation_failed", error.to_string())
}

fn approval_command_error(
    error: &anyhow::Error,
) -> harness_hat::command_output::CommandError {
    if let Some(error) = error.downcast_ref::<harness_hat::approvals::ApprovalCommandError>() {
        return harness_hat::command_output::CommandError::new(error.code, error.message.clone());
    }

    let text = error.to_string();
    let Some((code, message)) = text.split_once(": ") else {
        return harness_hat::command_output::CommandError::new("operation_failed", text);
    };
    let code = match code {
        "invalid_id" => "invalid_id",
        "not_found" => "not_found",
        "manager_unavailable" => "manager_unavailable",
        "busy" => "busy",
        "docker_unavailable" => "docker_unavailable",
        "timed_out" => "timed_out",
        "denied" => "denied",
        "too_many_jobs" => "too_many_jobs",
        "input_backpressure" => "input_backpressure",
        "not_running" => "not_running",
        "refresh_failed" => "refresh_failed",
        "invalid_rules" => "invalid_rules",
        "incompatible_action" => "incompatible_action",
        "rules_blocked" => "rules_blocked",
        "ambiguous_workspace" => "ambiguous_workspace",
        "rules_changed" => "rules_changed",
        "conflict" => "conflict",
        _ => return harness_hat::command_output::CommandError::new("operation_failed", text),
    };
    harness_hat::command_output::CommandError::new(code, message)
}

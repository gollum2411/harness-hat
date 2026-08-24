use anyhow::{Context, Result, bail};
use serde::Serialize;
use std::net::IpAddr;
use std::time::Duration;

use crate::cli::DaemonCommand;
use crate::command_output::{Envelope, print_json};
use crate::config::Config;
use crate::control_client::{ControlConnection, decode_json};
use crate::server::{DaemonRestartResponse, DaemonStatusResponse};

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct DaemonStatusView {
    pub installed: bool,
    pub mode: Option<String>,
    pub reachable: bool,
    pub version: Option<String>,
    pub config_path: String,
    pub control_endpoint: Option<String>,
    pub docker_available: Option<bool>,
    pub docker_reason: Option<String>,
    pub active_sessions: Option<usize>,
}

#[derive(Debug, Clone, Serialize)]
struct DaemonPayload {
    daemon: DaemonStatusView,
}

/// Dispatch the canonical daemon resource actions.
pub fn run(command: DaemonCommand) -> Result<i32> {
    match command {
        DaemonCommand::Status { json } => {
            let (view, exit_code) = collect_status();
            if json {
                print_json(&Envelope::new(DaemonPayload { daemon: view }))?;
            } else {
                println!("{}", render_text(&view));
            }
            Ok(exit_code)
        }
        DaemonCommand::Install { headless } => {
            crate::service::install(None, headless)?;
            Ok(0)
        }
        DaemonCommand::Uninstall => {
            crate::service::uninstall()?;
            Ok(0)
        }
        DaemonCommand::Reload => {
            let _ = reload()?;
            println!("Daemon configuration reloaded; running sessions preserved.");
            Ok(0)
        }
    }
}

fn collect_status() -> (DaemonStatusView, i32) {
    let installation = match crate::service::status() {
        Ok(status) => status,
        Err(error) => {
            eprintln!("daemon installation status unavailable: {error}");
            crate::service::InstallationStatus {
                installed: false,
                mode: None,
            }
        }
    };
    let config_path = crate::manager::default_home_config_path()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|_| "null".to_string());
    let mut view = DaemonStatusView {
        installed: installation.installed,
        mode: installation.mode,
        reachable: false,
        version: None,
        config_path,
        control_endpoint: None,
        docker_available: None,
        docker_reason: None,
        active_sessions: None,
    };

    let config_path = match crate::manager::default_home_config_path() {
        Ok(path) if path.is_file() => path,
        Ok(path) => {
            eprintln!("daemon config unavailable at {}", path.display());
            return (view, 1);
        }
        Err(error) => {
            eprintln!("daemon config path unavailable: {error}");
            return (view, 1);
        }
    };
    let config = match crate::config::load(&config_path) {
        Ok(config) => config,
        Err(error) => {
            eprintln!("daemon config unavailable: {error}");
            return (view, 1);
        }
    };
    let connection = match ControlConnection::from_config(&config) {
        Ok(connection) => connection,
        Err(error) => {
            eprintln!("daemon control connection unavailable: {error}");
            return (view, 1);
        }
    };
    view.control_endpoint = Some(connection.url("/").trim_end_matches('/').to_string());

    let client = match reqwest::blocking::Client::builder()
        .connect_timeout(Duration::from_secs(2))
        .timeout(Duration::from_secs(3))
        .build()
    {
        Ok(client) => client,
        Err(error) => {
            eprintln!("daemon status client unavailable: {error}");
            return (view, 1);
        }
    };
    let response = match connection
        .authorize(client.get(connection.url("/daemon/status")))
        .send()
    {
        Ok(response) => response,
        Err(error) => {
            eprintln!("daemon is not reachable: {error}");
            return (view, 1);
        }
    };
    let status = match decode_json::<DaemonStatusResponse>(response) {
        Ok(status) => status,
        Err(error) => {
            eprintln!("daemon status unavailable: {error}");
            return (view, 1);
        }
    };
    view.reachable = true;
    view.version = Some(status.version);
    view.config_path = status.config_path;
    view.docker_available = Some(status.docker_available);
    view.docker_reason = status.docker_reason;
    view.active_sessions = Some(status.active_sessions);
    (view, 0)
}

fn render_text(view: &DaemonStatusView) -> String {
    format!(
        "installed: {}\nmode: {}\nreachable: {}\nversion: {}\nconfig_path: {}\ncontrol_endpoint: {}\ndocker_available: {}\ndocker_reason: {}\nactive_sessions: {}",
        view.installed,
        option_text(view.mode.as_deref()),
        view.reachable,
        option_text(view.version.as_deref()),
        view.config_path,
        option_text(view.control_endpoint.as_deref()),
        option_display(view.docker_available),
        option_text(view.docker_reason.as_deref()),
        option_display(view.active_sessions),
    )
}

fn option_text(value: Option<&str>) -> &str {
    value.unwrap_or("null")
}

fn option_display<T: std::fmt::Display>(value: Option<T>) -> String {
    value
        .map(|value| value.to_string())
        .unwrap_or_else(|| "null".to_string())
}

/// Reload the globally installed daemon without replacing its process or sessions.
pub fn reload() -> Result<DaemonRestartResponse> {
    let config_path = crate::manager::default_home_config_path()
        .context("cannot determine daemon config path")?;
    if !config_path.is_file() {
        bail!(
            "no harness-hat config available; run `{} init` first",
            crate::cli::COMMAND_NAME
        );
    }
    let config = crate::config::load(&config_path)?;
    let response = reload_config(&config)?;
    if !response.ok {
        bail!("daemon refresh response did not confirm success");
    }
    Ok(response)
}

/// Shared authenticated reload operation used by both canonical and legacy adapters.
pub(crate) fn reload_config(config: &Config) -> Result<DaemonRestartResponse> {
    let connection = ControlConnection::from_config(config)
        .with_context(|| "could not read manager token â€” is the daemon running?")?;
    let control_url = connection.url("/").trim_end_matches('/').to_string();
    probe_manager(&connection).with_context(|| {
        format!(
            "daemon is not reachable at {control_url}; start it with `{}`",
            crate::cli::COMMAND_NAME
        )
    })?;
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .context("building http client")?;
    post_reload(&connection, &client)
}

/// Refresh a reachable daemon after a local configuration mutation.
///
/// A connection failure from `/healthz` means no daemon is active and is not
/// an error. Once an HTTP responder answers, authentication and refresh
/// failures are returned so callers do not silently leave stale daemon state.
pub(crate) fn reload_if_reachable(config: &Config) -> Result<bool> {
    let client = reqwest::blocking::Client::builder()
        .connect_timeout(Duration::from_secs(2))
        .timeout(Duration::from_secs(2))
        .build()
        .context("building daemon refresh client")?;
    let health = match client.get(control_url(config, "/healthz")).send() {
        Ok(response) => response,
        Err(_) => return Ok(false),
    };
    drop(health);

    let connection = ControlConnection::from_config(config)
        .context("daemon responded to /healthz but its authentication token is unavailable")?;
    let refreshed = post_reload(&connection, &client)?;
    if !refreshed.ok {
        bail!("daemon refresh response did not confirm success");
    }
    Ok(true)
}

fn post_reload(
    connection: &ControlConnection,
    client: &reqwest::blocking::Client,
) -> Result<DaemonRestartResponse> {
    let response = connection
        .authorize(client.post(connection.url("/daemon/restart")))
        .send()
        .context("posting /daemon/restart")?;
    let status = response.status();
    if !status.is_success() {
        let body = response
            .bytes()
            .context("reading daemon refresh response")?;
        if let Ok(error) = serde_json::from_slice::<crate::server::ErrorResponse>(&body) {
            bail!("daemon refresh failed ({status}): {}", error.reason);
        }
        bail!(
            "daemon refresh failed ({status}): {}",
            String::from_utf8_lossy(&body).trim()
        );
    }
    let response: DaemonRestartResponse =
        decode_json(response).context("parsing daemon refresh response")?;
    Ok(response)
}
fn probe_manager(connection: &ControlConnection) -> Result<()> {
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(3))
        .build()
        .context("building manager probe client")?;
    let response = connection
        .authorize(client.get(connection.url("/healthz")))
        .send()
        .context("connecting to manager")?;
    let status = response.status();
    let body = response
        .bytes()
        .context("reading manager health response")?;
    if health_response_allows_reload(status, &body) {
        return Ok(());
    }
    bail!("manager returned {status} on /healthz");
}

fn health_response_allows_reload(status: reqwest::StatusCode, body: &[u8]) -> bool {
    status.is_success()
        || (status == reqwest::StatusCode::SERVICE_UNAVAILABLE
            && serde_json::from_slice::<crate::server::ErrorResponse>(body)
                .is_ok_and(|error| error.error == "docker_unavailable"))
}

fn control_url(config: &Config, path: &str) -> String {
    let host = &config.defaults.control.server_host;
    let host = if host.parse::<IpAddr>().is_ok_and(|ip| ip.is_ipv6())
        || (host.contains(':') && !(host.starts_with('[') && host.ends_with(']')))
    {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    format!(
        "http://{host}:{}{path}",
        config.defaults.control.server_port
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_view() -> DaemonStatusView {
        DaemonStatusView {
            installed: true,
            mode: Some("headless".to_string()),
            reachable: true,
            version: Some("0.8.7".to_string()),
            config_path: "/home/me/.config/harness-hat/harness-hat.toml".to_string(),
            control_endpoint: Some("http://127.0.0.1:7878".to_string()),
            docker_available: Some(false),
            docker_reason: Some("docker unavailable".to_string()),
            active_sessions: Some(2),
        }
    }

    #[test]
    fn status_json_uses_a_daemon_envelope_and_no_secrets() {
        let view = sample_view();
        let value = serde_json::to_value(Envelope::new(DaemonPayload { daemon: view }))
            .expect("serialize daemon status");
        assert_eq!(
            value,
            serde_json::json!({
                "schema_version": 1,
                "daemon": {
                    "installed": true,
                    "mode": "headless",
                    "reachable": true,
                    "version": "0.8.7",
                    "config_path": "/home/me/.config/harness-hat/harness-hat.toml",
                    "control_endpoint": "http://127.0.0.1:7878",
                    "docker_available": false,
                    "docker_reason": "docker unavailable",
                    "active_sessions": 2
                }
            })
        );
        let text = value.to_string();
        assert!(!text.contains("token"));
        assert!(!text.contains("rules"));
    }

    #[test]
    fn status_text_labels_every_field_and_renders_missing_remote_values_as_null() {
        let mut view = sample_view();
        view.reachable = false;
        view.version = None;
        view.control_endpoint = None;
        view.docker_available = None;
        view.docker_reason = None;
        view.active_sessions = None;
        let text = render_text(&view);
        assert_eq!(
            text,
            "installed: true\nmode: headless\nreachable: false\nversion: null\nconfig_path: /home/me/.config/harness-hat/harness-hat.toml\ncontrol_endpoint: null\ndocker_available: null\ndocker_reason: null\nactive_sessions: null"
        );
    }
    #[test]
    fn reload_probe_accepts_docker_unavailable_503() {
        let body = serde_json::to_vec(&crate::server::ErrorResponse {
            error: "docker_unavailable".to_string(),
            reason: "docker is not running".to_string(),
        })
        .expect("serialize health error");
        assert!(health_response_allows_reload(
            reqwest::StatusCode::SERVICE_UNAVAILABLE,
            &body,
        ));
    }

    #[test]
    fn reload_probe_rejects_unrelated_503() {
        let body = serde_json::to_vec(&crate::server::ErrorResponse {
            error: "manager_unavailable".to_string(),
            reason: "stopping".to_string(),
        })
        .expect("serialize health error");
        assert!(!health_response_allows_reload(
            reqwest::StatusCode::SERVICE_UNAVAILABLE,
            &body,
        ));
    }
}

use anyhow::{Context, Result, bail};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::Serialize;
use std::cmp::Ordering;
use std::ffi::OsString;
use std::process::Command;
use std::time::Duration;

use crate::container::{
    LABEL_ALIAS, LABEL_MOUNT_TARGET, LABEL_SHELL, LABEL_TEMPLATE, LABEL_WORKSPACE,
    parse_docker_label,
};
use crate::control_client::{ControlConnection, decode_json};
use crate::server::{HostSessionStopRequest, StopResponse};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionRecord {
    pub id: String,
    pub container_id: String,
    pub docker_name: String,
    pub workspace: String,
    pub template: String,
    pub mount_target: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct SessionView {
    pub id: String,
    pub container_id: String,
    pub docker_name: String,
    pub workspace: String,
    pub template: String,
    pub mount_target: Option<String>,
    pub attach_shell: Option<String>,
    pub state: Option<String>,
    pub created_at: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SessionsPayload {
    pub sessions: Vec<SessionView>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SessionPayload {
    pub session: SessionView,
}

#[derive(Debug)]
pub struct SessionNotFound {
    pub id: String,
}

impl std::fmt::Display for SessionNotFound {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "session {} is not running", self.id)
    }
}

impl std::error::Error for SessionNotFound {}

/// Start a fresh session for a registered workspace without attaching or
/// persisting a template override.
pub fn start(
    workspace: String,
    template: Option<String>,
) -> Result<crate::workspace::StartedSession> {
    crate::workspace::start_registered_session(crate::workspace::StartSessionRequest {
        explicit_config: None,
        workspace_name: workspace,
        template_override: template,
        persist_template: false,
        force_rebuild: false,
        launch_cwd: None,
    })
}

impl SessionRecord {
    pub fn view(&self) -> SessionView {
        SessionView {
            id: self.id.clone(),
            container_id: self.container_id.clone(),
            docker_name: self.docker_name.clone(),
            workspace: self.workspace.clone(),
            template: self.template.clone(),
            mount_target: self.mount_target.clone(),
            attach_shell: None,
            state: None,
            created_at: None,
        }
    }
}

pub fn format_list(sessions: &[SessionRecord]) -> String {
    format_list_with_container_id(sessions, full_container_id)
}

pub(crate) fn format_legacy_list(sessions: &[SessionRecord]) -> String {
    format_list_with_container_id(sessions, legacy_container_id)
}

fn format_list_with_container_id(
    sessions: &[SessionRecord],
    container_id: fn(&SessionRecord) -> &str,
) -> String {
    if sessions.is_empty() {
        return "No running sessions.".to_string();
    }

    let container_width = sessions
        .iter()
        .map(|session| container_id(session).len())
        .chain(std::iter::once("CONTAINER".len()))
        .max()
        .unwrap_or(0);
    let workspace_width = sessions
        .iter()
        .map(|session| session.workspace.len())
        .chain(std::iter::once("WORKSPACE".len()))
        .max()
        .unwrap_or(0);
    let template_width = sessions
        .iter()
        .map(|session| session.template.len())
        .chain(std::iter::once("TEMPLATE".len()))
        .max()
        .unwrap_or(0);

    let mut lines = vec![format!(
        "{:<8}{:<cid$}  {:<ws$}  {:<tpl$}",
        "SESSION",
        "CONTAINER",
        "WORKSPACE",
        "TEMPLATE",
        cid = container_width + 2,
        ws = workspace_width + 2,
        tpl = template_width,
    )];
    lines.extend(sessions.iter().map(|session| {
        format!(
            "{:<8}{:<cid$}  {:<ws$}  {:<tpl$}",
            session.id,
            container_id(session),
            session.workspace,
            session.template,
            cid = container_width + 2,
            ws = workspace_width + 2,
            tpl = template_width,
        )
    }));
    lines.join("\n")
}

fn full_container_id(session: &SessionRecord) -> &str {
    &session.container_id
}

fn legacy_container_id(session: &SessionRecord) -> &str {
    session
        .container_id
        .get(..12)
        .unwrap_or(&session.container_id)
}

pub fn format_inspect(view: &SessionView) -> String {
    format!(
        "SESSION: {}\nCONTAINER: {}\nDOCKER NAME: {}\nWORKSPACE: {}\nTEMPLATE: {}\nMOUNT TARGET: {}\nATTACH SHELL: {}\nSTATE: {}\nCREATED AT: {}",
        view.id,
        view.container_id,
        view.docker_name,
        view.workspace,
        view.template,
        view.mount_target.as_deref().unwrap_or("-"),
        view.attach_shell.as_deref().unwrap_or("-"),
        view.state.as_deref().unwrap_or("-"),
        view.created_at.as_deref().unwrap_or("-"),
    )
}

/// Discover running harness-hat containers directly from Docker labels.
pub fn running() -> Result<Vec<SessionRecord>> {
    let mut sessions = discover_running()?;
    sessions.sort_by(|left, right| compare_ids(&left.id, &right.id));
    Ok(sessions)
}

/// Legacy workspace attachment needs Docker's newest-first order to preserve
/// its "most recent session" behavior. The discovery itself remains owned by
/// this module; only the compatibility ordering is retained here.
pub(crate) fn running_for_legacy() -> Result<Vec<SessionRecord>> {
    discover_running()
}

fn docker_ps_args() -> [String; 6] {
    [
        "ps".to_string(),
        "--no-trunc".to_string(),
        "--filter".to_string(),
        format!("label={LABEL_ALIAS}"),
        "--format".to_string(),
        "{{.ID}}\t{{.Names}}\t{{.Labels}}".to_string(),
    ]
}

fn discover_running() -> Result<Vec<SessionRecord>> {
    let mut command = Command::new("docker");
    crate::process_util::hide_console_window(&mut command);
    let output = command
        .args(docker_ps_args())
        .output()
        .context("running docker ps")?;
    if !output.status.success() {
        bail!(
            "docker ps failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(parse_running_sessions(&String::from_utf8_lossy(
        &output.stdout,
    )))
}

pub(crate) fn parse_running_sessions(output: &str) -> Vec<SessionRecord> {
    output
        .lines()
        .filter_map(|line| {
            let mut columns = line.splitn(3, '\t');
            let (Some(container_id), Some(docker_name), Some(labels)) =
                (columns.next(), columns.next(), columns.next())
            else {
                return None;
            };
            let alias = parse_docker_label(labels, LABEL_ALIAS)?;
            Some(SessionRecord {
                id: normalize_id(&alias),
                container_id: container_id.trim().to_string(),
                docker_name: docker_name.trim().to_string(),
                workspace: parse_docker_label(labels, LABEL_WORKSPACE).unwrap_or_default(),
                template: parse_docker_label(labels, LABEL_TEMPLATE).unwrap_or_default(),
                mount_target: parse_docker_label(labels, LABEL_MOUNT_TARGET)
                    .filter(|target| !target.trim().is_empty()),
            })
        })
        .collect()
}

pub(crate) fn normalize_id(id: &str) -> String {
    id.parse::<u64>()
        .map(|value| value.to_string())
        .unwrap_or_else(|_| id.to_string())
}

pub(crate) fn compare_ids(left: &str, right: &str) -> Ordering {
    match (left.parse::<u64>(), right.parse::<u64>()) {
        (Ok(left), Ok(right)) => left.cmp(&right),
        (Ok(_), Err(_)) => Ordering::Less,
        (Err(_), Ok(_)) => Ordering::Greater,
        (Err(_), Err(_)) => left.cmp(right),
    }
}

pub fn find(id: &str) -> Result<SessionRecord> {
    let wanted = normalize_id(id);
    let mut matches: Vec<SessionRecord> = running()?
        .into_iter()
        .filter(|session| session.id == wanted)
        .collect();
    match matches.len() {
        0 => Err(anyhow::Error::new(SessionNotFound { id: wanted })),
        1 => Ok(matches.remove(0)),
        many => {
            eprintln!("warning: {many} running sessions share id '{wanted}'; using the first");
            Ok(matches.remove(0))
        }
    }
}

pub(crate) fn find_for_legacy(id: &str) -> Result<SessionRecord> {
    find(id).map_err(|error| {
        if error.downcast_ref::<SessionNotFound>().is_some() {
            legacy_not_found_error(id)
        } else {
            error
        }
    })
}

pub(crate) fn legacy_not_found_error(id: &str) -> anyhow::Error {
    let wanted = normalize_id(id);
    anyhow::Error::msg(format!(
        "no running session with id '{wanted}'. Run `{} sh` to list sessions. \
         (Sessions only exist while the manager is running — is it still open?)",
        crate::cli::COMMAND_NAME
    ))
}

pub fn inspect(id: &str) -> Result<SessionView> {
    let session = find(id)?;
    let mut command = Command::new("docker");
    crate::process_util::hide_console_window(&mut command);
    let output = command
        .args([
            "inspect",
            "-f",
            &format!(
                "{{{{.State.Status}}}}\t{{{{.Created}}}}\t{{{{index .Config.Labels \"{LABEL_SHELL}\"}}}}"
            ),
            &session.docker_name,
        ])
        .output()
        .context("running docker inspect")?;
    if !output.status.success() {
        bail!(
            "docker inspect failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let line = String::from_utf8_lossy(&output.stdout);
    parse_inspect_output(&session, line.lines().next().unwrap_or(""))
}

pub(crate) fn parse_inspect_output(session: &SessionRecord, output: &str) -> Result<SessionView> {
    let mut columns = output.splitn(3, '\t');
    let state = columns
        .next()
        .map(str::trim)
        .filter(|value| !value.is_empty() && *value != "<no value>")
        .map(ToOwned::to_owned);
    let created_at = columns
        .next()
        .map(str::trim)
        .filter(|value| !value.is_empty() && *value != "<no value>")
        .map(normalize_created_at)
        .transpose()?;
    let attach_shell = columns
        .next()
        .map(str::trim)
        .filter(|value| !value.is_empty() && *value != "<no value>")
        .map(ToOwned::to_owned);

    let mut view = session.view();
    view.attach_shell = attach_shell;
    view.state = state;
    view.created_at = created_at;
    Ok(view)
}

fn normalize_created_at(value: &str) -> Result<String> {
    let parsed = DateTime::parse_from_rfc3339(value)
        .with_context(|| format!("invalid Docker Created timestamp {value:?}"))?;
    Ok(parsed
        .with_timezone(&Utc)
        .to_rfc3339_opts(SecondsFormat::AutoSi, true))
}

pub fn attach(id: &str) -> Result<i32> {
    let session = find(id)?;
    attach_session(&session)
}

pub(crate) fn attach_for_legacy(id: &str) -> Result<i32> {
    let session = find_for_legacy(id)?;
    attach_session(&session)
}

fn attach_session(session: &SessionRecord) -> Result<i32> {
    crate::shell::exec_into_container(&session.docker_name, &[])
}

pub fn exec(id: &str, command: &[OsString]) -> Result<i32> {
    let session = find(id)?;
    exec_session(&session, command)
}

pub(crate) fn exec_for_legacy(id: &str, command: &[OsString]) -> Result<i32> {
    let session = find_for_legacy(id)?;
    exec_session(&session, command)
}

fn exec_session(session: &SessionRecord, command: &[OsString]) -> Result<i32> {
    crate::shell::exec_into_container(&session.docker_name, command)
}

pub fn open(id: &str, editor: crate::cli::OpenEditor) -> Result<()> {
    let session = find(id)?;
    open_session(id, editor, attached_container_uri(&session))
}

pub(crate) fn open_for_legacy(id: &str, editor: crate::cli::OpenEditor) -> Result<()> {
    let session = find_for_legacy(id)?;
    open_session(id, editor, legacy_attached_container_uri(&session))
}

fn open_session(id: &str, editor: crate::cli::OpenEditor, uri: String) -> Result<()> {
    let display = editor.display();
    let resolved = which::which(editor.binary()).with_context(|| {
        format!("editor `{display}` was not found on PATH — install it or provide a PATH wrapper")
    })?;
    let mut command = Command::new(&resolved);
    crate::process_util::hide_console_window(&mut command);
    let status = command
        .args(["--folder-uri", &uri])
        .status()
        .with_context(|| format!("launching `{display}` from {}", resolved.display()))?;
    if !status.success() {
        bail!("`{display} --folder-uri {uri}` exited with {status}");
    }
    println!("Opened session {} in {display}.", normalize_id(id));
    Ok(())
}

fn attached_container_uri(session: &SessionRecord) -> String {
    attached_container_uri_for_id(session, full_container_id(session))
}

fn legacy_attached_container_uri(session: &SessionRecord) -> String {
    attached_container_uri_for_id(session, legacy_container_id(session))
}

fn attached_container_uri_for_id(session: &SessionRecord, container_id: &str) -> String {
    let mount_target = session.mount_target.as_deref().unwrap_or("/workspace");
    let hex_id = hex_encode(container_id.as_bytes());
    format!("vscode-remote://attached-container+{hex_id}{mount_target}")
}

fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn require_stop_config_path(path: Option<std::path::PathBuf>) -> Result<std::path::PathBuf> {
    path.context("no harness-hat config available; is the daemon running?")
}

pub fn stop(id: &str) -> Result<()> {
    let session = find(id)?;
    let config_path = require_stop_config_path(crate::manager::discover_default_config_path())?;
    let config = crate::config::load(&config_path)?;
    let connection = ControlConnection::from_config(&config)?;
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .context("building session control client")?;
    let response = connection
        .authorize(client.post(connection.url("/sessions/stop")))
        .json(&HostSessionStopRequest {
            workspace_name: session.workspace,
            container_id: session.container_id,
        })
        .send()
        .context("requesting session stop; is the daemon running?")?;
    let response: StopResponse = decode_json(response)?;
    if !response.ok {
        bail!("daemon did not stop session {}", normalize_id(id));
    }
    println!("Stopped session {}.", normalize_id(id));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        SessionRecord, SessionView, SessionsPayload, compare_ids, docker_ps_args, format_inspect,
        format_legacy_list, format_list, legacy_not_found_error, normalize_id,
        parse_inspect_output, parse_running_sessions, require_stop_config_path,
    };
    use crate::command_output::Envelope;
    use std::path::PathBuf;

    fn record(id: &str) -> SessionRecord {
        SessionRecord {
            id: id.to_string(),
            container_id: "a1b2c3d4e5f6".to_string(),
            docker_name: "hh-session".to_string(),
            workspace: "api".to_string(),
            template: "rust".to_string(),
            mount_target: Some("/workspace".to_string()),
        }
    }

    #[test]
    fn numeric_aliases_normalize_without_padding() {
        assert_eq!(normalize_id("42"), "42");
        assert_eq!(normalize_id("0042"), "42");
        assert_eq!(normalize_id("abcd"), "abcd");
    }

    #[test]
    fn sessions_sort_numerically() {
        assert!(compare_ids("2", "10").is_lt());
        assert!(compare_ids("10", "2").is_gt());
    }

    #[test]
    fn parsed_sessions_sort_numerically() {
        let mut sessions = parse_running_sessions(
            "cid10\tname10\tharness-hat.alias=10,harness-hat.workspace=api,harness-hat.template=rust\n\
             cid2\tname2\tharness-hat.alias=2,harness-hat.workspace=api,harness-hat.template=rust\n",
        );
        sessions.sort_by(|left, right| compare_ids(&left.id, &right.id));
        assert_eq!(
            sessions
                .iter()
                .map(|session| session.id.as_str())
                .collect::<Vec<_>>(),
            ["2", "10"]
        );
    }

    #[test]
    fn docker_labels_produce_string_ids_and_direct_fields_only() {
        let sessions = parse_running_sessions(
            "a1b2c3d4e5f6\thh-session\tharness-hat.alias=0042,harness-hat.workspace=api,harness-hat.template=rust,harness-hat.mount-target=/workspace,harness-hat.session=SESSION-SECRET,ENV_SECRET=top-secret\n",
        );
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].id, "42");
        let value = serde_json::to_value(sessions[0].view()).expect("serialize session view");
        assert_eq!(value["id"], "42");
        assert_eq!(value["container_id"], "a1b2c3d4e5f6");
        assert!(!value.to_string().contains("SESSION-SECRET"));
        assert!(!value.to_string().contains("top-secret"));
    }

    #[test]
    fn inspect_created_timestamp_is_utc_rfc3339_and_includes_state_and_shell() {
        let view = parse_inspect_output(
            &record("42"),
            "running\t2026-08-22T10:20:30.123456789+02:00\t/bin/zsh",
        )
        .expect("inspect output");
        assert_eq!(view.id, "42");
        assert_eq!(view.state.as_deref(), Some("running"));
        assert_eq!(view.attach_shell.as_deref(), Some("/bin/zsh"));
        assert_eq!(
            view.created_at.as_deref(),
            Some("2026-08-22T08:20:30.123456789Z")
        );
        let serialized = serde_json::to_string(&view).expect("serialize inspect view");
        assert!(!serialized.contains("SESSION-SECRET"));
    }

    #[test]
    fn list_json_is_an_enveloped_sessions_array() {
        let payload = SessionsPayload {
            sessions: vec![record("42").view()],
        };
        let value = serde_json::to_value(Envelope::new(payload)).expect("serialize list");
        assert_eq!(
            value,
            serde_json::json!({
                "schema_version": 1,
                "sessions": [{
                    "id": "42",
                    "container_id": "a1b2c3d4e5f6",
                    "docker_name": "hh-session",
                    "workspace": "api",
                    "template": "rust",
                    "mount_target": "/workspace",
                    "attach_shell": null,
                    "state": null,
                    "created_at": null
                }]
            })
        );
    }

    #[test]
    fn canonical_list_text_has_columns_and_canonical_empty_message() {
        assert_eq!(format_list(&[]), "No running sessions.");
        let text = format_list(&[record("42")]);
        assert!(
            text.lines()
                .next()
                .is_some_and(|line| line.contains("SESSION")
                    && line.contains("CONTAINER")
                    && line.contains("WORKSPACE")
                    && line.contains("TEMPLATE"))
        );
        assert!(text.contains("42"));
    }

    #[test]
    fn canonical_inspect_text_labels_every_field() {
        let view = parse_inspect_output(&record("42"), "running\t2026-08-22T10:20:30Z\t/bin/bash")
            .expect("inspect output");
        let text = format_inspect(&view);
        for label in [
            "SESSION:",
            "CONTAINER:",
            "DOCKER NAME:",
            "WORKSPACE:",
            "TEMPLATE:",
            "MOUNT TARGET:",
            "ATTACH SHELL:",
            "STATE:",
            "CREATED AT:",
        ] {
            assert!(text.contains(label), "missing {label}");
        }
    }

    #[test]
    fn session_view_serialization_has_no_environment_or_token_fields() {
        let view = SessionView {
            id: "42".to_string(),
            container_id: "cid".to_string(),
            docker_name: "name".to_string(),
            workspace: "workspace".to_string(),
            template: "template".to_string(),
            mount_target: None,
            attach_shell: Some("/bin/bash".to_string()),
            state: Some("running".to_string()),
            created_at: None,
        };
        let serialized = serde_json::to_string(&view).expect("serialize view");
        assert!(!serialized.contains("environment"));
        assert!(!serialized.contains("token"));
        assert!(!serialized.contains("HARNESS_HAT"));
    }

    #[test]
    fn canonical_discovery_requests_full_container_ids() {
        let args = docker_ps_args();
        assert!(args.iter().any(|arg| arg == "--no-trunc"));
    }

    #[test]
    fn legacy_list_keeps_docker_short_container_display() {
        let mut session = record("42");
        session.container_id = "0123456789abcdef0123456789abcdef".to_string();
        let text = format_legacy_list(&[session]);
        assert!(text.contains("0123456789ab"));
        assert!(!text.contains("0123456789abcdef"));
    }

    #[test]
    fn stop_config_lookup_is_cwd_first_and_noninteractive() {
        let cwd = PathBuf::from("/tmp/project/harness-hat.toml");
        assert_eq!(
            require_stop_config_path(Some(cwd.clone())).expect("cwd config should resolve"),
            cwd
        );
        let error = require_stop_config_path(None).expect_err("missing config should error");
        assert_eq!(
            error.to_string(),
            "no harness-hat config available; is the daemon running?"
        );
    }

    #[test]
    fn legacy_missing_id_diagnostic_keeps_list_suggestion_and_manager_hint() {
        let error = legacy_not_found_error("42");
        assert_eq!(
            error.to_string(),
            "no running session with id '42'. Run `hat sh` to list sessions. \
             (Sessions only exist while the manager is running — is it still open?)"
        );
    }
    #[cfg(unix)]
    #[test]
    fn final_review_legacy_editor_uri_uses_short_id_but_canonical_uses_full_id() {
        use std::fs;
        use std::os::unix::fs::PermissionsExt;

        let _env_guard = crate::TEST_ENV_LOCK.lock().expect("test env lock");
        let root = tempfile::tempdir().expect("temp root");
        let bin = root.path().join("bin");
        fs::create_dir(&bin).expect("bin");
        let capture = root.path().join("editor-args.txt");
        let docker = bin.join("docker");
        fs::write(
            &docker,
            "#!/bin/sh\nprintf '0123456789abcdef0123456789abcdef\\thh-session\\tharness-hat.alias=42,harness-hat.workspace=api,harness-hat.template=rust,harness-hat.mount-target=/workspace\\n'\n",
        )
        .expect("docker wrapper");
        let editor = bin.join("capture-editor");
        fs::write(&editor, "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$CAPTURE\"\n")
            .expect("editor wrapper");
        fs::set_permissions(&docker, fs::Permissions::from_mode(0o755)).expect("docker mode");
        fs::set_permissions(&editor, fs::Permissions::from_mode(0o755)).expect("editor mode");

        let original_path = std::env::var_os("PATH");
        unsafe {
            std::env::set_var("PATH", &bin);
            std::env::set_var("CAPTURE", &capture);
        }
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let editor = crate::cli::OpenEditor::new("capture-editor".into()).expect("editor");
            super::open("42", editor.clone()).expect("canonical open");
            assert_eq!(
                fs::read_to_string(&capture).expect("canonical editor args"),
                "--folder-uri\nvscode-remote://attached-container+3031323334353637383961626364656630313233343536373839616263646566/workspace\n"
            );

            super::open_for_legacy("42", editor).expect("legacy open");
            assert_eq!(
                fs::read_to_string(&capture).expect("legacy editor args"),
                "--folder-uri\nvscode-remote://attached-container+303132333435363738396162/workspace\n"
            );
        }));
        match original_path {
            Some(value) => unsafe { std::env::set_var("PATH", value) },
            None => unsafe { std::env::remove_var("PATH") },
        }
        result.expect("editor URI assertions must not panic");
    }
}

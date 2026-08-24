use anyhow::{Context, Result, bail};
use serde::Serialize;
use std::time::Duration;

use crate::cli::ApprovalCommand;
use crate::command_output::{Envelope, print_json};
use crate::control_client::{ControlConnection, decode_json};
use crate::server::{
    ApprovalAction, ApprovalActionRequest, ApprovalActionResponse, PendingApprovalRecord,
    PendingApprovalsResponse,
};

#[derive(Debug, Clone, Serialize)]
pub struct ApprovalsPayload {
    pub approvals: Vec<PendingApprovalRecord>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ApprovalPayload {
    pub approval: PendingApprovalRecord,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalCommandError {
    pub code: &'static str,
    pub message: String,
}

impl ApprovalCommandError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for ApprovalCommandError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for ApprovalCommandError {}

pub fn run(command: ApprovalCommand) -> Result<()> {
    run_legacy(command)
}

pub fn run_canonical(command: ApprovalCommand) -> Result<()> {
    run_canonical_adapter(command)
}

fn load_connection() -> Result<ControlConnection> {
    let config_path = crate::manager::default_home_config_path()?;
    if !config_path.exists() {
        bail!(
            "global config does not exist at {}; run `hat install` first",
            config_path.display()
        );
    }
    let config = crate::config::load(&config_path)?;
    ControlConnection::from_config(&config)
}

fn approval_client() -> Result<reqwest::blocking::Client> {
    reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .context("building approvals client")
}

pub(crate) fn fetch_pending(
    connection: &ControlConnection,
) -> anyhow::Result<Vec<PendingApprovalRecord>> {
    let client = approval_client()?;
    let response = connection
        .authorize(client.get(connection.url("/approvals")))
        .send()
        .context("requesting pending approvals; is the daemon running?")?;
    let approvals: PendingApprovalsResponse = decode_json(response)?;
    Ok(approvals.approvals)
}

pub(crate) fn find_pending(
    records: &[PendingApprovalRecord],
    id: &str,
) -> Option<PendingApprovalRecord> {
    let lookup_id = normalize_approval_id(id).unwrap_or_else(|_| id.to_string());
    records
        .iter()
        .find(|record| record.id() == lookup_id)
        .cloned()
}

pub(crate) fn normalize_approval_id(
    raw: &str,
) -> std::result::Result<String, ApprovalCommandError> {
    if raw.is_empty() || raw.len() > 4 || !raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(ApprovalCommandError::new(
            "invalid_id",
            format!("invalid approval ID {raw:?}: approval IDs are one to four decimal digits"),
        ));
    }
    let value = raw.parse::<u16>().map_err(|_| {
        ApprovalCommandError::new(
            "invalid_id",
            format!("invalid approval ID {raw:?}: approval ID is outside 0000-9999"),
        )
    })?;
    Ok(format!("{value:04}"))
}

pub(crate) fn find_pending_for_inspect(
    records: &[PendingApprovalRecord],
    raw_id: &str,
) -> std::result::Result<PendingApprovalRecord, ApprovalCommandError> {
    let lookup_id = normalize_approval_id(raw_id)?;
    find_pending(records, &lookup_id).ok_or_else(|| approval_not_found(records, raw_id))
}

pub(crate) fn decide(
    connection: &ControlConnection,
    id: &str,
    action: ApprovalAction,
) -> anyhow::Result<ApprovalActionResponse> {
    let client = approval_client()?;
    let response = connection
        .authorize(client.post(connection.url(&format!("/approvals/{id}"))))
        .json(&ApprovalActionRequest { action })
        .send()
        .context("sending approval decision; is the daemon running?")?;
    decode_json(response)
}

fn run_legacy(command: ApprovalCommand) -> Result<()> {
    let connection = load_connection()?;
    match command {
        ApprovalCommand::List { json } => {
            let approvals = fetch_pending(&connection)?;
            let response = PendingApprovalsResponse { approvals };
            if json {
                println!("{}", serde_json::to_string_pretty(&response)?);
            } else {
                print_approvals_table(&response.approvals);
            }
        }
        ApprovalCommand::Inspect { id, json } => {
            let approvals = fetch_pending(&connection)?;
            let approval = find_pending_for_inspect(&approvals, &id).map_err(anyhow::Error::new)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&approval)?);
            } else {
                println!("{}", format_approval_inspect(&approval));
            }
        }
        ApprovalCommand::Allow { id, remember } => run_decision(
            &connection,
            &id,
            if remember {
                ApprovalAction::AllowForever
            } else {
                ApprovalAction::AllowOnce
            },
            false,
        )?,
        ApprovalCommand::Deny { id, remember } => run_decision(
            &connection,
            &id,
            if remember {
                ApprovalAction::DenyForever
            } else {
                ApprovalAction::DenyOnce
            },
            false,
        )?,
        ApprovalCommand::Trust { id } => {
            run_decision(&connection, &id, ApprovalAction::Trust, true)?
        }
    }
    Ok(())
}

fn run_canonical_adapter(command: ApprovalCommand) -> Result<()> {
    let connection = load_connection()?;
    match command {
        ApprovalCommand::List { json } => {
            let approvals = fetch_pending(&connection)?;
            if json {
                print_json(&Envelope::new(ApprovalsPayload { approvals }))?;
            } else {
                println!("{}", format_approval_list(&approvals));
            }
        }
        ApprovalCommand::Inspect { id, json } => {
            let approvals = fetch_pending(&connection)?;
            let approval = find_pending_for_inspect(&approvals, &id).map_err(anyhow::Error::new)?;
            if json {
                print_json(&Envelope::new(ApprovalPayload { approval }))?;
            } else {
                println!("{}", format_approval_inspect(&approval));
            }
        }
        ApprovalCommand::Allow { id, remember } => run_decision(
            &connection,
            &id,
            if remember {
                ApprovalAction::AllowForever
            } else {
                ApprovalAction::AllowOnce
            },
            false,
        )?,
        ApprovalCommand::Deny { id, remember } => run_decision(
            &connection,
            &id,
            if remember {
                ApprovalAction::DenyForever
            } else {
                ApprovalAction::DenyOnce
            },
            false,
        )?,
        ApprovalCommand::Trust { id } => {
            run_decision(&connection, &id, ApprovalAction::Trust, true)?
        }
    }
    Ok(())
}

fn run_decision(
    connection: &ControlConnection,
    id: &str,
    action: ApprovalAction,
    validate_kind: bool,
) -> Result<()> {
    if validate_kind {
        let lookup_id = normalize_approval_id(id).map_err(anyhow::Error::new)?;
        let approvals = fetch_pending(connection)?;
        let approval = find_pending(&approvals, &lookup_id)
            .ok_or_else(|| approval_not_found(&approvals, id))?;
        validate_trust_target(&approval).map_err(anyhow::Error::new)?;
    }
    let response = decide(connection, id, action)?;
    println!("{}: {}", response.id, response.message);
    Ok(())
}

pub(crate) fn approval_not_found(
    records: &[PendingApprovalRecord],
    id: &str,
) -> ApprovalCommandError {
    let mut available: Vec<&str> = records.iter().map(PendingApprovalRecord::id).collect();
    available.sort_unstable();
    let available = if available.is_empty() {
        "none".to_string()
    } else {
        available.join(", ")
    };
    ApprovalCommandError::new(
        "not_found",
        format!("approval {id} is not pending (available: {available})"),
    )
}

pub(crate) fn validate_trust_target(
    approval: &PendingApprovalRecord,
) -> std::result::Result<(), ApprovalCommandError> {
    if matches!(approval, PendingApprovalRecord::RulesChange { .. }) {
        return Ok(());
    }
    Err(ApprovalCommandError::new(
        "invalid_action",
        format!(
            "approval {} is not a rules-change record; use allow or deny instead",
            approval.id()
        ),
    ))
}

pub(crate) fn format_approval_list(approvals: &[PendingApprovalRecord]) -> String {
    if approvals.is_empty() {
        return "No pending approvals.".to_string();
    }
    approvals
        .iter()
        .map(format_approval_inspect)
        .collect::<Vec<_>>()
        .join("\n\n")
}

pub(crate) fn format_approval_inspect(approval: &PendingApprovalRecord) -> String {
    match approval {
        PendingApprovalRecord::Network {
            id,
            workspace,
            method,
            host,
            port,
            path,
        } => format!(
            "ID: {id}\nTYPE: network\nWORKSPACE: {}\nMETHOD: {method}\nHOST: {host}\nPORT: {}\nPATH: {path}",
            workspace.as_deref().unwrap_or("-"),
            port.map(|value| value.to_string())
                .unwrap_or_else(|| "-".to_string()),
        ),
        PendingApprovalRecord::Hostdo {
            id,
            workspace,
            argv,
            reason,
            cwd,
            image,
            timeout_secs,
        } => format!(
            "ID: {id}\nTYPE: hostdo\nWORKSPACE: {workspace}\nARGV: {}\nREASON: {}\nCWD: {cwd}\nIMAGE: {}\nTIMEOUT: {timeout_secs}s",
            format_argv(argv),
            reason.as_deref().unwrap_or("-"),
            image.as_deref().unwrap_or("-"),
        ),
        PendingApprovalRecord::RulesChange { id, path } => {
            format!("ID: {id}\nTYPE: rules-change\nPATH: {path}")
        }
    }
}

fn format_argv(argv: &[String]) -> String {
    serde_json::to_string(argv).expect("approval argv strings must serialize")
}

fn print_approvals_table(approvals: &[PendingApprovalRecord]) {
    if approvals.is_empty() {
        println!("No pending approvals.");
        return;
    }
    println!("ID    TYPE          WORKSPACE           DETAILS");
    for approval in approvals {
        let (id, kind, workspace, details) = match approval {
            PendingApprovalRecord::Network {
                id,
                workspace,
                method,
                host,
                port,
                path,
            } => {
                let port = port.map(|value| format!(":{value}")).unwrap_or_default();
                (
                    id,
                    "network",
                    workspace.as_deref().unwrap_or("-"),
                    format!("{method} {host}{port}{path}"),
                )
            }
            PendingApprovalRecord::Hostdo {
                id,
                workspace,
                argv,
                image,
                ..
            } => {
                let prefix = image
                    .as_deref()
                    .map(|value| format!("--image {value} "))
                    .unwrap_or_default();
                (
                    id,
                    "hostdo",
                    workspace.as_str(),
                    format!("{prefix}{}", argv.join(" ")),
                )
            }
            PendingApprovalRecord::RulesChange { id, path } => {
                (id, "rules-change", "-", path.clone())
            }
        };
        println!("{id:<5} {kind:<13} {workspace:<19} {details}");
    }
}
#[cfg(test)]
mod tests {
    use super::{
        ApprovalPayload, ApprovalsPayload, Envelope, PendingApprovalRecord,
        PendingApprovalsResponse, approval_not_found, find_pending, find_pending_for_inspect,
        format_approval_inspect, normalize_approval_id, print_approvals_table,
        validate_trust_target,
    };
    #[test]
    fn approval_id_normalization_matches_daemon_forms() {
        assert_eq!(normalize_approval_id("7").unwrap(), "0007");
        assert_eq!(normalize_approval_id("0042").unwrap(), "0042");
        assert_eq!(normalize_approval_id("9999").unwrap(), "9999");

        let records = vec![PendingApprovalRecord::RulesChange {
            id: "0007".to_string(),
            path: "/tmp/harness-rules.toml".to_string(),
        }];
        assert_eq!(
            find_pending(&records, &normalize_approval_id("7").unwrap()),
            Some(records[0].clone())
        );
    }

    #[test]
    fn invalid_approval_id_preserves_original_input() {
        for raw in ["", "10000", "abcd", "７"] {
            let error = normalize_approval_id(raw).expect_err("invalid approval ID");
            assert_eq!(error.code, "invalid_id");
            assert!(
                error.message.contains(raw),
                "{raw:?} missing from {}",
                error.message
            );
        }
    }

    #[test]
    fn hostdo_inspection_uses_an_explicit_argv_array() {
        let argv = vec![
            "cargo".to_string(),
            "test --all".to_string(),
            String::new(),
            "say \"hi\"".to_string(),
            "line\nbreak\tcontrol".to_string(),
        ];
        let approval = PendingApprovalRecord::Hostdo {
            id: "host-2".to_string(),
            workspace: "api".to_string(),
            argv: argv.clone(),
            reason: None,
            cwd: "/workspace/api".to_string(),
            image: None,
            timeout_secs: 45,
        };
        let text = format_approval_inspect(&approval);
        let expected = format!("ARGV: {}", serde_json::to_string(&argv).unwrap());
        assert!(
            text.contains(&expected),
            "missing explicit argv array in {text:?}"
        );
    }
    #[test]
    fn empty_approval_table_is_supported() {
        print_approvals_table(&[]);
    }
    fn sample_records() -> Vec<PendingApprovalRecord> {
        vec![
            PendingApprovalRecord::Network {
                id: "net-1".to_string(),
                workspace: Some("api".to_string()),
                method: "GET".to_string(),
                host: "example.test".to_string(),
                port: Some(443),
                path: "/v1/items".to_string(),
            },
            PendingApprovalRecord::Hostdo {
                id: "host-2".to_string(),
                workspace: "api".to_string(),
                argv: vec!["cargo".to_string(), "test".to_string()],
                reason: Some("run the focused tests".to_string()),
                cwd: "/workspace/api".to_string(),
                image: Some("rust:latest".to_string()),
                timeout_secs: 45,
            },
            PendingApprovalRecord::RulesChange {
                id: "rules-3".to_string(),
                path: "/workspace/api/harness-rules.toml".to_string(),
            },
        ]
    }

    #[test]
    fn approval_inspect_text_includes_all_review_context() {
        let records = sample_records();
        let network = format_approval_inspect(&records[0]);
        assert!(network.contains("GET"));
        assert!(network.contains("example.test"));
        assert!(network.contains("443"));
        assert!(network.contains("/v1/items"));
        assert!(network.contains("api"));

        let hostdo = format_approval_inspect(&records[1]);
        assert!(hostdo.contains("ARGV: [\"cargo\",\"test\"]"));
        assert!(hostdo.contains("run the focused tests"));
        assert!(hostdo.contains("/workspace/api"));
        assert!(hostdo.contains("rust:latest"));
        assert!(hostdo.contains("45"));

        let rules = format_approval_inspect(&records[2]);
        assert!(rules.contains("/workspace/api/harness-rules.toml"));
    }

    #[test]
    fn canonical_approval_json_is_versioned_and_legacy_json_is_not() {
        let records = sample_records();
        let canonical_list = serde_json::to_value(Envelope::new(ApprovalsPayload {
            approvals: records.clone(),
        }))
        .expect("serialize canonical list");
        assert_eq!(canonical_list["schema_version"], 1);
        assert_eq!(canonical_list["approvals"].as_array().unwrap().len(), 3);

        let canonical_inspect = serde_json::to_value(Envelope::new(ApprovalPayload {
            approval: records[0].clone(),
        }))
        .expect("serialize canonical inspect");
        assert_eq!(
            canonical_inspect,
            serde_json::json!({
                "schema_version": 1,
                "approval": {
                    "kind": "network",
                    "id": "net-1",
                    "workspace": "api",
                    "method": "GET",
                    "host": "example.test",
                    "port": 443,
                    "path": "/v1/items"
                }
            })
        );

        let legacy = serde_json::to_value(PendingApprovalsResponse { approvals: records })
            .expect("serialize legacy list");
        assert!(legacy.get("schema_version").is_none());
        assert!(legacy.get("approvals").is_some());
    }

    #[test]
    fn unknown_approval_error_lists_pending_ids() {
        let error = approval_not_found(&sample_records(), "missing");
        assert_eq!(error.code, "not_found");
        assert_eq!(
            error.message,
            "approval missing is not pending (available: host-2, net-1, rules-3)"
        );
    }

    #[test]
    fn trust_requires_a_rules_change_and_names_allow_and_deny() {
        let records = sample_records();
        let error = validate_trust_target(&records[0]).expect_err("network trust must fail");
        assert_eq!(error.code, "invalid_action");
        assert!(error.message.contains("allow"));
        assert!(error.message.contains("deny"));
        assert!(validate_trust_target(&records[2]).is_ok());
    }

    #[test]
    fn final_review_inspect_lookup_normalizes_short_selector_for_shared_find_pending() {
        let records = vec![PendingApprovalRecord::RulesChange {
            id: "0042".to_string(),
            path: "/workspace/api/harness-rules.toml".to_string(),
        }];
        let expected = records[0].clone();

        assert_eq!(find_pending(&records, "42"), Some(expected.clone()));
        assert_eq!(find_pending(&records, "0042"), Some(expected.clone()));
        assert_eq!(
            find_pending_for_inspect(&records, "42").expect("short selector lookup"),
            expected.clone()
        );
        assert_eq!(
            find_pending_for_inspect(&records, "0042").expect("padded selector lookup"),
            expected
        );

        for raw in ["", "10000", "abcd"] {
            let error = find_pending_for_inspect(&records, raw).expect_err("invalid selector");
            assert_eq!(error.code, "invalid_id");
            assert!(
                error.message.contains(raw),
                "{raw:?} missing from {}",
                error.message
            );
        }
        let not_found = find_pending_for_inspect(&records, "7").expect_err("missing selector");
        assert_eq!(not_found.code, "not_found");
        assert_eq!(
            not_found.message,
            "approval 7 is not pending (available: 0042)"
        );
    }
}

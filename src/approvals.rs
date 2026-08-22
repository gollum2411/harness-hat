use anyhow::{Context, Result, bail};
use std::time::Duration;

use crate::cli::ApprovalCommand;
use crate::control_client::{ControlConnection, decode_json};
use crate::server::{
    ApprovalAction, ApprovalActionRequest, ApprovalActionResponse, PendingApprovalRecord,
    PendingApprovalsResponse,
};

pub fn run(command: ApprovalCommand) -> Result<()> {
    let config_path = crate::manager::default_home_config_path()?;
    if !config_path.exists() {
        bail!(
            "global config does not exist at {}; run `hat install` first",
            config_path.display()
        );
    }
    let config = crate::config::load(&config_path)?;
    let connection = ControlConnection::from_config(&config)?;
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .context("building approvals client")?;

    match command {
        ApprovalCommand::List { json } => {
            let response = connection
                .authorize(client.get(connection.url("/approvals")))
                .send()
                .context("requesting pending approvals; is the daemon running?")?;
            let approvals: PendingApprovalsResponse = decode_json(response)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&approvals)?);
            } else {
                print_approvals_table(&approvals.approvals);
            }
        }
        ApprovalCommand::Allow { id, remember } => decide(
            &client,
            &connection,
            &id,
            if remember {
                ApprovalAction::AllowForever
            } else {
                ApprovalAction::AllowOnce
            },
        )?,
        ApprovalCommand::Deny { id, remember } => decide(
            &client,
            &connection,
            &id,
            if remember {
                ApprovalAction::DenyForever
            } else {
                ApprovalAction::DenyOnce
            },
        )?,
        ApprovalCommand::Trust { id } => {
            decide(&client, &connection, &id, ApprovalAction::Trust)?
        }
    }
    Ok(())
}

fn decide(
    client: &reqwest::blocking::Client,
    connection: &ControlConnection,
    id: &str,
    action: ApprovalAction,
) -> Result<()> {
    let response = connection
        .authorize(client.post(connection.url(&format!("/approvals/{id}"))))
        .json(&ApprovalActionRequest { action })
        .send()
        .context("sending approval decision; is the daemon running?")?;
    let response: ApprovalActionResponse = decode_json(response)?;
    println!("{}: {}", response.id, response.message);
    Ok(())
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
    use super::print_approvals_table;

    #[test]
    fn empty_approval_table_is_supported() {
        print_approvals_table(&[]);
    }
}

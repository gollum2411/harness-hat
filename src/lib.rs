#![allow(
    clippy::bind_instead_of_map,
    clippy::cmp_owned,
    clippy::collapsible_if,
    clippy::derivable_impls,
    clippy::double_ended_iterator_last,
    clippy::doc_lazy_continuation,
    clippy::field_reassign_with_default,
    clippy::match_like_matches_macro,
    clippy::too_many_arguments,
    clippy::type_complexity,
    clippy::while_let_loop
)]

pub mod activity;
mod ansi;
pub mod command_output;
pub mod control_client;
pub mod daemon_client;
pub mod approvals;
pub mod cli;
pub mod session;
pub mod config;
pub mod config_cli;
pub mod container;
mod fs_util;
pub mod init;
pub mod manager;
pub mod native_approval;
pub mod new_project;
pub mod notifications;
mod process_util;
pub mod proxy;
pub mod rebuild;
pub mod rules;
pub mod server;
pub mod service;
pub mod shared_config;
pub mod shell;
pub mod state;
pub mod telemetry;
pub mod templates;
pub mod tui;
pub mod workspace;
pub mod workspaces;

#[cfg(test)]
pub(crate) static TEST_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

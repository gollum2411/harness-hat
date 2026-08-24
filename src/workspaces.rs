use crate::command_output::Envelope;
use crate::config::{Config, WorkspaceConfig};
use crate::session::SessionRecord;
use anyhow::{Context, Result};
use serde::Serialize;
use std::path::{Path, PathBuf};

/// A stable, read-only description of one registered workspace.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct WorkspaceView {
    pub name: String,
    pub path: String,
    pub configured_template: Option<String>,
    pub remembered_template: Option<String>,
    pub effective_template: Option<String>,
    pub template_source: Option<String>,
    pub rules_path: String,
    pub session_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct WorkspacesPayload {
    pub workspaces: Vec<WorkspaceView>,
}

#[derive(Debug, Clone, Serialize)]
pub struct WorkspacePayload {
    pub workspace: WorkspaceView,
}

/// Structured errors emitted by canonical workspace commands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceError {
    pub code: &'static str,
    pub message: String,
}

impl WorkspaceError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for WorkspaceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for WorkspaceError {}

fn workspace_error(code: &'static str, message: impl Into<String>) -> anyhow::Error {
    anyhow::Error::new(WorkspaceError::new(code, message))
}

fn config_path_without_prompt() -> Result<PathBuf> {
    crate::manager::discover_default_config_path().ok_or_else(|| {
        workspace_error(
            "operation_failed",
            format!(
                "no harness-hat config available; run `{}` init first",
                crate::cli::COMMAND_NAME
            ),
        )
    })
}

fn load_config(config_path: &Path) -> Result<Config> {
    crate::config::load(config_path)
        .with_context(|| format!("loading config {}", config_path.display()))
}

fn workspace_rules_path(workspace: &WorkspaceConfig) -> PathBuf {
    workspace.canonical_path.join("harness-rules.toml")
}

fn running_sessions() -> Result<Vec<SessionRecord>> {
    crate::session::running().map_err(|error| {
        workspace_error(
            "operation_failed",
            format!("discovering running sessions: {error}"),
        )
    })
}

fn view_from_sessions(
    workspace: &WorkspaceConfig,
    sessions: &[SessionRecord],
) -> Result<WorkspaceView> {
    let rules_path = workspace_rules_path(workspace);
    let remembered_template = crate::rules::load(&rules_path)?.template;
    let configured_template = workspace.template.clone();
    let (effective_template, template_source) = match configured_template.as_deref() {
        Some(template) => (
            Some(template.to_string()),
            Some("primary_config".to_string()),
        ),
        None => remembered_template
            .as_deref()
            .map(|template| {
                (
                    Some(template.to_string()),
                    Some("workspace_rules".to_string()),
                )
            })
            .unwrap_or((None, None)),
    };

    Ok(WorkspaceView {
        name: workspace.name.clone(),
        path: workspace.canonical_path.display().to_string(),
        configured_template,
        remembered_template,
        effective_template,
        template_source,
        rules_path: rules_path.display().to_string(),
        session_ids: sessions
            .iter()
            .filter(|session| session.workspace == workspace.name)
            .map(|session| session.id.clone())
            .collect(),
    })
}

/// Build a view from already discovered sessions. This keeps view rendering
/// deterministic for callers that own session discovery (and for tests).
pub(crate) fn workspace_view_with_sessions(
    config: &Config,
    workspace: &WorkspaceConfig,
    sessions: &[SessionRecord],
) -> Result<WorkspaceView> {
    let _ = config;
    view_from_sessions(workspace, sessions)
}

fn view_for_workspace(
    config: &Config,
    workspace: &WorkspaceConfig,
    sessions: &[SessionRecord],
) -> Result<WorkspaceView> {
    workspace_view_with_sessions(config, workspace, sessions)
}

fn find_workspace<'a>(config: &'a Config, name: &str) -> Result<&'a WorkspaceConfig> {
    config
        .workspaces
        .iter()
        .find(|workspace| workspace.name == name)
        .ok_or_else(|| {
            workspace_error("not_found", format!("workspace {name:?} is not registered"))
        })
}

fn inspect_with_session_source<F>(
    config: &Config,
    name: &str,
    discover_sessions: F,
) -> Result<WorkspaceView>
where
    F: FnOnce() -> Result<Vec<SessionRecord>>,
{
    let workspace = find_workspace(config, name)?;
    let sessions = discover_sessions()?;
    view_for_workspace(config, workspace, &sessions)
}

/// Return canonical workspace views in config order.
pub fn list(config_path: &Path) -> Result<Vec<WorkspaceView>> {
    let config = load_config(config_path)?;
    let sessions = running_sessions()?;
    config
        .workspaces
        .iter()
        .map(|workspace| view_for_workspace(&config, workspace, &sessions))
        .collect()
}

pub fn inspect(config_path: &Path, name: &str) -> Result<WorkspaceView> {
    let config = load_config(config_path)?;
    inspect_with_session_source(&config, name, running_sessions)
}

fn resolve_template(config: &Config, workspace_path: &Path, requested: &str) -> Result<String> {
    let requested = requested.trim();
    if requested.is_empty() {
        return Err(workspace_error(
            "not_found",
            "template name must not be empty",
        ));
    }
    let templates = crate::config::resolve_workspace_container_templates(
        workspace_path,
        &config.defaults.containers,
        &config.containers,
    )
    .map_err(|error| {
        workspace_error(
            "operation_failed",
            format!("failed to resolve workspace templates: {error}"),
        )
    })?;
    templates
        .iter()
        .find(|template| template.name == requested)
        .map(|template| template.name.clone())
        .ok_or_else(|| {
            let available = templates
                .iter()
                .map(|template| template.name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            workspace_error(
                "not_found",
                format!("template {requested:?} is not available (available: {available})"),
            )
        })
}

fn reload_after_mutation(config: &Config) -> Result<()> {
    let _ = crate::daemon_client::reload_if_reachable(config)?;
    Ok(())
}

fn finish_workspace_mutation_with<F>(
    config_path: &Path,
    config: &Config,
    name: &str,
    reload: F,
) -> Result<WorkspaceView>
where
    F: FnOnce(&Config) -> Result<()>,
{
    reload(config)?;
    let updated = load_config(config_path)?;
    view_for_workspace(&updated, find_workspace(&updated, name)?, &[])
}

fn finish_workspace_mutation(
    config_path: &Path,
    config: &Config,
    name: &str,
) -> Result<WorkspaceView> {
    finish_workspace_mutation_with(config_path, config, name, reload_after_mutation)
}

fn read_rules_snapshot(path: &Path) -> Result<Option<Vec<u8>>> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(workspace_error(
            "operation_failed",
            format!("reading workspace rules {}: {error}", path.display()),
        )),
    }
}

fn restore_rules_snapshot(path: &Path, original: Option<&[u8]>) -> Result<()> {
    match original {
        Some(bytes) => crate::config::atomic_write_with_lock(path, bytes)
            .with_context(|| format!("restoring workspace rules {}", path.display())),
        None if path.exists() => std::fs::remove_file(path)
            .with_context(|| format!("removing staged workspace rules {}", path.display())),
        None => Ok(()),
    }
}

/// Register a canonical directory and optionally remember its template.
pub fn add(
    config_path: &Path,
    path: PathBuf,
    name: Option<String>,
    template: Option<String>,
) -> Result<WorkspaceView> {
    let mut config = crate::config::load_read_only(config_path)
        .with_context(|| format!("loading config {}", config_path.display()))?;
    let canonical_path = path
        .canonicalize()
        .with_context(|| format!("canonicalizing workspace path {}", path.display()))?;
    if !canonical_path.is_dir() {
        return Err(workspace_error(
            "operation_failed",
            format!(
                "workspace path {} is not a directory",
                canonical_path.display()
            ),
        ));
    }
    if config
        .workspaces
        .iter()
        .any(|workspace| workspace.canonical_path == canonical_path)
    {
        return Err(workspace_error(
            "already_exists",
            format!(
                "workspace path {} is already registered",
                canonical_path.display()
            ),
        ));
    }
    let workspace_name = name.unwrap_or_else(|| {
        let base = canonical_path
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| !name.trim().is_empty())
            .unwrap_or("workspace");
        crate::workspace::dedupe_workspace_name(&config, base)
    });
    if workspace_name.trim().is_empty() {
        return Err(workspace_error(
            "operation_failed",
            "workspace name must not be empty",
        ));
    }
    crate::config::reject_sensitive_workspace_path(&workspace_name, &canonical_path)?;
    if config
        .workspaces
        .iter()
        .any(|workspace| workspace.name == workspace_name)
    {
        return Err(workspace_error(
            "already_exists",
            format!("workspace name {workspace_name:?} is already registered"),
        ));
    }
    let resolved_template = template
        .as_deref()
        .map(|template| resolve_template(&config, &canonical_path, template))
        .transpose()?;
    let rules_path = canonical_path.join("harness-rules.toml");
    let original_rules = read_rules_snapshot(&rules_path)?;
    let stage_result = (|| -> Result<()> {
        crate::new_project::write_rules_if_missing(
            &canonical_path,
            crate::new_project::ProjectType::None,
        )?;
        if let Some(template) = resolved_template.as_deref() {
            crate::rules::set_workspace_template(&rules_path, template)?;
        }
        Ok(())
    })();
    if let Err(error) = stage_result {
        if let Err(rollback) = restore_rules_snapshot(&rules_path, original_rules.as_deref()) {
            return Err(workspace_error(
                "operation_failed",
                format!("staging workspace rules failed: {error}; rollback failed: {rollback}"),
            ));
        }
        return Err(workspace_error(
            "operation_failed",
            format!("staging workspace rules failed: {error}"),
        ));
    }
    let sidebar_hotkey =
        crate::config::select_workspace_sidebar_hotkey(&config.workspaces, &workspace_name);
    if let Err(error) = crate::new_project::append_project_block(
        config_path,
        &workspace_name,
        &canonical_path,
        sidebar_hotkey,
    ) {
        if let Err(rollback) = restore_rules_snapshot(&rules_path, original_rules.as_deref()) {
            return Err(workspace_error(
                "operation_failed",
                format!("registering workspace failed: {error}; rules rollback failed: {rollback}"),
            ));
        }
        return Err(workspace_error(
            "operation_failed",
            format!("registering workspace failed: {error}"),
        ));
    }
    config.workspaces.push(WorkspaceConfig {
        name: workspace_name.clone(),
        canonical_path: canonical_path.clone(),
        sidebar_hotkey: sidebar_hotkey.map(|value| value.to_string()),
        template: None,
        mount_cwd: false,
    });
    finish_workspace_mutation(config_path, &config, &workspace_name)
}
/// Update only the remembered workspace-local template.
pub fn update(config_path: &Path, name: &str, template: &str) -> Result<WorkspaceView> {
    let config = load_config(config_path)?;
    let workspace = find_workspace(&config, name)?.clone();
    if let Some(configured) = workspace.template.as_deref() {
        return Err(workspace_error(
            "template_enforced",
            format!("workspace {name:?} enforces template {configured:?} in primary config"),
        ));
    }
    let selected = resolve_template(&config, &workspace.canonical_path, template)?;
    crate::rules::set_workspace_template(&workspace_rules_path(&workspace), &selected)?;
    finish_workspace_mutation(config_path, &config, name)
}

/// Remove a registration without touching the workspace directory or rules.
pub fn remove(config_path: &Path, name: &str, stop_sessions: bool) -> Result<()> {
    let config = load_config(config_path)?;
    let _workspace = find_workspace(&config, name)?.clone();
    let sessions = running_sessions()?;
    let matching: Vec<_> = sessions
        .into_iter()
        .filter(|session| session.workspace == name)
        .collect();
    if !matching.is_empty() && !stop_sessions {
        let ids = matching
            .iter()
            .map(|session| session.id.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        return Err(workspace_error(
            "sessions_running",
            format!("workspace {name:?} has running sessions: {ids}; pass --stop-sessions"),
        ));
    }
    let mut stopped = 0usize;
    if stop_sessions {
        for session in matching {
            if let Err(error) = crate::session::stop(&session.id) {
                let suffix = if stopped > 0 {
                    format!("; stopped {stopped} session(s) before this failure")
                } else {
                    String::new()
                };
                return Err(workspace_error(
                    "operation_failed",
                    format!("stopping session {}: {error}{suffix}", session.id),
                ));
            }
            stopped += 1;
        }
    }
    let removed = match crate::new_project::remove_workspace_block(config_path, name) {
        Ok(removed) => removed,
        Err(error) => {
            let message = if stopped > 0 {
                format!("sessions were stopped; workspace registration remains: {error}")
            } else {
                error.to_string()
            };
            return Err(workspace_error("operation_failed", message));
        }
    };
    if !removed {
        return Err(workspace_error(
            "not_found",
            format!("workspace {name:?} is not registered"),
        ));
    }
    if let Err(error) = reload_after_mutation(&config) {
        let message = if stopped > 0 {
            format!(
                "sessions were stopped but workspace registration was removed; daemon refresh failed: {error}"
            )
        } else {
            format!("workspace registration was removed; daemon refresh failed: {error}")
        };
        return Err(workspace_error("operation_failed", message));
    }
    Ok(())
}

fn option_text(value: Option<&str>) -> &str {
    value.unwrap_or("-")
}

/// Render the compact text list used by `hat workspaces list`.
pub fn render_list(workspaces: &[WorkspaceView]) -> String {
    if workspaces.is_empty() {
        return "No workspaces configured.".to_string();
    }
    workspaces
        .iter()
        .map(|workspace| {
            format!(
                "Workspace {}\n  path: {}\n  configured_template: {}\n  remembered_template: {}\n  effective_template: {}\n  template_source: {}\n  rules_path: {}\n  session_ids: {}",
                workspace.name,
                workspace.path,
                option_text(workspace.configured_template.as_deref()),
                option_text(workspace.remembered_template.as_deref()),
                option_text(workspace.effective_template.as_deref()),
                option_text(workspace.template_source.as_deref()),
                workspace.rules_path,
                if workspace.session_ids.is_empty() {
                    "-".to_string()
                } else {
                    workspace.session_ids.join(", ")
                },
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Render labeled fields for `hat workspaces inspect NAME`.
pub fn render_inspect(workspace: &WorkspaceView) -> String {
    format!(
        "name: {}\npath: {}\nconfigured_template: {}\nremembered_template: {}\neffective_template: {}\ntemplate_source: {}\nrules_path: {}\nsession_ids: {}",
        workspace.name,
        workspace.path,
        option_text(workspace.configured_template.as_deref()),
        option_text(workspace.remembered_template.as_deref()),
        option_text(workspace.effective_template.as_deref()),
        option_text(workspace.template_source.as_deref()),
        workspace.rules_path,
        if workspace.session_ids.is_empty() {
            "-".to_string()
        } else {
            workspace.session_ids.join(", ")
        },
    )
}

/// Dispatch all five canonical plural workspace actions.
pub fn run(command: crate::cli::WorkspacesCommand) -> Result<i32> {
    let config_path = config_path_without_prompt()?;
    match command {
        crate::cli::WorkspacesCommand::List { json } => {
            let workspaces = list(&config_path)?;
            if json {
                crate::command_output::print_json(&Envelope::new(WorkspacesPayload {
                    workspaces,
                }))?;
            } else {
                println!("{}", render_list(&workspaces));
            }
        }
        crate::cli::WorkspacesCommand::Inspect { name, json } => {
            let workspace = inspect(&config_path, &name)?;
            if json {
                crate::command_output::print_json(&Envelope::new(WorkspacePayload { workspace }))?;
            } else {
                println!("{}", render_inspect(&workspace));
            }
        }
        crate::cli::WorkspacesCommand::Add {
            path,
            name,
            template,
        } => {
            let workspace = add(&config_path, path, name, template)?;
            println!("Added workspace {} at {}.", workspace.name, workspace.path);
        }
        crate::cli::WorkspacesCommand::Update { name, template } => {
            let workspace = update(&config_path, &name, &template)?;
            println!(
                "Updated workspace {} template to {} in {}.",
                workspace.name,
                option_text(workspace.remembered_template.as_deref()),
                workspace.rules_path
            );
        }
        crate::cli::WorkspacesCommand::Remove {
            name,
            stop_sessions,
        } => {
            remove(&config_path, &name, stop_sessions)?;
            println!("Removed workspace {} from {}.", name, config_path.display());
        }
    }
    Ok(0)
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, ContainerProfile, WorkspaceConfig};
    use crate::session::SessionRecord;
    use std::fs;
    fn temp_root() -> tempfile::TempDir {
        tempfile::tempdir_in(std::env::current_dir().expect("current directory"))
            .expect("temp root")
    }
    use std::path::{Path, PathBuf};

    fn write_config(root: &Path, workspaces: Vec<WorkspaceConfig>) -> PathBuf {
        let config_path = root.join("harness-hat.toml");
        let mut config = Config::default();
        config.logging.instance_id = Some("test-instance".to_string());
        config.docker_dir = root.join("docker");
        fs::create_dir_all(&config.docker_dir).expect("docker dir");
        config.manager.global_rules_file = root.join("global-rules.toml");
        config.workspaces = workspaces;
        config
            .container_profiles
            .insert("rust".to_string(), ContainerProfile::default());
        config
            .container_profiles
            .insert("python".to_string(), ContainerProfile::default());
        fs::write(
            &config_path,
            toml::to_string(&config).expect("serialize config"),
        )
        .expect("write config");
        config_path
    }

    fn workspace(root: &Path, name: &str, template: Option<&str>) -> WorkspaceConfig {
        WorkspaceConfig {
            name: name.to_string(),
            canonical_path: root.to_path_buf(),
            sidebar_hotkey: None,
            template: template.map(str::to_string),
            mount_cwd: false,
        }
    }

    fn session(id: &str, workspace: &str) -> SessionRecord {
        SessionRecord {
            id: id.to_string(),
            container_id: format!("container-{id}"),
            docker_name: format!("hat-{id}"),
            workspace: workspace.to_string(),
            template: "rust".to_string(),
            mount_target: Some("/workspace".to_string()),
        }
    }

    #[test]
    fn view_reports_template_precedence_and_running_session_ids() {
        let root = temp_root();
        let workspace_root = root.path().join("api");
        fs::create_dir_all(&workspace_root).expect("workspace");
        let workspace = workspace(&workspace_root, "api", Some("python"));
        let mut config = Config::default();
        config.workspaces = vec![workspace.clone()];
        crate::rules::set_workspace_template(&workspace_root.join("harness-rules.toml"), "rust")
            .expect("remember template");

        let view = workspace_view_with_sessions(&config, &workspace, &[session("12", "api")])
            .expect("view");
        assert_eq!(view.name, "api");
        assert_eq!(view.path, workspace_root.display().to_string());
        assert_eq!(view.configured_template.as_deref(), Some("python"));
        assert_eq!(view.remembered_template.as_deref(), Some("rust"));
        assert_eq!(view.effective_template.as_deref(), Some("python"));
        assert_eq!(view.template_source.as_deref(), Some("primary_config"));
        assert_eq!(
            view.rules_path,
            workspace_root
                .join("harness-rules.toml")
                .display()
                .to_string()
        );
        assert_eq!(view.session_ids, vec!["12"]);
    }

    #[test]
    fn add_rejects_duplicate_canonical_paths_and_names() {
        let root = temp_root();
        let existing_root = root.path().join("api");
        let other_root = root.path().join("other");
        fs::create_dir_all(&existing_root).expect("existing workspace");
        fs::create_dir_all(&other_root).expect("other workspace");
        let config_path = write_config(root.path(), vec![workspace(&existing_root, "api", None)]);

        let duplicate_path = add(&config_path, existing_root.clone(), None, None)
            .expect_err("duplicate path must fail");
        assert!(duplicate_path.to_string().contains("already_exists"));

        let duplicate_name = add(&config_path, other_root, Some("api".to_string()), None)
            .expect_err("duplicate name must fail");
        assert!(duplicate_name.to_string().contains("already_exists"));
    }

    #[test]
    fn add_uses_basename_and_dedupes_name() {
        let root = temp_root();
        let first = root.path().join("api");
        let second = root.path().join("other").join("api");
        fs::create_dir_all(&first).expect("first workspace");
        fs::create_dir_all(&second).expect("second workspace");
        let config_path = write_config(root.path(), vec![workspace(&first, "api", None)]);

        let added = add(&config_path, second, None, None).expect("deduped add");
        assert_eq!(added.name, "api-2");
    }

    #[test]
    fn add_keeps_registration_unchanged_when_rules_are_malformed_then_retries() {
        let root = temp_root();
        let workspace_root = root.path().join("api");
        fs::create_dir_all(&workspace_root).expect("workspace");
        let rules_path = workspace_root.join("harness-rules.toml");
        fs::write(&rules_path, "[network\n").expect("malformed rules");
        let config_path = write_config(root.path(), Vec::new());
        let before = fs::read_to_string(&config_path).expect("read config");

        let error = add(
            &config_path,
            workspace_root.clone(),
            Some("api".to_string()),
            Some("rust".to_string()),
        )
        .expect_err("malformed rules must reject add");
        assert!(error.to_string().contains("operation_failed"));
        assert_eq!(
            fs::read_to_string(&config_path).expect("read config"),
            before
        );

        fs::write(&rules_path, "version = 1\n").expect("repair rules");
        let added = add(
            &config_path,
            workspace_root,
            Some("api".to_string()),
            Some("rust".to_string()),
        )
        .expect("retry add");
        assert_eq!(added.name, "api");
        assert_eq!(
            crate::rules::load(&rules_path).unwrap().template.as_deref(),
            Some("rust")
        );
    }

    #[test]
    fn add_keeps_registration_unchanged_when_rules_path_is_unwritable_then_retries() {
        let root = temp_root();
        let workspace_root = root.path().join("api");
        fs::create_dir_all(&workspace_root).expect("workspace");
        let rules_path = workspace_root.join("harness-rules.toml");
        fs::create_dir(&rules_path).expect("rules directory");
        let config_path = write_config(root.path(), Vec::new());
        let before = fs::read_to_string(&config_path).expect("read config");

        let error = add(
            &config_path,
            workspace_root.clone(),
            Some("api".to_string()),
            Some("rust".to_string()),
        )
        .expect_err("directory rules path must reject add");
        assert!(error.to_string().contains("operation_failed"));
        assert_eq!(
            fs::read_to_string(&config_path).expect("read config"),
            before
        );

        fs::remove_dir(&rules_path).expect("remove rules directory");
        let added = add(
            &config_path,
            workspace_root,
            Some("api".to_string()),
            Some("rust".to_string()),
        )
        .expect("retry add");
        assert_eq!(added.name, "api");
    }

    #[test]
    fn update_refuses_primary_config_template_and_validates_remembered_template() {
        let root = temp_root();
        let workspace_root = root.path().join("api");
        fs::create_dir_all(&workspace_root).expect("workspace");
        let config_path = write_config(
            root.path(),
            vec![workspace(&workspace_root, "api", Some("rust"))],
        );

        let enforced = update(&config_path, "api", "python").expect_err("enforced");
        assert!(enforced.to_string().contains("template_enforced"));

        let mut config = crate::config::load(&config_path).expect("load config");
        config.workspaces[0].template = None;
        config.containers.clear();
        fs::write(
            &config_path,
            toml::to_string(&config).expect("serialize config"),
        )
        .expect("write config");
        let invalid = update(&config_path, "api", "missing").expect_err("invalid template");
        assert!(invalid.to_string().contains("not_found"));
    }

    #[test]
    fn inspect_validates_name_before_session_discovery() {
        let root = temp_root();
        let workspace_root = root.path().join("api");
        fs::create_dir_all(&workspace_root).expect("workspace");
        let mut config = Config::default();
        config.workspaces = vec![workspace(&workspace_root, "api", None)];
        let discovery_error = || -> Result<Vec<SessionRecord>> {
            Err(workspace_error("operation_failed", "docker unavailable"))
        };

        let missing = inspect_with_session_source(&config, "missing", discovery_error)
            .expect_err("missing name must be rejected before discovery");
        assert!(missing.to_string().contains("not_found"));

        let existing = inspect_with_session_source(&config, "api", || {
            Err(workspace_error("operation_failed", "docker unavailable"))
        })
        .expect_err("existing name must propagate discovery failure");
        assert!(existing.to_string().contains("operation_failed"));
    }

    #[test]
    fn update_refresh_boundary_runs_before_view_rebuild() {
        let root = temp_root();
        let workspace_root = root.path().join("api");
        fs::create_dir_all(&workspace_root).expect("workspace");
        let config_path = write_config(root.path(), vec![workspace(&workspace_root, "api", None)]);
        let config = crate::config::load(&config_path).expect("load config");

        let error = finish_workspace_mutation_with(&config_path, &config, "api", |_| {
            Err(anyhow::anyhow!("refresh failed"))
        })
        .expect_err("refresh failure must prevent view rebuild");
        assert!(error.to_string().contains("refresh failed"));
    }
    #[test]
    fn final_review_add_rejects_sensitive_workspace_without_side_effects() {
        let _env_guard = crate::TEST_ENV_LOCK.lock().expect("test env lock");
        let root = temp_root();
        let home = root.path().join("home");
        let workspace_root = home.join(".ssh").join("project");
        fs::create_dir_all(&workspace_root).expect("sensitive workspace");
        let marker = workspace_root.join("existing.txt");
        fs::write(&marker, b"untouched").expect("marker");
        let config_path = root.path().join("harness-hat.toml");
        let mut config = Config::default();
        config.docker_dir = root.path().join("docker");
        fs::create_dir_all(&config.docker_dir).expect("docker dir");
        config.manager.global_rules_file = root.path().join("global-rules.toml");
        fs::write(
            &config_path,
            toml::to_string(&config).expect("serialize config"),
        )
        .expect("write config");
        let config_before = fs::read(&config_path).expect("config before");
        assert!(
            crate::config::load_read_only(&config_path)
                .expect("load raw config")
                .logging
                .instance_id
                .is_none()
        );
        let marker_before = fs::read(&marker).expect("marker before");
        let rules_path = workspace_root.join("harness-rules.toml");
        assert!(!rules_path.exists());

        let original_home = std::env::var_os("HOME");
        unsafe { std::env::set_var("HOME", &home) };
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            add(
                &config_path,
                workspace_root.clone(),
                Some("project".to_string()),
                None,
            )
            .expect_err("sensitive workspace must be rejected before mutation")
        }));
        match original_home {
            Some(value) => unsafe { std::env::set_var("HOME", value) },
            None => unsafe { std::env::remove_var("HOME") },
        }
        let error = result.expect("sensitive workspace assertion must not panic");

        assert!(error.to_string().contains("sensitive path"));
        assert_eq!(fs::read(&config_path).expect("config after"), config_before);
        assert_eq!(fs::read(&marker).expect("marker after"), marker_before);
        assert!(!rules_path.exists(), "rules file must not be created");
    }
}

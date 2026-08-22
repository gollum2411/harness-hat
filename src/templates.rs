use anyhow::{Context, Result, bail};
use serde::Serialize;
use std::collections::HashSet;
use std::io::{self, BufRead, BufReader, Read};
use std::process::{Command, Stdio};
use std::thread;

use crate::command_output::{Envelope, print_json};
use crate::config::{Config, ContainerDef, LocalhostForward, WorkspaceConfig};

/// A resolved container definition and its redacted, serializable view.
#[derive(Debug, Clone)]
pub struct TemplateRecord {
    pub view: TemplateView,
    pub container: ContainerDef,
}

/// Public, non-secret representation of a container template.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct TemplateView {
    pub name: String,
    pub source: String,
    pub dockerfile: String,
    pub image: String,
    pub mount_target: String,
    pub memory: Option<String>,
    pub cpus: Option<String>,
    pub shm_size: Option<String>,
    pub attach_shell: Option<String>,
    pub env_names: Vec<String>,
    pub passthrough_env_names: Vec<String>,
    pub allowed_hosts: Vec<String>,
    pub localhost_forwards: Vec<LocalhostForward>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TemplatesPayload {
    pub templates: Vec<TemplateView>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TemplatePayload {
    pub template: TemplateView,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemplateError {
    pub code: &'static str,
    pub message: String,
}

impl TemplateError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for TemplateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for TemplateError {}

fn template_error(code: &'static str, message: impl Into<String>) -> anyhow::Error {
    anyhow::Error::new(TemplateError::new(code, message))
}

/// Resolve the canonical template catalog. Without a workspace this contains
/// only configured profiles. With a workspace it delegates all precedence,
/// local discovery, and naming behavior to the config resolver used by launch.
pub fn catalog(config: &Config, workspace: Option<&WorkspaceConfig>) -> Result<Vec<TemplateRecord>> {
    catalog_with_state(config, workspace, true)
}

/// Resolve a template catalog without creating or changing persistent session
/// state. Config validation uses this variant for workspace-local Dockerfiles.
pub fn catalog_read_only(
    config: &Config,
    workspace: Option<&WorkspaceConfig>,
) -> Result<Vec<TemplateRecord>> {
    catalog_with_state(config, workspace, false)
}

fn catalog_with_state(
    config: &Config,
    workspace: Option<&WorkspaceConfig>,
    create_state_dir: bool,
) -> Result<Vec<TemplateRecord>> {
    let configured_count = config.containers.len();
    let containers = match workspace {
        Some(workspace) if create_state_dir => crate::config::resolve_workspace_container_templates(
            &workspace.canonical_path,
            &config.defaults.containers,
            &config.containers,
        )?,
        Some(workspace) => crate::config::resolve_workspace_container_templates_read_only(
            &workspace.canonical_path,
            &config.defaults.containers,
            &config.containers,
        )?,
        None => config.containers.clone(),
    };

    containers
        .into_iter()
        .enumerate()
        .map(|(index, container)| {
            let source = if index < configured_count {
                "configured"
            } else {
                "workspace"
            };
            let view = view_for_container(config, &container, source);
            Ok(TemplateRecord { view, container })
        })
        .collect()
}

fn view_for_container(config: &Config, container: &ContainerDef, source: &str) -> TemplateView {
    let dockerfile = container
        .dockerfile_path
        .clone()
        .unwrap_or_else(|| config.docker_dir.join(format!("{}.dockerfile", container.image_stem)));
    let mut env_names = container.env.keys().cloned().collect::<Vec<_>>();
    env_names.sort();
    let mut passthrough_env_names = container.env_passthrough.clone();
    passthrough_env_names.sort();

    TemplateView {
        name: container.name.clone(),
        source: source.to_string(),
        dockerfile: dockerfile.display().to_string(),
        image: container.image.clone(),
        mount_target: container.mount_target.display().to_string(),
        memory: container.memory.clone(),
        cpus: container.cpus.clone(),
        shm_size: container.shm_size.clone(),
        attach_shell: container.attach_shell.clone(),
        env_names,
        passthrough_env_names,
        allowed_hosts: container.allowed_hosts.clone(),
        localhost_forwards: container.localhost_forwards.clone(),
    }
}

/// Select named templates in request order, removing duplicate names. `all`
/// selects every catalog entry in resolver order.
pub fn select_templates<'a>(
    catalog: &'a [TemplateRecord],
    names: &[String],
    all: bool,
) -> Result<Vec<&'a TemplateRecord>> {
    if all {
        if !names.is_empty() {
            return Err(template_error(
                "operation_failed",
                "template names cannot be combined with --all",
            ));
        }
        return Ok(catalog.iter().collect());
    }
    if names.is_empty() {
        return Err(template_error(
            "operation_failed",
            "template build requires at least one NAME or --all",
        ));
    }

    let mut selected = Vec::new();
    let mut seen = HashSet::new();
    for name in names {
        let Some(record) = catalog.iter().find(|record| record.view.name == *name) else {
            let available = catalog
                .iter()
                .map(|record| record.view.name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            return Err(template_error(
                "not_found",
                format!("unknown template '{name}'; available templates: {available}"),
            ));
        };
        if seen.insert(name.as_str()) {
            selected.push(record);
        }
    }
    Ok(selected)
}

/// Find an exact workspace name before invoking the catalog resolver. This is
/// important because local discovery can be expensive and must never turn a
/// misspelled workspace name into a scan of an unintended directory.
pub fn workspace_by_name<'a>(
    config: &'a Config,
    name: &str,
) -> Result<&'a WorkspaceConfig> {
    config
        .workspaces
        .iter()
        .find(|workspace| workspace.name == name)
        .ok_or_else(|| {
            let available = config
                .workspaces
                .iter()
                .map(|workspace| workspace.name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            template_error(
                "not_found",
                format!("unknown workspace '{name}'; available workspaces: {available}"),
            )
        })
}

pub fn render_list(records: &[TemplateRecord]) -> String {
    if records.is_empty() {
        return "No templates available.".to_string();
    }
    records
        .iter()
        .map(|record| {
            format!(
                "{}  source={}  image={}",
                record.view.name, record.view.source, record.view.image
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn render_inspect(view: &TemplateView) -> String {
    format!(
        "name: {}\nsource: {}\ndockerfile: {}\nimage: {}\nmount_target: {}\nmemory: {}\ncpus: {}\nshm_size: {}\nattach_shell: {}\nenv_names: {}\npassthrough_env_names: {}\nallowed_hosts: {}\nlocalhost_forwards: {}",
        view.name,
        view.source,
        view.dockerfile,
        view.image,
        view.mount_target,
        option_text(view.memory.as_deref()),
        option_text(view.cpus.as_deref()),
        option_text(view.shm_size.as_deref()),
        option_text(view.attach_shell.as_deref()),
        list_text(&view.env_names),
        list_text(&view.passthrough_env_names),
        list_text(&view.allowed_hosts),
        forwards_text(&view.localhost_forwards),
    )
}

fn option_text(value: Option<&str>) -> &str {
    value.unwrap_or("-")
}

fn list_text(values: &[String]) -> String {
    if values.is_empty() {
        "-".to_string()
    } else {
        values.join(", ")
    }
}

fn forwards_text(values: &[LocalhostForward]) -> String {
    if values.is_empty() {
        return "-".to_string();
    }
    values
        .iter()
        .map(|forward| {
            format!(
                "{}:{}",
                forward.container_port,
                forward.effective_host_port()
            )
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Dispatch a canonical template command using the same resolved catalog used
/// by workspace launch and the TUI.
pub fn run(command: crate::cli::TemplateCommand) -> Result<i32> {
    let config_path = crate::manager::discover_default_config_path().ok_or_else(|| {
        anyhow::anyhow!(
            "no harness-hat config available; run `{}` init first",
            crate::cli::COMMAND_NAME
        )
    })?;
    let config = crate::config::load(&config_path)
        .with_context(|| format!("loading config {}", config_path.display()))?;

    match command {
        crate::cli::TemplateCommand::List { workspace, json } => {
            let workspace = workspace
                .as_deref()
                .map(|name| workspace_by_name(&config, name))
                .transpose()?;
            let records = catalog(&config, workspace)?;
            if json {
                print_json(&Envelope::new(TemplatesPayload {
                    templates: records.iter().map(|record| record.view.clone()).collect(),
                }))?;
            } else {
                println!("{}", render_list(&records));
            }
        }
        crate::cli::TemplateCommand::Inspect {
            name,
            workspace,
            json,
        } => {
            let workspace = workspace
                .as_deref()
                .map(|name| workspace_by_name(&config, name))
                .transpose()?;
            let records = catalog(&config, workspace)?;
            let record = records
                .iter()
                .find(|record| record.view.name == name)
                .ok_or_else(|| {
                    let available = records
                        .iter()
                        .map(|record| record.view.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ");
                    template_error(
                        "not_found",
                        format!(
                            "unknown template '{name}'; available templates: {available}"
                        ),
                    )
                })?;
            if json {
                print_json(&Envelope::new(TemplatePayload {
                    template: record.view.clone(),
                }))?;
            } else {
                println!("{}", render_inspect(&record.view));
            }
        }
        crate::cli::TemplateCommand::Build {
            names,
            all,
            workspace,
            no_cache,
        } => {
            let workspace = workspace
                .as_deref()
                .map(|name| workspace_by_name(&config, name))
                .transpose()?;
            let records = catalog(&config, workspace)?;
            let selected = select_templates(&records, &names, all)?;
            build_selected(&config, &selected, no_cache)?;
            let names = selected
                .iter()
                .map(|record| record.view.name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            println!("Built {} template(s): {names}", selected.len());
        }
    }
    Ok(0)
}

fn build_selected(
    config: &Config,
    selected: &[&TemplateRecord],
    no_cache: bool,
) -> Result<()> {
    let requires_base = selected
        .iter()
        .any(|record| record.container.image != crate::rebuild::BASE_IMAGE_TAG);
    let base_exists = if requires_base && !no_cache {
        match crate::container::docker_image_exists(crate::rebuild::BASE_IMAGE_TAG) {
            Ok(exists) => exists,
            Err(error) => {
                eprintln!(
                    "warning: failed to inspect Docker image '{}': {error}; building base image",
                    crate::rebuild::BASE_IMAGE_TAG
                );
                false
            }
        }
    } else {
        false
    };

    let mut base_built = false;
    let mut failures = Vec::new();
    for record in selected {
        let dockerfile = record
            .container
            .dockerfile_path
            .clone()
            .unwrap_or_else(|| {
                config
                    .docker_dir
                    .join(format!("{}.dockerfile", record.container.image_stem))
            });
        let context = dockerfile.parent().unwrap_or(config.docker_dir.as_path());
        let (template_command, maybe_base_command) = crate::rebuild::build_commands_for(
            &dockerfile,
            &record.container.image,
            context,
            &config.docker_dir,
            no_cache,
        );

        if !base_built && maybe_base_command.is_some() {
            base_built = true;
            if crate::rebuild::needs_base_build(base_exists, no_cache) {
                if let Some(base_command) = maybe_base_command.as_ref()
                    && let Err(error) = run_docker_build_stream(base_command, "base image")
                {
                    failures.push(error.to_string());
                }
            }
        }

        if let Err(error) = run_docker_build_stream(&template_command, &record.view.name) {
            failures.push(error.to_string());
        }
    }

    if failures.is_empty() {
        Ok(())
    } else {
        bail!(
            "one or more template builds failed:\n{}",
            failures.join("\n")
        );
    }
}

fn run_docker_build_stream(args: &[String], label: &str) -> Result<()> {
    eprintln!("$ docker {}", shell_words::join(args));
    let mut child = Command::new("docker")
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("running Docker build for {label}"))?;
    let stdout = child
        .stdout
        .take()
        .context("capturing Docker build stdout")?;
    let stderr = child
        .stderr
        .take()
        .context("capturing Docker build stderr")?;
    let stdout_thread = thread::spawn(move || stream_docker_output(stdout));
    let stderr_thread = thread::spawn(move || stream_docker_output(stderr));
    let status = child
        .wait()
        .with_context(|| format!("waiting for Docker build for {label}"))?;

    let output_error = [stdout_thread, stderr_thread]
        .into_iter()
        .filter_map(|thread| match thread.join() {
            Ok(Ok(())) => None,
            Ok(Err(error)) => Some(error.to_string()),
            Err(_) => Some("Docker build output thread panicked".to_string()),
        })
        .next();
    if let Some(error) = output_error {
        bail!("streaming Docker build output for {label}: {error}");
    }
    if !status.success() {
        bail!("docker build for {label} exited with {status}");
    }
    Ok(())
}

fn stream_docker_output<R: Read>(reader: R) -> io::Result<()> {
    for line in BufReader::new(reader).lines() {
        eprintln!("{}", line?);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{TemplateView, catalog, select_templates};
    use crate::config::{
        Config, ContainerDef, ContainerMount, LocalhostForward, MountMode, WorkspaceConfig,
        default_mount_target,
    };
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    fn temp_root() -> tempfile::TempDir {
        tempfile::tempdir_in(std::env::current_dir().expect("current directory"))
            .expect("temp root")
    }

    fn with_temp_home<R>(home: &Path, f: impl FnOnce() -> R) -> R {
        let _guard = crate::TEST_ENV_LOCK.lock().expect("test env lock");
        let original_home = std::env::var_os("HOME");
        let original_xdg_data_home = std::env::var_os("XDG_DATA_HOME");
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            unsafe {
                std::env::set_var("HOME", home);
                std::env::set_var("XDG_DATA_HOME", home.join(".local/share"));
            }
            f()
        }));
        match original_home {
            Some(value) => unsafe { std::env::set_var("HOME", value) },
            None => unsafe { std::env::remove_var("HOME") },
        }
        match original_xdg_data_home {
            Some(value) => unsafe { std::env::set_var("XDG_DATA_HOME", value) },
            None => unsafe { std::env::remove_var("XDG_DATA_HOME") },
        }
        drop(_guard);
        match result {
            Ok(result) => result,
            Err(error) => std::panic::resume_unwind(error),
        }
    }

    fn configured_template(name: &str, root: &Path) -> ContainerDef {
        let mut env = HashMap::new();
        env.insert("ZED_SECRET_TOKEN".to_string(), "do-not-print".to_string());
        env.insert("API_KEY".to_string(), "also-secret".to_string());
        ContainerDef {
            name: name.to_string(),
            image: format!("harness-hat-{name}:local"),
            image_stem: name.to_string(),
            dockerfile_path: None,
            profile: Some(name.to_string()),
            mount_target: default_mount_target(),
            command: None,
            grayscale_palette: false,
            starter_network_allowlist: Vec::new(),
            allowed_hosts: vec!["registry.example".to_string()],
            mcp_log_paths: Vec::new(),
            mcp_log_pattern: None,
            mounts: vec![ContainerMount {
                host: root.join("seeded-secret.json"),
                container: PathBuf::from("/run/secret.json"),
                mode: MountMode::Ro,
                seed: Some(true),
                add_to_path: false,
            }],
            env,
            env_passthrough: vec!["PATH".to_string(), "ZED_SECRET_TOKEN".to_string()],
            localhost_forwards: vec![LocalhostForward {
                container_port: 8080,
                host_port: Some(18080),
            }],
            memory: Some("2g".to_string()),
            cpus: Some("1.5".to_string()),
            shm_size: Some("1g".to_string()),
            attach_shell: Some("/bin/zsh".to_string()),
            claude_settings: Some(root.join("seeded-settings.json")),
        }
    }

    fn workspace(root: &Path) -> WorkspaceConfig {
        WorkspaceConfig {
            name: "api".to_string(),
            canonical_path: root.join("api"),
            sidebar_hotkey: None,
            template: None,
            mount_cwd: false,
        }
    }

    fn config(root: &Path) -> Config {
        let docker_dir = root.join("docker");
        std::fs::create_dir_all(&docker_dir).expect("docker directory");
        let mut config = Config::default();
        config.docker_dir = docker_dir;
        config.containers = vec![configured_template("rust", root)];
        config
    }

    #[test]
    fn catalog_without_workspace_returns_configured_profiles_only() {
        let root = temp_root();
        let config = config(root.path());
        let records = catalog(&config, None).expect("catalog");
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].view.name, "rust");
        assert_eq!(records[0].view.source, "configured");
    }

    #[test]
    fn catalog_workspace_appends_local_templates_in_resolver_order() {
        let root = temp_root();
        let workspace_root = root.path().join("api");
        std::fs::create_dir_all(workspace_root.join("services")).expect("workspace");
        std::fs::write(
            workspace_root.join("custom.dockerfile"),
            "FROM harness-hat-base:local\nRUN echo local-secret\n",
        )
        .expect("local Dockerfile");
        std::fs::write(
            workspace_root.join("services/nested.dockerfile"),
            "FROM harness-hat-base:local\n",
        )
        .expect("nested Dockerfile");

        let config = config(root.path());
        let workspace = workspace(root.path());
        let records = with_temp_home(root.path(), || catalog(&config, Some(&workspace)))
            .expect("catalog");
        let names = records
            .iter()
            .map(|record| record.view.name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(names, vec!["rust", "custom", "services/nested"]);
        assert_eq!(records[0].view.source, "configured");
        assert_eq!(records[1].view.source, "workspace");
        assert_eq!(records[2].view.source, "workspace");
        assert!(records[1].view.dockerfile.ends_with("custom.dockerfile"));
    }

    #[test]
    fn template_view_contains_non_secret_fields_and_redacts_values() {
        let root = temp_root();
        let config = config(root.path());
        let workspace_root = root.path().join("api");
        std::fs::create_dir_all(&workspace_root).expect("workspace");
        std::fs::write(
            workspace_root.join("custom.dockerfile"),
            "FROM harness-hat-base:local\nRUN echo local-secret\n",
        )
        .expect("local Dockerfile");

        let record = &catalog(&config, None).expect("catalog")[0];
        let view: &TemplateView = &record.view;
        assert_eq!(view.image, "harness-hat-rust:local");
        assert_eq!(view.mount_target, "/workspace");
        assert_eq!(view.memory.as_deref(), Some("2g"));
        assert_eq!(view.cpus.as_deref(), Some("1.5"));
        assert_eq!(view.shm_size.as_deref(), Some("1g"));
        assert_eq!(view.attach_shell.as_deref(), Some("/bin/zsh"));
        assert_eq!(view.env_names, vec!["API_KEY", "ZED_SECRET_TOKEN"]);
        assert_eq!(view.passthrough_env_names, vec!["PATH", "ZED_SECRET_TOKEN"]);
        assert_eq!(view.allowed_hosts, vec!["registry.example"]);
        assert_eq!(
            view.localhost_forwards,
            vec![LocalhostForward {
                container_port: 8080,
                host_port: Some(18080),
            }]
        );

        let encoded = serde_json::to_string(view).expect("serialize view");
        assert!(encoded.contains("ZED_SECRET_TOKEN"));
        assert!(!encoded.contains("do-not-print"));
        assert!(!encoded.contains("also-secret"));

        let workspace = workspace(root.path());
        let records = with_temp_home(root.path(), || catalog(&config, Some(&workspace)))
            .expect("workspace catalog");
        let local = records
            .iter()
            .find(|record| record.view.name == "custom")
            .expect("local template");
        assert_eq!(local.view.source, "workspace");
        let local_encoded = serde_json::to_string(&local.view).expect("serialize local view");
        assert!(!local_encoded.contains("local-secret"));
    }

    #[test]
    fn unknown_template_error_lists_available_names() {
        let root = temp_root();
        let config = config(root.path());
        let records = catalog(&config, None).expect("catalog");
        let error = select_templates(&records, &["python".to_string()], false)
            .expect_err("unknown template");
        assert!(error.to_string().contains("available templates: rust"));
    }

    #[test]
    fn build_selection_deduplicates_request_order_and_supports_all() {
        let root = temp_root();
        let mut config = config(root.path());
        config
            .containers
            .push(configured_template("python", root.path()));
        let records = catalog(&config, None).expect("catalog");
        let selected = select_templates(
            &records,
            &["python".to_string(), "rust".to_string(), "python".to_string()],
            false,
        )
        .expect("select names");
        assert_eq!(
            selected
                .iter()
                .map(|record| record.view.name.as_str())
                .collect::<Vec<_>>(),
            vec!["python", "rust"]
        );
        let all = select_templates(&records, &[], true).expect("select all");
        assert_eq!(
            all.iter()
                .map(|record| record.view.name.as_str())
                .collect::<Vec<_>>(),
            vec!["rust", "python"]
        );
    }

    #[test]
    fn build_base_is_required_when_missing_or_no_cache_is_requested() {
        assert!(crate::rebuild::needs_base_build(false, false));
        assert!(crate::rebuild::needs_base_build(true, true));
        assert!(!crate::rebuild::needs_base_build(true, false));
    }
}
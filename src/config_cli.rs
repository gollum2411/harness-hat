use anyhow::{Context, Result, bail};
use serde::Serialize;
use std::path::{Path, PathBuf};

use crate::cli::ConfigCommand;
use crate::command_output::{Envelope, print_json};
use crate::config::{Config, load_read_only};

/// Stable, non-secret view of the resolved configuration path.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ConfigPathView {
    pub path: String,
}

/// Stable, non-secret validation result for a configuration.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ValidationView {
    pub path: String,
    pub valid: bool,
    pub workspaces: usize,
    pub templates: usize,
    pub rules_files_checked: usize,
}

#[derive(Debug, Serialize)]
struct ConfigPathPayload {
    config: ConfigPathView,
}

#[derive(Debug, Serialize)]
struct ValidationPayload {
    validation: ValidationView,
}

/// Write the sample configuration and return the exact path written.
///
/// The legacy top-level command passes `harness-hat.toml` as its default,
/// while canonical `config init` uses the per-user configuration location.
pub fn write_config(path: Option<PathBuf>, legacy_default: bool) -> Result<PathBuf> {
    let path = match path {
        Some(path) => path,
        None if legacy_default => PathBuf::from("harness-hat.toml"),
        None => crate::manager::default_home_config_path()?,
    };
    crate::init::write_sample_config(&path)?;
    Ok(path)
}

/// Resolve a config path without prompting or creating files.
pub fn resolve_path(explicit: Option<&Path>) -> Result<PathBuf> {
    let path = match explicit {
        Some(path) => path.to_path_buf(),
        None => crate::manager::discover_default_config_path().ok_or_else(|| {
            anyhow::anyhow!(
                "no harness-hat config found; run `hat config init` or provide an explicit path"
            )
        })?,
    };
    if !path.is_file() {
        bail!("config path is not a regular file: {}", path.display());
    }
    Ok(path)
}

fn canonical_path(path: &Path) -> Result<PathBuf> {
    path.canonicalize()
        .with_context(|| format!("cannot canonicalize config path: {}", path.display()))
}

/// Build the read-only validation view for a config path.
pub fn validate_path(path: &Path) -> Result<ValidationView> {
    let config = load_read_only(path)?;
    validate_references(path, &config)
}

fn validate_references(path: &Path, config: &Config) -> Result<ValidationView> {
    let global_rules = crate::rules::load_read_only(&config.manager.global_rules_file).with_context(|| {
        format!(
            "loading global rules file {}",
            config.manager.global_rules_file.display()
        )
    })?;
    let global_catalog = crate::templates::catalog_read_only(config, None)?;
    verify_template_reference(
        "global rules",
        global_rules.template.as_deref(),
        &global_catalog,
    )?;

    let mut rules_files_checked = 1;
    for workspace in &config.workspaces {
        let rules_path = workspace.canonical_path.join("harness-rules.toml");
        let rules = crate::rules::load_read_only(&rules_path).with_context(|| {
            format!(
                "loading rules for workspace '{}': {}",
                workspace.name,
                rules_path.display()
            )
        })?;
        rules_files_checked += 1;

        let catalog = crate::templates::catalog_read_only(config, Some(workspace))?;
        verify_template_reference(
            &format!("workspace '{}' configuration", workspace.name),
            workspace.template.as_deref(),
            &catalog,
        )?;
        verify_template_reference(
            &format!("workspace '{}' rules", workspace.name),
            rules.template.as_deref(),
            &catalog,
        )?;
    }

    Ok(ValidationView {
        path: canonical_path(path)?.display().to_string(),
        valid: true,
        workspaces: config.workspaces.len(),
        templates: config.containers.len(),
        rules_files_checked,
    })
}

fn verify_template_reference(
    source: &str,
    template: Option<&str>,
    catalog: &[crate::templates::TemplateRecord],
) -> Result<()> {
    let Some(template) = template else {
        return Ok(());
    };
    anyhow::ensure!(
        catalog.iter().any(|record| record.view.name == template),
        "{source} references template '{}' which is not present in the resolved template catalog",
        template
    );
    Ok(())
}

fn render_validation(view: &ValidationView) {
    println!(
        "config valid: {}\nworkspaces: {}\ntemplates: {}\nrules files checked: {}",
        view.path, view.workspaces, view.templates, view.rules_files_checked
    );
}

/// Execute a canonical config command. Returns the process exit code.
pub fn run(command: ConfigCommand) -> Result<i32> {
    match command {
        ConfigCommand::Init { path } => {
            let path = write_config(path, false)?;
            println!("config initialized: {}", path.display());
            Ok(0)
        }
        ConfigCommand::Path { json } => {
            let path = canonical_path(&resolve_path(None)?)?;
            let config = ConfigPathView {
                path: path.display().to_string(),
            };
            if json {
                print_json(&Envelope::new(ConfigPathPayload { config }))?;
            } else {
                println!("{}", config.path);
            }
            Ok(0)
        }
        ConfigCommand::Validate { path, json } => {
            let path = resolve_path(path.as_deref())?;
            let view = validate_path(&path)?;
            if json {
                print_json(&Envelope::new(ValidationPayload { validation: view }))?;
            } else {
                render_validation(&view);
            }
            Ok(0)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp_config() -> (tempfile::TempDir, PathBuf) {
        let temp = tempfile::tempdir_in(
            std::env::current_dir().expect("current directory"),
        )
        .expect("tempdir");
        let docker_dir = temp.path().join("docker");
        fs::create_dir(&docker_dir).expect("docker directory");
        let config = temp.path().join("harness-hat.toml");
        fs::write(
            &config,
            format!(
                "version = 1\ndocker_dir = {:?}\n[manager]\nglobal_rules_file = {:?}\n",
                docker_dir,
                temp.path().join("harness-rules.toml")
            ),
        )
        .expect("config");
        (temp, config)
    }

    #[test]
    fn validation_view_serializes_under_validation_key_without_secrets() {
        let view = ValidationView {
            path: "/tmp/harness-hat.toml".to_string(),
            valid: true,
            workspaces: 2,
            templates: 3,
            rules_files_checked: 3,
        };
        let value = serde_json::to_value(Envelope::new(ValidationPayload { validation: view }))
            .expect("serialize validation");
        assert_eq!(value["schema_version"], 1);
        assert_eq!(value["validation"]["valid"], true);
        assert!(value.get("token").is_none());
        assert!(value.get("secret").is_none());
    }

    #[test]
    fn validate_path_is_read_only() {
        let (_temp, path) = temp_config();
        let before = fs::read(&path).expect("before");
        let view = validate_path(&path).expect("validate");
        assert!(view.valid);
        assert_eq!(fs::read(&path).expect("after"), before);
        assert!(!path.with_extension("toml.lock").exists());
    }

    #[test]
    fn invalid_toml_is_rejected() {
        let (_temp, path) = temp_config();
        fs::write(&path, "version = [").expect("invalid config");
        assert!(validate_path(&path).is_err());
    }

    #[test]
    fn invalid_global_rules_are_rejected() {
        let (temp, path) = temp_config();
        fs::write(temp.path().join("harness-rules.toml"), "version = [")
            .expect("invalid rules");
        assert!(validate_path(&path).is_err());
    }

    #[test]
    fn invalid_workspace_rules_are_rejected() {
        let (temp, path) = temp_config();
        let workspace = temp.path().join("workspace");
        fs::create_dir(&workspace).expect("workspace");
        fs::write(workspace.join("harness-rules.toml"), "version = [")
            .expect("invalid workspace rules");
        let raw = fs::read_to_string(&path).expect("config");
        fs::write(
            &path,
            format!(
                "{raw}\n[[workspaces]]\nname = \"demo\"\ncanonical_path = {:?}\n",
                workspace
            ),
        )
        .expect("workspace config");
        assert!(validate_path(&path).is_err());
    }

    #[test]
    fn workspace_local_dockerfile_validation_does_not_create_keyring_state() {
        let (temp, path) = temp_config();
        let workspace = temp.path().join("workspace");
        let home = temp.path().join("home");
        std::fs::create_dir(&workspace).expect("workspace");
        std::fs::create_dir(&home).expect("home");
        std::fs::write(
            workspace.join("local.dockerfile"),
            "FROM harness-hat-base:local\n",
        )
        .expect("local Dockerfile");
        let raw = std::fs::read_to_string(&path).expect("config");
        std::fs::write(
            &path,
            format!(
                "{raw}\n[[workspaces]]\nname = \"demo\"\ncanonical_path = {:?}\n",
                workspace
            ),
        )
        .expect("workspace config");

        let _guard = crate::TEST_ENV_LOCK.lock().expect("test env lock");
        let original_home = std::env::var_os("HOME");
        let original_xdg = std::env::var_os("XDG_DATA_HOME");
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            unsafe {
                std::env::set_var("HOME", &home);
                std::env::set_var("XDG_DATA_HOME", home.join(".local/share"));
            }
            let state_dir = home.join(".local/share/harness-hat/container-keyrings");
            assert!(!state_dir.exists());
            let validation = validate_path(&path);
            assert!(validation.is_ok(), "validation failed: {validation:?}");
            assert!(!state_dir.exists());
        }));
        match original_home {
            Some(value) => unsafe { std::env::set_var("HOME", value) },
            None => unsafe { std::env::remove_var("HOME") },
        }
        match original_xdg {
            Some(value) => unsafe { std::env::set_var("XDG_DATA_HOME", value) },
            None => unsafe { std::env::remove_var("XDG_DATA_HOME") },
        }
        drop(_guard);
        result.expect("workspace-local validation must not panic");
    }


    #[test]
    fn remembered_template_must_exist_in_workspace_catalog() {
        let (temp, path) = temp_config();
        let workspace = temp.path().join("workspace");
        fs::create_dir(&workspace).expect("workspace");
        fs::write(
            workspace.join("harness-rules.toml"),
            "version = 1\ntemplate = \"missing\"\n",
        )
        .expect("workspace rules");
        let raw = fs::read_to_string(&path).expect("config");
        fs::write(
            &path,
            format!(
                "{raw}\n[[workspaces]]\nname = \"demo\"\ncanonical_path = {:?}\n",
                workspace
            ),
        )
        .expect("workspace config");
        assert!(validate_path(&path).is_err());
    }
}

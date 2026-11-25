//! Multi-target `config.toml` CRUD and path resolution.
//!
//! The config file is resolved in this order:
//! 1. an explicit `--config <PATH>` CLI value,
//! 2. the `EUCLI_RELEASE_CONFIG` environment variable,
//! 3. `<config_dir>/config.toml`, where `<config_dir>` is the
//!    `EUCLI_RELEASE_CONFIG_DIR` environment variable when set, otherwise
//!    `dirs::config_dir()/eucli-release`.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::common::is_safe_id;
use crate::error::{EucliReleaseError, Result};

/// Environment variable pointing directly at a config file.
const CONFIG_PATH_ENV: &str = "EUCLI_RELEASE_CONFIG";

/// Environment variable overriding the config directory.
const CONFIG_DIR_ENV: &str = "EUCLI_RELEASE_CONFIG_DIR";

/// Config file name inside the config directory.
const CONFIG_FILE_NAME: &str = "config.toml";

/// Catalog schema used by a target repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CatalogFormat {
    FastWindowV2,
    GenericV1,
}

/// A publish target: GitHub repository plus catalog placement rules.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetConfig {
    pub owner: String,
    pub repo: String,
    #[serde(default = "default_branch")]
    pub branch: String,
    #[serde(default = "default_catalog_file")]
    pub catalog_file: String,
    #[serde(default = "default_catalog_format")]
    pub catalog_format: CatalogFormat,
    #[serde(default = "default_tag_template")]
    pub tag_template: String,
}

/// Root configuration document.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseConfig {
    #[serde(default)]
    pub default_target: Option<String>,
    #[serde(default)]
    pub targets: BTreeMap<String, TargetConfig>,
}

fn default_branch() -> String {
    "main".to_string()
}

fn default_catalog_file() -> String {
    "catalog.json".to_string()
}

fn default_catalog_format() -> CatalogFormat {
    CatalogFormat::FastWindowV2
}

fn default_tag_template() -> String {
    "v{id}-{version}".to_string()
}

/// Resolves the config file path from the CLI flag, environment or default dir.
pub fn resolve_config_path(explicit: Option<&Path>) -> Result<PathBuf> {
    if let Some(path) = explicit {
        return Ok(path.to_path_buf());
    }
    if let Some(path) = non_empty_env(CONFIG_PATH_ENV) {
        return Ok(PathBuf::from(path));
    }
    let config_dir = match non_empty_env(CONFIG_DIR_ENV) {
        Some(dir) => PathBuf::from(dir),
        None => dirs::config_dir()
            .ok_or(EucliReleaseError::ConfigDirNotFound)?
            .join("eucli-release"),
    };
    Ok(config_dir.join(CONFIG_FILE_NAME))
}

/// Loads and validates a config file, returning an empty config when absent.
pub fn load_config(path: &Path) -> Result<ReleaseConfig> {
    if !path.exists() {
        return Ok(ReleaseConfig::default());
    }
    let text = fs::read_to_string(path)
        .map_err(|source| io_error(format!("read config {}", path.display()), source))?;
    let config: ReleaseConfig = toml::from_str(&text).map_err(|error| {
        EucliReleaseError::Config(format!("invalid config {}: {error}", path.display()))
    })?;
    validate_config(&config)?;
    Ok(config)
}

/// Serializes and writes a config file, creating parent directories.
pub fn save_config(path: &Path, config: &ReleaseConfig) -> Result<()> {
    let text = toml::to_string_pretty(config)
        .map_err(|error| EucliReleaseError::Config(format!("serialize config: {error}")))?;
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|source| {
                io_error(
                    format!("create config directory {}", parent.display()),
                    source,
                )
            })?;
        }
    }
    fs::write(path, text)
        .map_err(|source| io_error(format!("write config {}", path.display()), source))
}

/// Resolves the target to operate on, returning its name and config.
pub fn resolve_target<'a>(
    config: &'a ReleaseConfig,
    name: Option<&str>,
) -> Result<(&'a str, &'a TargetConfig)> {
    let requested = if let Some(name) = name {
        name.trim()
    } else if let Some(default) = config.default_target.as_deref() {
        default
    } else if config.targets.len() == 1 {
        config
            .targets
            .keys()
            .next()
            .map(String::as_str)
            .unwrap_or_default()
    } else {
        return Err(EucliReleaseError::TargetNotFound(format!(
            "no target selected; pass --target or configure default_target (available: {})",
            available_targets(config)
        )));
    };
    config
        .targets
        .get_key_value(requested)
        .map(|(key, target)| (key.as_str(), target))
        .ok_or_else(|| target_not_found(requested, config))
}

/// Adds (or replaces) a target and persists the config.
pub fn add_target(path: &Path, name: &str, target: TargetConfig, set_default: bool) -> Result<()> {
    let name = name.trim();
    validate_target(name, &target).map_err(EucliReleaseError::Validation)?;
    let mut config = load_config(path)?;
    let make_default = set_default || config.default_target.is_none();
    config.targets.insert(name.to_string(), target);
    if make_default {
        config.default_target = Some(name.to_string());
    }
    save_config(path, &config)
}

/// Removes a target and persists the config, returning the removed target.
pub fn remove_target(path: &Path, name: &str) -> Result<TargetConfig> {
    let name = name.trim();
    if !is_safe_id(name) {
        return Err(invalid_target_name(name));
    }
    let mut config = load_config(path)?;
    let removed = config
        .targets
        .remove(name)
        .ok_or_else(|| target_not_found(name, &config))?;
    if config.default_target.as_deref() == Some(name) {
        config.default_target = None;
    }
    save_config(path, &config)?;
    Ok(removed)
}

/// Sets the default target and persists the config.
pub fn set_default_target(path: &Path, name: &str) -> Result<()> {
    let name = name.trim();
    if !is_safe_id(name) {
        return Err(invalid_target_name(name));
    }
    let mut config = load_config(path)?;
    if !config.targets.contains_key(name) {
        return Err(target_not_found(name, &config));
    }
    config.default_target = Some(name.to_string());
    save_config(path, &config)
}

/// Validates every target and the `default_target` reference of a loaded config.
fn validate_config(config: &ReleaseConfig) -> Result<()> {
    for (name, target) in &config.targets {
        validate_target(name, target).map_err(EucliReleaseError::Config)?;
    }
    if let Some(default) = config.default_target.as_deref() {
        if !config.targets.contains_key(default) {
            return Err(EucliReleaseError::Config(format!(
                "default_target `{default}` does not match any configured target (available: {})",
                available_targets(config)
            )));
        }
    }
    Ok(())
}

/// Validates a target name and its required non-empty fields.
fn validate_target(name: &str, target: &TargetConfig) -> std::result::Result<(), String> {
    if !is_safe_id(name) {
        return Err(invalid_target_name(name).to_string());
    }
    for (field, value) in [
        ("owner", target.owner.as_str()),
        ("repo", target.repo.as_str()),
        ("branch", target.branch.as_str()),
        ("catalog_file", target.catalog_file.as_str()),
        ("tag_template", target.tag_template.as_str()),
    ] {
        if value.trim().is_empty() {
            return Err(format!("target `{name}` field `{field}` must not be empty"));
        }
    }
    Ok(())
}

fn invalid_target_name(name: &str) -> EucliReleaseError {
    EucliReleaseError::Validation(format!("target name must match [A-Za-z0-9_-]+: {name:?}"))
}

fn target_not_found(name: &str, config: &ReleaseConfig) -> EucliReleaseError {
    EucliReleaseError::TargetNotFound(format!(
        "target `{name}` is not configured (available: {})",
        available_targets(config)
    ))
}

fn available_targets(config: &ReleaseConfig) -> String {
    if config.targets.is_empty() {
        "none".to_string()
    } else {
        config
            .targets
            .keys()
            .cloned()
            .collect::<Vec<_>>()
            .join(", ")
    }
}

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn io_error(context: String, source: std::io::Error) -> EucliReleaseError {
    EucliReleaseError::Io { context, source }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::sync::Mutex;

    use tempfile::tempdir;

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    /// Restores an environment variable when dropped.
    struct EnvGuard {
        key: &'static str,
        original: Option<OsString>,
    }

    impl EnvGuard {
        fn capture(key: &'static str) -> Self {
            Self {
                key,
                original: std::env::var_os(key),
            }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            match &self.original {
                Some(value) => std::env::set_var(self.key, value),
                None => std::env::remove_var(self.key),
            }
        }
    }

    fn target(owner: &str, repo: &str) -> TargetConfig {
        TargetConfig {
            owner: owner.to_string(),
            repo: repo.to_string(),
            branch: "main".to_string(),
            catalog_file: "catalog.json".to_string(),
            catalog_format: CatalogFormat::FastWindowV2,
            tag_template: "v{id}-{version}".to_string(),
        }
    }

    fn config_with(targets: &[(&str, &str, &str)], default: Option<&str>) -> ReleaseConfig {
        let mut config = ReleaseConfig {
            default_target: default.map(str::to_string),
            targets: BTreeMap::new(),
        };
        for (name, owner, repo) in targets {
            config
                .targets
                .insert((*name).to_string(), target(owner, repo));
        }
        config
    }

    #[test]
    fn load_missing_config_returns_default() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("nested/config.toml");
        assert_eq!(load_config(&path).unwrap(), ReleaseConfig::default());
    }

    #[test]
    fn save_and_load_round_trip() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("nested/config.toml");
        let mut config = config_with(&[("fast-window", "owner", "store")], Some("fast-window"));
        config.targets.insert(
            "my-tools".to_string(),
            TargetConfig {
                owner: "owner".to_string(),
                repo: "tools".to_string(),
                branch: "dev".to_string(),
                catalog_file: "releases.json".to_string(),
                catalog_format: CatalogFormat::GenericV1,
                tag_template: "{id}-v{version}".to_string(),
            },
        );

        save_config(&path, &config).unwrap();
        let raw = fs::read_to_string(&path).unwrap();
        assert!(raw.contains("catalog_format = \"generic-v1\""), "{raw}");
        assert!(raw.contains("catalog_format = \"fast-window-v2\""), "{raw}");
        assert_eq!(load_config(&path).unwrap(), config);
    }

    #[test]
    fn load_config_applies_target_defaults() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(
            &path,
            "[targets.only]\nowner = \"owner\"\nrepo = \"repo\"\n",
        )
        .unwrap();

        let config = load_config(&path).unwrap();
        let target = &config.targets["only"];
        assert_eq!(target.branch, "main");
        assert_eq!(target.catalog_file, "catalog.json");
        assert_eq!(target.catalog_format, CatalogFormat::FastWindowV2);
        assert_eq!(target.tag_template, "v{id}-{version}");
    }

    #[test]
    fn add_target_persists_and_manages_default() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("nested/config.toml");

        add_target(&path, "first", target("owner", "first-repo"), false).unwrap();
        let config = load_config(&path).unwrap();
        assert_eq!(config.default_target.as_deref(), Some("first"));
        assert_eq!(config.targets["first"].repo, "first-repo");

        add_target(&path, "second", target("owner", "second-repo"), false).unwrap();
        assert_eq!(
            load_config(&path).unwrap().default_target.as_deref(),
            Some("first")
        );

        add_target(&path, "third", target("owner", "third-repo"), true).unwrap();
        let config = load_config(&path).unwrap();
        assert_eq!(config.default_target.as_deref(), Some("third"));
        assert_eq!(config.targets.len(), 3);

        add_target(&path, " first ", target("owner", "replaced-repo"), false).unwrap();
        let config = load_config(&path).unwrap();
        assert_eq!(config.targets["first"].repo, "replaced-repo");
        assert_eq!(config.default_target.as_deref(), Some("third"));
    }

    #[test]
    fn add_target_rejects_invalid_input() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("config.toml");

        assert!(matches!(
            add_target(&path, "bad name", target("owner", "repo"), false),
            Err(EucliReleaseError::Validation(_))
        ));
        assert!(matches!(
            add_target(&path, "bad/name", target("owner", "repo"), false),
            Err(EucliReleaseError::Validation(_))
        ));
        assert!(matches!(
            add_target(
                &path,
                "ok",
                TargetConfig {
                    owner: "  ".into(),
                    ..target("x", "repo")
                },
                false
            ),
            Err(EucliReleaseError::Validation(_))
        ));
        assert!(matches!(
            add_target(
                &path,
                "ok",
                TargetConfig {
                    tag_template: String::new(),
                    ..target("owner", "repo")
                },
                false
            ),
            Err(EucliReleaseError::Validation(_))
        ));
        assert!(!path.exists());
    }

    #[test]
    fn remove_target_removes_entry_and_clears_default() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("config.toml");
        add_target(&path, "one", target("owner", "one"), true).unwrap();
        add_target(&path, "two", target("owner", "two"), true).unwrap();

        assert_eq!(remove_target(&path, "one").unwrap().repo, "one");
        let config = load_config(&path).unwrap();
        assert!(!config.targets.contains_key("one"));
        assert_eq!(config.default_target.as_deref(), Some("two"));

        assert_eq!(remove_target(&path, " two ").unwrap().repo, "two");
        let config = load_config(&path).unwrap();
        assert!(config.targets.is_empty());
        assert_eq!(config.default_target, None);

        assert!(matches!(
            remove_target(&path, "missing"),
            Err(EucliReleaseError::TargetNotFound(_))
        ));
        assert!(matches!(
            remove_target(&path, "bad name"),
            Err(EucliReleaseError::Validation(_))
        ));
    }

    #[test]
    fn set_default_target_updates_and_validates() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("config.toml");
        add_target(&path, "one", target("owner", "one"), false).unwrap();
        add_target(&path, "two", target("owner", "two"), false).unwrap();

        set_default_target(&path, "two").unwrap();
        assert_eq!(
            load_config(&path).unwrap().default_target.as_deref(),
            Some("two")
        );

        assert!(matches!(
            set_default_target(&path, "missing"),
            Err(EucliReleaseError::TargetNotFound(_))
        ));
        assert!(matches!(
            set_default_target(&path, "bad name"),
            Err(EucliReleaseError::Validation(_))
        ));
    }

    #[test]
    fn resolve_target_prefers_explicit_then_default() {
        let config = config_with(
            &[("alpha", "owner", "alpha"), ("beta", "owner", "beta")],
            Some("beta"),
        );

        let (name, target) = resolve_target(&config, None).unwrap();
        assert_eq!(name, "beta");
        assert_eq!(target.repo, "beta");

        let (name, target) = resolve_target(&config, Some("alpha")).unwrap();
        assert_eq!(name, "alpha");
        assert_eq!(target.repo, "alpha");

        let (name, _) = resolve_target(&config, Some(" beta ")).unwrap();
        assert_eq!(name, "beta");

        assert!(matches!(
            resolve_target(&config, Some("missing")),
            Err(EucliReleaseError::TargetNotFound(_))
        ));
    }

    #[test]
    fn resolve_target_falls_back_to_sole_target() {
        let config = config_with(&[("only", "owner", "only")], None);
        let (name, target) = resolve_target(&config, None).unwrap();
        assert_eq!(name, "only");
        assert_eq!(target.repo, "only");

        let config = config_with(&[("one", "owner", "one"), ("two", "owner", "two")], None);
        assert!(matches!(
            resolve_target(&config, None),
            Err(EucliReleaseError::TargetNotFound(_))
        ));

        assert!(matches!(
            resolve_target(&ReleaseConfig::default(), None),
            Err(EucliReleaseError::TargetNotFound(_))
        ));
    }

    #[test]
    fn load_config_rejects_invalid_targets() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("config.toml");

        fs::write(
            &path,
            "[targets.\"bad name\"]\nowner = \"owner\"\nrepo = \"repo\"\n",
        )
        .unwrap();
        assert!(matches!(
            load_config(&path),
            Err(EucliReleaseError::Config(_))
        ));

        fs::write(&path, "[targets.ok]\nowner = \"\"\nrepo = \"repo\"\n").unwrap();
        assert!(matches!(
            load_config(&path),
            Err(EucliReleaseError::Config(_))
        ));

        fs::write(&path, "this is not toml").unwrap();
        assert!(matches!(
            load_config(&path),
            Err(EucliReleaseError::Config(_))
        ));
    }

    #[test]
    fn load_config_rejects_dangling_default_target() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, "default_target = \"missing\"\n").unwrap();
        assert!(matches!(
            load_config(&path),
            Err(EucliReleaseError::Config(_))
        ));
    }

    #[test]
    fn resolve_config_path_prefers_explicit_path() {
        let explicit = Path::new("explicit/config.toml");
        assert_eq!(resolve_config_path(Some(explicit)).unwrap(), explicit);
    }

    #[test]
    fn resolve_config_path_honours_env_overrides() {
        let _lock = ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _config_guard = EnvGuard::capture(CONFIG_PATH_ENV);
        let _dir_guard = EnvGuard::capture(CONFIG_DIR_ENV);

        std::env::set_var(CONFIG_PATH_ENV, "C:/tmp/env-config.toml");
        std::env::set_var(CONFIG_DIR_ENV, "C:/tmp/env-dir");

        assert_eq!(
            resolve_config_path(Some(Path::new("explicit.toml"))).unwrap(),
            PathBuf::from("explicit.toml")
        );
        assert_eq!(
            resolve_config_path(None).unwrap(),
            PathBuf::from("C:/tmp/env-config.toml")
        );

        std::env::set_var(CONFIG_PATH_ENV, "   ");
        assert_eq!(
            resolve_config_path(None).unwrap(),
            PathBuf::from("C:/tmp/env-dir").join(CONFIG_FILE_NAME)
        );

        std::env::remove_var(CONFIG_PATH_ENV);
        std::env::set_var(CONFIG_DIR_ENV, "  ");
        match dirs::config_dir() {
            Some(dir) => assert_eq!(
                resolve_config_path(None).unwrap(),
                dir.join("eucli-release").join(CONFIG_FILE_NAME)
            ),
            None => assert!(matches!(
                resolve_config_path(None),
                Err(EucliReleaseError::ConfigDirNotFound)
            )),
        }
    }
}

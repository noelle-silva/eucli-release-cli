//! Pure portable `config.toml` CRUD and path resolution.
//!
//! The config file is resolved in this order:
//! 1. an explicit `--config <PATH>` CLI value,
//! 2. `<dir_of_current_exe>/config.toml`.
//!
//! No `%APPDATA%`, no `dirs::config_dir` and no config-dir environment
//! variables are consulted: the binary is portable and owns the config file
//! that sits right next to it.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::common::{is_safe_id, normalize_relative_path};
use crate::error::{EucliReleaseError, Result};

/// Config file name next to the executable.
const CONFIG_FILE_NAME: &str = "config.toml";

/// Standard index update strategy for a target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum IndexMode {
    /// Update an array inside a single JSON file (`index_file`).
    AggregateArray,
    /// Write/delete one JSON file per item (`index_file_template`).
    PerItemFile,
    /// GitHub Release only; no index repository update.
    None,
}

impl Default for IndexMode {
    fn default() -> Self {
        Self::None
    }
}

/// A publish target: release repository, optional split index repository and
/// index placement rules.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetConfig {
    pub release_owner: String,
    pub release_repo: String,
    #[serde(default = "default_tag_template")]
    pub tag_template: String,
    #[serde(default)]
    pub index_owner: Option<String>,
    #[serde(default)]
    pub index_repo: Option<String>,
    #[serde(default = "default_index_branch")]
    pub index_branch: String,
    #[serde(default)]
    pub index_mode: IndexMode,
    #[serde(default)]
    pub index_file: Option<String>,
    #[serde(default = "default_array_field")]
    pub array_field: String,
    #[serde(default = "default_id_field")]
    pub id_field: String,
    #[serde(default = "default_version_field")]
    pub version_field: Option<String>,
    #[serde(default)]
    pub sort_by: Option<String>,
    #[serde(default)]
    pub timestamp_field: Option<String>,
    #[serde(default)]
    pub require_existing_index: bool,
    #[serde(default)]
    pub index_file_template: Option<String>,
}

impl Default for TargetConfig {
    fn default() -> Self {
        Self {
            release_owner: String::new(),
            release_repo: String::new(),
            tag_template: default_tag_template(),
            index_owner: None,
            index_repo: None,
            index_branch: default_index_branch(),
            index_mode: IndexMode::None,
            index_file: None,
            array_field: default_array_field(),
            id_field: default_id_field(),
            version_field: default_version_field(),
            sort_by: None,
            timestamp_field: None,
            require_existing_index: false,
            index_file_template: None,
        }
    }
}

impl TargetConfig {
    /// Owner of the index repository (falls back to the release owner).
    pub fn effective_index_owner(&self) -> &str {
        self.index_owner.as_deref().unwrap_or(&self.release_owner)
    }

    /// Repository of the index (falls back to the release repository).
    pub fn effective_index_repo(&self) -> &str {
        self.index_repo.as_deref().unwrap_or(&self.release_repo)
    }
}

/// Root configuration document.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseConfig {
    #[serde(default)]
    pub default_target: Option<String>,
    #[serde(default)]
    pub targets: BTreeMap<String, TargetConfig>,
}

fn default_index_branch() -> String {
    "main".to_string()
}

fn default_tag_template() -> String {
    "v{id}-{version}".to_string()
}

fn default_array_field() -> String {
    "items".to_string()
}

fn default_id_field() -> String {
    "id".to_string()
}

fn default_version_field() -> Option<String> {
    Some("version".to_string())
}

/// Resolves the config file path from the CLI flag or the executable directory.
pub fn resolve_config_path(explicit: Option<&Path>) -> Result<PathBuf> {
    if let Some(path) = explicit {
        return Ok(path.to_path_buf());
    }
    let exe = std::env::current_exe()
        .map_err(|source| io_error("resolve current executable".to_string(), source))?;
    let dir = exe.parent().ok_or(EucliReleaseError::ExeDirNotFound)?;
    Ok(dir.join(CONFIG_FILE_NAME))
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

/// Validates a target name, its shared required fields and its index rules.
fn validate_target(name: &str, target: &TargetConfig) -> std::result::Result<(), String> {
    if !is_safe_id(name) {
        return Err(invalid_target_name(name).to_string());
    }
    for (field, value) in [
        ("release_owner", target.release_owner.as_str()),
        ("release_repo", target.release_repo.as_str()),
        ("tag_template", target.tag_template.as_str()),
        ("index_branch", target.index_branch.as_str()),
    ] {
        if value.trim().is_empty() {
            return Err(format!("target `{name}` field `{field}` must not be empty"));
        }
    }
    for (field, value) in [
        ("index_owner", target.index_owner.as_deref()),
        ("index_repo", target.index_repo.as_deref()),
    ] {
        if value.is_some_and(|value| value.trim().is_empty()) {
            return Err(format!("target `{name}` field `{field}` must not be empty"));
        }
    }
    match target.index_mode {
        IndexMode::AggregateArray => validate_aggregate_target(name, target)?,
        IndexMode::PerItemFile => validate_per_item_target(name, target)?,
        IndexMode::None => {}
    }
    Ok(())
}

fn validate_aggregate_target(name: &str, target: &TargetConfig) -> std::result::Result<(), String> {
    let index_file = target
        .index_file
        .as_deref()
        .ok_or_else(|| format!("target `{name}` requires `index_file` for aggregate-array mode"))?;
    normalize_relative_path(index_file, "index_file").map_err(|error| error.to_string())?;
    for (field, value) in [
        ("array_field", target.array_field.as_str()),
        ("id_field", target.id_field.as_str()),
    ] {
        if value.trim().is_empty() {
            return Err(format!("target `{name}` field `{field}` must not be empty"));
        }
    }
    Ok(())
}

fn validate_per_item_target(name: &str, target: &TargetConfig) -> std::result::Result<(), String> {
    let template = target.index_file_template.as_deref().ok_or_else(|| {
        format!("target `{name}` requires `index_file_template` for per-item-file mode")
    })?;
    if template.trim().is_empty() {
        return Err(format!(
            "target `{name}` field `index_file_template` must not be empty"
        ));
    }
    if !template.contains("{id}") {
        return Err(format!(
            "target `{name}` field `index_file_template` must contain `{{id}}`"
        ));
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

fn io_error(context: String, source: std::io::Error) -> EucliReleaseError {
    EucliReleaseError::Io { context, source }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn aggregate_target() -> TargetConfig {
        TargetConfig {
            release_owner: "noelle-silva".to_string(),
            release_repo: "fast-window-plugins-download".to_string(),
            index_mode: IndexMode::AggregateArray,
            index_file: Some("catalog.json".to_string()),
            array_field: "apps".to_string(),
            sort_by: Some("name".to_string()),
            timestamp_field: Some("generatedAt".to_string()),
            require_existing_index: true,
            ..TargetConfig::default()
        }
    }

    fn per_item_target() -> TargetConfig {
        TargetConfig {
            release_owner: "noelle-silva".to_string(),
            release_repo: "my-tools-releases".to_string(),
            index_owner: Some("noelle-silva".to_string()),
            index_repo: Some("eucli-index".to_string()),
            index_mode: IndexMode::PerItemFile,
            index_file_template: Some("manifests/{id}.json".to_string()),
            ..TargetConfig::default()
        }
    }

    fn release_only_target(owner: &str, repo: &str) -> TargetConfig {
        TargetConfig {
            release_owner: owner.to_string(),
            release_repo: repo.to_string(),
            ..TargetConfig::default()
        }
    }

    fn config_with(targets: &[(&str, TargetConfig)], default: Option<&str>) -> ReleaseConfig {
        let mut config = ReleaseConfig {
            default_target: default.map(str::to_string),
            targets: BTreeMap::new(),
        };
        for (name, target) in targets {
            config.targets.insert((*name).to_string(), target.clone());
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
    fn save_and_load_round_trip_both_modes() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("nested/config.toml");
        let config = config_with(
            &[
                ("fast-window", aggregate_target()),
                ("my-tools", per_item_target()),
            ],
            Some("fast-window"),
        );

        save_config(&path, &config).unwrap();
        let raw = fs::read_to_string(&path).unwrap();
        assert!(raw.contains("index_mode = \"aggregate-array\""), "{raw}");
        assert!(raw.contains("index_mode = \"per-item-file\""), "{raw}");
        assert!(
            raw.contains("index_file_template = \"manifests/{id}.json\""),
            "{raw}"
        );
        assert_eq!(load_config(&path).unwrap(), config);
    }

    #[test]
    fn load_config_applies_target_defaults() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(
            &path,
            "[targets.only]\nrelease_owner = \"owner\"\nrelease_repo = \"repo\"\n",
        )
        .unwrap();

        let config = load_config(&path).unwrap();
        let target = &config.targets["only"];
        assert_eq!(target.tag_template, "v{id}-{version}");
        assert_eq!(target.index_owner, None);
        assert_eq!(target.index_repo, None);
        assert_eq!(target.index_branch, "main");
        assert_eq!(target.index_mode, IndexMode::None);
        assert_eq!(target.index_file, None);
        assert_eq!(target.array_field, "items");
        assert_eq!(target.id_field, "id");
        assert_eq!(target.version_field.as_deref(), Some("version"));
        assert_eq!(target.sort_by, None);
        assert_eq!(target.timestamp_field, None);
        assert!(!target.require_existing_index);
        assert_eq!(target.index_file_template, None);
    }

    #[test]
    fn effective_index_repo_falls_back_to_release_repo() {
        let target = release_only_target("owner", "release-repo");
        assert_eq!(target.effective_index_owner(), "owner");
        assert_eq!(target.effective_index_repo(), "release-repo");

        let target = per_item_target();
        assert_eq!(target.effective_index_owner(), "noelle-silva");
        assert_eq!(target.effective_index_repo(), "eucli-index");
    }

    #[test]
    fn index_mode_serializes_as_kebab_case_and_defaults_to_none() {
        assert_eq!(
            serde_json::to_string(&IndexMode::AggregateArray).unwrap(),
            "\"aggregate-array\""
        );
        assert_eq!(
            serde_json::to_string(&IndexMode::PerItemFile).unwrap(),
            "\"per-item-file\""
        );
        assert_eq!(serde_json::to_string(&IndexMode::None).unwrap(), "\"none\"");
        assert_eq!(IndexMode::default(), IndexMode::None);
    }

    #[test]
    fn validate_target_accepts_valid_modes() {
        assert!(validate_target("fast-window", &aggregate_target()).is_ok());
        assert!(validate_target("my-tools", &per_item_target()).is_ok());
        assert!(validate_target("plain", &release_only_target("owner", "repo")).is_ok());
    }

    #[test]
    fn validate_target_rejects_empty_required_fields() {
        for (field, target) in [
            (
                "release_owner",
                TargetConfig {
                    release_owner: "  ".to_string(),
                    ..release_only_target("owner", "repo")
                },
            ),
            (
                "release_repo",
                TargetConfig {
                    release_repo: String::new(),
                    ..release_only_target("owner", "repo")
                },
            ),
            (
                "tag_template",
                TargetConfig {
                    tag_template: " ".to_string(),
                    ..release_only_target("owner", "repo")
                },
            ),
            (
                "index_branch",
                TargetConfig {
                    index_branch: String::new(),
                    ..release_only_target("owner", "repo")
                },
            ),
            (
                "index_owner",
                TargetConfig {
                    index_owner: Some("  ".to_string()),
                    ..release_only_target("owner", "repo")
                },
            ),
            (
                "index_repo",
                TargetConfig {
                    index_repo: Some(String::new()),
                    ..release_only_target("owner", "repo")
                },
            ),
        ] {
            let error = validate_target("ok", &target).unwrap_err();
            assert!(error.contains(&format!("`{field}`")), "{field}: {error}");
        }
    }

    #[test]
    fn validate_target_rejects_invalid_aggregate_settings() {
        let missing_file = TargetConfig {
            index_file: None,
            ..aggregate_target()
        };
        let error = validate_target("ok", &missing_file).unwrap_err();
        assert!(error.contains("index_file"), "{error}");

        let unsafe_file = TargetConfig {
            index_file: Some("../catalog.json".to_string()),
            ..aggregate_target()
        };
        let error = validate_target("ok", &unsafe_file).unwrap_err();
        assert!(error.contains("unsafe"), "{error}");

        let empty_array = TargetConfig {
            array_field: "  ".to_string(),
            ..aggregate_target()
        };
        let error = validate_target("ok", &empty_array).unwrap_err();
        assert!(error.contains("array_field"), "{error}");

        let empty_id = TargetConfig {
            id_field: String::new(),
            ..aggregate_target()
        };
        let error = validate_target("ok", &empty_id).unwrap_err();
        assert!(error.contains("id_field"), "{error}");
    }

    #[test]
    fn validate_target_rejects_invalid_per_item_settings() {
        let missing_template = TargetConfig {
            index_file_template: None,
            ..per_item_target()
        };
        let error = validate_target("ok", &missing_template).unwrap_err();
        assert!(error.contains("index_file_template"), "{error}");

        let empty_template = TargetConfig {
            index_file_template: Some("   ".to_string()),
            ..per_item_target()
        };
        let error = validate_target("ok", &empty_template).unwrap_err();
        assert!(error.contains("index_file_template"), "{error}");

        let no_placeholder = TargetConfig {
            index_file_template: Some("manifests/latest.json".to_string()),
            ..per_item_target()
        };
        let error = validate_target("ok", &no_placeholder).unwrap_err();
        assert!(error.contains("{id}"), "{error}");
    }

    #[test]
    fn validate_target_rejects_invalid_name() {
        assert!(validate_target("bad name", &release_only_target("owner", "repo")).is_err());
        assert!(validate_target("bad/name", &release_only_target("owner", "repo")).is_err());
        assert!(validate_target("", &release_only_target("owner", "repo")).is_err());
    }

    #[test]
    fn add_target_persists_and_manages_default() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("nested/config.toml");

        add_target(
            &path,
            "first",
            release_only_target("owner", "first-repo"),
            false,
        )
        .unwrap();
        let config = load_config(&path).unwrap();
        assert_eq!(config.default_target.as_deref(), Some("first"));
        assert_eq!(config.targets["first"].release_repo, "first-repo");

        add_target(&path, "second", per_item_target(), false).unwrap();
        assert_eq!(
            load_config(&path).unwrap().default_target.as_deref(),
            Some("first")
        );

        add_target(&path, "third", aggregate_target(), true).unwrap();
        let config = load_config(&path).unwrap();
        assert_eq!(config.default_target.as_deref(), Some("third"));
        assert_eq!(config.targets.len(), 3);

        add_target(
            &path,
            " first ",
            release_only_target("owner", "replaced"),
            false,
        )
        .unwrap();
        let config = load_config(&path).unwrap();
        assert_eq!(config.targets["first"].release_repo, "replaced");
        assert_eq!(config.default_target.as_deref(), Some("third"));
    }

    #[test]
    fn add_target_rejects_invalid_input() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("config.toml");

        assert!(matches!(
            add_target(
                &path,
                "bad name",
                release_only_target("owner", "repo"),
                false
            ),
            Err(EucliReleaseError::Validation(_))
        ));
        assert!(matches!(
            add_target(
                &path,
                "bad/name",
                release_only_target("owner", "repo"),
                false
            ),
            Err(EucliReleaseError::Validation(_))
        ));
        assert!(matches!(
            add_target(
                &path,
                "ok",
                TargetConfig {
                    release_owner: "  ".into(),
                    ..release_only_target("owner", "repo")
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
                    ..release_only_target("owner", "repo")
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
                    index_mode: IndexMode::AggregateArray,
                    index_file: None,
                    ..release_only_target("owner", "repo")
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
        add_target(&path, "one", release_only_target("owner", "one"), true).unwrap();
        add_target(&path, "two", release_only_target("owner", "two"), true).unwrap();

        assert_eq!(remove_target(&path, "one").unwrap().release_repo, "one");
        let config = load_config(&path).unwrap();
        assert!(!config.targets.contains_key("one"));
        assert_eq!(config.default_target.as_deref(), Some("two"));

        assert_eq!(remove_target(&path, " two ").unwrap().release_repo, "two");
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
        add_target(&path, "one", release_only_target("owner", "one"), false).unwrap();
        add_target(&path, "two", release_only_target("owner", "two"), false).unwrap();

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
            &[
                ("alpha", release_only_target("owner", "alpha")),
                ("beta", release_only_target("owner", "beta")),
            ],
            Some("beta"),
        );

        let (name, target) = resolve_target(&config, None).unwrap();
        assert_eq!(name, "beta");
        assert_eq!(target.release_repo, "beta");

        let (name, target) = resolve_target(&config, Some("alpha")).unwrap();
        assert_eq!(name, "alpha");
        assert_eq!(target.release_repo, "alpha");

        let (name, _) = resolve_target(&config, Some(" beta ")).unwrap();
        assert_eq!(name, "beta");

        assert!(matches!(
            resolve_target(&config, Some("missing")),
            Err(EucliReleaseError::TargetNotFound(_))
        ));
    }

    #[test]
    fn resolve_target_falls_back_to_sole_target() {
        let config = config_with(&[("only", release_only_target("owner", "only"))], None);
        let (name, target) = resolve_target(&config, None).unwrap();
        assert_eq!(name, "only");
        assert_eq!(target.release_repo, "only");

        let config = config_with(
            &[
                ("one", release_only_target("owner", "one")),
                ("two", release_only_target("owner", "two")),
            ],
            None,
        );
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
            "[targets.\"bad name\"]\nrelease_owner = \"owner\"\nrelease_repo = \"repo\"\n",
        )
        .unwrap();
        assert!(matches!(
            load_config(&path),
            Err(EucliReleaseError::Config(_))
        ));

        fs::write(
            &path,
            "[targets.ok]\nrelease_owner = \"\"\nrelease_repo = \"repo\"\n",
        )
        .unwrap();
        assert!(matches!(
            load_config(&path),
            Err(EucliReleaseError::Config(_))
        ));

        fs::write(
            &path,
            "[targets.ok]\nrelease_owner = \"owner\"\nrelease_repo = \"repo\"\nindex_mode = \"aggregate-array\"\n",
        )
        .unwrap();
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
    fn resolve_config_path_defaults_next_to_current_executable() {
        let exe = std::env::current_exe().unwrap();
        let expected = exe.parent().unwrap().join(CONFIG_FILE_NAME);
        assert_eq!(resolve_config_path(None).unwrap(), expected);
    }
}

//! Multi-target `config.toml` CRUD and path resolution.
//!
//! The public types and signatures are final; implementations land in T03.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::Result;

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
#[allow(unused_variables)]
pub fn resolve_config_path(explicit: Option<&Path>) -> Result<PathBuf> {
    todo!()
}

/// Loads and validates a config file, returning an empty config when absent.
#[allow(unused_variables)]
pub fn load_config(path: &Path) -> Result<ReleaseConfig> {
    todo!()
}

/// Serializes and writes a config file, creating parent directories.
#[allow(unused_variables)]
pub fn save_config(path: &Path, config: &ReleaseConfig) -> Result<()> {
    todo!()
}

/// Resolves the target to operate on, returning its name and config.
#[allow(unused_variables)]
pub fn resolve_target<'a>(
    config: &'a ReleaseConfig,
    name: Option<&str>,
) -> Result<(&'a str, &'a TargetConfig)> {
    todo!()
}

/// Adds (or replaces) a target and persists the config.
#[allow(unused_variables)]
pub fn add_target(path: &Path, name: &str, target: TargetConfig, set_default: bool) -> Result<()> {
    todo!()
}

/// Removes a target and persists the config, returning the removed target.
#[allow(unused_variables)]
pub fn remove_target(path: &Path, name: &str) -> Result<TargetConfig> {
    todo!()
}

/// Sets the default target and persists the config.
#[allow(unused_variables)]
pub fn set_default_target(path: &Path, name: &str) -> Result<()> {
    todo!()
}

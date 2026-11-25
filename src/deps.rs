//! Tauri npm vs `Cargo.lock` minor-version dependency parity checker.
//!
//! The public types and signatures are final; implementations land in T04.

use std::collections::BTreeMap;
use std::path::Path;

use serde::Serialize;

use crate::error::Result;

/// Per-package dependency status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum DepEntryStatus {
    Ok,
    Loose,
    Drift,
    Unbound,
}

/// One npm package compared against its Rust crate counterpart.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DepEntry {
    pub package_name: String,
    pub crate_name: String,
    pub crate_version: String,
    pub declared_range: String,
    pub installed_version: String,
    pub status: DepEntryStatus,
    pub suggested_range: Option<String>,
}

/// Aggregate dependency status for one app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum AppDepStatus {
    Ok,
    Loose,
    Failing,
    Skipped,
    Unavailable,
}

/// Dependency report for one app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AppDepReport {
    pub app_name: String,
    pub app_dir: String,
    pub status: AppDepStatus,
    pub detail: String,
    pub entries: Vec<DepEntry>,
}

/// Maps an `@tauri-apps/*` npm package name to its Rust crate name.
#[allow(unused_variables)]
pub fn crate_name_for_npm_package(package_name: &str) -> String {
    todo!()
}

/// Returns the `major.minor` prefix of a version, if present.
#[allow(unused_variables)]
pub fn minor_of(version: &str) -> Option<String> {
    todo!()
}

/// Returns `true` when the declared range can cross a minor version boundary.
#[allow(unused_variables)]
pub fn range_crosses_minor(range: &str) -> bool {
    todo!()
}

/// Reads `name -> version` pairs from a `Cargo.lock` file.
#[allow(unused_variables)]
pub fn read_crate_versions(cargo_lock_path: &Path) -> Result<BTreeMap<String, String>> {
    todo!()
}

/// Inspects one app directory and reports its dependency parity.
#[allow(unused_variables)]
pub fn inspect_app_deps(app_name: &str, app_dir: &Path) -> AppDepReport {
    todo!()
}

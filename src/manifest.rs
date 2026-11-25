//! Strict `fw-app.json` manifest parser and validator.
//!
//! The public types and signatures are final; implementations land in T04.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::Result;

/// Manifest file name inside the protocol directory.
pub const MANIFEST_FILE_NAME: &str = "fw-app.json";

/// Manifest `type` value for desktop applications.
pub const APP_TYPE_DESKTOP: &str = "desktop-app";

/// Manifest `type` value for service applications.
pub const APP_TYPE_SERVICE: &str = "service-app";

/// A user-facing command exposed by the app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppCommand {
    pub id: String,
    pub title: String,
}

/// An allowed exception for a reserved name inside the store package.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReservedNameExemption {
    pub name: String,
    pub reason: String,
}

/// Validated manifest facts shared by packaging, verification and publishing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestFacts {
    pub app_type: String,
    pub id: String,
    pub name: String,
    pub description: String,
    pub version_source: String,
    pub executable: String,
    pub icon: String,
    pub service: Option<serde_json::Value>,
    pub commands: Vec<AppCommand>,
    pub reserved_name_exemptions: Vec<ReservedNameExemption>,
}

/// Locates the protocol directory that contains `fw-app.json`.
#[allow(unused_variables)]
pub fn locate_protocol_dir(app_dir: &Path) -> Result<PathBuf> {
    todo!()
}

/// Reads `<protocol_dir>/fw-app.json` as raw JSON.
#[allow(unused_variables)]
pub fn read_manifest_raw(protocol_dir: &Path) -> Result<serde_json::Value> {
    todo!()
}

/// Parses the optional `reservedNameExemptions` array.
#[allow(unused_variables)]
pub fn parse_reserved_name_exemptions(
    value: Option<&serde_json::Value>,
) -> Result<Vec<ReservedNameExemption>> {
    todo!()
}

/// Returns `true` when `name` is explicitly exempted.
#[allow(unused_variables)]
pub fn is_reserved_name_exempted(exemptions: &[ReservedNameExemption], name: &str) -> bool {
    todo!()
}

/// Parses and validates a raw manifest document.
#[allow(unused_variables)]
pub fn parse_manifest_facts(raw: &serde_json::Value) -> Result<ManifestFacts> {
    todo!()
}

/// Reads and validates the manifest inside the protocol directory.
#[allow(unused_variables)]
pub fn load_manifest_facts(protocol_dir: &Path) -> Result<ManifestFacts> {
    todo!()
}

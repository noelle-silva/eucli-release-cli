//! Offline store package verifier.
//!
//! The public types and signatures are final; implementations land in T06.

use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::common::ArtifactFacts;
use crate::error::Result;

/// Outcome of a single verification check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VerifyCheck {
    pub name: String,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Catalog entry facts confirmed by an optional local catalog check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CatalogCheckResult {
    pub id: String,
    pub version: String,
    pub sha256: String,
    #[serde(rename = "downloadUrl")]
    pub download_url: String,
}

/// Full verification result for one store package.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VerifyResult {
    #[serde(rename = "appId")]
    pub app_id: String,
    pub version: String,
    pub artifact: ArtifactFacts,
    pub checks: Vec<VerifyCheck>,
    pub catalog: Option<CatalogCheckResult>,
}

/// Picks the most recently modified non-hidden file in `<protocol_dir>/dist`.
#[allow(unused_variables)]
pub fn latest_artifact_in_dist(protocol_dir: &Path) -> Result<PathBuf> {
    todo!()
}

/// Verifies a store package offline against its source manifest.
#[allow(unused_variables)]
pub fn verify_store_package(
    app_dir: &Path,
    zip_path: Option<&Path>,
    catalog_path: Option<&Path>,
) -> Result<VerifyResult> {
    todo!()
}

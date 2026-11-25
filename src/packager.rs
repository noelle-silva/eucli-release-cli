//! Store package builder: deterministic archive ZIP and exploded overlay.
//!
//! The public types and signatures are final; implementations land in T06.

use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::error::Result;

/// Output form of a store package.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackageForm {
    Archive,
    Exploded,
}

/// Facts about a packaged store artifact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PackResult {
    pub path: PathBuf,
    pub name: String,
    pub sha256: Option<String>,
    pub size_bytes: Option<u64>,
}

/// Unpacks a ZIP archive while rejecting unsafe paths.
#[allow(unused_variables)]
pub fn unpack_zip_safe(archive_path: &Path, target_dir: &Path) -> Result<()> {
    todo!()
}

/// Packs a directory into a deterministic deflated ZIP archive.
#[allow(unused_variables)]
pub fn pack_zip_dir(source_dir: &Path, target_path: &Path) -> Result<()> {
    todo!()
}

/// Overlay-copies a tree, overwriting matching files and preserving others.
#[allow(unused_variables)]
pub fn overlay_copy_tree(source_dir: &Path, target_dir: &Path) -> Result<()> {
    todo!()
}

/// Builds a store package in the requested form.
#[allow(unused_variables)]
pub fn pack_store_package(
    app_dir: &Path,
    raw_zip: &Path,
    form: PackageForm,
    out_dir: Option<&Path>,
) -> Result<PackResult> {
    todo!()
}

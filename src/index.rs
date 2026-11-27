//! Generic static JSON index engine (stub for T10).
//!
//! Renders user-supplied JSON entry templates from release facts and applies
//! the `aggregate-array` / `per-item-file` index update rules. T10 fills in
//! these declarations with behaviour; T09 only fixes their public interface.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::TargetConfig;
use crate::error::Result;

/// One uploaded asset as indexed in a rendered entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UploadedAssetMeta {
    pub name: String,
    #[serde(rename = "downloadUrl")]
    pub download_url: String,
    pub sha256: String,
    #[serde(rename = "sizeBytes")]
    pub size_bytes: u64,
}

/// Every fact a rendered index entry may reference about the release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseContext {
    pub id: String,
    pub version: String,
    pub tag: String,
    pub release_url: String,
    pub generated_at: String,
    pub assets: Vec<UploadedAssetMeta>,
}

/// An item removed from an aggregate index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemovedIndexItem {
    pub id: String,
    pub version: Option<String>,
    pub entry: Value,
}

/// Renders an index entry template with release placeholders.
pub fn render_entry_template(template: &Value, ctx: &ReleaseContext) -> Result<Value> {
    let _ = (template, ctx);
    todo!("T10: render_entry_template")
}

/// Builds the default generic entry when no custom template is supplied.
pub fn build_default_entry(
    ctx: &ReleaseContext,
    name: Option<&str>,
    description: Option<&str>,
) -> Value {
    let _ = (ctx, name, description);
    todo!("T10: build_default_entry")
}

/// Renders the per-item index file path from its template.
pub fn render_per_item_path(template: &str, id: &str, version: &str) -> Result<String> {
    let _ = (template, id, version);
    todo!("T10: render_per_item_path")
}

/// Enforces the aggregate-array version policy before any release upload.
pub fn assert_aggregate_version_policy(
    existing: Option<&Value>,
    target: &TargetConfig,
    id: &str,
    new_version: &str,
) -> Result<()> {
    let _ = (existing, target, id, new_version);
    todo!("T10: assert_aggregate_version_policy")
}

/// Inserts or replaces an entry in the aggregate-array index document.
pub fn upsert_aggregate_index(
    existing: Option<&Value>,
    target: &TargetConfig,
    id: &str,
    new_version: &str,
    entry: Value,
    generated_at: &str,
) -> Result<Value> {
    let _ = (existing, target, id, new_version, entry, generated_at);
    todo!("T10: upsert_aggregate_index")
}

/// Removes an entry from the aggregate-array index document.
pub fn remove_aggregate_index(
    existing: &Value,
    target: &TargetConfig,
    id: &str,
    generated_at: &str,
) -> Result<(Value, RemovedIndexItem)> {
    let _ = (existing, target, id, generated_at);
    todo!("T10: remove_aggregate_index")
}

/// Enforces the per-item-file version policy before any release upload.
pub fn assert_per_item_version_policy(
    existing: Option<&Value>,
    target: &TargetConfig,
    id: &str,
    new_version: &str,
) -> Result<()> {
    let _ = (existing, target, id, new_version);
    todo!("T10: assert_per_item_version_policy")
}

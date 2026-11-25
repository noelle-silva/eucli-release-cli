//! Static catalog engine for both `fast-window-v2` and `generic-v1` formats.
//!
//! The public types and signatures are final; implementations land in T05.

use serde::{Deserialize, Serialize};

use crate::error::Result;

/// One downloadable asset of a generic catalog item.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GenericAsset {
    pub name: String,
    pub platform: String,
    #[serde(rename = "downloadUrl")]
    pub download_url: String,
    pub sha256: String,
    #[serde(rename = "sizeBytes")]
    pub size_bytes: u64,
}

/// One item of a `generic-v1` catalog.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GenericCatalogItem {
    pub id: String,
    pub name: String,
    pub description: String,
    pub version: String,
    pub tag: String,
    pub assets: Vec<GenericAsset>,
}

/// Summary of an entry removed from a catalog.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemovedEntry {
    pub id: String,
    pub name: String,
    pub version: String,
}

/// Validates the top-level `fast-window-v2` catalog shape.
#[allow(unused_variables)]
pub fn assert_fw_catalog_shape(catalog: &serde_json::Value) -> Result<()> {
    todo!()
}

/// Rejects equal or lower versions for an already published app.
#[allow(unused_variables)]
pub fn assert_fw_publish_version_policy(
    catalog: &serde_json::Value,
    app_id: &str,
    version: &str,
) -> Result<()> {
    todo!()
}

/// Inserts or replaces an app entry and returns the rebuilt catalog.
#[allow(unused_variables)]
pub fn upsert_fw_app(
    catalog: &serde_json::Value,
    app_entry: serde_json::Value,
    generated_at: &str,
) -> Result<serde_json::Value> {
    todo!()
}

/// Removes an app entry and returns the rebuilt catalog plus removal summary.
#[allow(unused_variables)]
pub fn remove_fw_app(
    catalog: &serde_json::Value,
    app_id: &str,
    generated_at: &str,
) -> Result<(serde_json::Value, RemovedEntry)> {
    todo!()
}

/// Validates the top-level `generic-v1` catalog shape.
#[allow(unused_variables)]
pub fn assert_generic_catalog_shape(catalog: &serde_json::Value) -> Result<()> {
    todo!()
}

/// Rejects equal or lower versions for an already published item.
#[allow(unused_variables)]
pub fn assert_generic_publish_version_policy(
    catalog: &serde_json::Value,
    item_id: &str,
    version: &str,
) -> Result<()> {
    todo!()
}

/// Inserts or replaces a generic item and returns the rebuilt catalog.
#[allow(unused_variables)]
pub fn upsert_generic_item(
    catalog: &serde_json::Value,
    item: &GenericCatalogItem,
    generated_at: &str,
) -> Result<serde_json::Value> {
    todo!()
}

/// Removes a generic item and returns the rebuilt catalog plus removal summary.
#[allow(unused_variables)]
pub fn remove_generic_item(
    catalog: &serde_json::Value,
    item_id: &str,
    generated_at: &str,
) -> Result<(serde_json::Value, RemovedEntry)> {
    todo!()
}

/// Builds an empty `generic-v1` catalog document.
#[allow(unused_variables)]
pub fn empty_generic_catalog(generated_at: &str) -> serde_json::Value {
    todo!()
}

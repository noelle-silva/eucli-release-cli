//! Static catalog engine for both `fast-window-v2` and `generic-v1` formats.
//!
//! These are pure data operations: validate, rebuild, upsert and remove
//! catalog entries without touching the network or the filesystem.
//!
//! - `fast-window-v2` mirrors `legacy/modules/fast-window-dev-store-catalog.mjs`.
//! - `generic-v1` applies the same strict ascending-SemVer policy to arbitrary
//!   release repositories, sorting items by `id`.

use std::cmp::Ordering;

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::common;
use crate::error::{EucliReleaseError, Result};

/// `catalogVersion` of the FastWindow app-store catalog.
const FW_CATALOG_VERSION: u64 = 2;

/// `catalogVersion` of the generic catalog.
const GENERIC_CATALOG_VERSION: u64 = 1;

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
pub fn assert_fw_catalog_shape(catalog: &serde_json::Value) -> Result<()> {
    if !catalog.is_object() {
        return Err(catalog_error("catalog must be a JSON object"));
    }
    if catalog.get("catalogVersion").and_then(Value::as_u64) != Some(FW_CATALOG_VERSION) {
        return Err(catalog_error("catalog.catalogVersion must be 2"));
    }
    if !catalog.get("apps").is_some_and(Value::is_array) {
        return Err(catalog_error("catalog.apps must be an array"));
    }
    if !catalog.get("plugins").is_some_and(Value::is_array) {
        return Err(catalog_error("catalog.plugins must be an array"));
    }
    Ok(())
}

/// Rejects equal or lower versions for an already published app.
pub fn assert_fw_publish_version_policy(
    catalog: &serde_json::Value,
    app_id: &str,
    version: &str,
) -> Result<()> {
    assert_fw_catalog_shape(catalog)?;
    let app_id = app_id.trim();
    let Some(published) = find_entry(field_array(catalog, "apps")?, app_id) else {
        return Ok(());
    };
    let published_version = entry_text(published, "version");
    let published_version = published_version.trim();
    match common::compare_semver_strict(version, published_version)? {
        Ordering::Equal => Err(catalog_error(format!(
            "app {app_id}@{version}: version already published, overwrite forbidden"
        ))),
        Ordering::Less => Err(catalog_error(format!(
            "app {app_id}: version must increase (published {published_version}, requested {version})"
        ))),
        Ordering::Greater => Ok(()),
    }
}

/// Inserts or replaces an app entry and returns the rebuilt catalog.
pub fn upsert_fw_app(
    catalog: &serde_json::Value,
    app_entry: serde_json::Value,
    generated_at: &str,
) -> Result<serde_json::Value> {
    assert_fw_catalog_shape(catalog)?;
    let app_id = app_entry
        .as_object()
        .and_then(|entry| entry.get("id"))
        .and_then(Value::as_str)
        .ok_or_else(|| catalog_error("app entry must be an object with a string id"))?;
    if !common::is_safe_id(app_id) {
        return Err(invalid_id_error("app", app_id));
    }
    let app_id = app_id.trim();

    let mut apps: Vec<Value> = field_array(catalog, "apps")?
        .iter()
        .filter(|existing| entry_id(existing) != app_id)
        .cloned()
        .collect();
    apps.push(app_entry);
    build_fw_catalog(catalog, apps, generated_at)
}

/// Removes an app entry and returns the rebuilt catalog plus removal summary.
pub fn remove_fw_app(
    catalog: &serde_json::Value,
    app_id: &str,
    generated_at: &str,
) -> Result<(serde_json::Value, RemovedEntry)> {
    assert_fw_catalog_shape(catalog)?;
    if !common::is_safe_id(app_id) {
        return Err(invalid_id_error("app", app_id));
    }
    let app_id = app_id.trim();

    let apps = field_array(catalog, "apps")?;
    let removed = find_entry(apps, app_id)
        .ok_or_else(|| catalog_error(format!("app not found in catalog: {app_id}")))?;
    let removed_entry = to_removed_entry(removed);
    let remaining: Vec<Value> = apps
        .iter()
        .filter(|existing| entry_id(existing) != app_id)
        .cloned()
        .collect();
    let next_catalog = build_fw_catalog(catalog, remaining, generated_at)?;
    Ok((next_catalog, removed_entry))
}

/// Validates the top-level `generic-v1` catalog shape.
pub fn assert_generic_catalog_shape(catalog: &serde_json::Value) -> Result<()> {
    if !catalog.is_object() {
        return Err(catalog_error("catalog must be a JSON object"));
    }
    if catalog.get("catalogVersion").and_then(Value::as_u64) != Some(GENERIC_CATALOG_VERSION) {
        return Err(catalog_error("catalog.catalogVersion must be 1"));
    }
    if !catalog.get("items").is_some_and(Value::is_array) {
        return Err(catalog_error("catalog.items must be an array"));
    }
    Ok(())
}

/// Rejects equal or lower versions for an already published item.
pub fn assert_generic_publish_version_policy(
    catalog: &serde_json::Value,
    item_id: &str,
    version: &str,
) -> Result<()> {
    assert_generic_catalog_shape(catalog)?;
    let item_id = item_id.trim();
    let Some(published) = find_entry(field_array(catalog, "items")?, item_id) else {
        return Ok(());
    };
    let published_version = entry_text(published, "version");
    let published_version = published_version.trim();
    match common::compare_semver_strict(version, published_version)? {
        Ordering::Equal => Err(catalog_error(format!(
            "item {item_id}@{version}: version already published, overwrite forbidden"
        ))),
        Ordering::Less => Err(catalog_error(format!(
            "item {item_id}: version must increase (published {published_version}, requested {version})"
        ))),
        Ordering::Greater => Ok(()),
    }
}

/// Inserts or replaces a generic item and returns the rebuilt catalog.
pub fn upsert_generic_item(
    catalog: &serde_json::Value,
    item: &GenericCatalogItem,
    generated_at: &str,
) -> Result<serde_json::Value> {
    assert_generic_catalog_shape(catalog)?;
    if !common::is_safe_id(&item.id) {
        return Err(invalid_id_error("item", &item.id));
    }
    if common::parse_semver_strict(&item.version).is_none() {
        return Err(catalog_error(format!(
            "item {} version must be x.y.z: {}",
            item.id.trim(),
            item.version.trim()
        )));
    }
    let item_id = item.id.trim();

    let mut items: Vec<Value> = field_array(catalog, "items")?
        .iter()
        .filter(|existing| entry_id(existing) != item_id)
        .cloned()
        .collect();
    items.push(
        serde_json::to_value(item)
            .map_err(|error| catalog_error(format!("cannot serialize catalog item: {error}")))?,
    );
    Ok(build_generic_catalog(items, generated_at))
}

/// Removes a generic item and returns the rebuilt catalog plus removal summary.
pub fn remove_generic_item(
    catalog: &serde_json::Value,
    item_id: &str,
    generated_at: &str,
) -> Result<(serde_json::Value, RemovedEntry)> {
    assert_generic_catalog_shape(catalog)?;
    if !common::is_safe_id(item_id) {
        return Err(invalid_id_error("item", item_id));
    }
    let item_id = item_id.trim();

    let items = field_array(catalog, "items")?;
    let removed = find_entry(items, item_id)
        .ok_or_else(|| catalog_error(format!("item not found in catalog: {item_id}")))?;
    let removed_entry = to_removed_entry(removed);
    let remaining: Vec<Value> = items
        .iter()
        .filter(|existing| entry_id(existing) != item_id)
        .cloned()
        .collect();
    Ok((
        build_generic_catalog(remaining, generated_at),
        removed_entry,
    ))
}

/// Builds an empty `generic-v1` catalog document.
pub fn empty_generic_catalog(generated_at: &str) -> serde_json::Value {
    json!({
        "catalogVersion": GENERIC_CATALOG_VERSION,
        "generatedAt": generated_at,
        "items": [],
    })
}

/// Rebuilds a `fast-window-v2` catalog: normalized host (when present), sorted
/// apps and plugins, refreshed `generatedAt`.
fn build_fw_catalog(catalog: &Value, mut apps: Vec<Value>, generated_at: &str) -> Result<Value> {
    sort_entries_by_name(&mut apps);
    let mut plugins = field_array(catalog, "plugins")?.clone();
    sort_entries_by_name(&mut plugins);

    let host = match catalog.get("host") {
        Some(host) => Some(normalize_host_entry(host)?),
        None => None,
    };

    let mut rebuilt = Map::new();
    rebuilt.insert("catalogVersion".to_string(), json!(FW_CATALOG_VERSION));
    rebuilt.insert("generatedAt".to_string(), json!(generated_at));
    if let Some(host) = host {
        rebuilt.insert("host".to_string(), host);
    }
    rebuilt.insert("apps".to_string(), Value::Array(apps));
    rebuilt.insert("plugins".to_string(), Value::Array(plugins));
    Ok(Value::Object(rebuilt))
}

/// Rebuilds a `generic-v1` catalog with items sorted by `id`.
fn build_generic_catalog(mut items: Vec<Value>, generated_at: &str) -> Value {
    items.sort_by(|left, right| entry_id(left).cmp(entry_id(right)));
    json!({
        "catalogVersion": GENERIC_CATALOG_VERSION,
        "generatedAt": generated_at,
        "items": items,
    })
}

/// Validates a host entry and returns its clean normalized representation.
fn normalize_host_entry(host: &Value) -> Result<Value> {
    let host_object = host
        .as_object()
        .ok_or_else(|| catalog_error("catalog.host must be an object"))?;

    if host_object.get("id").and_then(Value::as_str) != Some("fast-window") {
        return Err(catalog_error("catalog.host.id must be fast-window"));
    }

    let name = host_object
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .ok_or_else(|| catalog_error("catalog.host.name must be a non-empty string"))?;

    let version = host_object
        .get("version")
        .and_then(Value::as_str)
        .and_then(common::parse_semver_strict)
        .ok_or_else(|| catalog_error("catalog.host.version must be x.y.z"))?;

    let windows = host_object
        .get("platforms")
        .and_then(|platforms| platforms.get("windows"))
        .and_then(Value::as_object)
        .ok_or_else(|| catalog_error("catalog.host.platforms.windows must be an object"))?;

    if windows.get("installerType").and_then(Value::as_str) != Some("msi") {
        return Err(catalog_error(
            "catalog.host.platforms.windows.installerType must be msi",
        ));
    }

    let download_url = windows
        .get("downloadUrl")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|url| url.starts_with("https://"))
        .ok_or_else(|| {
            catalog_error("catalog.host.platforms.windows.downloadUrl must be an https:// URL")
        })?;

    let sha256 = windows
        .get("sha256")
        .and_then(Value::as_str)
        .map(|value| value.trim().to_ascii_lowercase())
        .filter(|value| is_sha256_hex(value))
        .ok_or_else(|| {
            catalog_error("catalog.host.platforms.windows.sha256 must be a sha256 hex string")
        })?;

    let size_bytes = match windows.get("sizeBytes") {
        Some(value) => Some(value.as_u64().ok_or_else(|| {
            catalog_error("catalog.host.platforms.windows.sizeBytes must be a non-negative integer")
        })?),
        None => None,
    };

    let mut normalized_windows = Map::new();
    normalized_windows.insert("installerType".to_string(), json!("msi"));
    normalized_windows.insert("downloadUrl".to_string(), json!(download_url));
    normalized_windows.insert("sha256".to_string(), json!(sha256));
    if let Some(size_bytes) = size_bytes {
        normalized_windows.insert("sizeBytes".to_string(), json!(size_bytes));
    }

    Ok(json!({
        "id": "fast-window",
        "name": name,
        "version": version,
        "platforms": { "windows": Value::Object(normalized_windows) },
    }))
}

/// Returns the array stored under `field`, failing fast when it is not an array.
fn field_array<'a>(catalog: &'a Value, field: &str) -> Result<&'a Vec<Value>> {
    catalog
        .get(field)
        .and_then(Value::as_array)
        .ok_or_else(|| catalog_error(format!("catalog.{field} must be an array")))
}

/// Finds a catalog entry whose trimmed `id` matches the given id.
fn find_entry<'a>(entries: &'a [Value], id: &str) -> Option<&'a Value> {
    entries.iter().find(|entry| entry_id(entry) == id)
}

/// Returns the trimmed `id` of a catalog entry, or `""` when absent.
fn entry_id(entry: &Value) -> &str {
    entry
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
}

/// Returns the `name` of a catalog entry, or `""` when absent.
fn entry_name(entry: &Value) -> &str {
    entry.get("name").and_then(Value::as_str).unwrap_or("")
}

/// Returns a string field of a catalog entry, or `""` when absent.
fn entry_text(entry: &Value, field: &str) -> String {
    entry
        .get(field)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// Sorts catalog entries by `name` ascending; missing names count as `""`.
fn sort_entries_by_name(entries: &mut [Value]) {
    entries.sort_by(|left, right| entry_name(left).cmp(entry_name(right)));
}

/// Builds a [`RemovedEntry`] from a catalog entry.
fn to_removed_entry(entry: &Value) -> RemovedEntry {
    RemovedEntry {
        id: entry_text(entry, "id"),
        name: entry_text(entry, "name"),
        version: entry_text(entry, "version"),
    }
}

/// Returns `true` for a lowercase 64-character hexadecimal digest.
fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn catalog_error(message: impl Into<String>) -> EucliReleaseError {
    EucliReleaseError::Catalog(message.into())
}

fn invalid_id_error(kind: &str, value: &str) -> EucliReleaseError {
    let shown = value.trim();
    let shown = if shown.is_empty() { "(empty)" } else { shown };
    catalog_error(format!("{kind} id is invalid: {shown}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::EucliReleaseError;

    const GENERATED_AT: &str = "2026-05-02T00:00:00.000Z";

    fn fake_host_entry() -> Value {
        json!({
            "id": "fast-window",
            "name": "Fast Window",
            "version": "1.8.5",
            "platforms": {
                "windows": {
                    "installerType": "msi",
                    "downloadUrl": "https://github.com/noelle-silva/fast-window/releases/download/vhost-1.8.5/fast-window-1.8.5-windows-x64.msi",
                    "sha256": "a".repeat(64),
                    "sizeBytes": 123,
                }
            }
        })
    }

    fn app_entry(id: &str, name: &str, version: &str) -> Value {
        json!({
            "id": id,
            "name": name,
            "description": format!("{name} app"),
            "version": version,
            "icon": { "type": "data", "dataUrl": "data:image/svg+xml;base64,AA==" },
            "platforms": {
                "windows": {
                    "downloadUrl": format!("https://example.com/{id}.zip"),
                    "sha256": "b".repeat(64),
                }
            }
        })
    }

    fn catalog_with(apps: Vec<Value>) -> Value {
        json!({ "catalogVersion": 2, "apps": apps, "plugins": [] })
    }

    fn catalog_with_host(host: Value) -> Value {
        let mut catalog = catalog_with(vec![app_entry("demo", "Demo", "1.0.0")]);
        catalog["host"] = host;
        catalog
    }

    fn entry_ids(entries: &Value) -> Vec<&str> {
        entries
            .as_array()
            .expect("entries must be an array")
            .iter()
            .map(|entry| entry["id"].as_str().expect("string id"))
            .collect()
    }

    fn expect_catalog_error<T: std::fmt::Debug>(result: Result<T>) -> String {
        match result {
            Err(EucliReleaseError::Catalog(message)) => message,
            other => panic!("expected a catalog error, got {other:?}"),
        }
    }

    #[test]
    fn fw_catalog_shape_validation() {
        assert!(assert_fw_catalog_shape(&catalog_with(Vec::new())).is_ok());

        let message = expect_catalog_error(assert_fw_catalog_shape(&Value::Null));
        assert!(message.contains("must be a JSON object"), "{message}");

        let message = expect_catalog_error(assert_fw_catalog_shape(
            &json!({ "catalogVersion": 1, "apps": [], "plugins": [] }),
        ));
        assert!(message.contains("catalogVersion must be 2"), "{message}");

        let message = expect_catalog_error(assert_fw_catalog_shape(
            &json!({ "catalogVersion": 2.0, "apps": [], "plugins": [] }),
        ));
        assert!(message.contains("catalogVersion must be 2"), "{message}");

        let message = expect_catalog_error(assert_fw_catalog_shape(
            &json!({ "catalogVersion": 2, "apps": {}, "plugins": [] }),
        ));
        assert!(
            message.contains("catalog.apps must be an array"),
            "{message}"
        );

        let message = expect_catalog_error(assert_fw_catalog_shape(
            &json!({ "catalogVersion": 2, "apps": [] }),
        ));
        assert!(
            message.contains("catalog.plugins must be an array"),
            "{message}"
        );
    }

    #[test]
    fn fw_upsert_preserves_host_and_sorts_by_name() {
        let host = fake_host_entry();
        let mut catalog = catalog_with(vec![app_entry("z-app", "Z App", "1.0.0")]);
        catalog["generatedAt"] = json!("2026-05-01T00:00:00.000Z");
        catalog["host"] = host.clone();
        catalog["plugins"] = json!([
            { "id": "z-plugin", "name": "Z Plugin" },
            { "id": "a-plugin", "name": "A Plugin" }
        ]);

        let mut desktop_app = app_entry("a-app", "A App", "1.0.0");
        desktop_app["type"] = json!("desktop-app");

        let next = upsert_fw_app(&catalog, desktop_app, GENERATED_AT).unwrap();

        assert_eq!(next["catalogVersion"], 2);
        assert_eq!(next["host"], host);
        assert_eq!(next["generatedAt"], GENERATED_AT);
        assert_eq!(entry_ids(&next["apps"]), vec!["a-app", "z-app"]);
        assert_eq!(entry_ids(&next["plugins"]), vec!["a-plugin", "z-plugin"]);
        let upserted = next["apps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|app| app["id"] == "a-app")
            .expect("upserted app");
        assert_eq!(upserted["type"], "desktop-app");
    }

    #[test]
    fn fw_upsert_replaces_existing_app_with_same_id() {
        let catalog = catalog_with(vec![app_entry("demo", "Demo", "1.0.0")]);
        let next =
            upsert_fw_app(&catalog, app_entry("demo", "Demo", "1.1.0"), GENERATED_AT).unwrap();

        let apps = next["apps"].as_array().unwrap();
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0]["id"], "demo");
        assert_eq!(apps[0]["version"], "1.1.0");
    }

    #[test]
    fn fw_upsert_rejects_invalid_app_entries() {
        let catalog = catalog_with(Vec::new());

        let message =
            expect_catalog_error(upsert_fw_app(&catalog, json!({ "name": "No Id" }), "now"));
        assert!(message.contains("string id"), "{message}");

        let message = expect_catalog_error(upsert_fw_app(&catalog, json!({ "id": 5 }), "now"));
        assert!(message.contains("string id"), "{message}");

        let message = expect_catalog_error(upsert_fw_app(&catalog, json!({ "id": "a/b" }), "now"));
        assert!(message.contains("app id is invalid: a/b"), "{message}");

        let message = expect_catalog_error(upsert_fw_app(&catalog, json!({ "id": "   " }), "now"));
        assert!(message.contains("(empty)"), "{message}");
    }

    #[test]
    fn fw_remove_preserves_host_and_reports_removed_entry() {
        let host = fake_host_entry();
        let mut catalog = catalog_with(vec![
            app_entry("remove-me", "Remove Me", "2.0.0"),
            app_entry("keep-me", "Keep Me", "3.0.0"),
        ]);
        catalog["host"] = host.clone();

        let (next, removed) = remove_fw_app(&catalog, "remove-me", GENERATED_AT).unwrap();

        assert_eq!(
            removed,
            RemovedEntry {
                id: "remove-me".to_string(),
                name: "Remove Me".to_string(),
                version: "2.0.0".to_string(),
            }
        );
        assert_eq!(next["host"], host);
        assert_eq!(next["generatedAt"], GENERATED_AT);
        assert_eq!(entry_ids(&next["apps"]), vec!["keep-me"]);
    }

    #[test]
    fn fw_remove_missing_or_invalid_id_fails_fast() {
        let catalog = catalog_with(Vec::new());

        let message = expect_catalog_error(remove_fw_app(&catalog, "missing", "now"));
        assert!(
            message.contains("not found in catalog: missing"),
            "{message}"
        );

        let message = expect_catalog_error(remove_fw_app(&catalog, "a/b", "now"));
        assert!(message.contains("app id is invalid: a/b"), "{message}");
    }

    #[test]
    fn fw_rebuild_rejects_invalid_host_entries() {
        let demo = || app_entry("demo", "Demo", "1.0.0");

        let mut host = fake_host_entry();
        host["id"] = json!("other");
        let message = expect_catalog_error(upsert_fw_app(&catalog_with_host(host), demo(), "now"));
        assert!(
            message.contains("catalog.host.id must be fast-window"),
            "{message}"
        );

        let mut host = fake_host_entry();
        host["name"] = json!("   ");
        let message = expect_catalog_error(upsert_fw_app(&catalog_with_host(host), demo(), "now"));
        assert!(message.contains("catalog.host.name"), "{message}");

        let mut host = fake_host_entry();
        host["version"] = json!("1.8");
        let message = expect_catalog_error(upsert_fw_app(&catalog_with_host(host), demo(), "now"));
        assert!(message.contains("catalog.host.version"), "{message}");

        let mut host = fake_host_entry();
        host["platforms"] = json!([]);
        let message = expect_catalog_error(upsert_fw_app(&catalog_with_host(host), demo(), "now"));
        assert!(
            message.contains("catalog.host.platforms.windows must be an object"),
            "{message}"
        );

        let mut host = fake_host_entry();
        host["platforms"]["windows"]["installerType"] = json!("exe");
        let message = expect_catalog_error(upsert_fw_app(&catalog_with_host(host), demo(), "now"));
        assert!(message.contains("installerType must be msi"), "{message}");

        let mut host = fake_host_entry();
        host["platforms"]["windows"]["downloadUrl"] = json!("http://example.com/fw.msi");
        let message = expect_catalog_error(upsert_fw_app(&catalog_with_host(host), demo(), "now"));
        assert!(message.contains("must be an https:// URL"), "{message}");

        let mut host = fake_host_entry();
        host["platforms"]["windows"]["sha256"] = json!("not-a-digest");
        let message = expect_catalog_error(upsert_fw_app(&catalog_with_host(host), demo(), "now"));
        assert!(message.contains("sha256 hex"), "{message}");

        let mut host = fake_host_entry();
        host["platforms"]["windows"]["sizeBytes"] = json!(-1);
        let message = expect_catalog_error(upsert_fw_app(&catalog_with_host(host), demo(), "now"));
        assert!(message.contains("non-negative integer"), "{message}");

        let mut host = fake_host_entry();
        host["platforms"]["windows"]["sizeBytes"] = json!(1.5);
        let message = expect_catalog_error(upsert_fw_app(&catalog_with_host(host), demo(), "now"));
        assert!(message.contains("non-negative integer"), "{message}");

        let message = expect_catalog_error(upsert_fw_app(
            &catalog_with_host(Value::Null),
            demo(),
            "now",
        ));
        assert!(
            message.contains("catalog.host must be an object"),
            "{message}"
        );
    }

    #[test]
    fn fw_host_entry_is_normalized() {
        let host = json!({
            "id": "fast-window",
            "name": "  Fast Window  ",
            "version": " 1.8.5 ",
            "platforms": {
                "windows": {
                    "installerType": "msi",
                    "downloadUrl": "  https://example.com/fw.msi  ",
                    "sha256": "A".repeat(64),
                }
            },
            "unknown": "dropped"
        });

        let next = upsert_fw_app(
            &catalog_with_host(host),
            app_entry("new-app", "New", "1.0.0"),
            GENERATED_AT,
        )
        .unwrap();

        let normalized = &next["host"];
        assert_eq!(normalized["id"], "fast-window");
        assert_eq!(normalized["name"], "Fast Window");
        assert_eq!(normalized["version"], "1.8.5");
        assert_eq!(
            normalized["platforms"]["windows"]["downloadUrl"],
            "https://example.com/fw.msi"
        );
        assert_eq!(normalized["platforms"]["windows"]["sha256"], "a".repeat(64));
        assert!(normalized["platforms"]["windows"]
            .get("sizeBytes")
            .is_none());
        assert!(normalized.get("unknown").is_none());
    }

    #[test]
    fn fw_catalog_without_host_omits_host_key() {
        let next = upsert_fw_app(
            &catalog_with(Vec::new()),
            app_entry("demo", "Demo", "1.0.0"),
            GENERATED_AT,
        )
        .unwrap();
        assert!(next.get("host").is_none());
    }

    #[test]
    fn fw_name_sorting_treats_missing_names_as_empty() {
        let catalog = catalog_with(vec![
            app_entry("beta", "Beta", "1.0.0"),
            json!({ "id": "none" }),
        ]);
        let next = upsert_fw_app(
            &catalog,
            json!({ "id": "alpha", "name": "Alpha" }),
            GENERATED_AT,
        )
        .unwrap();
        assert_eq!(entry_ids(&next["apps"]), vec!["none", "alpha", "beta"]);
    }

    #[test]
    fn fw_version_policy_allows_first_release_and_bumps() {
        let catalog = catalog_with(vec![app_entry("demo", "Demo", "1.2.3")]);

        assert!(assert_fw_publish_version_policy(&catalog, "fresh", "0.1.0").is_ok());
        assert!(assert_fw_publish_version_policy(&catalog, "demo", "1.2.4").is_ok());

        let message =
            expect_catalog_error(assert_fw_publish_version_policy(&catalog, "demo", "1.2.3"));
        assert!(message.contains("overwrite forbidden"), "{message}");
        assert!(message.contains("demo@1.2.3"), "{message}");

        let message =
            expect_catalog_error(assert_fw_publish_version_policy(&catalog, "demo", "1.2.2"));
        assert!(message.contains("version must increase"), "{message}");
    }

    #[test]
    fn fw_version_policy_rejects_invalid_published_versions() {
        let catalog = catalog_with(vec![app_entry("demo", "Demo", "^1.2.3")]);
        assert!(matches!(
            assert_fw_publish_version_policy(&catalog, "demo", "1.2.4"),
            Err(EucliReleaseError::Validation(_))
        ));
    }

    fn generic_item(id: &str, name: &str, version: &str) -> GenericCatalogItem {
        GenericCatalogItem {
            id: id.to_string(),
            name: name.to_string(),
            description: format!("{name} description"),
            version: version.to_string(),
            tag: format!("{id}-v{version}"),
            assets: vec![GenericAsset {
                name: format!("{id}_{version}_windows-x64.zip"),
                platform: "windows".to_string(),
                download_url: format!("https://example.com/{id}/{version}/asset.zip"),
                sha256: "c".repeat(64),
                size_bytes: 12345,
            }],
        }
    }

    fn generic_item_value(item: &GenericCatalogItem) -> Value {
        serde_json::to_value(item).unwrap()
    }

    fn generic_catalog_with(items: Vec<Value>) -> Value {
        json!({
            "catalogVersion": 1,
            "generatedAt": "2026-05-01T00:00:00Z",
            "items": items,
        })
    }

    #[test]
    fn generic_empty_catalog_has_version_one_and_no_items() {
        let catalog = empty_generic_catalog("2026-05-01T00:00:00Z");

        assert_eq!(catalog["catalogVersion"], 1);
        assert_eq!(catalog["generatedAt"], "2026-05-01T00:00:00Z");
        assert_eq!(catalog["items"], json!([]));
        assert!(assert_generic_catalog_shape(&catalog).is_ok());
    }

    #[test]
    fn generic_catalog_shape_validation() {
        assert!(assert_generic_catalog_shape(&empty_generic_catalog("now")).is_ok());

        let message = expect_catalog_error(assert_generic_catalog_shape(&Value::Null));
        assert!(message.contains("must be a JSON object"), "{message}");

        let message = expect_catalog_error(assert_generic_catalog_shape(
            &json!({ "catalogVersion": 2, "items": [] }),
        ));
        assert!(message.contains("catalogVersion must be 1"), "{message}");

        let message = expect_catalog_error(assert_generic_catalog_shape(
            &json!({ "catalogVersion": 1, "items": {} }),
        ));
        assert!(
            message.contains("catalog.items must be an array"),
            "{message}"
        );

        let message = expect_catalog_error(assert_generic_catalog_shape(
            &json!({ "catalogVersion": 1 }),
        ));
        assert!(
            message.contains("catalog.items must be an array"),
            "{message}"
        );
    }

    #[test]
    fn generic_upsert_appends_and_sorts_by_id() {
        let catalog = empty_generic_catalog("2026-05-01T00:00:00Z");

        let first = upsert_generic_item(
            &catalog,
            &generic_item("zeta", "Zeta", "1.0.0"),
            "2026-05-02T00:00:00Z",
        )
        .unwrap();
        assert_eq!(entry_ids(&first["items"]), vec!["zeta"]);

        let second = upsert_generic_item(
            &first,
            &generic_item("alpha", "Alpha", "2.0.0"),
            "2026-05-03T00:00:00Z",
        )
        .unwrap();
        assert_eq!(second["catalogVersion"], 1);
        assert_eq!(second["generatedAt"], "2026-05-03T00:00:00Z");
        assert_eq!(entry_ids(&second["items"]), vec!["alpha", "zeta"]);

        let alpha = &second["items"][0];
        assert_eq!(alpha["name"], "Alpha");
        assert_eq!(alpha["tag"], "alpha-v2.0.0");
        assert_eq!(
            alpha["assets"][0]["downloadUrl"],
            "https://example.com/alpha/2.0.0/asset.zip"
        );
        assert_eq!(alpha["assets"][0]["sizeBytes"], 12345);
    }

    #[test]
    fn generic_upsert_replaces_existing_item_with_same_id() {
        let catalog = generic_catalog_with(vec![
            generic_item_value(&generic_item("demo", "Demo", "1.0.0")),
            generic_item_value(&generic_item("zzz", "Zzz", "1.0.0")),
        ]);

        let next = upsert_generic_item(
            &catalog,
            &generic_item("demo", "Demo Renamed", "1.1.0"),
            GENERATED_AT,
        )
        .unwrap();

        let items = next["items"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(entry_ids(&next["items"]), vec!["demo", "zzz"]);
        assert_eq!(items[0]["name"], "Demo Renamed");
        assert_eq!(items[0]["version"], "1.1.0");
    }

    #[test]
    fn generic_upsert_rejects_invalid_id_and_version() {
        let catalog = empty_generic_catalog("now");

        let message = expect_catalog_error(upsert_generic_item(
            &catalog,
            &generic_item("a/b", "Bad", "1.0.0"),
            "now",
        ));
        assert!(message.contains("item id is invalid: a/b"), "{message}");

        let message = expect_catalog_error(upsert_generic_item(
            &catalog,
            &generic_item("demo", "Demo", "1.0"),
            "now",
        ));
        assert!(message.contains("version must be x.y.z: 1.0"), "{message}");
    }

    #[test]
    fn generic_version_policy_allows_first_release_and_bumps() {
        let catalog = generic_catalog_with(vec![generic_item_value(&generic_item(
            "demo", "Demo", "1.2.3",
        ))]);

        assert!(assert_generic_publish_version_policy(&catalog, "fresh", "0.1.0").is_ok());
        assert!(assert_generic_publish_version_policy(&catalog, "demo", "1.2.4").is_ok());

        let message = expect_catalog_error(assert_generic_publish_version_policy(
            &catalog, "demo", "1.2.3",
        ));
        assert!(message.contains("overwrite forbidden"), "{message}");
        assert!(message.contains("demo@1.2.3"), "{message}");

        let message = expect_catalog_error(assert_generic_publish_version_policy(
            &catalog, "demo", "1.2.2",
        ));
        assert!(message.contains("version must increase"), "{message}");
    }

    #[test]
    fn generic_remove_reports_removed_entry_and_keeps_order() {
        let catalog = generic_catalog_with(vec![
            generic_item_value(&generic_item("alpha", "Alpha", "1.0.0")),
            generic_item_value(&generic_item("beta", "Beta", "2.0.0")),
            generic_item_value(&generic_item("gamma", "Gamma", "3.0.0")),
        ]);

        let (next, removed) = remove_generic_item(&catalog, "beta", GENERATED_AT).unwrap();

        assert_eq!(
            removed,
            RemovedEntry {
                id: "beta".to_string(),
                name: "Beta".to_string(),
                version: "2.0.0".to_string(),
            }
        );
        assert_eq!(entry_ids(&next["items"]), vec!["alpha", "gamma"]);
        assert_eq!(next["generatedAt"], GENERATED_AT);
    }

    #[test]
    fn generic_remove_missing_or_invalid_id_fails_fast() {
        let catalog = generic_catalog_with(Vec::new());

        let message = expect_catalog_error(remove_generic_item(&catalog, "missing", "now"));
        assert!(
            message.contains("not found in catalog: missing"),
            "{message}"
        );

        let message = expect_catalog_error(remove_generic_item(&catalog, "a/b", "now"));
        assert!(message.contains("item id is invalid: a/b"), "{message}");
    }
}

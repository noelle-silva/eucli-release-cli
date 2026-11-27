//! Generic static JSON index engine.
//!
//! Renders user-supplied JSON entry templates from release facts and applies
//! the `aggregate-array` / `per-item-file` index update rules.

use std::cmp::Ordering;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::common::{
    compare_semver_strict, is_safe_id, normalize_relative_path, parse_semver_strict,
};
use crate::config::TargetConfig;
use crate::error::{EucliReleaseError, Result};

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

/// Exact placeholder for the full uploaded asset array.
const ASSETS_PLACEHOLDER: &str = "{{assets}}";

/// Exact placeholder for the primary asset size as a JSON integer.
const SIZE_BYTES_PLACEHOLDER: &str = "{{sizeBytes}}";

/// Prefix of an indexed placeholder expression (`{{assets[` / `assets[`).
const INDEXED_ASSET_PREFIX: &str = "assets[";

/// Suffix of the exact indexed size placeholder (`{{assets[N].sizeBytes}}`).
const INDEXED_SIZE_BYTES_SUFFIX: &str = "].sizeBytes}}";

/// Renders an index entry template with release placeholders.
pub fn render_entry_template(template: &Value, ctx: &ReleaseContext) -> Result<Value> {
    match template {
        Value::Array(items) => items
            .iter()
            .map(|item| render_entry_template(item, ctx))
            .collect::<Result<Vec<_>>>()
            .map(Value::Array),
        Value::Object(fields) => {
            let mut rendered = Map::with_capacity(fields.len());
            for (key, value) in fields {
                rendered.insert(key.clone(), render_entry_template(value, ctx)?);
            }
            Ok(Value::Object(rendered))
        }
        Value::String(raw) => render_string_value(raw, ctx),
        other => Ok(other.clone()),
    }
}

/// Builds the default generic entry when no custom template is supplied.
pub fn build_default_entry(
    ctx: &ReleaseContext,
    name: Option<&str>,
    description: Option<&str>,
) -> Value {
    let mut entry = Map::new();
    entry.insert("id".to_string(), Value::String(ctx.id.clone()));

    let display_name = name
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(&ctx.id);
    entry.insert("name".to_string(), Value::String(display_name.to_string()));

    if let Some(description) = description.filter(|value| !value.trim().is_empty()) {
        entry.insert(
            "description".to_string(),
            Value::String(description.to_string()),
        );
    }

    entry.insert("version".to_string(), Value::String(ctx.version.clone()));
    entry.insert("tag".to_string(), Value::String(ctx.tag.clone()));
    entry.insert(
        "updatedAt".to_string(),
        Value::String(ctx.generated_at.clone()),
    );
    entry.insert("assets".to_string(), assets_value(ctx));
    Value::Object(entry)
}

/// Renders the per-item index file path from its template.
pub fn render_per_item_path(template: &str, id: &str, version: &str) -> Result<String> {
    let id = require_safe_id(id)?;
    let rendered = template.replace("{id}", id).replace("{version}", version);
    normalize_relative_path(&rendered, "index_file_template")
}

/// Enforces the aggregate-array version policy before any release upload.
pub fn assert_aggregate_version_policy(
    existing: Option<&Value>,
    target: &TargetConfig,
    id: &str,
    new_version: &str,
) -> Result<()> {
    let new_version = require_semver(new_version)?;

    let Some(existing) = existing else {
        return if target.require_existing_index {
            Err(index_error(
                "remote index file does not exist and require_existing_index is true",
            ))
        } else {
            Ok(())
        };
    };

    let items = aggregate_items(existing, target)?;
    let Some(version_field) = target.version_field.as_deref() else {
        return Ok(());
    };
    let Some(item) = items
        .iter()
        .find(|item| matches_id(item, &target.id_field, id))
    else {
        return Ok(());
    };

    let published_version = item
        .as_object()
        .and_then(|item| string_version(item, version_field))
        .ok_or_else(|| {
            index_error(format!(
                "index entry `{id}` has no string `{version_field}` field"
            ))
        })?;
    ensure_ascending(id, &new_version, published_version)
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
    assert_aggregate_version_policy(existing, target, id, new_version)?;
    validate_entry(&entry, &target.id_field, id)?;

    let mut root = match existing {
        Some(existing) => existing
            .as_object()
            .cloned()
            .ok_or_else(|| index_error("remote index file must be a JSON object"))?,
        None => Map::new(),
    };
    let mut items = match root.remove(&target.array_field) {
        Some(Value::Array(items)) => items,
        Some(_) => {
            return Err(index_error(format!(
                "remote index field `{}` must be a JSON array",
                target.array_field
            )))
        }
        None => Vec::new(),
    };

    items.retain(|item| !matches_id(item, &target.id_field, id));
    items.push(entry);

    let sort_field = target
        .sort_by
        .as_deref()
        .unwrap_or(target.id_field.as_str());
    items.sort_by(|left, right| {
        sort_field_value(left, sort_field)
            .cmp(sort_field_value(right, sort_field))
            .then_with(|| {
                sort_field_value(left, &target.id_field)
                    .cmp(sort_field_value(right, &target.id_field))
            })
    });

    root.insert(target.array_field.clone(), Value::Array(items));
    refresh_timestamp(&mut root, target, generated_at);
    Ok(Value::Object(root))
}

/// Removes an entry from the aggregate-array index document.
pub fn remove_aggregate_index(
    existing: &Value,
    target: &TargetConfig,
    id: &str,
    generated_at: &str,
) -> Result<(Value, RemovedIndexItem)> {
    let id = require_safe_id(id)?;

    let mut root = existing
        .as_object()
        .cloned()
        .ok_or_else(|| index_error("remote index file must be a JSON object"))?;
    let mut items = root
        .get(&target.array_field)
        .and_then(Value::as_array)
        .cloned()
        .ok_or_else(|| {
            index_error(format!(
                "remote index field `{}` must be a JSON array",
                target.array_field
            ))
        })?;

    let position = items
        .iter()
        .position(|item| matches_id(item, &target.id_field, id))
        .ok_or_else(|| index_error(format!("index entry `{id}` does not exist")))?;
    let item = items.remove(position);

    let version = target.version_field.as_deref().and_then(|field| {
        item.as_object()
            .and_then(|item| string_version(item, field))
            .map(str::to_string)
    });

    root.insert(target.array_field.clone(), Value::Array(items));
    refresh_timestamp(&mut root, target, generated_at);
    Ok((
        Value::Object(root),
        RemovedIndexItem {
            id: id.to_string(),
            version,
            entry: item,
        },
    ))
}

/// Enforces the per-item-file version policy before any release upload.
pub fn assert_per_item_version_policy(
    existing: Option<&Value>,
    target: &TargetConfig,
    id: &str,
    new_version: &str,
) -> Result<()> {
    let new_version = require_semver(new_version)?;

    let (Some(existing), Some(version_field)) = (existing, target.version_field.as_deref()) else {
        return Ok(());
    };
    let root = existing
        .as_object()
        .ok_or_else(|| index_error("remote index file must be a JSON object"))?;
    let published_version = string_version(root, version_field).ok_or_else(|| {
        index_error(format!(
            "remote index file for `{id}` has no string `{version_field}` field"
        ))
    })?;
    ensure_ascending(id, &new_version, published_version)
}

/// Renders one JSON string value, preserving non-string primitives elsewhere.
fn render_string_value(raw: &str, ctx: &ReleaseContext) -> Result<Value> {
    if raw == ASSETS_PLACEHOLDER {
        return Ok(assets_value(ctx));
    }
    if raw == SIZE_BYTES_PLACEHOLDER {
        return primary_asset(ctx, "sizeBytes").map(|asset| Value::Number(asset.size_bytes.into()));
    }
    if let Some(index) = exact_indexed_size_bytes_index(raw) {
        let token = format!("assets[{index}].sizeBytes");
        return asset_at(ctx, index, &token).map(|asset| Value::Number(asset.size_bytes.into()));
    }
    Ok(Value::String(render_placeholders(raw, ctx)?))
}

/// Returns the index when `raw` is exactly `{{assets[N].sizeBytes}}`.
fn exact_indexed_size_bytes_index(raw: &str) -> Option<usize> {
    let index = raw
        .strip_prefix("{{assets[")?
        .strip_suffix(INDEXED_SIZE_BYTES_SUFFIX)?;
    parse_asset_index(index)
}

/// Expands every known placeholder in a string in a single pass.
fn render_placeholders(raw: &str, ctx: &ReleaseContext) -> Result<String> {
    let mut rendered = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(open) = rest.find("{{") {
        rendered.push_str(&rest[..open]);
        let after_open = &rest[open + 2..];
        let Some(close) = after_open.find("}}") else {
            rendered.push_str(&rest[open..]);
            return Ok(rendered);
        };
        let token = &after_open[..close];
        match resolve_placeholder(token, ctx)? {
            Some(value) => rendered.push_str(&value),
            None => {
                rendered.push_str("{{");
                rendered.push_str(token);
                rendered.push_str("}}");
            }
        }
        rest = &after_open[close + 2..];
    }
    rendered.push_str(rest);
    Ok(rendered)
}

/// Resolves one placeholder token, returning `None` for unknown tokens.
fn resolve_placeholder(token: &str, ctx: &ReleaseContext) -> Result<Option<String>> {
    let value = match token {
        "id" => ctx.id.clone(),
        "version" => ctx.version.clone(),
        "tag" => ctx.tag.clone(),
        "releaseUrl" => ctx.release_url.clone(),
        "generatedAt" => ctx.generated_at.clone(),
        "downloadUrl" => primary_asset(ctx, token)?.download_url.clone(),
        "sha256" => primary_asset(ctx, token)?.sha256.clone(),
        "fileName" => primary_asset(ctx, token)?.name.clone(),
        "sizeBytes" => primary_asset(ctx, token)?.size_bytes.to_string(),
        "assets" => {
            return Err(index_error(
                "index placeholder `{{assets}}` must be the complete value of a JSON string",
            ))
        }
        _ => return resolve_asset_placeholder(token, ctx),
    };
    Ok(Some(value))
}

/// Resolves an `assets[N].<field>` token, returning `None` for other tokens.
fn resolve_asset_placeholder(token: &str, ctx: &ReleaseContext) -> Result<Option<String>> {
    if !token.starts_with(INDEXED_ASSET_PREFIX) {
        return Ok(None);
    }
    let (index, field) = token
        .strip_prefix(INDEXED_ASSET_PREFIX)
        .and_then(|rest| rest.split_once("]."))
        .ok_or_else(|| unresolved_placeholder(token))?;
    let index = parse_asset_index(index).ok_or_else(|| unresolved_placeholder(token))?;
    let asset = asset_at(ctx, index, token)?;
    let value = match field {
        "downloadUrl" => asset.download_url.clone(),
        "sha256" => asset.sha256.clone(),
        "fileName" | "name" => asset.name.clone(),
        "sizeBytes" => asset.size_bytes.to_string(),
        _ => {
            return Err(index_error(format!(
                "index placeholder `{{{{{token}}}}}` has an unsupported asset field `{field}`"
            )))
        }
    };
    Ok(Some(value))
}

/// Serializes every uploaded asset into its indexed JSON shape.
fn assets_value(ctx: &ReleaseContext) -> Value {
    Value::Array(
        ctx.assets
            .iter()
            .map(|asset| serde_json::to_value(asset).expect("UploadedAssetMeta serializes to JSON"))
            .collect(),
    )
}

/// Returns the primary asset or an error when no asset was uploaded.
fn primary_asset<'a>(ctx: &'a ReleaseContext, token: &str) -> Result<&'a UploadedAssetMeta> {
    ctx.assets.first().ok_or_else(|| {
        index_error(format!(
            "index placeholder `{{{{{token}}}}}` requires at least one uploaded asset"
        ))
    })
}

/// Returns the asset at `index` or an out-of-bounds error.
fn asset_at<'a>(
    ctx: &'a ReleaseContext,
    index: usize,
    token: &str,
) -> Result<&'a UploadedAssetMeta> {
    ctx.assets.get(index).ok_or_else(|| {
        index_error(format!(
            "index placeholder `{{{{{token}}}}}` references asset #{index} but only {} were uploaded",
            ctx.assets.len()
        ))
    })
}

/// Parses a decimal asset index, rejecting signs and empty values.
fn parse_asset_index(raw: &str) -> Option<usize> {
    if raw.is_empty() || !raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    raw.parse().ok()
}

/// Validates an id, surfacing failures as validation errors.
fn require_safe_id(raw: &str) -> Result<&str> {
    let trimmed = raw.trim();
    if !is_safe_id(trimmed) {
        return Err(EucliReleaseError::Validation(format!(
            "id must match [A-Za-z0-9_-]+: {trimmed:?}"
        )));
    }
    Ok(trimmed)
}

/// Validates a strict `x.y.z` version, surfacing failures as index errors.
fn require_semver(raw: &str) -> Result<String> {
    parse_semver_strict(raw).ok_or_else(|| index_error(format!("version must be x.y.z: {raw:?}")))
}

/// Validates that a rendered entry carries the expected item id.
fn validate_entry(entry: &Value, id_field: &str, id: &str) -> Result<()> {
    let entry = entry
        .as_object()
        .ok_or_else(|| index_error("index entry must be a JSON object"))?;
    let entry_id = entry
        .get(id_field)
        .and_then(Value::as_str)
        .ok_or_else(|| index_error(format!("index entry field `{id_field}` must be a string")))?;
    if entry_id.trim() != id.trim() {
        return Err(index_error(format!(
            "index entry id `{}` does not match `{id}`",
            entry_id.trim()
        )));
    }
    Ok(())
}

/// Returns the aggregate array of the remote index document.
fn aggregate_items<'a>(root: &'a Value, target: &TargetConfig) -> Result<&'a [Value]> {
    root.as_object()
        .ok_or_else(|| index_error("remote index file must be a JSON object"))?
        .get(&target.array_field)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .ok_or_else(|| {
            index_error(format!(
                "remote index field `{}` must be a JSON array",
                target.array_field
            ))
        })
}

/// Returns `true` when the item's id field matches `id` after trimming.
fn matches_id(item: &Value, id_field: &str, id: &str) -> bool {
    item.get(id_field)
        .and_then(Value::as_str)
        .is_some_and(|value| value.trim() == id.trim())
}

/// Reads a trimmed, non-empty string version field from an object.
fn string_version<'a>(object: &'a Map<String, Value>, field: &str) -> Option<&'a str> {
    object
        .get(field)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|version| !version.is_empty())
}

/// Reads a sort key, treating missing or non-string fields as empty.
fn sort_field_value<'a>(item: &'a Value, field: &str) -> &'a str {
    item.get(field).and_then(Value::as_str).unwrap_or_default()
}

/// Enforces that `new_version` is strictly greater than `published_version`.
fn ensure_ascending(id: &str, new_version: &str, published_version: &str) -> Result<()> {
    match compare_semver_strict(new_version, published_version)? {
        Ordering::Greater => Ok(()),
        Ordering::Equal => Err(index_error(format!(
            "index entry `{id}` is already published at version `{published_version}`; overwriting the same version is forbidden"
        ))),
        Ordering::Less => Err(index_error(format!(
            "refusing to downgrade index entry `{id}` from `{published_version}` to `{new_version}`"
        ))),
    }
}

/// Refreshes the configured timestamp field of an index document.
fn refresh_timestamp(root: &mut Map<String, Value>, target: &TargetConfig, generated_at: &str) {
    if let Some(field) = target
        .timestamp_field
        .as_deref()
        .filter(|field| !field.trim().is_empty())
    {
        root.insert(field.to_string(), Value::String(generated_at.to_string()));
    }
}

fn unresolved_placeholder(token: &str) -> EucliReleaseError {
    index_error(format!("unresolved index placeholder `{{{{{token}}}}}`"))
}

fn index_error(message: impl Into<String>) -> EucliReleaseError {
    EucliReleaseError::Index(message.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::IndexMode;
    use serde_json::json;

    const GENERATED_AT: &str = "2026-11-27T00:00:00Z";

    fn test_context() -> ReleaseContext {
        ReleaseContext {
            id: "fast-window".to_string(),
            version: "1.2.3".to_string(),
            tag: "vfast-window-1.2.3".to_string(),
            release_url: "https://github.com/owner/repo/releases/tag/vfast-window-1.2.3"
                .to_string(),
            generated_at: GENERATED_AT.to_string(),
            assets: vec![
                test_asset(
                    "fast-window.exe",
                    "https://example.test/fast-window.exe",
                    "sha-primary",
                    111,
                ),
                test_asset(
                    "fast-window.zip",
                    "https://example.test/fast-window.zip",
                    "sha-secondary",
                    222,
                ),
            ],
        }
    }

    fn assetless_context() -> ReleaseContext {
        ReleaseContext {
            assets: Vec::new(),
            ..test_context()
        }
    }

    fn test_asset(
        name: &str,
        download_url: &str,
        sha256: &str,
        size_bytes: u64,
    ) -> UploadedAssetMeta {
        UploadedAssetMeta {
            name: name.to_string(),
            download_url: download_url.to_string(),
            sha256: sha256.to_string(),
            size_bytes,
        }
    }

    fn aggregate_target() -> TargetConfig {
        TargetConfig {
            release_owner: "owner".to_string(),
            release_repo: "release-repo".to_string(),
            index_mode: IndexMode::AggregateArray,
            index_file: Some("catalog.json".to_string()),
            array_field: "apps".to_string(),
            id_field: "id".to_string(),
            version_field: Some("version".to_string()),
            sort_by: Some("name".to_string()),
            timestamp_field: Some("generatedAt".to_string()),
            ..TargetConfig::default()
        }
    }

    fn per_item_target() -> TargetConfig {
        TargetConfig {
            release_owner: "owner".to_string(),
            release_repo: "release-repo".to_string(),
            index_mode: IndexMode::PerItemFile,
            index_file_template: Some("manifests/{id}/{version}.json".to_string()),
            ..TargetConfig::default()
        }
    }

    fn aggregate_root(items: Value) -> Value {
        json!({
            "catalogVersion": 7,
            "host": {"name": "example", "plugins": [{"id": "plugin"}]},
            "plugins": ["legacy-plugin"],
            "generatedAt": "2000-01-01T00:00:00Z",
            "apps": items,
        })
    }

    #[test]
    fn render_entry_template_renders_nested_objects_and_arrays() {
        let ctx = test_context();
        let template = json!({
            "id": "{{id}}",
            "meta": {
                "version": "v{{version}}",
                "tag": "{{tag}}",
                "releaseUrl": "{{releaseUrl}}",
                "generatedAt": "{{generatedAt}}",
                "literal": "{{unknown}}",
            },
            "items": [
                "{{id}}",
                "{{assets[1].sha256}}",
                {"fileName": "{{assets[0].fileName}}"},
                7,
                true,
                null,
            ],
        });

        let rendered = render_entry_template(&template, &ctx).unwrap();

        assert_eq!(
            rendered,
            json!({
                "id": "fast-window",
                "meta": {
                    "version": "v1.2.3",
                    "tag": "vfast-window-1.2.3",
                    "releaseUrl": "https://github.com/owner/repo/releases/tag/vfast-window-1.2.3",
                    "generatedAt": GENERATED_AT,
                    "literal": "{{unknown}}",
                },
                "items": [
                    "fast-window",
                    "sha-secondary",
                    {"fileName": "fast-window.exe"},
                    7,
                    true,
                    null,
                ],
            })
        );
    }

    #[test]
    fn render_entry_template_distinguishes_exact_and_embedded_size_bytes() {
        let ctx = test_context();
        let rendered = render_entry_template(
            &json!({
                "exact": "{{sizeBytes}}",
                "embedded": "size={{sizeBytes}}",
                "indexedExact": "{{assets[1].sizeBytes}}",
                "indexedEmbedded": "size={{assets[1].sizeBytes}}",
                "downloadUrl": "{{downloadUrl}}",
                "sha256": "{{sha256}}",
                "fileName": "{{fileName}}",
            }),
            &ctx,
        )
        .unwrap();

        assert_eq!(rendered["exact"], json!(111_u64));
        assert_eq!(rendered["embedded"], json!("size=111"));
        assert_eq!(rendered["indexedExact"], json!(222_u64));
        assert_eq!(rendered["indexedEmbedded"], json!("size=222"));
        assert_eq!(
            rendered["downloadUrl"],
            json!("https://example.test/fast-window.exe")
        );
        assert_eq!(rendered["sha256"], json!("sha-primary"));
        assert_eq!(rendered["fileName"], json!("fast-window.exe"));
    }

    #[test]
    fn render_entry_template_expands_assets_array() {
        let rendered =
            render_entry_template(&json!({"assets": "{{assets}}"}), &test_context()).unwrap();
        assert_eq!(
            rendered["assets"],
            json!([
                {
                    "name": "fast-window.exe",
                    "downloadUrl": "https://example.test/fast-window.exe",
                    "sha256": "sha-primary",
                    "sizeBytes": 111_u64,
                },
                {
                    "name": "fast-window.zip",
                    "downloadUrl": "https://example.test/fast-window.zip",
                    "sha256": "sha-secondary",
                    "sizeBytes": 222_u64,
                },
            ])
        );

        let rendered =
            render_entry_template(&json!({"assets": "{{assets}}"}), &assetless_context()).unwrap();
        assert_eq!(rendered["assets"], json!([]));
    }

    #[test]
    fn render_entry_template_supports_indexed_asset_placeholders() {
        let rendered = render_entry_template(
            &json!({
                "url": "{{assets[1].downloadUrl}}",
                "sha": "{{assets[1].sha256}}",
                "fileName": "{{assets[1].fileName}}",
                "name": "{{assets[1].name}}",
                "size": "{{assets[1].sizeBytes}}",
                "primaryUrl": "{{assets[0].downloadUrl}}",
            }),
            &test_context(),
        )
        .unwrap();

        assert_eq!(
            rendered["url"],
            json!("https://example.test/fast-window.zip")
        );
        assert_eq!(rendered["sha"], json!("sha-secondary"));
        assert_eq!(rendered["fileName"], json!("fast-window.zip"));
        assert_eq!(rendered["name"], json!("fast-window.zip"));
        assert_eq!(rendered["size"], json!(222_u64));
        assert_eq!(
            rendered["primaryUrl"],
            json!("https://example.test/fast-window.exe")
        );
    }

    #[test]
    fn render_entry_template_rejects_unresolved_asset_placeholders() {
        let assetless = assetless_context();
        for template in [
            json!("{{downloadUrl}}"),
            json!("{{sha256}}"),
            json!("{{fileName}}"),
            json!("{{sizeBytes}}"),
            json!("prefix {{sizeBytes}} suffix"),
            json!("{{assets}} suffix"),
        ] {
            let error = render_entry_template(&template, &assetless).unwrap_err();
            assert!(
                matches!(error, EucliReleaseError::Index(_)),
                "{template}: {error}"
            );
        }

        let ctx = test_context();
        for template in [
            json!("{{assets[2].sha256}}"),
            json!("{{assets[9].sizeBytes}}"),
            json!("{{assets[x].sha256}}"),
            json!("{{assets[0].unknown}}"),
        ] {
            let error = render_entry_template(&template, &ctx).unwrap_err();
            assert!(
                matches!(error, EucliReleaseError::Index(_)),
                "{template}: {error}"
            );
        }
    }

    #[test]
    fn render_entry_template_clones_non_string_primitives() {
        let template = json!({"null": null, "bool": false, "number": 42, "float": 1.5});
        let rendered = render_entry_template(&template, &assetless_context()).unwrap();
        assert_eq!(rendered, template);
    }

    #[test]
    fn build_default_entry_renders_name_description_and_assets() {
        let entry = build_default_entry(
            &test_context(),
            Some("  Fast Window  "),
            Some("Desktop app"),
        );
        assert_eq!(
            entry,
            json!({
                "id": "fast-window",
                "name": "Fast Window",
                "description": "Desktop app",
                "version": "1.2.3",
                "tag": "vfast-window-1.2.3",
                "updatedAt": GENERATED_AT,
                "assets": [
                    {
                        "name": "fast-window.exe",
                        "downloadUrl": "https://example.test/fast-window.exe",
                        "sha256": "sha-primary",
                        "sizeBytes": 111_u64,
                    },
                    {
                        "name": "fast-window.zip",
                        "downloadUrl": "https://example.test/fast-window.zip",
                        "sha256": "sha-secondary",
                        "sizeBytes": 222_u64,
                    },
                ],
            })
        );
    }

    #[test]
    fn build_default_entry_falls_back_to_id_and_omits_blank_description() {
        let ctx = test_context();
        for (name, description) in [(None, None), (Some("   "), Some("   "))] {
            let entry = build_default_entry(&ctx, name, description);
            assert_eq!(entry["id"], json!("fast-window"));
            assert_eq!(entry["name"], json!("fast-window"));
            assert!(entry.get("description").is_none(), "{entry}");
        }
    }

    #[test]
    fn build_default_entry_keeps_non_blank_description_verbatim() {
        let entry = build_default_entry(&test_context(), None, Some("  Desktop app  "));
        assert_eq!(entry["description"], json!("  Desktop app  "));
    }

    #[test]
    fn render_per_item_path_replaces_templates_and_normalizes() {
        assert_eq!(
            render_per_item_path("manifests/{id}/{version}.json", "fast_window", "1.2.3").unwrap(),
            "manifests/fast_window/1.2.3.json"
        );
        assert_eq!(
            render_per_item_path(r"manifests\{id}.json", "app", "1.2.3").unwrap(),
            "manifests/app.json"
        );
    }

    #[test]
    fn render_per_item_path_rejects_unsafe_values() {
        assert!(matches!(
            render_per_item_path("manifests/{id}.json", "../evil", "1.2.3"),
            Err(EucliReleaseError::Validation(_))
        ));
        assert!(matches!(
            render_per_item_path("../{id}.json", "app", "1.2.3"),
            Err(EucliReleaseError::Validation(_))
        ));
        assert!(matches!(
            render_per_item_path("manifests/{id}/{version}.json", "app", "../../evil"),
            Err(EucliReleaseError::Validation(_))
        ));
    }

    #[test]
    fn aggregate_version_policy_requires_existing_index_when_configured() {
        let target = aggregate_target();
        assert!(assert_aggregate_version_policy(None, &target, "app", "1.0.0").is_ok());

        let strict = TargetConfig {
            require_existing_index: true,
            ..aggregate_target()
        };
        let error = assert_aggregate_version_policy(None, &strict, "app", "1.0.0").unwrap_err();
        assert!(matches!(error, EucliReleaseError::Index(_)));
        assert!(
            error.to_string().contains("require_existing_index"),
            "{error}"
        );
    }

    #[test]
    fn aggregate_version_policy_enforces_strictly_ascending_versions() {
        let target = aggregate_target();
        let existing = aggregate_root(json!([{"id": "app", "name": "App", "version": "1.2.3"}]));

        assert!(assert_aggregate_version_policy(Some(&existing), &target, "app", "1.2.4").is_ok());
        assert!(assert_aggregate_version_policy(Some(&existing), &target, "app", "2.0.0").is_ok());
        assert!(
            assert_aggregate_version_policy(Some(&existing), &target, "new-app", "0.1.0").is_ok()
        );

        let same =
            assert_aggregate_version_policy(Some(&existing), &target, "app", "1.2.3").unwrap_err();
        assert!(matches!(same, EucliReleaseError::Index(_)));
        assert!(same.to_string().contains("overwriting"), "{same}");

        let downgrade =
            assert_aggregate_version_policy(Some(&existing), &target, "app", "1.2.2").unwrap_err();
        assert!(matches!(downgrade, EucliReleaseError::Index(_)));
        assert!(downgrade.to_string().contains("downgrade"), "{downgrade}");

        let invalid =
            assert_aggregate_version_policy(Some(&existing), &target, "app", "1.2").unwrap_err();
        assert!(matches!(invalid, EucliReleaseError::Index(_)));
    }

    #[test]
    fn aggregate_version_policy_skips_when_version_field_disabled() {
        let target = TargetConfig {
            version_field: None,
            ..aggregate_target()
        };
        let existing = aggregate_root(json!([{"id": "app", "name": "App", "version": "9.9.9"}]));
        assert!(assert_aggregate_version_policy(Some(&existing), &target, "app", "1.0.0").is_ok());
    }

    #[test]
    fn aggregate_index_rejects_invalid_documents() {
        let target = aggregate_target();
        for existing in [
            json!(["not-an-object"]),
            json!({"apps": {"not": "an-array"}}),
            json!({"other": []}),
        ] {
            let error = assert_aggregate_version_policy(Some(&existing), &target, "app", "1.0.0")
                .unwrap_err();
            assert!(
                matches!(error, EucliReleaseError::Index(_)),
                "{existing}: {error}"
            );
        }

        let invalid_item_version =
            aggregate_root(json!([{"id": "app", "name": "App", "version": 3}]));
        let error =
            assert_aggregate_version_policy(Some(&invalid_item_version), &target, "app", "2.0.0")
                .unwrap_err();
        assert!(matches!(error, EucliReleaseError::Index(_)));
    }

    #[test]
    fn upsert_aggregate_index_preserves_unknown_top_level_fields() {
        let target = aggregate_target();
        let existing = aggregate_root(json!([{"id": "app", "name": "App", "version": "1.0.0"}]));
        let entry = json!({"id": "app", "name": "App", "version": "1.1.0", "tag": "vapp-1.1.0"});

        let next = upsert_aggregate_index(
            Some(&existing),
            &target,
            "app",
            "1.1.0",
            entry.clone(),
            "2026-11-27T01:00:00Z",
        )
        .unwrap();

        assert_eq!(next["catalogVersion"], json!(7));
        assert_eq!(next["host"], existing["host"]);
        assert_eq!(next["plugins"], json!(["legacy-plugin"]));
        assert_eq!(next["generatedAt"], json!("2026-11-27T01:00:00Z"));
        assert_eq!(next["apps"], json!([entry]));

        assert_eq!(existing["apps"][0]["version"], json!("1.0.0"));
        assert_eq!(existing["generatedAt"], json!("2000-01-01T00:00:00Z"));
    }

    #[test]
    fn upsert_aggregate_index_auto_creates_only_when_allowed() {
        let target = aggregate_target();
        let entry = json!({"id": "app", "name": "App", "version": "1.0.0"});

        let next =
            upsert_aggregate_index(None, &target, "app", "1.0.0", entry.clone(), GENERATED_AT)
                .unwrap();
        assert_eq!(next, json!({"apps": [entry], "generatedAt": GENERATED_AT}));

        let strict = TargetConfig {
            require_existing_index: true,
            ..aggregate_target()
        };
        let error =
            upsert_aggregate_index(None, &strict, "app", "1.0.0", entry, GENERATED_AT).unwrap_err();
        assert!(matches!(error, EucliReleaseError::Index(_)));
    }

    #[test]
    fn upsert_aggregate_index_skips_timestamp_when_unconfigured() {
        let target = TargetConfig {
            timestamp_field: None,
            ..aggregate_target()
        };
        let entry = json!({"id": "app", "name": "App", "version": "1.0.0"});
        let next =
            upsert_aggregate_index(None, &target, "app", "1.0.0", entry, GENERATED_AT).unwrap();
        assert!(next.get("generatedAt").is_none(), "{next}");
    }

    #[test]
    fn upsert_aggregate_index_sorts_by_configured_field_then_id() {
        let target = aggregate_target();
        let existing = aggregate_root(json!([
            {"id": "zeta", "name": "Same", "version": "1.0.0"},
            {"id": "alpha", "name": "Beta", "version": "1.0.0"},
            {"id": "beta", "name": "Same", "version": "1.0.0"},
        ]));
        let entry = json!({"id": "gamma", "name": "Alpha", "version": "1.0.0"});

        let next = upsert_aggregate_index(
            Some(&existing),
            &target,
            "gamma",
            "1.0.0",
            entry,
            GENERATED_AT,
        )
        .unwrap();

        let ids: Vec<&str> = next["apps"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, vec!["gamma", "alpha", "beta", "zeta"]);
    }

    #[test]
    fn upsert_aggregate_index_falls_back_to_id_sorting() {
        let target = TargetConfig {
            sort_by: None,
            ..aggregate_target()
        };
        let existing = aggregate_root(json!([
            {"id": "delta", "name": "A", "version": "1.0.0"},
            {"id": "alpha", "name": "Z", "version": "1.0.0"},
        ]));
        let entry = json!({"id": "charlie", "name": "M", "version": "1.0.0"});

        let next = upsert_aggregate_index(
            Some(&existing),
            &target,
            "charlie",
            "1.0.0",
            entry,
            GENERATED_AT,
        )
        .unwrap();

        let ids: Vec<&str> = next["apps"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, vec!["alpha", "charlie", "delta"]);
    }

    #[test]
    fn upsert_aggregate_index_rejects_mismatched_entry_ids() {
        let target = aggregate_target();

        for entry in [
            json!({"id": "other", "version": "1.0.0"}),
            json!("not-an-object"),
            json!({"id": 3}),
        ] {
            let error = upsert_aggregate_index(None, &target, "app", "1.0.0", entry, GENERATED_AT)
                .unwrap_err();
            assert!(matches!(error, EucliReleaseError::Index(_)));
        }
    }

    #[test]
    fn remove_aggregate_index_removes_entry_and_preserves_document() {
        let target = aggregate_target();
        let existing = aggregate_root(json!([
            {"id": "alpha", "name": "Alpha", "version": "1.0.0"},
            {"id": "beta", "name": "Beta", "version": "2.0.0"},
            {"id": "charlie", "name": "Charlie", "version": "3.0.0"},
        ]));

        let (next, removed) =
            remove_aggregate_index(&existing, &target, " beta ", GENERATED_AT).unwrap();

        assert_eq!(removed.id, "beta");
        assert_eq!(removed.version.as_deref(), Some("2.0.0"));
        assert_eq!(
            removed.entry,
            json!({"id": "beta", "name": "Beta", "version": "2.0.0"})
        );
        assert_eq!(
            next["apps"],
            json!([
                {"id": "alpha", "name": "Alpha", "version": "1.0.0"},
                {"id": "charlie", "name": "Charlie", "version": "3.0.0"},
            ])
        );
        assert_eq!(next["catalogVersion"], json!(7));
        assert_eq!(next["host"], existing["host"]);
        assert_eq!(next["generatedAt"], json!(GENERATED_AT));
    }

    #[test]
    fn remove_aggregate_index_rejects_missing_or_invalid_requests() {
        let target = aggregate_target();
        let existing = aggregate_root(json!([{"id": "app", "name": "App", "version": "1.0.0"}]));

        let missing =
            remove_aggregate_index(&existing, &target, "other", GENERATED_AT).unwrap_err();
        assert!(matches!(missing, EucliReleaseError::Index(_)));
        assert!(missing.to_string().contains("does not exist"), "{missing}");

        assert!(matches!(
            remove_aggregate_index(&existing, &target, "../evil", GENERATED_AT),
            Err(EucliReleaseError::Validation(_))
        ));
        assert!(matches!(
            remove_aggregate_index(&json!([]), &target, "app", GENERATED_AT),
            Err(EucliReleaseError::Index(_))
        ));
        assert!(matches!(
            remove_aggregate_index(&json!({"apps": {}}), &target, "app", GENERATED_AT),
            Err(EucliReleaseError::Index(_))
        ));
    }

    #[test]
    fn remove_aggregate_index_omits_version_when_disabled() {
        let target = TargetConfig {
            version_field: None,
            ..aggregate_target()
        };
        let existing = aggregate_root(json!([{"id": "app", "version": "1.0.0"}]));

        let (_, removed) = remove_aggregate_index(&existing, &target, "app", GENERATED_AT).unwrap();
        assert_eq!(removed.version, None);
    }

    #[test]
    fn per_item_version_policy_enforces_strictly_ascending_versions() {
        let target = per_item_target();
        assert!(assert_per_item_version_policy(None, &target, "app", "1.0.0").is_ok());

        let existing = json!({"id": "app", "version": "1.5.0", "name": "App"});
        assert!(assert_per_item_version_policy(Some(&existing), &target, "app", "1.5.1").is_ok());

        let padded = json!({"id": "app", "version": " 2.0.0 "});
        assert!(assert_per_item_version_policy(Some(&padded), &target, "app", "2.0.1").is_ok());

        let same =
            assert_per_item_version_policy(Some(&existing), &target, "app", "1.5.0").unwrap_err();
        assert!(matches!(same, EucliReleaseError::Index(_)));
        assert!(same.to_string().contains("overwriting"), "{same}");

        let downgrade =
            assert_per_item_version_policy(Some(&existing), &target, "app", "1.4.9").unwrap_err();
        assert!(matches!(downgrade, EucliReleaseError::Index(_)));
        assert!(downgrade.to_string().contains("downgrade"), "{downgrade}");

        let invalid =
            assert_per_item_version_policy(Some(&existing), &target, "app", "1.5").unwrap_err();
        assert!(matches!(invalid, EucliReleaseError::Index(_)));
    }

    #[test]
    fn per_item_version_policy_handles_missing_or_disabled_version_field() {
        let target = per_item_target();

        assert!(assert_per_item_version_policy(
            Some(&json!({"id": "app"})),
            &target,
            "app",
            "1.0.0"
        )
        .is_err());

        assert!(assert_per_item_version_policy(
            Some(&json!(["not-an-object"])),
            &target,
            "app",
            "1.0.0"
        )
        .is_err());

        let disabled = TargetConfig {
            version_field: None,
            ..per_item_target()
        };
        assert!(assert_per_item_version_policy(
            Some(&json!({"id": "app"})),
            &disabled,
            "app",
            "1.0.0"
        )
        .is_ok());
    }
}

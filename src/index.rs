//! Generic static JSON index engine.
//!
//! Renders user-supplied JSON entry templates from release facts and applies
//! `aggregate-array` (with optional seamless version history),
//! `aggregate-history` (pure nested version-history containers), and
//! `per-item-file` index update rules.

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
    pub release_repo: String,
    pub release_repo_url: String,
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

const ASSETS_PLACEHOLDER: &str = "{{assets}}";
const SIZE_BYTES_PLACEHOLDER: &str = "{{sizeBytes}}";
const INDEXED_ASSET_PREFIX: &str = "assets[";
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

/// Returns `true` when `item` matches `target.id_field == id` AND every
/// configured `target.scope_fields` `(key, value)` pair.
pub fn matches_item(item: &Value, target: &TargetConfig, id: &str) -> bool {
    if !matches_id(item, &target.id_field, id) {
        return false;
    }
    target.scope_fields.iter().all(|(key, expected)| {
        item.get(key)
            .and_then(Value::as_str)
            .is_some_and(|actual| actual.trim() == expected.trim())
    })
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
    let Some(item) = items.iter().find(|item| matches_item(item, target, id)) else {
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
///
/// When `target.history_field` is configured (e.g. `Some("versions")`), the
/// existing item's history array is preserved (or seeded from a legacy
/// single-version item) and the new version snapshot is appended onto the
/// upserted entry.
pub fn upsert_aggregate_index(
    existing: Option<&Value>,
    target: &TargetConfig,
    id: &str,
    new_version: &str,
    mut entry: Value,
    history_entry: Option<Value>,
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

    let previous_item = items
        .iter()
        .find(|item| matches_item(item, target, id))
        .cloned();

    if let Some(history_field) = target.history_field.as_deref() {
        attach_history_list(
            &mut entry,
            previous_item.as_ref(),
            history_entry,
            history_field,
            target.version_field.as_deref(),
            id,
            new_version,
        )?;
    }

    items.retain(|item| !matches_item(item, target, id));
    items.push(entry);
    sort_items(&mut items, target);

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
        .position(|item| matches_item(item, target, id))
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

/// Enforces the `aggregate-history` version policy before any release upload.
pub fn assert_aggregate_history_version_policy(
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
    let Some(item) = items.iter().find(|item| matches_item(item, target, id)) else {
        return Ok(());
    };
    let versions = item
        .get(&target.versions_field)
        .and_then(Value::as_array)
        .ok_or_else(|| {
            index_error(format!(
                "index entry `{id}` field `{}` must be a JSON array",
                target.versions_field
            ))
        })?;

    let mut highest: Option<&str> = None;
    for record in versions {
        let ver = record
            .as_object()
            .and_then(|obj| string_version(obj, version_field))
            .ok_or_else(|| {
                index_error(format!(
                    "history record for `{id}` has no string `{version_field}` field"
                ))
            })?;
        highest = match highest {
            None => Some(ver),
            Some(current) => match compare_semver_strict(ver, current)? {
                Ordering::Greater => Some(ver),
                _ => Some(current),
            },
        };
    }

    if let Some(published_version) = highest {
        ensure_ascending(id, &new_version, published_version)?;
    }
    Ok(())
}

/// Appends one version record into an `aggregate-history` index document.
pub fn upsert_aggregate_history_index(
    existing: Option<&Value>,
    target: &TargetConfig,
    id: &str,
    new_version: &str,
    version_entry: Value,
    item_meta: Option<Value>,
    generated_at: &str,
) -> Result<Value> {
    assert_aggregate_history_version_policy(existing, target, id, new_version)?;
    if !version_entry.is_object() {
        return Err(index_error("history version entry must be a JSON object"));
    }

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

    let existing_pos = items.iter().position(|item| matches_item(item, target, id));
    let mut item_obj = match existing_pos {
        Some(pos) => items
            .remove(pos)
            .as_object()
            .cloned()
            .ok_or_else(|| index_error("index entry must be a JSON object"))?,
        None => Map::new(),
    };

    if let Some(meta) = item_meta {
        let meta_obj = meta
            .as_object()
            .ok_or_else(|| index_error("--item-meta must be a JSON object"))?;
        for (key, value) in meta_obj {
            if key != &target.versions_field {
                item_obj.insert(key.clone(), value.clone());
            }
        }
    }

    item_obj.insert(
        target.id_field.clone(),
        Value::String(id.trim().to_string()),
    );
    for (key, value) in &target.scope_fields {
        item_obj.insert(key.clone(), Value::String(value.trim().to_string()));
    }

    let mut versions = match item_obj.remove(&target.versions_field) {
        Some(Value::Array(list)) => list,
        Some(_) => {
            return Err(index_error(format!(
                "index entry `{id}` field `{}` must be a JSON array",
                target.versions_field
            )))
        }
        None => Vec::new(),
    };
    versions.push(version_entry);
    item_obj.insert(target.versions_field.clone(), Value::Array(versions));

    items.push(Value::Object(item_obj));
    if target.sort_by.is_some() {
        sort_items(&mut items, target);
    }

    root.insert(target.array_field.clone(), Value::Array(items));
    refresh_timestamp(&mut root, target, generated_at);
    Ok(Value::Object(root))
}

/// Removes an item (or a single version from its `versions_field`) from an
/// `aggregate-history` document.
pub fn remove_aggregate_history_index(
    existing: &Value,
    target: &TargetConfig,
    id: &str,
    version: Option<&str>,
    generated_at: &str,
) -> Result<(Value, RemovedIndexItem)> {
    let id = require_safe_id(id)?;
    let version = version.map(require_semver).transpose()?;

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
        .position(|item| matches_item(item, target, id))
        .ok_or_else(|| index_error(format!("index entry `{id}` does not exist")))?;

    let removed = match version {
        None => {
            let item = items.remove(position);
            RemovedIndexItem {
                id: id.to_string(),
                version: None,
                entry: item,
            }
        }
        Some(target_ver) => {
            let version_field = target.version_field.as_deref().unwrap_or("version");
            let mut item_obj = items[position]
                .as_object()
                .cloned()
                .ok_or_else(|| index_error("index entry must be a JSON object"))?;
            let mut versions = item_obj
                .get(&target.versions_field)
                .and_then(Value::as_array)
                .cloned()
                .ok_or_else(|| {
                    index_error(format!(
                        "index entry `{id}` field `{}` must be a JSON array",
                        target.versions_field
                    ))
                })?;
            let ver_pos = versions
                .iter()
                .position(|record| {
                    record
                        .as_object()
                        .and_then(|obj| string_version(obj, version_field))
                        .is_some_and(|v| v == target_ver)
                })
                .ok_or_else(|| {
                    index_error(format!(
                        "index entry `{id}` does not contain version `{target_ver}`"
                    ))
                })?;
            let removed_record = versions.remove(ver_pos);
            if versions.is_empty() {
                items.remove(position);
            } else {
                item_obj.insert(target.versions_field.clone(), Value::Array(versions));
                items[position] = Value::Object(item_obj);
            }
            RemovedIndexItem {
                id: id.to_string(),
                version: Some(target_ver),
                entry: removed_record,
            }
        }
    };

    root.insert(target.array_field.clone(), Value::Array(items));
    refresh_timestamp(&mut root, target, generated_at);
    Ok((Value::Object(root), removed))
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

fn attach_history_list(
    entry: &mut Value,
    previous_item: Option<&Value>,
    explicit_history_entry: Option<Value>,
    history_field: &str,
    version_field: Option<&str>,
    id: &str,
    new_version: &str,
) -> Result<()> {
    let mut history: Vec<Value> = match previous_item {
        Some(prev) => match prev.get(history_field) {
            Some(Value::Array(existing_history)) => existing_history.clone(),
            Some(_) => {
                return Err(index_error(format!(
                    "existing index entry `{id}` field `{history_field}` must be a JSON array"
                )))
            }
            None => {
                // Seed history with the legacy single-version entry so no prior release is lost.
                let mut seeded = prev
                    .as_object()
                    .cloned()
                    .ok_or_else(|| index_error("existing index entry must be a JSON object"))?;
                seeded.remove(history_field);
                vec![Value::Object(seeded)]
            }
        },
        None => Vec::new(),
    };

    if let Some(v_field) = version_field {
        let already_recorded = history.iter().any(|record| {
            record
                .as_object()
                .and_then(|obj| string_version(obj, v_field))
                .is_some_and(|v| v == new_version)
        });
        if already_recorded {
            return Err(index_error(format!(
                "index entry `{id}` history `{history_field}` already contains version `{new_version}`"
            )));
        }
    }

    let snapshot = match explicit_history_entry {
        Some(custom) => custom,
        None => {
            let mut cloned = entry
                .as_object()
                .cloned()
                .ok_or_else(|| index_error("index entry must be a JSON object"))?;
            cloned.remove(history_field);
            Value::Object(cloned)
        }
    };
    history.push(snapshot);

    let entry_obj = entry
        .as_object_mut()
        .ok_or_else(|| index_error("index entry must be a JSON object"))?;
    entry_obj.insert(history_field.to_string(), Value::Array(history));
    Ok(())
}

fn sort_items(items: &mut [Value], target: &TargetConfig) {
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
}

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

fn exact_indexed_size_bytes_index(raw: &str) -> Option<usize> {
    let index = raw
        .strip_prefix("{{assets[")?
        .strip_suffix(INDEXED_SIZE_BYTES_SUFFIX)?;
    parse_asset_index(index)
}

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

fn resolve_placeholder(token: &str, ctx: &ReleaseContext) -> Result<Option<String>> {
    let value = match token {
        "id" => ctx.id.clone(),
        "version" => ctx.version.clone(),
        "tag" => ctx.tag.clone(),
        "releaseRepo" => ctx.release_repo.clone(),
        "releaseRepoUrl" => ctx.release_repo_url.clone(),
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

fn assets_value(ctx: &ReleaseContext) -> Value {
    Value::Array(
        ctx.assets
            .iter()
            .map(|asset| serde_json::to_value(asset).expect("UploadedAssetMeta serializes to JSON"))
            .collect(),
    )
}

fn primary_asset<'a>(ctx: &'a ReleaseContext, token: &str) -> Result<&'a UploadedAssetMeta> {
    ctx.assets.first().ok_or_else(|| {
        index_error(format!(
            "index placeholder `{{{{{token}}}}}` requires at least one uploaded asset"
        ))
    })
}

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

fn parse_asset_index(raw: &str) -> Option<usize> {
    if raw.is_empty() || !raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    raw.parse().ok()
}

fn require_safe_id(raw: &str) -> Result<&str> {
    let trimmed = raw.trim();
    if !is_safe_id(trimmed) {
        return Err(EucliReleaseError::Validation(format!(
            "id must match [A-Za-z0-9_-]+: {trimmed:?}"
        )));
    }
    Ok(trimmed)
}

fn require_semver(raw: &str) -> Result<String> {
    parse_semver_strict(raw).ok_or_else(|| index_error(format!("version must be x.y.z: {raw:?}")))
}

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

fn matches_id(item: &Value, id_field: &str, id: &str) -> bool {
    item.get(id_field)
        .and_then(Value::as_str)
        .is_some_and(|value| value.trim() == id.trim())
}

fn string_version<'a>(object: &'a Map<String, Value>, field: &str) -> Option<&'a str> {
    object
        .get(field)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|version| !version.is_empty())
}

fn sort_field_value<'a>(item: &'a Value, field: &str) -> &'a str {
    item.get(field).and_then(Value::as_str).unwrap_or_default()
}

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

    const GENERATED_AT: &str = "2026-12-23T00:00:00Z";

    fn test_context() -> ReleaseContext {
        ReleaseContext {
            id: "ai-draw".to_string(),
            version: "1.2.3".to_string(),
            tag: "vai-draw-1.2.3".to_string(),
            release_repo: "noelle-silva/ai-draw".to_string(),
            release_repo_url: "https://github.com/noelle-silva/ai-draw".to_string(),
            release_url: "https://github.com/noelle-silva/ai-draw/releases/tag/vai-draw-1.2.3"
                .to_string(),
            generated_at: GENERATED_AT.to_string(),
            assets: vec![UploadedAssetMeta {
                name: "ai-draw-1.2.3.zip".to_string(),
                download_url: "https://github.com/noelle-silva/ai-draw/releases/download/vai-draw-1.2.3/ai-draw-1.2.3.zip".to_string(),
                sha256: "abc123".to_string(),
                size_bytes: 1024,
            }],
        }
    }

    #[test]
    fn renders_release_repo_and_asset_placeholders() {
        let ctx = test_context();
        let rendered = render_entry_template(
            &json!({
                "id": "{{id}}",
                "repo": "{{releaseRepo}}",
                "repoUrl": "{{releaseRepoUrl}}",
                "sizeBytes": "{{sizeBytes}}",
                "downloadUrl": "{{downloadUrl}}",
                "assets": "{{assets}}"
            }),
            &ctx,
        )
        .unwrap();
        assert_eq!(rendered["repo"], "noelle-silva/ai-draw");
        assert_eq!(
            rendered["repoUrl"],
            "https://github.com/noelle-silva/ai-draw"
        );
        assert_eq!(rendered["sizeBytes"], 1024);
    }

    #[test]
    fn aggregate_array_with_history_seeds_legacy_and_appends_versions() {
        let target = TargetConfig {
            release_owner: "noelle-silva".into(),
            release_repo: "ai-draw".into(),
            index_owner: Some("noelle-silva".into()),
            index_repo: Some("fast-window-plugins-download".into()),
            index_mode: IndexMode::AggregateArray,
            index_file: Some("catalog.json".into()),
            array_field: "apps".into(),
            history_field: Some("versions".into()),
            timestamp_field: Some("generatedAt".into()),
            ..TargetConfig::default()
        };

        let legacy = json!({
            "catalogVersion": 2,
            "apps": [{
                "id": "ai-draw",
                "name": "AI Draw",
                "version": "1.0.0"
            }]
        });

        let updated = upsert_aggregate_index(
            Some(&legacy),
            &target,
            "ai-draw",
            "1.1.0",
            json!({"id": "ai-draw", "name": "AI Draw", "version": "1.1.0"}),
            None,
            GENERATED_AT,
        )
        .unwrap();

        let versions = updated["apps"][0]["versions"].as_array().unwrap();
        assert_eq!(versions.len(), 2);
        assert_eq!(versions[0]["version"], "1.0.0");
        assert_eq!(versions[1]["version"], "1.1.0");
        assert_eq!(updated["apps"][0]["version"], "1.1.0");
        assert!(versions[1].get("versions").is_none());
    }

    #[test]
    fn aggregate_history_appends_scoped_versions_and_supports_removal() {
        let target = TargetConfig {
            release_owner: "noelle-silva".into(),
            release_repo: "eucli-box-ai-tools".into(),
            index_owner: Some("noelle-silva".into()),
            index_repo: Some("eucli-box-series-release".into()),
            index_mode: IndexMode::AggregateHistory,
            index_file: Some("release-catalog/index.json".into()),
            array_field: "artifacts".into(),
            id_field: "id".into(),
            scope_fields: vec![("kind".into(), "tool".into())],
            versions_field: "versions".into(),
            timestamp_field: Some("updatedAt".into()),
            ..TargetConfig::default()
        };

        let existing = json!({
            "schemaVersion": 2,
            "updatedAt": "2026-01-01T00:00:00Z",
            "artifacts": [
                {
                    "kind": "plugin",
                    "id": "demo",
                    "versions": [{"version": "0.1.0"}]
                },
                {
                    "kind": "tool",
                    "id": "demo",
                    "versions": [{"version": "0.1.0"}]
                }
            ]
        });

        let updated = upsert_aggregate_history_index(
            Some(&existing),
            &target,
            "demo",
            "0.2.0",
            json!({"version": "0.2.0", "packages": []}),
            Some(json!({"kind": "tool", "id": "demo", "sourceRepository": "https://github.com/noelle-silva/eucli-box-ai-tools"})),
            GENERATED_AT,
        )
        .unwrap();

        let artifacts = updated["artifacts"].as_array().unwrap();
        assert_eq!(artifacts.len(), 2);
        let tool = artifacts
            .iter()
            .find(|a| a["kind"] == "tool" && a["id"] == "demo")
            .unwrap();
        assert_eq!(tool["versions"].as_array().unwrap().len(), 2);
        assert_eq!(
            tool["sourceRepository"],
            "https://github.com/noelle-silva/eucli-box-ai-tools"
        );

        let (after_ver_rm, removed) =
            remove_aggregate_history_index(&updated, &target, "demo", Some("0.2.0"), GENERATED_AT)
                .unwrap();
        assert_eq!(removed.version.as_deref(), Some("0.2.0"));
        let tool_after = after_ver_rm["artifacts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["kind"] == "tool" && a["id"] == "demo")
            .unwrap();
        assert_eq!(tool_after["versions"].as_array().unwrap().len(), 1);
    }
}

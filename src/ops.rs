//! Atomic publish / unpublish transactions.
//!
//! Every remote mutation is preceded by local validation and a remote index
//! pre-flight, so invalid inputs and SemVer regressions never reach GitHub.
//! A publish that uploads a release but then fails to update the index rolls
//! the uploaded release back, leaving no half-finished transaction behind.

use std::collections::BTreeSet;
use std::path::PathBuf;

use serde::Serialize;
use serde_json::Value;

use crate::common::{self, ArtifactFacts};
use crate::config::{IndexMode, TargetConfig};
use crate::error::{EucliReleaseError, Result};
use crate::gh::{self, AssetUploadSpec, EnsureAssetsInput, GhRunner, RemoteFile, UploadedRelease};
use crate::index::{self, ReleaseContext, UploadedAssetMeta};

/// Maximum index-repository mutations tried before a transaction gives up.
const INDEX_MAX_ATTEMPTS: usize = 3;

/// Everything a publish needs beyond the resolved stateless target spec.
#[derive(Debug, Clone, PartialEq)]
pub struct PublishInput {
    /// Item id; must match `[A-Za-z0-9_-]+`.
    pub id: String,
    /// Strict `x.y.z` version.
    pub version: String,
    /// Artifact files uploaded as release assets (at least one).
    pub assets: Vec<PathBuf>,
    /// Optional user-supplied JSON entry template with `{{...}}` placeholders.
    pub entry: Option<Value>,
    /// Optional custom history-record template for `aggregate-array` with `--history-field`.
    pub history_entry: Option<Value>,
    /// Optional outer item metadata template for `aggregate-history`.
    pub item_meta: Option<Value>,
    /// Release display name (defaults to the tag).
    pub name: Option<String>,
    /// Optional release description.
    pub description: Option<String>,
    /// Explicit release tag, bypassing the target `tag_template`.
    pub tag_override: Option<String>,
    /// Skip the index update even when index options are present.
    pub no_index: bool,
    /// Overwrite release assets that already exist for the tag.
    pub force: bool,
    /// Render and validate everything without mutating GitHub.
    pub dry_run: bool,
}

/// Outcome of a publish, or the preview of a dry run.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PublishResult {
    pub id: String,
    pub version: String,
    pub tag: String,
    /// `owner/repo` of the release repository.
    pub release_repo: String,
    /// `owner/repo` of the index repository (`None` without an index).
    pub index_repo: Option<String>,
    /// Repository-relative index file path (`None` without an index).
    pub index_path: Option<String>,
    /// Browsable URL of the index file (`None` without an index).
    pub index_url: Option<String>,
    /// Release HTML URL (`None` on a dry run).
    pub release_url: Option<String>,
    /// Index commit URL (`None` without an index or on a dry run).
    pub index_commit_url: Option<String>,
    /// Uploaded (or, on a dry run, planned) assets in argument order.
    pub assets: Vec<UploadedAssetMeta>,
    /// Rendered index entry (`None` when no index is written).
    pub entry: Option<Value>,
    pub dry_run: bool,
}

/// Outcome of an unpublish, or the preview of a dry run.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnpublishResult {
    pub id: String,
    /// Version of the removed entry when known.
    pub version: Option<String>,
    /// `owner/repo` of the index repository.
    pub index_repo: String,
    /// Repository-relative path of the modified/removed index file.
    pub index_path: String,
    /// Browsable URL of the index file.
    pub index_url: String,
    /// Index commit URL (`None` on a dry run).
    pub index_commit_url: Option<String>,
    /// The removed entry document.
    pub entry: Value,
    pub dry_run: bool,
}

/// Publishes one release and, when configured, updates the remote index.
pub fn publish<R: GhRunner>(
    gh: &R,
    target: &TargetConfig,
    input: &PublishInput,
) -> Result<PublishResult> {
    target.validate_for_publish()?;
    let id = require_safe_id(&input.id)?;
    let version = require_semver(&input.version)?;
    let artifacts = collect_artifacts(&input.assets)?;
    let tag = resolve_tag(input, target, id, &version)?;
    let assets = index_assets(&artifacts, target, &tag);
    let mode = if input.no_index {
        IndexMode::None
    } else {
        target.index_mode
    };

    gh.check_auth()?;

    let generated_at = common::now_rfc3339_utc();
    let release_repo_str = repo_slug(&target.release_owner, &target.release_repo);
    let release_repo_url = format!("https://github.com/{release_repo_str}");

    let index_plan = match preflight_index(gh, target, mode, id, &version)? {
        Some(snapshot) => {
            let context = ReleaseContext {
                id: id.to_string(),
                version: version.clone(),
                tag: tag.clone(),
                release_repo: release_repo_str.clone(),
                release_repo_url,
                release_url: release_tag_url(target, &tag),
                generated_at: generated_at.clone(),
                assets: assets.clone(),
            };
            let entry = match input.entry.as_ref() {
                Some(template) => index::render_entry_template(template, &context)?,
                None => index::build_default_entry(
                    &context,
                    input.name.as_deref(),
                    input.description.as_deref(),
                ),
            };
            let history_entry = input
                .history_entry
                .as_ref()
                .map(|tpl| index::render_entry_template(tpl, &context))
                .transpose()?;
            let item_meta = input
                .item_meta
                .as_ref()
                .map(|tpl| index::render_entry_template(tpl, &context))
                .transpose()?;
            Some(IndexPlan {
                snapshot,
                entry,
                history_entry,
                item_meta,
            })
        }
        None => None,
    };

    let index_path = index_plan.as_ref().map(|plan| plan.snapshot.path.clone());
    let index_url = index_path
        .as_deref()
        .map(|path| index_file_url(target, path));
    let index_repo = index_path.as_ref().map(|_| index_repo_slug(target));
    let entry = index_plan.as_ref().map(|plan| plan.entry.clone());

    if input.dry_run {
        return Ok(PublishResult {
            id: id.to_string(),
            version,
            tag,
            release_repo: release_repo_str,
            index_repo,
            index_path,
            index_url,
            release_url: None,
            index_commit_url: None,
            assets,
            entry,
            dry_run: true,
        });
    }

    let uploaded = gh::ensure_release_assets(
        gh,
        &target.release_owner,
        &target.release_repo,
        &EnsureAssetsInput {
            tag: tag.clone(),
            name: release_name(input, &tag),
            body: release_body(id, &version),
            assets: artifacts.iter().map(upload_spec).collect(),
            force: input.force,
        },
    )?;

    let index_commit_url = match index_plan {
        None => None,
        Some(plan) => {
            let context = IndexWriteContext {
                id,
                version: &version,
                generated_at: &generated_at,
            };
            Some(
                publish_index(gh, target, mode, plan, context)
                    .map_err(|error| rollback_publish(gh, target, &uploaded, error))?,
            )
        }
    };

    Ok(PublishResult {
        id: id.to_string(),
        version,
        tag,
        release_repo: release_repo_str,
        index_repo,
        index_path,
        index_url,
        release_url: Some(uploaded.release_url),
        index_commit_url,
        assets,
        entry,
        dry_run: false,
    })
}

/// Removes one item (or one version in `aggregate-history`) from the remote index.
pub fn unpublish<R: GhRunner>(
    gh: &R,
    target: &TargetConfig,
    id: &str,
    version: Option<&str>,
    dry_run: bool,
) -> Result<UnpublishResult> {
    target.validate_for_index()?;
    let id = require_safe_id(id)?;
    let mode = target.index_mode;
    if version.is_some() && mode != IndexMode::AggregateHistory {
        return Err(EucliReleaseError::Validation(
            "--version on unpublish is only supported for aggregate-history mode".to_string(),
        ));
    }

    gh.check_auth()?;
    let generated_at = common::now_rfc3339_utc();
    match mode {
        IndexMode::AggregateArray => unpublish_aggregate(gh, target, id, dry_run, &generated_at),
        IndexMode::AggregateHistory => {
            unpublish_aggregate_history(gh, target, id, version, dry_run, &generated_at)
        }
        IndexMode::PerItemFile => unpublish_per_item(gh, target, id, dry_run),
        IndexMode::None => Err(no_index_error(target)),
    }
}

/// Reads the remote index file (or a single item) without mutating anything.
pub fn inspect_index<R: GhRunner>(
    gh: &R,
    target: &TargetConfig,
    id: Option<&str>,
) -> Result<Value> {
    target.validate_for_index()?;
    match target.index_mode {
        IndexMode::None => Err(no_index_error(target)),
        IndexMode::AggregateArray | IndexMode::AggregateHistory => {
            let path = aggregate_index_path(target)?.to_string();
            let snapshot = fetch_index(gh, target, &path)?;
            let root = snapshot
                .value
                .ok_or_else(|| missing_index_error(target, &path))?;
            let Some(id) = id else {
                return Ok(root);
            };
            let id = require_safe_id(id)?;
            let items = root
                .get(&target.array_field)
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    EucliReleaseError::Index(format!(
                        "remote index field `{}` must be a JSON array",
                        target.array_field
                    ))
                })?;
            items
                .iter()
                .find(|item| index::matches_item(item, target, id))
                .cloned()
                .ok_or_else(|| no_index_entry_error(id))
        }
        IndexMode::PerItemFile => {
            let id = id.ok_or_else(|| {
                EucliReleaseError::Validation(
                    "index show for per-item-file mode requires --id".to_string(),
                )
            })?;
            let id = require_safe_id(id)?;
            let path = per_item_index_path(target, id, "")?;
            let snapshot = fetch_index(gh, target, &path)?;
            snapshot
                .value
                .ok_or_else(|| missing_index_error(target, &path))
        }
    }
}

struct IndexSnapshot {
    path: String,
    remote: Option<RemoteFile>,
    value: Option<Value>,
}

struct IndexPlan {
    snapshot: IndexSnapshot,
    entry: Value,
    history_entry: Option<Value>,
    item_meta: Option<Value>,
}

struct IndexWriteContext<'a> {
    id: &'a str,
    version: &'a str,
    generated_at: &'a str,
}

struct IndexWrite<T> {
    content: String,
    outcome: T,
}

fn preflight_index<R: GhRunner>(
    gh: &R,
    target: &TargetConfig,
    mode: IndexMode,
    id: &str,
    version: &str,
) -> Result<Option<IndexSnapshot>> {
    match mode {
        IndexMode::None => Ok(None),
        IndexMode::AggregateArray => {
            let path = aggregate_index_path(target)?.to_string();
            let snapshot = fetch_index(gh, target, &path)?;
            index::assert_aggregate_version_policy(snapshot.value.as_ref(), target, id, version)?;
            Ok(Some(snapshot))
        }
        IndexMode::AggregateHistory => {
            let path = aggregate_index_path(target)?.to_string();
            let snapshot = fetch_index(gh, target, &path)?;
            index::assert_aggregate_history_version_policy(
                snapshot.value.as_ref(),
                target,
                id,
                version,
            )?;
            Ok(Some(snapshot))
        }
        IndexMode::PerItemFile => {
            let path = per_item_index_path(target, id, version)?;
            let snapshot = fetch_index(gh, target, &path)?;
            index::assert_per_item_version_policy(snapshot.value.as_ref(), target, id, version)?;
            Ok(Some(snapshot))
        }
    }
}

fn publish_index<R: GhRunner>(
    gh: &R,
    target: &TargetConfig,
    mode: IndexMode,
    plan: IndexPlan,
    context: IndexWriteContext<'_>,
) -> Result<String> {
    let IndexPlan {
        snapshot,
        entry,
        history_entry,
        item_meta,
    } = plan;
    let message = format!(
        "Update {} ({} {})",
        snapshot.path, context.id, context.version
    );
    match mode {
        IndexMode::AggregateArray => {
            let ((), commit_url) =
                write_index_with_retry(gh, target, snapshot, &message, |snapshot| {
                    let next = index::upsert_aggregate_index(
                        snapshot.value.as_ref(),
                        target,
                        context.id,
                        context.version,
                        entry.clone(),
                        history_entry.clone(),
                        context.generated_at,
                    )?;
                    Ok(IndexWrite {
                        content: render_index_document(&next)?,
                        outcome: (),
                    })
                })?;
            Ok(commit_url)
        }
        IndexMode::AggregateHistory => {
            let ((), commit_url) =
                write_index_with_retry(gh, target, snapshot, &message, |snapshot| {
                    let next = index::upsert_aggregate_history_index(
                        snapshot.value.as_ref(),
                        target,
                        context.id,
                        context.version,
                        entry.clone(),
                        item_meta.clone(),
                        context.generated_at,
                    )?;
                    Ok(IndexWrite {
                        content: render_index_document(&next)?,
                        outcome: (),
                    })
                })?;
            Ok(commit_url)
        }
        IndexMode::PerItemFile => {
            let ((), commit_url) =
                write_index_with_retry(gh, target, snapshot, &message, |snapshot| {
                    index::assert_per_item_version_policy(
                        snapshot.value.as_ref(),
                        target,
                        context.id,
                        context.version,
                    )?;
                    Ok(IndexWrite {
                        content: render_index_document(&entry)?,
                        outcome: (),
                    })
                })?;
            Ok(commit_url)
        }
        IndexMode::None => Err(no_index_error(target)),
    }
}

fn unpublish_aggregate<R: GhRunner>(
    gh: &R,
    target: &TargetConfig,
    id: &str,
    dry_run: bool,
    generated_at: &str,
) -> Result<UnpublishResult> {
    let path = aggregate_index_path(target)?.to_string();
    let snapshot = fetch_index(gh, target, &path)?;
    let existing = snapshot
        .value
        .as_ref()
        .ok_or_else(|| missing_index_error(target, &path))?;
    let (_, preview) = index::remove_aggregate_index(existing, target, id, generated_at)?;

    if dry_run {
        return Ok(unpublish_result(
            target,
            id,
            &path,
            preview.version,
            preview.entry,
            None,
            true,
        ));
    }

    let message = format!("Remove {path} ({id})");
    let (removed, commit_url) =
        write_index_with_retry(gh, target, snapshot, &message, |snapshot| {
            let existing = snapshot
                .value
                .as_ref()
                .ok_or_else(|| missing_index_error(target, &snapshot.path))?;
            let (next, removed) =
                index::remove_aggregate_index(existing, target, id, generated_at)?;
            Ok(IndexWrite {
                content: render_index_document(&next)?,
                outcome: removed,
            })
        })?;

    Ok(unpublish_result(
        target,
        id,
        &path,
        removed.version,
        removed.entry,
        Some(commit_url),
        false,
    ))
}

fn unpublish_aggregate_history<R: GhRunner>(
    gh: &R,
    target: &TargetConfig,
    id: &str,
    version: Option<&str>,
    dry_run: bool,
    generated_at: &str,
) -> Result<UnpublishResult> {
    let path = aggregate_index_path(target)?.to_string();
    let snapshot = fetch_index(gh, target, &path)?;
    let existing = snapshot
        .value
        .as_ref()
        .ok_or_else(|| missing_index_error(target, &path))?;
    let (_, preview) =
        index::remove_aggregate_history_index(existing, target, id, version, generated_at)?;

    if dry_run {
        return Ok(unpublish_result(
            target,
            id,
            &path,
            preview.version,
            preview.entry,
            None,
            true,
        ));
    }

    let message = match version {
        Some(ver) => format!("Remove {path} ({id} {ver})"),
        None => format!("Remove {path} ({id})"),
    };
    let (removed, commit_url) =
        write_index_with_retry(gh, target, snapshot, &message, |snapshot| {
            let existing = snapshot
                .value
                .as_ref()
                .ok_or_else(|| missing_index_error(target, &snapshot.path))?;
            let (next, removed) =
                index::remove_aggregate_history_index(existing, target, id, version, generated_at)?;
            Ok(IndexWrite {
                content: render_index_document(&next)?,
                outcome: removed,
            })
        })?;

    Ok(unpublish_result(
        target,
        id,
        &path,
        removed.version,
        removed.entry,
        Some(commit_url),
        false,
    ))
}

fn unpublish_per_item<R: GhRunner>(
    gh: &R,
    target: &TargetConfig,
    id: &str,
    dry_run: bool,
) -> Result<UnpublishResult> {
    let path = per_item_index_path(target, id, "")?;
    let snapshot = fetch_index(gh, target, &path)?;
    let entry = snapshot
        .value
        .clone()
        .ok_or_else(|| missing_index_error(target, &path))?;

    if dry_run {
        let version = index_version(target, &entry);
        return Ok(unpublish_result(
            target, id, &path, version, entry, None, true,
        ));
    }

    let message = format!("Remove {path} ({id})");
    let commit_url = delete_index_with_retry(gh, target, snapshot, &message)?;
    let version = index_version(target, &entry);
    Ok(unpublish_result(
        target,
        id,
        &path,
        version,
        entry,
        Some(commit_url),
        false,
    ))
}

fn write_index_with_retry<R, F, T>(
    gh: &R,
    target: &TargetConfig,
    mut snapshot: IndexSnapshot,
    message: &str,
    mut build: F,
) -> Result<(T, String)>
where
    R: GhRunner,
    F: FnMut(&IndexSnapshot) -> Result<IndexWrite<T>>,
{
    let mut attempt = 1;
    loop {
        let IndexWrite { content, outcome } = build(&snapshot)?;
        let sha = snapshot.remote.as_ref().map(|file| file.sha.as_str());
        match gh.put_repo_file(
            target.effective_index_owner(),
            target.effective_index_repo(),
            &snapshot.path,
            &target.index_branch,
            message,
            &content,
            sha,
        ) {
            Ok(commit_url) => return Ok((outcome, commit_url)),
            Err(EucliReleaseError::Conflict(_)) if attempt < INDEX_MAX_ATTEMPTS => {
                attempt += 1;
                snapshot = fetch_index(gh, target, &snapshot.path)?;
            }
            Err(error) => return Err(error),
        }
    }
}

fn delete_index_with_retry<R: GhRunner>(
    gh: &R,
    target: &TargetConfig,
    mut snapshot: IndexSnapshot,
    message: &str,
) -> Result<String> {
    let mut attempt = 1;
    loop {
        let sha = snapshot
            .remote
            .as_ref()
            .map(|file| file.sha.clone())
            .ok_or_else(|| missing_index_error(target, &snapshot.path))?;
        match gh.delete_repo_file(
            target.effective_index_owner(),
            target.effective_index_repo(),
            &snapshot.path,
            &target.index_branch,
            message,
            &sha,
        ) {
            Ok(commit_url) => return Ok(commit_url),
            Err(EucliReleaseError::Conflict(_)) if attempt < INDEX_MAX_ATTEMPTS => {
                attempt += 1;
                snapshot = fetch_index(gh, target, &snapshot.path)?;
            }
            Err(error) => return Err(error),
        }
    }
}

fn rollback_publish<R: GhRunner>(
    gh: &R,
    target: &TargetConfig,
    uploaded: &UploadedRelease,
    index_error: EucliReleaseError,
) -> EucliReleaseError {
    match gh::cleanup_uploaded_release(
        gh,
        &target.release_owner,
        &target.release_repo,
        uploaded,
    ) {
        Ok(()) => index_error,
        Err(rollback_error) => EucliReleaseError::Gh(format!(
            "index update failed: {index_error}; rollback of the uploaded release also failed: {rollback_error}"
        )),
    }
}

fn fetch_index<R: GhRunner>(gh: &R, target: &TargetConfig, path: &str) -> Result<IndexSnapshot> {
    let remote = gh.get_repo_file(
        target.effective_index_owner(),
        target.effective_index_repo(),
        path,
        &target.index_branch,
    )?;
    let value = remote
        .as_ref()
        .map(|file| parse_index_document(path, &file.content))
        .transpose()?;
    Ok(IndexSnapshot {
        path: path.to_string(),
        remote,
        value,
    })
}

fn render_index_document(document: &Value) -> Result<String> {
    serde_json::to_string_pretty(document)
        .map(|text| format!("{text}\n"))
        .map_err(|error| EucliReleaseError::Index(format!("serialize index document: {error}")))
}

fn parse_index_document(path: &str, content: &str) -> Result<Value> {
    serde_json::from_str(content).map_err(|error| {
        EucliReleaseError::Index(format!(
            "remote index file `{path}` is not valid JSON: {error}"
        ))
    })
}

fn collect_artifacts(paths: &[PathBuf]) -> Result<Vec<ArtifactFacts>> {
    if paths.is_empty() {
        return Err(EucliReleaseError::Validation(
            "at least one release asset is required".to_string(),
        ));
    }
    let mut seen = BTreeSet::new();
    let mut artifacts = Vec::with_capacity(paths.len());
    for path in paths {
        let facts = common::artifact_facts(path)?;
        if !seen.insert(facts.file_name.clone()) {
            return Err(EucliReleaseError::Validation(format!(
                "duplicate release asset name `{}`",
                facts.file_name
            )));
        }
        artifacts.push(facts);
    }
    Ok(artifacts)
}

fn index_assets(
    artifacts: &[ArtifactFacts],
    target: &TargetConfig,
    tag: &str,
) -> Vec<UploadedAssetMeta> {
    artifacts
        .iter()
        .map(|facts| UploadedAssetMeta {
            name: facts.file_name.clone(),
            download_url: release_download_url(target, tag, &facts.file_name),
            sha256: facts.sha256.clone(),
            size_bytes: facts.size_bytes,
        })
        .collect()
}

fn resolve_tag(
    input: &PublishInput,
    target: &TargetConfig,
    id: &str,
    version: &str,
) -> Result<String> {
    match input.tag_override.as_deref() {
        Some(raw) => {
            let tag = raw.trim();
            if tag.is_empty() {
                return Err(EucliReleaseError::Validation(
                    "tag must not be empty".to_string(),
                ));
            }
            Ok(tag.to_string())
        }
        None => Ok(common::render_tag(&target.tag_template, id, version)),
    }
}

fn upload_spec(facts: &ArtifactFacts) -> AssetUploadSpec {
    AssetUploadSpec {
        asset_name: facts.file_name.clone(),
        asset_path: facts.path.clone(),
    }
}

fn release_name(input: &PublishInput, tag: &str) -> String {
    input
        .name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or(tag)
        .to_string()
}

fn release_body(id: &str, version: &str) -> String {
    format!("Automated release for {id} {version}")
}

fn release_download_url(target: &TargetConfig, tag: &str, file_name: &str) -> String {
    format!(
        "https://github.com/{}/{}/releases/download/{tag}/{file_name}",
        target.release_owner, target.release_repo
    )
}

fn release_tag_url(target: &TargetConfig, tag: &str) -> String {
    format!(
        "https://github.com/{}/{}/releases/tag/{tag}",
        target.release_owner, target.release_repo
    )
}

fn index_file_url(target: &TargetConfig, path: &str) -> String {
    format!(
        "https://raw.githubusercontent.com/{}/{}/{}/{}",
        target.effective_index_owner(),
        target.effective_index_repo(),
        target.index_branch,
        path
    )
}

fn repo_slug(owner: &str, repo: &str) -> String {
    format!("{owner}/{repo}")
}

fn index_repo_slug(target: &TargetConfig) -> String {
    repo_slug(
        target.effective_index_owner(),
        target.effective_index_repo(),
    )
}

#[allow(clippy::too_many_arguments)]
fn unpublish_result(
    target: &TargetConfig,
    id: &str,
    path: &str,
    version: Option<String>,
    entry: Value,
    index_commit_url: Option<String>,
    dry_run: bool,
) -> UnpublishResult {
    UnpublishResult {
        id: id.to_string(),
        version,
        index_repo: index_repo_slug(target),
        index_path: path.to_string(),
        index_url: index_file_url(target, path),
        index_commit_url,
        entry,
        dry_run,
    }
}

fn index_version(target: &TargetConfig, entry: &Value) -> Option<String> {
    let field = target.version_field.as_deref()?;
    let version = entry.get(field)?.as_str()?.trim();
    (!version.is_empty()).then(|| version.to_string())
}

fn aggregate_index_path(target: &TargetConfig) -> Result<&str> {
    target
        .index_file
        .as_deref()
        .filter(|path| !path.trim().is_empty())
        .ok_or_else(|| {
            EucliReleaseError::Validation(
                "`--index-file` is required for aggregate index modes".to_string(),
            )
        })
}

fn per_item_index_path(target: &TargetConfig, id: &str, version: &str) -> Result<String> {
    let template = target
        .index_file_template
        .as_deref()
        .filter(|template| !template.trim().is_empty())
        .ok_or_else(|| {
            EucliReleaseError::Validation(
                "`--index-file-template` is required for per-item-file mode".to_string(),
            )
        })?;
    index::render_per_item_path(template, id, version)
}

fn require_safe_id(raw: &str) -> Result<&str> {
    let trimmed = raw.trim();
    if !common::is_safe_id(trimmed) {
        return Err(EucliReleaseError::Validation(format!(
            "id must match [A-Za-z0-9_-]+: {trimmed:?}"
        )));
    }
    Ok(trimmed)
}

fn require_semver(raw: &str) -> Result<String> {
    common::parse_semver_strict(raw)
        .ok_or_else(|| EucliReleaseError::Validation(format!("version must be x.y.z: {raw:?}")))
}

fn no_index_error(target: &TargetConfig) -> EucliReleaseError {
    EucliReleaseError::Validation(format!(
        "target {}/{} has no index repository configured (index_mode = none)",
        target.effective_index_owner(),
        target.effective_index_repo()
    ))
}

fn no_index_entry_error(id: &str) -> EucliReleaseError {
    EucliReleaseError::Index(format!("index entry `{id}` does not exist"))
}

fn missing_index_error(target: &TargetConfig, path: &str) -> EucliReleaseError {
    EucliReleaseError::Index(format!(
        "remote index file `{path}` does not exist in {}/{}@{}",
        target.effective_index_owner(),
        target.effective_index_repo(),
        target.index_branch
    ))
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::Path;

    use serde_json::json;
    use tempfile::tempdir;

    use super::*;
    use crate::gh::{GhRelease, GhReleaseAsset};

    #[derive(Default)]
    struct MockGh {
        files: RefCell<BTreeMap<(String, String, String), RemoteFile>>,
        releases: RefCell<Vec<GhRelease>>,
        assets: RefCell<Vec<GhReleaseAsset>>,
        fail_put: RefCell<bool>,
        deleted_releases: RefCell<Vec<u64>>,
    }

    impl GhRunner for MockGh {
        fn check_auth(&self) -> Result<()> {
            Ok(())
        }
        fn get_release_by_tag(&self, _o: &str, _r: &str, tag: &str) -> Result<Option<GhRelease>> {
            Ok(self
                .releases
                .borrow()
                .iter()
                .find(|r| r.tag_name == tag)
                .cloned())
        }
        fn create_release(
            &self,
            owner: &str,
            repo: &str,
            tag: &str,
            _name: &str,
            _body: &str,
        ) -> Result<GhRelease> {
            let rel = GhRelease {
                id: 1,
                tag_name: tag.to_string(),
                html_url: format!("https://github.com/{owner}/{repo}/releases/tag/{tag}"),
                upload_url: String::new(),
            };
            self.releases.borrow_mut().push(rel.clone());
            Ok(rel)
        }
        fn list_release_assets(&self, _o: &str, _r: &str, _id: u64) -> Result<Vec<GhReleaseAsset>> {
            Ok(self.assets.borrow().clone())
        }
        fn upload_release_asset(
            &self,
            owner: &str,
            repo: &str,
            tag: &str,
            asset_path: &Path,
            _clobber: bool,
        ) -> Result<()> {
            let name = asset_path
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned();
            let id = self.assets.borrow().len() as u64 + 10;
            self.assets.borrow_mut().push(GhReleaseAsset {
                id,
                name: name.clone(),
                browser_download_url: format!(
                    "https://github.com/{owner}/{repo}/releases/download/{tag}/{name}"
                ),
            });
            Ok(())
        }
        fn delete_release(&self, _o: &str, _r: &str, release_id: u64) -> Result<()> {
            self.deleted_releases.borrow_mut().push(release_id);
            Ok(())
        }
        fn delete_tag(&self, _o: &str, _r: &str, _tag: &str) -> Result<()> {
            Ok(())
        }
        fn delete_release_asset(&self, _o: &str, _r: &str, _asset_id: u64) -> Result<()> {
            Ok(())
        }
        fn get_repo_file(
            &self,
            owner: &str,
            repo: &str,
            path: &str,
            _branch: &str,
        ) -> Result<Option<RemoteFile>> {
            Ok(self
                .files
                .borrow()
                .get(&(owner.to_string(), repo.to_string(), path.to_string()))
                .cloned())
        }
        fn put_repo_file(
            &self,
            owner: &str,
            repo: &str,
            path: &str,
            _branch: &str,
            _message: &str,
            content: &str,
            _sha: Option<&str>,
        ) -> Result<String> {
            if *self.fail_put.borrow() {
                return Err(EucliReleaseError::Gh("simulated put failure".into()));
            }
            self.files.borrow_mut().insert(
                (owner.to_string(), repo.to_string(), path.to_string()),
                RemoteFile {
                    content: content.to_string(),
                    sha: "sha-new".to_string(),
                },
            );
            Ok(format!("https://github.com/{owner}/{repo}/commit/deadbeef"))
        }
        fn delete_repo_file(
            &self,
            owner: &str,
            repo: &str,
            path: &str,
            _branch: &str,
            _message: &str,
            _sha: &str,
        ) -> Result<String> {
            self.files.borrow_mut().remove(&(
                owner.to_string(),
                repo.to_string(),
                path.to_string(),
            ));
            Ok(format!("https://github.com/{owner}/{repo}/commit/removed"))
        }
    }

    #[test]
    fn split_repo_publish_updates_separate_index_with_history_and_rolls_back_on_error() {
        let dir = tempdir().unwrap();
        let asset = dir.path().join("ai-draw-0.2.0.zip");
        fs::write(&asset, b"zip-content").unwrap();

        let gh = MockGh::default();
        gh.files.borrow_mut().insert(
            (
                "noelle-silva".into(),
                "fast-window-plugins-download".into(),
                "catalog.json".into(),
            ),
            RemoteFile {
                content: json!({
                    "catalogVersion": 2,
                    "apps": [{
                        "id": "ai-draw",
                        "name": "AI Draw",
                        "version": "0.1.0",
                        "platforms": {"windows": {"downloadUrl": "https://old"}}
                    }],
                    "plugins": []
                })
                .to_string(),
                sha: "sha-1".into(),
            },
        );

        let target = TargetConfig {
            release_owner: "noelle-silva".into(),
            release_repo: "ai-draw".into(),
            tag_template: "v{id}-{version}".into(),
            index_owner: Some("noelle-silva".into()),
            index_repo: Some("fast-window-plugins-download".into()),
            index_mode: IndexMode::AggregateArray,
            index_file: Some("catalog.json".into()),
            array_field: "apps".into(),
            history_field: Some("versions".into()),
            timestamp_field: Some("generatedAt".into()),
            require_existing_index: true,
            ..TargetConfig::default()
        };

        let result = publish(
            &gh,
            &target,
            &PublishInput {
                id: "ai-draw".into(),
                version: "0.2.0".into(),
                assets: vec![asset.clone()],
                entry: Some(json!({
                    "id": "{{id}}",
                    "name": "AI Draw",
                    "version": "{{version}}",
                    "platforms": {
                        "windows": {
                            "downloadUrl": "{{downloadUrl}}",
                            "sha256": "{{sha256}}",
                            "sizeBytes": "{{sizeBytes}}"
                        }
                    }
                })),
                history_entry: None,
                item_meta: None,
                name: None,
                description: None,
                tag_override: None,
                no_index: false,
                force: false,
                dry_run: false,
            },
        )
        .unwrap();

        assert_eq!(result.release_repo, "noelle-silva/ai-draw");
        assert_eq!(
            result.index_repo.as_deref(),
            Some("noelle-silva/fast-window-plugins-download")
        );
        let stored = gh
            .files
            .borrow()
            .get(&(
                "noelle-silva".into(),
                "fast-window-plugins-download".into(),
                "catalog.json".into(),
            ))
            .unwrap()
            .content
            .clone();
        let parsed: Value = serde_json::from_str(&stored).unwrap();
        assert_eq!(
            parsed["apps"][0]["platforms"]["windows"]["downloadUrl"],
            "https://github.com/noelle-silva/ai-draw/releases/download/vai-draw-0.2.0/ai-draw-0.2.0.zip"
        );
        assert_eq!(parsed["apps"][0]["versions"].as_array().unwrap().len(), 2);

        // Verify rollback when index write fails.
        let asset_v3 = dir.path().join("ai-draw-0.3.0.zip");
        fs::write(&asset_v3, b"zip-content-v3").unwrap();
        *gh.fail_put.borrow_mut() = true;
        let err = publish(
            &gh,
            &target,
            &PublishInput {
                id: "ai-draw".into(),
                version: "0.3.0".into(),
                assets: vec![asset_v3],
                entry: Some(json!({"id": "{{id}}", "version": "{{version}}"})),
                history_entry: None,
                item_meta: None,
                name: None,
                description: None,
                tag_override: None,
                no_index: false,
                force: false,
                dry_run: false,
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("simulated put failure"), "{err}");
        assert!(!gh.deleted_releases.borrow().is_empty());
    }
}

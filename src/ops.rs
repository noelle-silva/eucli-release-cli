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

/// Everything a publish needs beyond the resolved target.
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
    /// Release display name (defaults to the tag).
    pub name: Option<String>,
    /// Optional release description.
    pub description: Option<String>,
    /// Explicit release tag, bypassing the target `tag_template`.
    pub tag_override: Option<String>,
    /// Skip the index update even when the target configures one.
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
    /// Version of the removed entry when the index exposes one.
    pub version: Option<String>,
    /// `owner/repo` of the index repository.
    pub index_repo: String,
    /// Repository-relative path of the removed index file.
    pub index_path: String,
    /// Browsable URL of the removed index file.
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

    // Authenticate before any remote read so a broken `gh` setup fails fast.
    gh.check_auth()?;

    // Validate the remote index policy BEFORE uploading anything.
    let generated_at = common::now_rfc3339_utc();
    let index_plan = match preflight_index(gh, target, mode, id, &version)? {
        Some(snapshot) => {
            let context = ReleaseContext {
                id: id.to_string(),
                version: version.clone(),
                tag: tag.clone(),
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
            Some(IndexPlan { snapshot, entry })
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
            release_repo: repo_slug(&target.release_owner, &target.release_repo),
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
        release_repo: repo_slug(&target.release_owner, &target.release_repo),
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

/// Removes one item from the remote index.
pub fn unpublish<R: GhRunner>(
    gh: &R,
    target: &TargetConfig,
    id: &str,
    dry_run: bool,
) -> Result<UnpublishResult> {
    let id = require_safe_id(id)?;
    let mode = match target.index_mode {
        IndexMode::None => return Err(no_index_error(target)),
        mode => mode,
    };

    gh.check_auth()?;
    let generated_at = common::now_rfc3339_utc();
    match mode {
        IndexMode::AggregateArray => unpublish_aggregate(gh, target, id, dry_run, &generated_at),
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
    match target.index_mode {
        IndexMode::None => Err(no_index_error(target)),
        IndexMode::AggregateArray => {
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
                .find(|item| matches_index_id(item, target, id))
                .cloned()
                .ok_or_else(|| no_index_entry_error(id))
        }
        IndexMode::PerItemFile => {
            let id = id.ok_or_else(|| {
                EucliReleaseError::Validation(
                    "index show for per-item-file targets requires --id".to_string(),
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

/// A remote index file plus its parsed JSON (when it exists).
struct IndexSnapshot {
    path: String,
    remote: Option<RemoteFile>,
    value: Option<Value>,
}

/// A pre-flight-checked index snapshot plus its rendered publish entry.
struct IndexPlan {
    snapshot: IndexSnapshot,
    entry: Value,
}

/// Facts shared by both index-writing modes while publishing.
struct IndexWriteContext<'a> {
    id: &'a str,
    version: &'a str,
    generated_at: &'a str,
}

/// A rebuilt index document plus the domain value the caller wants back.
struct IndexWrite<T> {
    content: String,
    outcome: T,
}

/// Reads the remote index and enforces the version policy before any upload.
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
        IndexMode::PerItemFile => {
            let path = per_item_index_path(target, id, version)?;
            let snapshot = fetch_index(gh, target, &path)?;
            index::assert_per_item_version_policy(snapshot.value.as_ref(), target, id, version)?;
            Ok(Some(snapshot))
        }
    }
}

/// Writes the publish entry through the mode-specific index transaction.
fn publish_index<R: GhRunner>(
    gh: &R,
    target: &TargetConfig,
    mode: IndexMode,
    plan: IndexPlan,
    context: IndexWriteContext<'_>,
) -> Result<String> {
    let IndexPlan { snapshot, entry } = plan;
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

/// Removes an entry from the aggregate index document.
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

/// Deletes the per-item index file through the contents API.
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

/// Puts a rebuilt index document, refetching the remote state on every 409.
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

/// Deletes an index file, refetching its blob sha on every 409.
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

/// Rolls an uploaded release back after a permanent index failure.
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

/// Fetches and parses one remote index file.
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

/// Serializes an index document as pretty JSON with a trailing newline.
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

/// Collects artifact facts, rejecting empty and duplicate asset lists.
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

/// Renders the indexed asset metadata with deterministic download URLs.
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

/// Resolves the release tag, honouring an explicit `--tag` override.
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

/// Reads the version a per-item document records, when configured.
fn index_version(target: &TargetConfig, entry: &Value) -> Option<String> {
    let field = target.version_field.as_deref()?;
    let version = entry.get(field)?.as_str()?.trim();
    (!version.is_empty()).then(|| version.to_string())
}

fn matches_index_id(item: &Value, target: &TargetConfig, id: &str) -> bool {
    item.get(&target.id_field)
        .and_then(Value::as_str)
        .is_some_and(|value| value.trim() == id)
}

fn aggregate_index_path(target: &TargetConfig) -> Result<&str> {
    target
        .index_file
        .as_deref()
        .filter(|path| !path.trim().is_empty())
        .ok_or_else(|| {
            EucliReleaseError::Config(
                "target requires `index_file` for aggregate-array mode".to_string(),
            )
        })
}

fn per_item_index_path(target: &TargetConfig, id: &str, version: &str) -> Result<String> {
    let template = target
        .index_file_template
        .as_deref()
        .filter(|template| !template.trim().is_empty())
        .ok_or_else(|| {
            EucliReleaseError::Config(
                "target requires `index_file_template` for per-item-file mode".to_string(),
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
    use std::path::{Path, PathBuf};

    use serde_json::{json, Value};
    use tempfile::tempdir;

    use super::*;
    use crate::gh::{GhRelease, GhReleaseAsset};

    const RELEASE_ID: u64 = 501;

    #[derive(Default)]
    struct MockState {
        repo_files: BTreeMap<String, RemoteFile>,
        conflict_replacements: BTreeMap<String, RemoteFile>,
        conflicts_remaining: usize,
        fail_writes: bool,
        fail_cleanup: bool,
        release: Option<GhRelease>,
        assets: Vec<GhReleaseAsset>,
        next_asset_id: u64,
        writes: usize,
        calls: Vec<String>,
        written_documents: Vec<(String, Value)>,
        put_shas: Vec<Option<String>>,
    }

    /// In-memory [`GhRunner`] covering releases, assets and repository files.
    struct MockGhRunner {
        state: RefCell<MockState>,
    }

    impl MockGhRunner {
        fn new() -> Self {
            Self {
                state: RefCell::new(MockState {
                    next_asset_id: 1000,
                    ..MockState::default()
                }),
            }
        }

        fn seed_file(&self, owner: &str, repo: &str, path: &str, value: &Value, sha: &str) {
            self.state
                .borrow_mut()
                .repo_files
                .insert(file_key(owner, repo, path), remote_file(value, sha));
        }

        fn conflict_next_write(&self, owner: &str, repo: &str, path: &str, replacement: &Value) {
            let mut state = self.state.borrow_mut();
            state.conflicts_remaining += 1;
            state.conflict_replacements.insert(
                file_key(owner, repo, path),
                remote_file(replacement, "sha-conflict"),
            );
        }

        fn fail_writes(&self) {
            self.state.borrow_mut().fail_writes = true;
        }

        fn fail_cleanup(&self) {
            self.state.borrow_mut().fail_cleanup = true;
        }

        fn calls(&self) -> Vec<String> {
            self.state.borrow().calls.clone()
        }

        fn call_count(&self, prefix: &str) -> usize {
            self.state
                .borrow()
                .calls
                .iter()
                .filter(|call| call.starts_with(prefix))
                .count()
        }

        fn put_shas(&self) -> Vec<Option<String>> {
            self.state.borrow().put_shas.clone()
        }

        fn written_documents(&self) -> Vec<(String, Value)> {
            self.state.borrow().written_documents.clone()
        }

        fn stored_file(&self, owner: &str, repo: &str, path: &str) -> Option<RemoteFile> {
            self.state
                .borrow()
                .repo_files
                .get(&file_key(owner, repo, path))
                .cloned()
        }
    }

    impl GhRunner for MockGhRunner {
        fn check_auth(&self) -> Result<()> {
            self.state.borrow_mut().calls.push("check_auth".to_string());
            Ok(())
        }

        fn get_release_by_tag(
            &self,
            _owner: &str,
            _repo: &str,
            tag: &str,
        ) -> Result<Option<GhRelease>> {
            let mut state = self.state.borrow_mut();
            state.calls.push(format!("get_release:{tag}"));
            Ok(state.release.clone())
        }

        fn create_release(
            &self,
            owner: &str,
            repo: &str,
            tag: &str,
            _name: &str,
            _body: &str,
        ) -> Result<GhRelease> {
            let mut state = self.state.borrow_mut();
            state
                .calls
                .push(format!("create_release:{owner}/{repo}:{tag}"));
            let release = GhRelease {
                id: RELEASE_ID,
                tag_name: tag.to_string(),
                html_url: format!("https://github.com/{owner}/{repo}/releases/tag/{tag}"),
                upload_url: format!(
                    "https://uploads.github.com/repos/{owner}/{repo}/releases/{RELEASE_ID}/assets{{?name,label}}"
                ),
            };
            state.release = Some(release.clone());
            state.assets.clear();
            Ok(release)
        }

        fn list_release_assets(
            &self,
            _owner: &str,
            _repo: &str,
            release_id: u64,
        ) -> Result<Vec<GhReleaseAsset>> {
            let mut state = self.state.borrow_mut();
            state
                .calls
                .push(format!("list_release_assets:{release_id}"));
            Ok(state.assets.clone())
        }

        fn upload_release_asset(
            &self,
            owner: &str,
            repo: &str,
            tag: &str,
            asset_path: &Path,
            clobber: bool,
        ) -> Result<()> {
            let file_name = asset_path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default()
                .to_string();
            let mut state = self.state.borrow_mut();
            state.calls.push(format!(
                "upload:{owner}/{repo}:{tag}:{file_name}:clobber={clobber}"
            ));
            if clobber {
                state.assets.retain(|asset| asset.name != file_name);
            }
            let id = state.next_asset_id;
            state.next_asset_id += 1;
            state.assets.push(GhReleaseAsset {
                id,
                name: file_name.clone(),
                browser_download_url: format!(
                    "https://github.com/{owner}/{repo}/releases/download/{tag}/{file_name}"
                ),
            });
            Ok(())
        }

        fn delete_release(&self, _owner: &str, _repo: &str, release_id: u64) -> Result<()> {
            let mut state = self.state.borrow_mut();
            state.calls.push(format!("delete_release:{release_id}"));
            if state.fail_cleanup {
                return Err(EucliReleaseError::Gh(
                    "simulated cleanup failure".to_string(),
                ));
            }
            if state
                .release
                .as_ref()
                .is_some_and(|release| release.id == release_id)
            {
                state.release = None;
                state.assets.clear();
            }
            Ok(())
        }

        fn delete_tag(&self, _owner: &str, _repo: &str, tag: &str) -> Result<()> {
            let mut state = self.state.borrow_mut();
            state.calls.push(format!("delete_tag:{tag}"));
            if state.fail_cleanup {
                return Err(EucliReleaseError::Gh(
                    "simulated cleanup failure".to_string(),
                ));
            }
            Ok(())
        }

        fn delete_release_asset(&self, _owner: &str, _repo: &str, asset_id: u64) -> Result<()> {
            let mut state = self.state.borrow_mut();
            state.calls.push(format!("delete_asset:{asset_id}"));
            if state.fail_cleanup {
                return Err(EucliReleaseError::Gh(
                    "simulated cleanup failure".to_string(),
                ));
            }
            state.assets.retain(|asset| asset.id != asset_id);
            Ok(())
        }

        fn get_repo_file(
            &self,
            owner: &str,
            repo: &str,
            path: &str,
            _branch: &str,
        ) -> Result<Option<RemoteFile>> {
            let key = file_key(owner, repo, path);
            let mut state = self.state.borrow_mut();
            state.calls.push(format!("get_file:{key}"));
            Ok(state.repo_files.get(&key).cloned())
        }

        #[allow(clippy::too_many_arguments)]
        fn put_repo_file(
            &self,
            owner: &str,
            repo: &str,
            path: &str,
            _branch: &str,
            message: &str,
            content: &str,
            sha: Option<&str>,
        ) -> Result<String> {
            let key = file_key(owner, repo, path);
            let mut state = self.state.borrow_mut();
            state.calls.push(format!("put_file:{key}:{message}"));
            state.put_shas.push(sha.map(str::to_string));
            if state.fail_writes {
                return Err(EucliReleaseError::Gh(
                    "simulated index write failure".to_string(),
                ));
            }
            if state.conflicts_remaining > 0 {
                state.conflicts_remaining -= 1;
                if let Some(replacement) = state.conflict_replacements.remove(&key) {
                    state.repo_files.insert(key.clone(), replacement);
                }
                return Err(EucliReleaseError::Conflict(
                    "simulated 409 conflict".to_string(),
                ));
            }
            let document: Value = serde_json::from_str(content).map_err(|error| {
                EucliReleaseError::Gh(format!("mock received invalid JSON: {error}"))
            })?;
            state.writes += 1;
            let write_sha = format!("sha-write-{}", state.writes);
            state.repo_files.insert(
                key.clone(),
                RemoteFile {
                    content: content.to_string(),
                    sha: write_sha.clone(),
                },
            );
            state.written_documents.push((key, document));
            Ok(format!(
                "https://github.com/{owner}/{repo}/commit/{write_sha}"
            ))
        }

        #[allow(clippy::too_many_arguments)]
        fn delete_repo_file(
            &self,
            owner: &str,
            repo: &str,
            path: &str,
            _branch: &str,
            message: &str,
            sha: &str,
        ) -> Result<String> {
            let key = file_key(owner, repo, path);
            let mut state = self.state.borrow_mut();
            state
                .calls
                .push(format!("delete_file:{key}:{message}:sha={sha}"));
            if state.conflicts_remaining > 0 {
                state.conflicts_remaining -= 1;
                if let Some(replacement) = state.conflict_replacements.remove(&key) {
                    state.repo_files.insert(key.clone(), replacement);
                }
                return Err(EucliReleaseError::Conflict(
                    "simulated 409 conflict".to_string(),
                ));
            }
            if state.repo_files.remove(&key).is_none() {
                return Err(EucliReleaseError::Gh(format!(
                    "repository file `{key}` not found"
                )));
            }
            state.writes += 1;
            Ok(format!(
                "https://github.com/{owner}/{repo}/commit/sha-delete-{}",
                state.writes
            ))
        }
    }

    fn file_key(owner: &str, repo: &str, path: &str) -> String {
        format!("{owner}/{repo}/{path}")
    }

    fn remote_file(value: &Value, sha: &str) -> RemoteFile {
        RemoteFile {
            content: serde_json::to_string_pretty(value).expect("serialize mock file"),
            sha: sha.to_string(),
        }
    }

    fn write_artifact(dir: &Path, name: &str, contents: &[u8]) -> PathBuf {
        let path = dir.join(name);
        fs::write(&path, contents).expect("write artifact");
        path
    }

    fn aggregate_target() -> TargetConfig {
        TargetConfig {
            release_owner: "acme".to_string(),
            release_repo: "apps-download".to_string(),
            index_mode: IndexMode::AggregateArray,
            index_file: Some("catalog.json".to_string()),
            array_field: "apps".to_string(),
            id_field: "id".to_string(),
            version_field: Some("version".to_string()),
            sort_by: Some("name".to_string()),
            timestamp_field: Some("generatedAt".to_string()),
            require_existing_index: true,
            ..TargetConfig::default()
        }
    }

    fn per_item_target() -> TargetConfig {
        TargetConfig {
            release_owner: "acme".to_string(),
            release_repo: "my-tools-releases".to_string(),
            index_owner: Some("acme".to_string()),
            index_repo: Some("eucli-index".to_string()),
            index_mode: IndexMode::PerItemFile,
            index_file_template: Some("manifests/{id}.json".to_string()),
            tag_template: "{id}-v{version}".to_string(),
            ..TargetConfig::default()
        }
    }

    fn aggregate_catalog(apps: Value) -> Value {
        json!({
            "catalogVersion": 3,
            "host": {"name": "acme", "plugins": [{"id": "host-plugin"}]},
            "plugins": ["legacy-plugin"],
            "generatedAt": "2000-01-01T00:00:00Z",
            "apps": apps,
        })
    }

    fn staged_entry_template() -> Value {
        json!({
            "id": "{{id}}",
            "name": "Fast Window",
            "version": "{{version}}",
            "updatedAt": "{{generatedAt}}",
            "platforms": {
                "windows": {
                    "downloadUrl": "{{downloadUrl}}",
                    "sha256": "{{sha256}}",
                    "sizeBytes": "{{sizeBytes}}",
                },
            },
        })
    }

    fn base_input(assets: Vec<PathBuf>) -> PublishInput {
        PublishInput {
            id: "fast-window".to_string(),
            version: "1.2.3".to_string(),
            assets,
            entry: None,
            name: Some("Fast Window".to_string()),
            description: Some("Desktop app".to_string()),
            tag_override: None,
            no_index: false,
            force: false,
            dry_run: false,
        }
    }

    fn seed_aggregate_catalog(gh: &MockGhRunner) {
        gh.seed_file(
            "acme",
            "apps-download",
            "catalog.json",
            &aggregate_catalog(json!([
                {"id": "other", "name": "Other", "version": "1.0.0"}
            ])),
            "sha-initial",
        );
    }

    #[test]
    fn publish_aggregate_renders_custom_entry_and_preserves_siblings() {
        let dir = tempdir().unwrap();
        let artifact = write_artifact(dir.path(), "fast-window.exe", b"exe-bytes");
        let gh = MockGhRunner::new();
        seed_aggregate_catalog(&gh);

        let input = PublishInput {
            entry: Some(staged_entry_template()),
            ..base_input(vec![artifact])
        };
        let result = publish(&gh, &aggregate_target(), &input).unwrap();

        assert!(!result.dry_run);
        assert_eq!(result.id, "fast-window");
        assert_eq!(result.version, "1.2.3");
        assert_eq!(result.tag, "vfast-window-1.2.3");
        assert_eq!(result.release_repo, "acme/apps-download");
        assert_eq!(result.index_repo.as_deref(), Some("acme/apps-download"));
        assert_eq!(result.index_path.as_deref(), Some("catalog.json"));
        assert_eq!(
            result.index_url.as_deref(),
            Some("https://raw.githubusercontent.com/acme/apps-download/main/catalog.json")
        );
        assert_eq!(
            result.release_url.as_deref(),
            Some("https://github.com/acme/apps-download/releases/tag/vfast-window-1.2.3")
        );
        assert_eq!(
            result.index_commit_url.as_deref(),
            Some("https://github.com/acme/apps-download/commit/sha-write-1")
        );

        assert_eq!(result.assets.len(), 1);
        assert_eq!(result.assets[0].name, "fast-window.exe");
        assert_eq!(
            result.assets[0].download_url,
            "https://github.com/acme/apps-download/releases/download/vfast-window-1.2.3/fast-window.exe"
        );
        assert_eq!(result.assets[0].size_bytes, 9);
        assert_eq!(
            result.assets[0].sha256,
            common::sha256_file_hex(&dir.path().join("fast-window.exe")).unwrap()
        );

        let entry = result.entry.as_ref().expect("rendered entry");
        assert_eq!(entry["id"], "fast-window");
        assert_eq!(entry["name"], "Fast Window");
        assert_eq!(entry["version"], "1.2.3");
        assert_eq!(
            entry["platforms"]["windows"]["downloadUrl"],
            result.assets[0].download_url
        );
        assert_eq!(
            entry["platforms"]["windows"]["sha256"],
            result.assets[0].sha256
        );
        assert_eq!(
            entry["platforms"]["windows"]["sizeBytes"],
            result.assets[0].size_bytes
        );

        let documents = gh.written_documents();
        assert_eq!(documents.len(), 1);
        let (key, document) = &documents[0];
        assert_eq!(key, "acme/apps-download/catalog.json");
        assert_eq!(document["catalogVersion"], 3);
        assert_eq!(document["host"]["name"], "acme");
        assert_eq!(document["host"]["plugins"], json!([{"id": "host-plugin"}]));
        assert_eq!(document["plugins"], json!(["legacy-plugin"]));
        assert_ne!(document["generatedAt"], "2000-01-01T00:00:00Z");

        let apps = document["apps"].as_array().expect("apps array");
        assert_eq!(apps.len(), 2);
        assert_eq!(apps[0]["id"], "fast-window");
        assert_eq!(
            apps[0]["platforms"]["windows"]["sizeBytes"],
            result.assets[0].size_bytes
        );
        assert_eq!(apps[1]["id"], "other");

        assert_eq!(gh.put_shas(), vec![Some("sha-initial".to_string())]);
        assert_eq!(gh.call_count("upload:acme/apps-download:"), 1);
        assert!(gh.calls().contains(&"check_auth".to_string()));
    }

    #[test]
    fn publish_aggregate_retries_conflicts_with_fresh_remote_state() {
        let dir = tempdir().unwrap();
        let artifact = write_artifact(dir.path(), "fast-window.exe", b"exe-bytes");
        let gh = MockGhRunner::new();
        seed_aggregate_catalog(&gh);
        gh.conflict_next_write(
            "acme",
            "apps-download",
            "catalog.json",
            &aggregate_catalog(json!([
                {"id": "other", "name": "Other", "version": "1.0.0"},
                {"id": "third", "name": "Third", "version": "2.0.0"}
            ])),
        );

        let result = publish(&gh, &aggregate_target(), &base_input(vec![artifact])).unwrap();

        assert_eq!(
            result.index_commit_url.as_deref(),
            Some("https://github.com/acme/apps-download/commit/sha-write-1")
        );
        assert_eq!(
            gh.put_shas(),
            vec![
                Some("sha-initial".to_string()),
                Some("sha-conflict".to_string())
            ]
        );
        assert_eq!(gh.call_count("get_file:acme/apps-download/catalog.json"), 2);

        let documents = gh.written_documents();
        assert_eq!(documents.len(), 1);
        let ids: Vec<&str> = documents[0].1["apps"]
            .as_array()
            .expect("apps array")
            .iter()
            .map(|app| app["id"].as_str().expect("string id"))
            .collect();
        assert_eq!(ids, ["fast-window", "other", "third"]);
    }

    #[test]
    fn publish_aggregate_rolls_back_release_when_index_write_fails() {
        let dir = tempdir().unwrap();
        let artifact = write_artifact(dir.path(), "fast-window.exe", b"exe-bytes");
        let gh = MockGhRunner::new();
        seed_aggregate_catalog(&gh);
        gh.fail_writes();

        let error = publish(&gh, &aggregate_target(), &base_input(vec![artifact])).unwrap_err();

        assert!(
            error.to_string().contains("simulated index write failure"),
            "{error}"
        );
        let calls = gh.calls();
        assert!(
            calls.contains(&format!("delete_release:{RELEASE_ID}")),
            "{calls:?}"
        );
        assert!(
            calls.contains(&"delete_tag:vfast-window-1.2.3".to_string()),
            "{calls:?}"
        );
        assert!(gh.state.borrow().release.is_none());
        assert!(gh.state.borrow().assets.is_empty());
    }

    #[test]
    fn publish_rollback_failure_reports_both_errors() {
        let dir = tempdir().unwrap();
        let artifact = write_artifact(dir.path(), "fast-window.exe", b"exe-bytes");
        let gh = MockGhRunner::new();
        seed_aggregate_catalog(&gh);
        gh.fail_writes();
        gh.fail_cleanup();

        let error = publish(&gh, &aggregate_target(), &base_input(vec![artifact])).unwrap_err();

        let message = error.to_string();
        assert!(
            message.contains("simulated index write failure"),
            "{message}"
        );
        assert!(message.contains("simulated cleanup failure"), "{message}");
    }

    #[test]
    fn publish_per_item_writes_to_split_index_repository() {
        let dir = tempdir().unwrap();
        let artifact = write_artifact(dir.path(), "tool.zip", b"zip-bytes");
        let gh = MockGhRunner::new();

        let input = PublishInput {
            id: "tool".to_string(),
            version: "1.0.0".to_string(),
            ..base_input(vec![artifact])
        };
        let result = publish(&gh, &per_item_target(), &input).unwrap();

        assert_eq!(result.tag, "tool-v1.0.0");
        assert_eq!(result.release_repo, "acme/my-tools-releases");
        assert_eq!(result.index_repo.as_deref(), Some("acme/eucli-index"));
        assert_eq!(result.index_path.as_deref(), Some("manifests/tool.json"));
        assert_eq!(
            result.index_url.as_deref(),
            Some("https://raw.githubusercontent.com/acme/eucli-index/main/manifests/tool.json")
        );
        assert_eq!(
            result.release_url.as_deref(),
            Some("https://github.com/acme/my-tools-releases/releases/tag/tool-v1.0.0")
        );
        assert_eq!(
            result.assets[0].download_url,
            "https://github.com/acme/my-tools-releases/releases/download/tool-v1.0.0/tool.zip"
        );

        let calls = gh.calls();
        assert!(
            calls.contains(
                &"upload:acme/my-tools-releases:tool-v1.0.0:tool.zip:clobber=false".to_string()
            ),
            "{calls:?}"
        );
        assert_eq!(
            gh.call_count("get_file:acme/eucli-index/manifests/tool.json"),
            1
        );
        assert_eq!(gh.put_shas(), vec![None]);

        let documents = gh.written_documents();
        assert_eq!(documents.len(), 1);
        assert_eq!(documents[0].0, "acme/eucli-index/manifests/tool.json");
        let document = &documents[0].1;
        assert_eq!(document["id"], "tool");
        assert_eq!(document["name"], "Fast Window");
        assert_eq!(document["version"], "1.0.0");
        assert_eq!(document["tag"], "tool-v1.0.0");
        assert_eq!(document["assets"][0]["name"], "tool.zip");
        assert_eq!(
            document["assets"][0]["downloadUrl"],
            result.assets[0].download_url
        );

        let stored = gh
            .stored_file("acme", "eucli-index", "manifests/tool.json")
            .expect("index file written");
        assert!(stored.content.ends_with("}\n"), "{}", stored.content);
        assert_eq!(stored.sha, "sha-write-1");
    }

    #[test]
    fn unpublish_per_item_previews_then_deletes_index_file() {
        let gh = MockGhRunner::new();
        let entry = json!({"id": "app", "version": "1.2.3", "name": "App"});
        gh.seed_file(
            "acme",
            "eucli-index",
            "manifests/app.json",
            &entry,
            "sha-index",
        );

        let preview = unpublish(&gh, &per_item_target(), "app", true).unwrap();
        assert!(preview.dry_run);
        assert_eq!(preview.id, "app");
        assert_eq!(preview.version.as_deref(), Some("1.2.3"));
        assert_eq!(preview.index_repo, "acme/eucli-index");
        assert_eq!(preview.index_path, "manifests/app.json");
        assert_eq!(
            preview.index_url,
            "https://raw.githubusercontent.com/acme/eucli-index/main/manifests/app.json"
        );
        assert_eq!(preview.index_commit_url, None);
        assert_eq!(preview.entry, entry);
        assert_eq!(gh.call_count("delete_file:"), 0);
        assert!(gh
            .stored_file("acme", "eucli-index", "manifests/app.json")
            .is_some());

        let result = unpublish(&gh, &per_item_target(), "app", false).unwrap();
        assert!(!result.dry_run);
        assert_eq!(
            result.index_commit_url.as_deref(),
            Some("https://github.com/acme/eucli-index/commit/sha-delete-1")
        );
        let deletes: Vec<String> = gh
            .calls()
            .into_iter()
            .filter(|call| call.starts_with("delete_file:"))
            .collect();
        assert_eq!(
            deletes,
            vec![
                "delete_file:acme/eucli-index/manifests/app.json:Remove manifests/app.json (app):sha=sha-index"
                    .to_string()
            ]
        );
        assert!(gh
            .stored_file("acme", "eucli-index", "manifests/app.json")
            .is_none());
    }

    #[test]
    fn publish_no_index_uploads_multiple_assets_only() {
        let dir = tempdir().unwrap();
        let first = write_artifact(dir.path(), "tool.exe", b"exe");
        let second = write_artifact(dir.path(), "tool.zip", b"zip-bytes");
        let gh = MockGhRunner::new();
        seed_aggregate_catalog(&gh);

        let input = PublishInput {
            no_index: true,
            entry: None,
            ..base_input(vec![first, second])
        };
        let result = publish(&gh, &aggregate_target(), &input).unwrap();

        assert_eq!(result.assets.len(), 2);
        assert_eq!(
            result.assets[1].download_url,
            "https://github.com/acme/apps-download/releases/download/vfast-window-1.2.3/tool.zip"
        );
        assert!(result.release_url.is_some());
        assert_eq!(result.index_repo, None);
        assert_eq!(result.index_path, None);
        assert_eq!(result.index_url, None);
        assert_eq!(result.index_commit_url, None);
        assert_eq!(result.entry, None);
        assert_eq!(gh.call_count("upload:acme/apps-download:"), 2);
        assert_eq!(gh.call_count("get_file:"), 0);
        assert_eq!(gh.call_count("put_file:"), 0);
    }

    #[test]
    fn publish_dry_run_previews_without_mutating_github() {
        let dir = tempdir().unwrap();
        let artifact = write_artifact(dir.path(), "fast-window.exe", b"exe-bytes");
        let gh = MockGhRunner::new();
        seed_aggregate_catalog(&gh);

        let input = PublishInput {
            dry_run: true,
            ..base_input(vec![artifact])
        };
        let result = publish(&gh, &aggregate_target(), &input).unwrap();

        assert!(result.dry_run);
        assert_eq!(result.release_url, None);
        assert_eq!(result.index_commit_url, None);
        assert_eq!(
            result.index_url.as_deref(),
            Some("https://raw.githubusercontent.com/acme/apps-download/main/catalog.json")
        );
        assert!(result.entry.is_some());
        assert_eq!(gh.call_count("get_file:acme/apps-download/catalog.json"), 1);
        assert_eq!(gh.call_count("upload:"), 0);
        assert_eq!(gh.call_count("create_release:"), 0);
        assert_eq!(gh.call_count("put_file:"), 0);
    }

    #[test]
    fn publish_rejects_invalid_inputs_before_touching_github() {
        let dir = tempdir().unwrap();
        let artifact = write_artifact(dir.path(), "tool.zip", b"zip");
        let gh = MockGhRunner::new();
        let target = per_item_target();

        let empty = publish(&gh, &target, &base_input(Vec::new())).unwrap_err();
        assert!(matches!(empty, EucliReleaseError::Validation(_)));
        assert!(empty.to_string().contains("at least one"), "{empty}");

        let other = tempdir().unwrap();
        let duplicate = write_artifact(other.path(), "tool.zip", b"other");
        let duplicated =
            publish(&gh, &target, &base_input(vec![artifact.clone(), duplicate])).unwrap_err();
        assert!(matches!(duplicated, EucliReleaseError::Validation(_)));
        assert!(duplicated.to_string().contains("duplicate"), "{duplicated}");

        let unsafe_id = PublishInput {
            id: "../escape".to_string(),
            ..base_input(vec![artifact.clone()])
        };
        assert!(matches!(
            publish(&gh, &target, &unsafe_id),
            Err(EucliReleaseError::Validation(_))
        ));

        let bad_version = PublishInput {
            id: "tool".to_string(),
            version: "1.0".to_string(),
            ..base_input(vec![artifact])
        };
        let error = publish(&gh, &target, &bad_version).unwrap_err();
        assert!(matches!(error, EucliReleaseError::Validation(_)));
        assert!(
            error.to_string().contains("version must be x.y.z"),
            "{error}"
        );

        assert!(gh.calls().is_empty());
    }

    #[test]
    fn publish_preflight_rejects_semver_regressions_before_upload() {
        let dir = tempdir().unwrap();
        let artifact = write_artifact(dir.path(), "fast-window.exe", b"exe-bytes");
        let gh = MockGhRunner::new();
        gh.seed_file(
            "acme",
            "apps-download",
            "catalog.json",
            &aggregate_catalog(json!([
                {"id": "fast-window", "name": "Fast Window", "version": "2.0.0"}
            ])),
            "sha-initial",
        );

        let error = publish(
            &gh,
            &aggregate_target(),
            &PublishInput {
                version: "1.9.9".to_string(),
                ..base_input(vec![artifact])
            },
        )
        .unwrap_err();
        assert!(matches!(error, EucliReleaseError::Index(_)));
        assert!(error.to_string().contains("downgrade"), "{error}");
        assert_eq!(gh.call_count("upload:"), 0);
        assert_eq!(gh.call_count("create_release:"), 0);
        assert_eq!(gh.call_count("put_file:"), 0);
    }

    #[test]
    fn unpublish_aggregate_removes_entry_and_previews_dry_run() {
        let gh = MockGhRunner::new();
        let catalog = aggregate_catalog(json!([
            {"id": "app", "name": "App", "version": "1.0.0"},
            {"id": "keep", "name": "Keep", "version": "2.0.0"}
        ]));
        gh.seed_file(
            "acme",
            "apps-download",
            "catalog.json",
            &catalog,
            "sha-initial",
        );

        let preview = unpublish(&gh, &aggregate_target(), "app", true).unwrap();
        assert!(preview.dry_run);
        assert_eq!(preview.version.as_deref(), Some("1.0.0"));
        assert_eq!(preview.entry["name"], "App");
        assert_eq!(preview.index_commit_url, None);
        assert_eq!(gh.call_count("put_file:"), 0);

        let result = unpublish(&gh, &aggregate_target(), "app", false).unwrap();
        assert!(!result.dry_run);
        assert_eq!(
            result.index_commit_url.as_deref(),
            Some("https://github.com/acme/apps-download/commit/sha-write-1")
        );
        let documents = gh.written_documents();
        assert_eq!(documents.len(), 1);
        let ids: Vec<&str> = documents[0].1["apps"]
            .as_array()
            .expect("apps array")
            .iter()
            .map(|app| app["id"].as_str().expect("string id"))
            .collect();
        assert_eq!(ids, ["keep"]);
        assert_eq!(documents[0].1["catalogVersion"], 3);
        assert!(gh.calls().contains(
            &"put_file:acme/apps-download/catalog.json:Remove catalog.json (app)".to_string()
        ));
    }

    #[test]
    fn unpublish_rejects_targets_without_index_and_missing_entries() {
        let gh = MockGhRunner::new();
        let release_only = TargetConfig {
            release_owner: "acme".to_string(),
            release_repo: "apps".to_string(),
            ..TargetConfig::default()
        };
        assert!(matches!(
            unpublish(&gh, &release_only, "app", false),
            Err(EucliReleaseError::Validation(_))
        ));

        seed_aggregate_catalog(&gh);
        let error = unpublish(&gh, &aggregate_target(), "ghost", false).unwrap_err();
        assert!(matches!(error, EucliReleaseError::Index(_)));
        assert!(error.to_string().contains("does not exist"), "{error}");

        let missing = MockGhRunner::new();
        let error = unpublish(&missing, &per_item_target(), "app", false).unwrap_err();
        assert!(matches!(error, EucliReleaseError::Index(_)));
    }

    #[test]
    fn inspect_index_reads_aggregate_and_per_item_documents() {
        let gh = MockGhRunner::new();
        seed_aggregate_catalog(&gh);

        let root = inspect_index(&gh, &aggregate_target(), None).unwrap();
        assert_eq!(root["catalogVersion"], 3);

        let item = inspect_index(&gh, &aggregate_target(), Some("other")).unwrap();
        assert_eq!(item["id"], "other");
        assert_eq!(item["version"], "1.0.0");

        assert!(matches!(
            inspect_index(&gh, &aggregate_target(), Some("missing")),
            Err(EucliReleaseError::Index(_))
        ));

        gh.seed_file(
            "acme",
            "eucli-index",
            "manifests/app.json",
            &json!({"id": "app", "version": "1.2.3"}),
            "sha-index",
        );
        let item = inspect_index(&gh, &per_item_target(), Some("app")).unwrap();
        assert_eq!(item["version"], "1.2.3");

        assert!(matches!(
            inspect_index(&gh, &per_item_target(), None),
            Err(EucliReleaseError::Validation(_))
        ));
        assert!(matches!(
            inspect_index(&gh, &per_item_target(), Some("ghost")),
            Err(EucliReleaseError::Index(_))
        ));

        let release_only = TargetConfig {
            release_owner: "acme".to_string(),
            release_repo: "apps".to_string(),
            ..TargetConfig::default()
        };
        assert!(matches!(
            inspect_index(&gh, &release_only, None),
            Err(EucliReleaseError::Validation(_))
        ));
    }
}

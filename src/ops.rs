//! High-level publish and unpublish flows with atomic rollback and 409 retry.
//!
//! Every remote mutation is preceded by offline verification and version-policy
//! checks so broken packages and downgraded versions never reach GitHub. When a
//! catalog update fails permanently, the release/asset uploaded by the same
//! operation is rolled back so the remote repository never keeps a half publish.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Serialize;
use serde_json::{json, Value};

use crate::catalog::{self, GenericAsset, GenericCatalogItem, RemovedEntry};
use crate::common::{self, ArtifactFacts, CatalogIcon};
use crate::config::{CatalogFormat, TargetConfig};
use crate::error::{EucliReleaseError, Result};
use crate::gh::{self, EnsureAssetInput, GhRunner, RemoteFile, UploadedRelease};
use crate::manifest::{self, ManifestFacts};
use crate::verify;

/// Environment variable overriding the executable used to resolve app directories.
pub const EUCLI_RUN_BIN_ENV: &str = "EUCLI_RUN_BIN";

/// Executable that maps a registered app id to its directory.
const EUCLI_RUN_BIN: &str = "eucli-run";

/// Maximum catalog write attempts before a publish is rolled back.
const CATALOG_WRITE_MAX_ATTEMPTS: usize = 3;

/// Platform label used for generic assets when none is requested.
const DEFAULT_GENERIC_PLATFORM: &str = "windows";

/// Outcome of a publish (or the preview of a dry run).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PublishResult {
    pub id: String,
    pub version: String,
    pub tag: String,
    pub file_name: String,
    pub size_bytes: u64,
    pub sha256: String,
    pub release_url: String,
    pub asset_url: String,
    pub catalog_url: String,
    pub catalog_commit_url: Option<String>,
    pub dry_run: bool,
}

/// Input describing a generic (`generic-v1`) publish.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GenericPublishInput {
    pub id: String,
    pub version: String,
    pub file: PathBuf,
    pub name: Option<String>,
    pub description: Option<String>,
    pub platform: Option<String>,
    pub force: bool,
    pub dry_run: bool,
}

/// Outcome of an unpublish (or the preview of a dry run).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnpublishResult {
    pub id: String,
    pub removed: RemovedEntry,
    pub dry_run: bool,
    pub catalog_url: String,
    pub catalog_commit_url: Option<String>,
}

/// Resolves an app directory through `eucli-run path <app_id>`.
///
/// `EUCLI_RUN_BIN` overrides the executable, which keeps tests and alternative
/// installations independent of `PATH`. The executable is resolved to a real
/// file first so Windows `.cmd`/`.bat` shims work.
pub fn resolve_app_dir_via_eucli_run(app_id: &str) -> Result<PathBuf> {
    let app_id = require_safe_id(app_id, "app id")?;
    let executable = eucli_run_executable();
    let context = format!(
        "run `{executable} path {app_id}` (set {EUCLI_RUN_BIN_ENV} to override the executable)"
    );
    let resolved =
        common::resolve_executable_in_path(&executable).ok_or_else(|| EucliReleaseError::Io {
            context: context.clone(),
            source: std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("`{executable}` does not resolve to an executable file"),
            ),
        })?;

    let output = Command::new(&resolved)
        .args(["path", app_id])
        .output()
        .map_err(|source| EucliReleaseError::Io { context, source })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(EucliReleaseError::Validation(format!(
            "`{executable} path {app_id}` failed ({}): {}",
            output.status,
            stderr.trim()
        )));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let reported = stdout.trim();
    if reported.is_empty() {
        return Err(EucliReleaseError::Validation(format!(
            "`{executable} path {app_id}` printed no app directory"
        )));
    }
    let app_dir = PathBuf::from(reported);
    if !app_dir.is_dir() {
        return Err(EucliReleaseError::Validation(format!(
            "`{executable} path {app_id}` returned a path that is not an existing directory: {}",
            app_dir.display()
        )));
    }
    Ok(app_dir)
}

/// Publishes a FastWindow store package to a `fast-window-v2` target.
pub fn publish_fast_window_app<R: GhRunner>(
    gh: &R,
    target: &TargetConfig,
    app_dir: &Path,
    zip_path: Option<&Path>,
    force: bool,
    dry_run: bool,
) -> Result<PublishResult> {
    ensure_catalog_format(target, CatalogFormat::FastWindowV2, "fast-window-v2")?;

    let protocol_dir = manifest::locate_protocol_dir(app_dir)?;
    let app = manifest::load_manifest_facts(&protocol_dir)?;
    let version = common::read_version(app_dir, &app.version_source)?;
    let icon = common::build_catalog_icon(app_dir, &app.icon)?;
    let zip = match zip_path {
        Some(path) => path.to_path_buf(),
        None => verify::latest_artifact_in_dist(&protocol_dir)?,
    };
    // Broken packages must never touch GitHub.
    verify::verify_store_package(app_dir, Some(&zip), None)?;
    let artifact = common::artifact_facts(&zip)?;

    gh.check_auth()?;
    let snapshot = load_catalog_for_publish(gh, target)?;
    catalog::assert_fw_publish_version_policy(&snapshot.catalog, &app.id, &version)?;

    let tag = common::render_tag(&target.tag_template, &app.id, &version);
    let facts = PublishFacts::new(&app.id, &version, tag, artifact, target);
    if dry_run {
        return Ok(facts.dry_run_result());
    }

    let entry = fw_catalog_entry(&app, &version, &icon, &facts);
    let message = catalog_update_message(target, &app.id);
    commit_release_and_catalog(gh, target, &facts, snapshot, force, &message, |catalog| {
        catalog::assert_fw_publish_version_policy(catalog, &facts.id, &facts.version)?;
        let next = catalog::upsert_fw_app(catalog, entry.clone(), &common::now_rfc3339_utc())?;
        Ok(CatalogWrite {
            catalog: next,
            outcome: (),
        })
    })
}

/// Publishes one artifact to a `generic-v1` target.
pub fn publish_generic_item<R: GhRunner>(
    gh: &R,
    target: &TargetConfig,
    input: &GenericPublishInput,
) -> Result<PublishResult> {
    ensure_catalog_format(target, CatalogFormat::GenericV1, "generic-v1")?;

    let id = require_safe_id(&input.id, "item id")?;
    let version = common::parse_semver_strict(&input.version).ok_or_else(|| {
        EucliReleaseError::Validation(format!("version must be x.y.z: {}", input.version.trim()))
    })?;
    let artifact = common::artifact_facts(&input.file)?;

    gh.check_auth()?;
    let snapshot = load_catalog_for_publish(gh, target)?;
    catalog::assert_generic_publish_version_policy(&snapshot.catalog, id, &version)?;

    let tag = common::render_tag(&target.tag_template, id, &version);
    let facts = PublishFacts::new(id, &version, tag, artifact, target);
    if input.dry_run {
        return Ok(facts.dry_run_result());
    }

    let item = generic_catalog_item(input, &facts);
    let message = catalog_update_message(target, id);
    commit_release_and_catalog(
        gh,
        target,
        &facts,
        snapshot,
        input.force,
        &message,
        |catalog| {
            catalog::assert_generic_publish_version_policy(catalog, &facts.id, &facts.version)?;
            let next = catalog::upsert_generic_item(catalog, &item, &common::now_rfc3339_utc())?;
            Ok(CatalogWrite {
                catalog: next,
                outcome: (),
            })
        },
    )
}

/// Removes one entry from the target catalog.
pub fn unpublish_entry<R: GhRunner>(
    gh: &R,
    target: &TargetConfig,
    id: &str,
    dry_run: bool,
) -> Result<UnpublishResult> {
    let id = require_safe_id(id, "entry id")?;
    gh.check_auth()?;
    let snapshot = load_existing_catalog(gh, target)?;
    let catalog_url = catalog_raw_url(target);

    if dry_run {
        let (_, removed) = remove_entry(target.catalog_format, &snapshot.catalog, id)?;
        return Ok(UnpublishResult {
            id: id.to_string(),
            removed,
            dry_run: true,
            catalog_url,
            catalog_commit_url: None,
        });
    }

    let message = format!("Remove {} entry ({})", target.catalog_file, id);
    let (removed, commit_url) =
        write_catalog_with_retry(gh, target, snapshot, &message, |catalog| {
            let (next_catalog, removed) = remove_entry(target.catalog_format, catalog, id)?;
            Ok(CatalogWrite {
                catalog: next_catalog,
                outcome: removed,
            })
        })?;

    Ok(UnpublishResult {
        id: id.to_string(),
        removed,
        dry_run: false,
        catalog_url,
        catalog_commit_url: Some(commit_url),
    })
}

/// Facts shared by both publish flows, derived from the artifact and target.
struct PublishFacts {
    id: String,
    version: String,
    tag: String,
    artifact: ArtifactFacts,
    download_url: String,
    catalog_url: String,
}

impl PublishFacts {
    fn new(
        id: &str,
        version: &str,
        tag: String,
        artifact: ArtifactFacts,
        target: &TargetConfig,
    ) -> Self {
        let download_url = format!(
            "https://github.com/{}/{}/releases/download/{}/{}",
            target.owner, target.repo, tag, artifact.file_name
        );
        Self {
            id: id.to_string(),
            version: version.to_string(),
            tag,
            artifact,
            download_url,
            catalog_url: catalog_raw_url(target),
        }
    }

    fn dry_run_result(&self) -> PublishResult {
        PublishResult {
            id: self.id.clone(),
            version: self.version.clone(),
            tag: self.tag.clone(),
            file_name: self.artifact.file_name.clone(),
            size_bytes: self.artifact.size_bytes,
            sha256: self.artifact.sha256.clone(),
            release_url: String::new(),
            asset_url: String::new(),
            catalog_url: self.catalog_url.clone(),
            catalog_commit_url: None,
            dry_run: true,
        }
    }

    fn completed_result(
        &self,
        uploaded: &UploadedRelease,
        catalog_commit_url: String,
    ) -> PublishResult {
        PublishResult {
            id: self.id.clone(),
            version: self.version.clone(),
            tag: self.tag.clone(),
            file_name: self.artifact.file_name.clone(),
            size_bytes: self.artifact.size_bytes,
            sha256: self.artifact.sha256.clone(),
            release_url: uploaded.release_url.clone(),
            asset_url: uploaded.asset_url.clone(),
            catalog_url: self.catalog_url.clone(),
            catalog_commit_url: Some(catalog_commit_url),
            dry_run: false,
        }
    }
}

/// A remote catalog document plus the blob `sha` needed for an optimistic write.
#[derive(Debug, Clone)]
struct CatalogSnapshot {
    catalog: Value,
    sha: Option<String>,
}

/// Uploads the release asset and writes the catalog, rolling the upload back on
/// any catalog failure.
fn commit_release_and_catalog<R, F>(
    gh: &R,
    target: &TargetConfig,
    facts: &PublishFacts,
    snapshot: CatalogSnapshot,
    force: bool,
    message: &str,
    build_catalog: F,
) -> Result<PublishResult>
where
    R: GhRunner,
    F: FnMut(&Value) -> Result<CatalogWrite<()>>,
{
    let uploaded = upload_release_asset(gh, target, facts, force)?;
    let (_, catalog_commit_url) =
        match write_catalog_with_retry(gh, target, snapshot, message, build_catalog) {
            Ok(written) => written,
            Err(catalog_error) => {
                return Err(rollback_uploaded_release(
                    gh,
                    target,
                    &uploaded,
                    catalog_error,
                ));
            }
        };
    Ok(facts.completed_result(&uploaded, catalog_commit_url))
}

fn upload_release_asset<R: GhRunner>(
    gh: &R,
    target: &TargetConfig,
    facts: &PublishFacts,
    force: bool,
) -> Result<UploadedRelease> {
    gh::ensure_release_asset(
        gh,
        &target.owner,
        &target.repo,
        &EnsureAssetInput {
            tag: facts.tag.clone(),
            name: facts.tag.clone(),
            body: format!("Automated release for {} {}", facts.id, facts.version),
            asset_name: facts.artifact.file_name.clone(),
            asset_path: facts.artifact.path.clone(),
            force,
        },
    )
}

/// Rolls the uploaded release/asset back and reports both failures when the
/// rollback itself cannot complete.
fn rollback_uploaded_release<R: GhRunner>(
    gh: &R,
    target: &TargetConfig,
    uploaded: &UploadedRelease,
    catalog_error: EucliReleaseError,
) -> EucliReleaseError {
    match gh::cleanup_uploaded_release(gh, &target.owner, &target.repo, uploaded) {
        Ok(()) => catalog_error,
        Err(cleanup_error) => EucliReleaseError::Gh(format!(
            "catalog update failed: {catalog_error}; rollback of the uploaded release also failed: {cleanup_error}"
        )),
    }
}

/// A catalog document rebuilt by a caller-supplied builder, plus the domain
/// value that caller wants back once the write succeeds.
struct CatalogWrite<T> {
    catalog: Value,
    outcome: T,
}

/// Writes the catalog, re-fetching the latest remote state and rebuilding the
/// document after each `409 Conflict` (up to three attempts).
///
/// Returns the outcome produced by the successful builder run together with the
/// commit URL, so callers never need to smuggle state out of the closure.
fn write_catalog_with_retry<R, F, T>(
    gh: &R,
    target: &TargetConfig,
    initial: CatalogSnapshot,
    message: &str,
    mut build_catalog: F,
) -> Result<(T, String)>
where
    R: GhRunner,
    F: FnMut(&Value) -> Result<CatalogWrite<T>>,
{
    let mut snapshot = initial;
    let mut attempt = 1;
    loop {
        let CatalogWrite { catalog, outcome } = build_catalog(&snapshot.catalog)?;
        let content = render_catalog(&catalog)?;
        match gh.put_repo_file(
            &target.owner,
            &target.repo,
            &target.catalog_file,
            &target.branch,
            message,
            &content,
            snapshot.sha.as_deref(),
        ) {
            Ok(commit_url) => return Ok((outcome, commit_url)),
            Err(EucliReleaseError::Conflict(_)) if attempt < CATALOG_WRITE_MAX_ATTEMPTS => {
                attempt += 1;
                snapshot = load_existing_catalog(gh, target)?;
            }
            Err(error) => return Err(error),
        }
    }
}

/// Loads the remote catalog, initializing an empty `generic-v1` document when
/// the file does not exist yet.
fn load_catalog_for_publish<R: GhRunner>(gh: &R, target: &TargetConfig) -> Result<CatalogSnapshot> {
    if let Some(snapshot) = fetch_remote_catalog(gh, target)? {
        return Ok(snapshot);
    }
    match target.catalog_format {
        CatalogFormat::GenericV1 => Ok(CatalogSnapshot {
            catalog: catalog::empty_generic_catalog(&common::now_rfc3339_utc()),
            sha: None,
        }),
        CatalogFormat::FastWindowV2 => Err(missing_catalog_error(target)),
    }
}

/// Loads an existing remote catalog; a missing file is an error.
fn load_existing_catalog<R: GhRunner>(gh: &R, target: &TargetConfig) -> Result<CatalogSnapshot> {
    fetch_remote_catalog(gh, target)?.ok_or_else(|| missing_catalog_error(target))
}

fn fetch_remote_catalog<R: GhRunner>(
    gh: &R,
    target: &TargetConfig,
) -> Result<Option<CatalogSnapshot>> {
    let remote = gh.get_repo_file(
        &target.owner,
        &target.repo,
        &target.catalog_file,
        &target.branch,
    )?;
    remote
        .map(|remote| parse_remote_catalog(&remote))
        .transpose()
}

fn parse_remote_catalog(remote: &RemoteFile) -> Result<CatalogSnapshot> {
    let catalog = serde_json::from_str(&remote.content).map_err(|error| {
        EucliReleaseError::Catalog(format!("remote catalog is not valid JSON: {error}"))
    })?;
    Ok(CatalogSnapshot {
        catalog,
        sha: Some(remote.sha.clone()),
    })
}

fn missing_catalog_error(target: &TargetConfig) -> EucliReleaseError {
    EucliReleaseError::Catalog(format!(
        "remote catalog {} is missing in {}/{}@{}",
        target.catalog_file, target.owner, target.repo, target.branch
    ))
}

fn render_catalog(catalog: &Value) -> Result<String> {
    serde_json::to_string_pretty(catalog)
        .map(|text| format!("{text}\n"))
        .map_err(|error| EucliReleaseError::Catalog(format!("serialize catalog: {error}")))
}

fn remove_entry(format: CatalogFormat, catalog: &Value, id: &str) -> Result<(Value, RemovedEntry)> {
    let generated_at = common::now_rfc3339_utc();
    match format {
        CatalogFormat::FastWindowV2 => catalog::remove_fw_app(catalog, id, &generated_at),
        CatalogFormat::GenericV1 => catalog::remove_generic_item(catalog, id, &generated_at),
    }
}

fn fw_catalog_entry(
    app: &ManifestFacts,
    version: &str,
    icon: &CatalogIcon,
    facts: &PublishFacts,
) -> Value {
    json!({
        "type": &app.app_type,
        "id": &app.id,
        "name": &app.name,
        "description": &app.description,
        "version": version,
        "icon": icon,
        "platforms": {
            "windows": {
                "downloadUrl": &facts.download_url,
                "sha256": &facts.artifact.sha256,
                "sizeBytes": facts.artifact.size_bytes,
            }
        },
        "commands": &app.commands,
    })
}

fn generic_catalog_item(input: &GenericPublishInput, facts: &PublishFacts) -> GenericCatalogItem {
    let name = input
        .name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or(&facts.id);
    let description = input.description.as_deref().map(str::trim).unwrap_or("");
    let platform = input
        .platform
        .as_deref()
        .map(str::trim)
        .filter(|platform| !platform.is_empty())
        .unwrap_or(DEFAULT_GENERIC_PLATFORM);

    GenericCatalogItem {
        id: facts.id.clone(),
        name: name.to_string(),
        description: description.to_string(),
        version: facts.version.clone(),
        tag: facts.tag.clone(),
        assets: vec![GenericAsset {
            name: facts.artifact.file_name.clone(),
            platform: platform.to_string(),
            download_url: facts.download_url.clone(),
            sha256: facts.artifact.sha256.clone(),
            size_bytes: facts.artifact.size_bytes,
        }],
    }
}

fn ensure_catalog_format(
    target: &TargetConfig,
    expected: CatalogFormat,
    expected_label: &str,
) -> Result<()> {
    if target.catalog_format == expected {
        return Ok(());
    }
    let actual_label = match target.catalog_format {
        CatalogFormat::FastWindowV2 => "fast-window-v2",
        CatalogFormat::GenericV1 => "generic-v1",
    };
    Err(EucliReleaseError::Validation(format!(
        "target {}/{} is not configured as {expected_label} (found {actual_label})",
        target.owner, target.repo
    )))
}

fn catalog_raw_url(target: &TargetConfig) -> String {
    format!(
        "https://raw.githubusercontent.com/{}/{}/{}/{}",
        target.owner, target.repo, target.branch, target.catalog_file
    )
}

fn catalog_update_message(target: &TargetConfig, id: &str) -> String {
    format!("Update {} ({})", target.catalog_file, id)
}

fn eucli_run_executable() -> String {
    std::env::var(EUCLI_RUN_BIN_ENV)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| EUCLI_RUN_BIN.to_string())
}

fn require_safe_id<'a>(value: &'a str, field: &str) -> Result<&'a str> {
    let trimmed = value.trim();
    if !common::is_safe_id(trimmed) {
        let shown = if trimmed.is_empty() {
            "(empty)"
        } else {
            trimmed
        };
        return Err(EucliReleaseError::Validation(format!(
            "{field} must match [A-Za-z0-9_-]+: {shown}"
        )));
    }
    Ok(trimmed)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::fs;
    use std::sync::Mutex;

    use serde_json::json;
    use tempfile::{tempdir, TempDir};

    use super::*;
    use crate::gh::{GhRelease, GhReleaseAsset};
    use crate::packager::{self, PackageForm};

    const RELEASE_ID: u64 = 77;

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    #[derive(Default)]
    struct MockState {
        catalog: Option<RemoteFile>,
        conflicts_remaining: usize,
        conflict_catalog: Option<RemoteFile>,
        fail_catalog_writes: bool,
        fail_cleanup: bool,
        release: Option<GhRelease>,
        assets: Vec<GhReleaseAsset>,
        next_asset_id: u64,
        writes: usize,
        calls: Vec<String>,
        put_shas: Vec<Option<String>>,
        written_catalogs: Vec<Value>,
    }

    /// In-memory [`GhRunner`] covering releases, assets and catalog contents.
    struct MockGhRunner {
        state: RefCell<MockState>,
    }

    impl MockGhRunner {
        fn new(catalog: Option<Value>) -> Self {
            Self {
                state: RefCell::new(MockState {
                    catalog: catalog.map(remote_file),
                    next_asset_id: 1000,
                    ..MockState::default()
                }),
            }
        }

        fn conflicts(&self, count: usize) {
            self.state.borrow_mut().conflicts_remaining = count;
        }

        fn conflict_catalog(&self, catalog: Value) {
            self.state.borrow_mut().conflict_catalog =
                Some(remote_file_with_sha(catalog, "sha-conflict"));
        }

        fn fail_catalog_writes(&self) {
            self.state.borrow_mut().fail_catalog_writes = true;
        }

        fn fail_cleanup(&self) {
            self.state.borrow_mut().fail_cleanup = true;
        }

        fn calls(&self) -> Vec<String> {
            self.state.borrow().calls.clone()
        }

        fn put_shas(&self) -> Vec<Option<String>> {
            self.state.borrow().put_shas.clone()
        }

        fn written_catalogs(&self) -> Vec<Value> {
            self.state.borrow().written_catalogs.clone()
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
            state.calls.push(format!("get_release_by_tag:{tag}"));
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
            state.calls.push(format!("create_release:{tag}"));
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
            state
                .calls
                .push(format!("upload:{tag}:{file_name}:clobber={clobber}"));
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
            state.release = None;
            state.assets.clear();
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
            _owner: &str,
            _repo: &str,
            _path: &str,
            _branch: &str,
        ) -> Result<Option<RemoteFile>> {
            let mut state = self.state.borrow_mut();
            state.calls.push("get_repo_file".to_string());
            Ok(state.catalog.clone())
        }

        #[allow(clippy::too_many_arguments)]
        fn put_repo_file(
            &self,
            _owner: &str,
            _repo: &str,
            _path: &str,
            _branch: &str,
            message: &str,
            content: &str,
            sha: Option<&str>,
        ) -> Result<String> {
            let mut state = self.state.borrow_mut();
            state.calls.push(format!("put_repo_file:{message}"));
            state.put_shas.push(sha.map(str::to_string));
            if state.fail_catalog_writes {
                return Err(EucliReleaseError::Gh(
                    "simulated catalog write failure".to_string(),
                ));
            }
            if state.conflicts_remaining > 0 {
                state.conflicts_remaining -= 1;
                if let Some(replacement) = state.conflict_catalog.take() {
                    state.catalog = Some(replacement);
                }
                return Err(EucliReleaseError::Conflict(
                    "simulated 409 conflict".to_string(),
                ));
            }
            let parsed: Value = serde_json::from_str(content).map_err(|error| {
                EucliReleaseError::Gh(format!("mock received invalid catalog JSON: {error}"))
            })?;
            state.writes += 1;
            let sha = format!("sha-write-{}", state.writes);
            state.catalog = Some(RemoteFile {
                content: content.to_string(),
                sha: sha.clone(),
            });
            state.written_catalogs.push(parsed);
            Ok(format!("https://github.com/acme/store/commit/{sha}"))
        }
    }

    fn remote_file(catalog: Value) -> RemoteFile {
        remote_file_with_sha(catalog, "sha-initial")
    }

    fn remote_file_with_sha(catalog: Value, sha: &str) -> RemoteFile {
        RemoteFile {
            content: serde_json::to_string_pretty(&catalog).expect("serialize mock catalog"),
            sha: sha.to_string(),
        }
    }

    fn fw_target() -> TargetConfig {
        TargetConfig {
            owner: "acme".to_string(),
            repo: "store".to_string(),
            branch: "main".to_string(),
            catalog_file: "catalog.json".to_string(),
            catalog_format: CatalogFormat::FastWindowV2,
            tag_template: "v{id}-{version}".to_string(),
        }
    }

    fn generic_target() -> TargetConfig {
        TargetConfig {
            owner: "acme".to_string(),
            repo: "tools".to_string(),
            branch: "main".to_string(),
            catalog_file: "releases.json".to_string(),
            catalog_format: CatalogFormat::GenericV1,
            tag_template: "{id}-v{version}".to_string(),
        }
    }

    fn fw_catalog(apps: Vec<Value>) -> Value {
        json!({
            "catalogVersion": 2,
            "generatedAt": "2026-01-01T00:00:00.000Z",
            "apps": apps,
            "plugins": [],
        })
    }

    fn app_entry(id: &str, version: &str) -> Value {
        json!({
            "id": id,
            "name": id,
            "version": version,
            "platforms": {
                "windows": {
                    "downloadUrl": format!("https://example.com/{id}.zip"),
                    "sha256": "a".repeat(64),
                }
            },
        })
    }

    fn generic_catalog(items: Vec<Value>) -> Value {
        json!({
            "catalogVersion": 1,
            "generatedAt": "2026-01-01T00:00:00Z",
            "items": items,
        })
    }

    fn generic_item(id: &str, version: &str) -> Value {
        json!({
            "id": id,
            "name": id,
            "description": "",
            "version": version,
            "tag": format!("{id}-v{version}"),
            "assets": [{
                "name": format!("{id}-{version}.zip"),
                "platform": "windows",
                "downloadUrl": format!("https://example.com/{id}-{version}.zip"),
                "sha256": "b".repeat(64),
                "sizeBytes": 1,
            }],
        })
    }

    struct PublishFixture {
        _root: TempDir,
        app_dir: PathBuf,
        zip: PathBuf,
    }

    /// Builds an app whose store package is valid, so publishes can reach the
    /// GitHub phase.
    fn create_publish_fixture() -> PublishFixture {
        let root = tempdir().expect("temp dir");
        let app_dir = root.path().join("app");
        fs::create_dir_all(app_dir.join(".fast-window-dev-protocol")).unwrap();
        fs::create_dir_all(app_dir.join("assets")).unwrap();
        fs::write(app_dir.join("release.json"), br#"{"version":"1.2.3"}"#).unwrap();
        fs::write(app_dir.join("assets/icon.svg"), b"<svg>icon</svg>").unwrap();
        fs::write(
            app_dir.join(".fast-window-dev-protocol/fw-app.json"),
            serde_json::to_vec(&json!({
                "type": "desktop-app",
                "id": "sample-app",
                "name": "Sample App",
                "description": "Sample description",
                "versionSource": "release.json",
                "package": {
                    "windowsExecutable": "sample-app.exe",
                    "icon": "assets/icon.svg",
                },
                "commands": [{ "id": "open", "title": "Open" }],
            }))
            .unwrap(),
        )
        .unwrap();

        let raw_dir = root.path().join("raw");
        fs::create_dir_all(&raw_dir).unwrap();
        fs::write(raw_dir.join("sample-app.exe"), b"fake-exe").unwrap();
        let raw_zip = root.path().join("sample.zip");
        packager::pack_zip_dir(&raw_dir, &raw_zip).unwrap();
        let packed =
            packager::pack_store_package(&app_dir, &raw_zip, PackageForm::Archive, None).unwrap();

        PublishFixture {
            _root: root,
            app_dir,
            zip: packed.path,
        }
    }

    fn write_generic_artifact(dir: &Path) -> PathBuf {
        let path = dir.join("my-tool_1.0.0_windows-x64.zip");
        fs::write(&path, b"artifact-bytes").unwrap();
        path
    }

    fn generic_input(file: &Path, version: &str) -> GenericPublishInput {
        GenericPublishInput {
            id: "my-tool".to_string(),
            version: version.to_string(),
            file: file.to_path_buf(),
            name: Some("My Tool".to_string()),
            description: Some("A tool".to_string()),
            platform: None,
            force: false,
            dry_run: false,
        }
    }

    fn app_ids(catalog: &Value, field: &str) -> Vec<String> {
        catalog[field]
            .as_array()
            .expect("catalog array")
            .iter()
            .map(|entry| entry["id"].as_str().expect("string id").to_string())
            .collect()
    }

    #[test]
    fn publishes_fast_window_app_and_writes_catalog() {
        let fixture = create_publish_fixture();
        let gh = MockGhRunner::new(Some(fw_catalog(vec![app_entry("other", "1.0.0")])));
        let target = fw_target();

        let result = publish_fast_window_app(
            &gh,
            &target,
            &fixture.app_dir,
            Some(&fixture.zip),
            false,
            false,
        )
        .unwrap();

        assert!(!result.dry_run);
        assert_eq!(result.id, "sample-app");
        assert_eq!(result.version, "1.2.3");
        assert_eq!(result.tag, "vsample-app-1.2.3");
        assert_eq!(result.file_name, "sample.zip");
        assert_eq!(
            result.catalog_url,
            "https://raw.githubusercontent.com/acme/store/main/catalog.json"
        );
        assert_eq!(
            result.release_url,
            "https://github.com/acme/store/releases/tag/vsample-app-1.2.3"
        );
        assert_eq!(
            result.asset_url,
            "https://github.com/acme/store/releases/download/vsample-app-1.2.3/sample.zip"
        );
        assert_eq!(
            result.catalog_commit_url.as_deref(),
            Some("https://github.com/acme/store/commit/sha-write-1")
        );

        let written = gh.written_catalogs();
        assert_eq!(written.len(), 1);
        assert_eq!(app_ids(&written[0], "apps"), ["sample-app", "other"]);
        let sample = written[0]["apps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|app| app["id"] == "sample-app")
            .expect("published app");
        assert_eq!(sample["version"], "1.2.3");
        assert_eq!(sample["type"], "desktop-app");
        assert_eq!(sample["icon"]["type"], "data");
        assert_eq!(sample["commands"][0]["id"], "open");
        assert_eq!(
            sample["platforms"]["windows"]["downloadUrl"],
            result.asset_url
        );
        assert_eq!(sample["platforms"]["windows"]["sha256"], result.sha256);
        assert_eq!(
            sample["platforms"]["windows"]["sizeBytes"],
            result.size_bytes
        );
        assert_eq!(gh.put_shas(), vec![Some("sha-initial".to_string())]);
    }

    #[test]
    fn fast_window_dry_run_skips_github_mutations() {
        let fixture = create_publish_fixture();
        let gh = MockGhRunner::new(Some(fw_catalog(Vec::new())));

        let result = publish_fast_window_app(
            &gh,
            &fw_target(),
            &fixture.app_dir,
            Some(&fixture.zip),
            false,
            true,
        )
        .unwrap();

        assert!(result.dry_run);
        assert_eq!(result.release_url, "");
        assert_eq!(result.asset_url, "");
        assert_eq!(result.catalog_commit_url, None);
        assert!(gh.written_catalogs().is_empty());
        let calls = gh.calls();
        assert!(calls.contains(&"check_auth".to_string()));
        assert!(calls.contains(&"get_repo_file".to_string()));
        assert!(!calls.iter().any(|call| call.starts_with("create_release")
            || call.starts_with("upload:")
            || call.starts_with("put_repo_file")));
    }

    #[test]
    fn fast_window_publish_rejects_version_downgrade_before_upload() {
        let fixture = create_publish_fixture();
        let gh = MockGhRunner::new(Some(fw_catalog(vec![app_entry("sample-app", "2.0.0")])));

        let error = publish_fast_window_app(
            &gh,
            &fw_target(),
            &fixture.app_dir,
            Some(&fixture.zip),
            false,
            false,
        )
        .unwrap_err();

        assert!(matches!(error, EucliReleaseError::Catalog(_)));
        assert!(error.to_string().contains("version must increase"));
        let calls = gh.calls();
        assert!(!calls.iter().any(|call| call.starts_with("create_release")
            || call.starts_with("upload:")
            || call.starts_with("put_repo_file")));
        assert!(gh.written_catalogs().is_empty());
    }

    #[test]
    fn fast_window_publish_retries_catalog_conflict() {
        let fixture = create_publish_fixture();
        let gh = MockGhRunner::new(Some(fw_catalog(vec![app_entry("other", "1.0.0")])));
        gh.conflicts(1);
        gh.conflict_catalog(fw_catalog(vec![
            app_entry("other", "1.0.0"),
            app_entry("third-party", "1.0.0"),
        ]));

        let result = publish_fast_window_app(
            &gh,
            &fw_target(),
            &fixture.app_dir,
            Some(&fixture.zip),
            false,
            false,
        )
        .unwrap();

        assert!(result.catalog_commit_url.is_some());
        assert_eq!(
            gh.put_shas(),
            vec![
                Some("sha-initial".to_string()),
                Some("sha-conflict".to_string()),
            ]
        );
        let fetches = gh
            .calls()
            .iter()
            .filter(|call| *call == "get_repo_file")
            .count();
        assert_eq!(fetches, 2);

        let written = gh.written_catalogs();
        assert_eq!(written.len(), 1);
        assert_eq!(
            app_ids(&written[0], "apps"),
            ["sample-app", "other", "third-party"]
        );
    }

    #[test]
    fn fast_window_publish_rolls_back_release_when_catalog_write_fails() {
        let fixture = create_publish_fixture();
        let gh = MockGhRunner::new(Some(fw_catalog(Vec::new())));
        gh.fail_catalog_writes();

        let error = publish_fast_window_app(
            &gh,
            &fw_target(),
            &fixture.app_dir,
            Some(&fixture.zip),
            false,
            false,
        )
        .unwrap_err();

        assert!(error
            .to_string()
            .contains("simulated catalog write failure"));
        let calls = gh.calls();
        assert!(calls.contains(&format!("delete_release:{RELEASE_ID}")));
        assert!(calls.contains(&"delete_tag:vsample-app-1.2.3".to_string()));
        assert!(gh.state.borrow().release.is_none());
        assert!(gh.state.borrow().assets.is_empty());
    }

    #[test]
    fn rollback_failure_reports_both_errors() {
        let fixture = create_publish_fixture();
        let gh = MockGhRunner::new(Some(fw_catalog(Vec::new())));
        gh.fail_catalog_writes();
        gh.fail_cleanup();

        let error = publish_fast_window_app(
            &gh,
            &fw_target(),
            &fixture.app_dir,
            Some(&fixture.zip),
            false,
            false,
        )
        .unwrap_err();

        let message = error.to_string();
        assert!(
            message.contains("simulated catalog write failure"),
            "{message}"
        );
        assert!(message.contains("simulated cleanup failure"), "{message}");
    }

    #[test]
    fn fast_window_publish_requires_existing_catalog() {
        let fixture = create_publish_fixture();
        let gh = MockGhRunner::new(None);

        let error = publish_fast_window_app(
            &gh,
            &fw_target(),
            &fixture.app_dir,
            Some(&fixture.zip),
            false,
            false,
        )
        .unwrap_err();

        assert!(matches!(error, EucliReleaseError::Catalog(_)));
        assert!(error.to_string().contains("is missing"));
    }

    #[test]
    fn generic_publish_creates_catalog_when_remote_file_is_missing() {
        let root = tempdir().unwrap();
        let file = write_generic_artifact(root.path());
        let gh = MockGhRunner::new(None);

        let result =
            publish_generic_item(&gh, &generic_target(), &generic_input(&file, "1.0.0")).unwrap();

        assert_eq!(result.tag, "my-tool-v1.0.0");
        assert_eq!(
            result.catalog_url,
            "https://raw.githubusercontent.com/acme/tools/main/releases.json"
        );
        assert_eq!(gh.put_shas(), vec![None]);

        let written = gh.written_catalogs();
        assert_eq!(written.len(), 1);
        assert_eq!(written[0]["catalogVersion"], 1);
        assert!(written[0]["generatedAt"]
            .as_str()
            .is_some_and(|value| !value.is_empty()));
        assert_eq!(app_ids(&written[0], "items"), ["my-tool"]);
        let item = &written[0]["items"][0];
        assert_eq!(item["name"], "My Tool");
        assert_eq!(item["description"], "A tool");
        assert_eq!(item["version"], "1.0.0");
        assert_eq!(item["assets"][0]["platform"], "windows");
        assert_eq!(item["assets"][0]["name"], "my-tool_1.0.0_windows-x64.zip");
        assert_eq!(item["assets"][0]["downloadUrl"], result.asset_url);
    }

    #[test]
    fn generic_publish_bumps_existing_item() {
        let root = tempdir().unwrap();
        let file = write_generic_artifact(root.path());
        let gh = MockGhRunner::new(Some(generic_catalog(vec![generic_item(
            "my-tool", "1.0.0",
        )])));

        publish_generic_item(&gh, &generic_target(), &generic_input(&file, "1.1.0")).unwrap();

        let written = gh.written_catalogs();
        assert_eq!(app_ids(&written[0], "items"), ["my-tool"]);
        assert_eq!(written[0]["items"][0]["version"], "1.1.0");
        assert_eq!(written[0]["items"][0]["tag"], "my-tool-v1.1.0");
    }

    #[test]
    fn generic_publish_rejects_equal_version_before_upload() {
        let root = tempdir().unwrap();
        let file = write_generic_artifact(root.path());
        let gh = MockGhRunner::new(Some(generic_catalog(vec![generic_item(
            "my-tool", "1.0.0",
        )])));

        let error = publish_generic_item(&gh, &generic_target(), &generic_input(&file, "1.0.0"))
            .unwrap_err();

        assert!(error.to_string().contains("overwrite forbidden"));
        assert!(!gh
            .calls()
            .iter()
            .any(|call| call.starts_with("create_release") || call.starts_with("upload:")));
    }

    #[test]
    fn generic_publish_rolls_back_release_on_catalog_failure() {
        let root = tempdir().unwrap();
        let file = write_generic_artifact(root.path());
        let gh = MockGhRunner::new(None);
        gh.fail_catalog_writes();

        let error = publish_generic_item(&gh, &generic_target(), &generic_input(&file, "1.0.0"))
            .unwrap_err();

        assert!(error
            .to_string()
            .contains("simulated catalog write failure"));
        let calls = gh.calls();
        assert!(calls.contains(&format!("delete_release:{RELEASE_ID}")));
        assert!(calls.contains(&"delete_tag:my-tool-v1.0.0".to_string()));
        assert!(gh.state.borrow().release.is_none());
    }

    #[test]
    fn generic_publish_dry_run_does_not_upload() {
        let root = tempdir().unwrap();
        let file = write_generic_artifact(root.path());
        let gh = MockGhRunner::new(None);
        let mut input = generic_input(&file, "1.0.0");
        input.dry_run = true;

        let result = publish_generic_item(&gh, &generic_target(), &input).unwrap();

        assert!(result.dry_run);
        assert_eq!(result.catalog_commit_url, None);
        assert!(gh.written_catalogs().is_empty());
    }

    #[test]
    fn unpublish_removes_fast_window_entry() {
        let gh = MockGhRunner::new(Some(fw_catalog(vec![
            app_entry("demo", "1.0.0"),
            app_entry("keep", "2.0.0"),
        ])));

        let result = unpublish_entry(&gh, &fw_target(), "demo", false).unwrap();

        assert_eq!(result.id, "demo");
        assert_eq!(
            result.removed,
            RemovedEntry {
                id: "demo".to_string(),
                name: "demo".to_string(),
                version: "1.0.0".to_string(),
            }
        );
        assert!(!result.dry_run);
        assert_eq!(
            result.catalog_commit_url.as_deref(),
            Some("https://github.com/acme/store/commit/sha-write-1")
        );
        assert_eq!(
            result.catalog_url,
            "https://raw.githubusercontent.com/acme/store/main/catalog.json"
        );
        assert_eq!(app_ids(&gh.written_catalogs()[0], "apps"), ["keep"]);
        assert!(gh
            .calls()
            .contains(&"put_repo_file:Remove catalog.json entry (demo)".to_string()));
    }

    #[test]
    fn unpublish_fast_window_dry_run_does_not_write() {
        let gh = MockGhRunner::new(Some(fw_catalog(vec![app_entry("demo", "1.0.0")])));

        let result = unpublish_entry(&gh, &fw_target(), "demo", true).unwrap();

        assert!(result.dry_run);
        assert_eq!(result.catalog_commit_url, None);
        assert!(gh.written_catalogs().is_empty());
        assert!(!gh
            .calls()
            .iter()
            .any(|call| call.starts_with("put_repo_file")));
    }

    #[test]
    fn unpublish_removes_generic_entry() {
        let gh = MockGhRunner::new(Some(generic_catalog(vec![
            generic_item("alpha", "1.0.0"),
            generic_item("beta", "2.0.0"),
        ])));

        let result = unpublish_entry(&gh, &generic_target(), "beta", false).unwrap();

        assert_eq!(result.removed.version, "2.0.0");
        assert_eq!(app_ids(&gh.written_catalogs()[0], "items"), ["alpha"]);
        assert!(gh
            .calls()
            .contains(&"put_repo_file:Remove releases.json entry (beta)".to_string()));
    }

    #[test]
    fn unpublish_generic_dry_run_does_not_write() {
        let gh = MockGhRunner::new(Some(generic_catalog(vec![generic_item("alpha", "1.0.0")])));

        let result = unpublish_entry(&gh, &generic_target(), "alpha", true).unwrap();

        assert!(result.dry_run);
        assert_eq!(result.removed.id, "alpha");
        assert!(gh.written_catalogs().is_empty());
    }

    #[test]
    fn unpublish_requires_catalog_and_entry() {
        let missing_catalog = MockGhRunner::new(None);
        let error = unpublish_entry(&missing_catalog, &fw_target(), "demo", false).unwrap_err();
        assert!(error.to_string().contains("is missing"));

        let gh = MockGhRunner::new(Some(fw_catalog(vec![app_entry("demo", "1.0.0")])));
        let error = unpublish_entry(&gh, &fw_target(), "absent", false).unwrap_err();
        assert!(error.to_string().contains("not found in catalog"));
    }

    #[test]
    fn unpublish_rejects_unsafe_ids() {
        let gh = MockGhRunner::new(Some(fw_catalog(Vec::new())));
        for id in ["", "  ", "a/b", "../escape"] {
            let error = unpublish_entry(&gh, &fw_target(), id, true).unwrap_err();
            assert!(
                matches!(error, EucliReleaseError::Validation(_)),
                "{id:?} should be rejected"
            );
        }
    }

    #[test]
    fn publish_rejects_mismatched_catalog_formats() {
        let fixture = create_publish_fixture();
        let gh = MockGhRunner::new(Some(fw_catalog(Vec::new())));
        let error = publish_fast_window_app(
            &gh,
            &generic_target(),
            &fixture.app_dir,
            Some(&fixture.zip),
            false,
            true,
        )
        .unwrap_err();
        assert!(error.to_string().contains("generic-v1"));

        let root = tempdir().unwrap();
        let file = write_generic_artifact(root.path());
        let error =
            publish_generic_item(&gh, &fw_target(), &generic_input(&file, "1.0.0")).unwrap_err();
        assert!(error.to_string().contains("fast-window-v2"));
    }

    #[test]
    fn resolve_app_dir_via_eucli_run_rejects_invalid_ids() {
        for id in ["", "  ", "a b", "../escape", "a/b"] {
            let error = resolve_app_dir_via_eucli_run(id).unwrap_err();
            assert!(
                matches!(error, EucliReleaseError::Validation(_)),
                "{id:?} should be rejected"
            );
        }
    }

    #[test]
    fn resolve_app_dir_via_eucli_run_honours_bin_override() {
        let _lock = ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let root = tempdir().unwrap();
        let missing_bin = root.path().join("missing-eucli-run");
        std::env::set_var(EUCLI_RUN_BIN_ENV, &missing_bin);

        let error = resolve_app_dir_via_eucli_run("demo").unwrap_err();

        std::env::remove_var(EUCLI_RUN_BIN_ENV);
        assert!(matches!(error, EucliReleaseError::Io { .. }));
        assert!(error.to_string().contains("missing-eucli-run"));
    }
}

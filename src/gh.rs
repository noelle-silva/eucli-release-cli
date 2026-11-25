//! GitHub backend abstraction over the `gh` CLI.
//!
//! [`CliGhRunner`] is the production implementation; every GitHub interaction
//! the crate performs goes through the mockable [`GhRunner`] trait.

use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use base64::Engine as _;
use serde_json::Value;

use crate::common;
use crate::error::{EucliReleaseError, Result};

/// Environment variable overriding the `gh` executable (name or explicit path).
const EUCLI_RELEASE_GH_BIN_ENV: &str = "EUCLI_RELEASE_GH_BIN";

/// Program name used when no executable override is configured.
const GH_PROGRAM: &str = "gh";

/// Page size used while walking release assets.
const ASSETS_PAGE_SIZE: usize = 100;

/// Hard cap on release-asset pages, matching the GitHub API pagination rules.
const ASSETS_MAX_PAGES: usize = 10;

/// A GitHub release as returned by the REST API.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GhRelease {
    pub id: u64,
    pub tag_name: String,
    pub html_url: String,
    pub upload_url: String,
}

/// A single asset attached to a GitHub release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GhReleaseAsset {
    pub id: u64,
    pub name: String,
    pub browser_download_url: String,
}

/// A repository file fetched from the GitHub contents API.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteFile {
    pub content: String,
    pub sha: String,
}

/// Input describing the release asset that must exist remotely.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnsureAssetInput {
    pub tag: String,
    pub name: String,
    pub body: String,
    pub asset_name: String,
    pub asset_path: PathBuf,
    pub force: bool,
}

/// Result of ensuring a release asset exists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UploadedRelease {
    pub release_id: u64,
    pub tag: String,
    pub created_release: bool,
    pub uploaded_asset_id: u64,
    pub release_url: String,
    pub asset_url: String,
}

/// Every GitHub interaction the crate performs, mockable in tests.
pub trait GhRunner {
    fn check_auth(&self) -> Result<()>;

    fn get_release_by_tag(&self, owner: &str, repo: &str, tag: &str) -> Result<Option<GhRelease>>;

    fn create_release(
        &self,
        owner: &str,
        repo: &str,
        tag: &str,
        name: &str,
        body: &str,
    ) -> Result<GhRelease>;

    fn list_release_assets(
        &self,
        owner: &str,
        repo: &str,
        release_id: u64,
    ) -> Result<Vec<GhReleaseAsset>>;

    fn upload_release_asset(
        &self,
        owner: &str,
        repo: &str,
        tag: &str,
        asset_path: &Path,
        clobber: bool,
    ) -> Result<()>;

    fn delete_release(&self, owner: &str, repo: &str, release_id: u64) -> Result<()>;

    fn delete_tag(&self, owner: &str, repo: &str, tag: &str) -> Result<()>;

    fn delete_release_asset(&self, owner: &str, repo: &str, asset_id: u64) -> Result<()>;

    fn get_repo_file(
        &self,
        owner: &str,
        repo: &str,
        path: &str,
        branch: &str,
    ) -> Result<Option<RemoteFile>>;

    #[allow(clippy::too_many_arguments)]
    fn put_repo_file(
        &self,
        owner: &str,
        repo: &str,
        path: &str,
        branch: &str,
        message: &str,
        content: &str,
        sha: Option<&str>,
    ) -> Result<String>;
}

/// Production [`GhRunner`] backed by the local `gh` executable.
pub struct CliGhRunner;

impl GhRunner for CliGhRunner {
    fn check_auth(&self) -> Result<()> {
        let output = run_gh(&["auth", "status"], None)?;
        if output.status.success() {
            return Ok(());
        }
        Err(EucliReleaseError::Gh(format!(
            "GitHub CLI is not authenticated; run `gh auth login` and retry: {}",
            output_text(&output)
        )))
    }

    fn get_release_by_tag(&self, owner: &str, repo: &str, tag: &str) -> Result<Option<GhRelease>> {
        let endpoint = format!(
            "repos/{owner}/{repo}/releases/tags/{}",
            encode_path_segment(tag)
        );
        let output = run_gh(&["api", &endpoint], None)?;
        if !output.status.success() {
            if is_not_found(&output) {
                return Ok(None);
            }
            return Err(gh_error("get release by tag", &output));
        }
        Ok(Some(release_from_json(
            "get release by tag",
            &parse_json("get release by tag", &output)?,
        )?))
    }

    fn create_release(
        &self,
        owner: &str,
        repo: &str,
        tag: &str,
        name: &str,
        body: &str,
    ) -> Result<GhRelease> {
        let endpoint = format!("repos/{owner}/{repo}/releases");
        let payload = serde_json::json!({
            "tag_name": tag,
            "name": name,
            "body": body,
            "draft": false,
            "prerelease": false,
        });
        let bytes = serde_json::to_vec(&payload).map_err(|error| {
            EucliReleaseError::Gh(format!("serialize release payload: {error}"))
        })?;
        let output = ensure_success(
            "create release",
            run_gh(
                &["api", "-X", "POST", &endpoint, "--input", "-"],
                Some(&bytes),
            )?,
        )?;
        release_from_json("create release", &parse_json("create release", &output)?)
    }

    fn list_release_assets(
        &self,
        owner: &str,
        repo: &str,
        release_id: u64,
    ) -> Result<Vec<GhReleaseAsset>> {
        let mut assets = Vec::new();
        for page in 1..=ASSETS_MAX_PAGES {
            let endpoint = format!(
                "repos/{owner}/{repo}/releases/{release_id}/assets?per_page={ASSETS_PAGE_SIZE}&page={page}"
            );
            let output = ensure_success("list release assets", run_gh(&["api", &endpoint], None)?)?;
            let value = parse_json("list release assets", &output)?;
            let batch = value.as_array().ok_or_else(|| {
                EucliReleaseError::Gh(
                    "list release assets response is not a JSON array".to_string(),
                )
            })?;
            for item in batch {
                assets.push(asset_from_json("list release assets", item)?);
            }
            if batch.len() < ASSETS_PAGE_SIZE {
                break;
            }
        }
        Ok(assets)
    }

    fn upload_release_asset(
        &self,
        owner: &str,
        repo: &str,
        tag: &str,
        asset_path: &Path,
        clobber: bool,
    ) -> Result<()> {
        let asset_path = asset_path.to_str().ok_or_else(|| {
            EucliReleaseError::Gh(format!(
                "release asset path is not valid UTF-8: {}",
                asset_path.display()
            ))
        })?;
        let repo_slug = format!("{owner}/{repo}");
        let mut args = vec!["release", "upload", tag, asset_path, "--repo", &repo_slug];
        if clobber {
            args.push("--clobber");
        }
        ensure_success("upload release asset", run_gh(&args, None)?)?;
        Ok(())
    }

    fn delete_release(&self, owner: &str, repo: &str, release_id: u64) -> Result<()> {
        let endpoint = format!("repos/{owner}/{repo}/releases/{release_id}");
        ensure_success(
            "delete release",
            run_gh(&["api", "-X", "DELETE", &endpoint], None)?,
        )?;
        Ok(())
    }

    fn delete_tag(&self, owner: &str, repo: &str, tag: &str) -> Result<()> {
        let endpoint = format!(
            "repos/{owner}/{repo}/git/refs/tags/{}",
            encode_path_segment(tag)
        );
        let output = run_gh(&["api", "-X", "DELETE", &endpoint], None)?;
        if !output.status.success() {
            if is_not_found(&output) {
                return Ok(());
            }
            return Err(gh_error("delete tag", &output));
        }
        Ok(())
    }

    fn delete_release_asset(&self, owner: &str, repo: &str, asset_id: u64) -> Result<()> {
        let endpoint = format!("repos/{owner}/{repo}/releases/assets/{asset_id}");
        ensure_success(
            "delete release asset",
            run_gh(&["api", "-X", "DELETE", &endpoint], None)?,
        )?;
        Ok(())
    }

    fn get_repo_file(
        &self,
        owner: &str,
        repo: &str,
        path: &str,
        branch: &str,
    ) -> Result<Option<RemoteFile>> {
        let endpoint = format!(
            "repos/{owner}/{repo}/contents/{}?ref={}",
            encode_repo_path(path),
            encode_path_segment(branch)
        );
        let output = run_gh(&["api", &endpoint], None)?;
        if !output.status.success() {
            if is_not_found(&output) {
                return Ok(None);
            }
            return Err(gh_error("read repository file", &output));
        }

        let value = parse_json("read repository file", &output)?;
        let encoding = json_string(&value, "encoding", "read repository file")?;
        if encoding != "base64" {
            return Err(EucliReleaseError::Gh(format!(
                "read repository file returned unsupported encoding `{encoding}`"
            )));
        }
        let encoded = json_string(&value, "content", "read repository file")?;
        let compact: String = encoded
            .chars()
            .filter(|character| !character.is_whitespace())
            .collect();
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(compact.as_bytes())
            .map_err(|error| {
                EucliReleaseError::Gh(format!("decode repository file content: {error}"))
            })?;
        let content = String::from_utf8(bytes).map_err(|error| {
            EucliReleaseError::Gh(format!(
                "repository file `{path}` is not valid UTF-8: {error}"
            ))
        })?;
        let sha = json_string(&value, "sha", "read repository file")?;
        Ok(Some(RemoteFile { content, sha }))
    }

    #[allow(clippy::too_many_arguments)]
    fn put_repo_file(
        &self,
        owner: &str,
        repo: &str,
        path: &str,
        branch: &str,
        message: &str,
        content: &str,
        sha: Option<&str>,
    ) -> Result<String> {
        let endpoint = format!("repos/{owner}/{repo}/contents/{}", encode_repo_path(path));
        let mut payload = serde_json::json!({
            "message": message,
            "content": base64::engine::general_purpose::STANDARD.encode(content.as_bytes()),
            "branch": branch,
        });
        if let Some(sha) = sha {
            payload["sha"] = Value::String(sha.to_string());
        }
        let bytes = serde_json::to_vec(&payload).map_err(|error| {
            EucliReleaseError::Gh(format!("serialize repository file payload: {error}"))
        })?;
        let output = run_gh(
            &["api", "-X", "PUT", &endpoint, "--input", "-"],
            Some(&bytes),
        )?;
        if !output.status.success() {
            if is_conflict(&output) {
                return Err(EucliReleaseError::Conflict(format!(
                    "update `{path}` on `{branch}` failed: {}",
                    output_text(&output)
                )));
            }
            return Err(gh_error("update repository file", &output));
        }
        let value = parse_json("update repository file", &output)?;
        let commit = value.get("commit").ok_or_else(|| {
            EucliReleaseError::Gh("update repository file response is missing `commit`".to_string())
        })?;
        json_string(commit, "html_url", "update repository file")
    }
}

/// Creates or reuses a release and uploads the requested asset.
pub fn ensure_release_asset<R: GhRunner>(
    gh: &R,
    owner: &str,
    repo: &str,
    input: &EnsureAssetInput,
) -> Result<UploadedRelease> {
    let mut created_release = false;
    let release = match gh.get_release_by_tag(owner, repo, &input.tag)? {
        Some(release) => release,
        None => {
            created_release = true;
            gh.create_release(owner, repo, &input.tag, &input.name, &input.body)?
        }
    };

    let assets = gh.list_release_assets(owner, repo, release.id)?;
    if assets.iter().any(|asset| asset.name == input.asset_name) && !input.force {
        let refusal = EucliReleaseError::Validation(format!(
            "release asset `{}` already exists for tag `{}` in {owner}/{repo}; pass --force to overwrite",
            input.asset_name, input.tag
        ));
        if created_release {
            if let Err(cleanup_error) =
                rollback_created_release(gh, owner, repo, release.id, &input.tag)
            {
                return Err(EucliReleaseError::Gh(format!(
                    "{refusal}; rollback of the newly created release failed: {cleanup_error}"
                )));
            }
        }
        return Err(refusal);
    }

    if let Err(upload_error) =
        gh.upload_release_asset(owner, repo, &input.tag, &input.asset_path, input.force)
    {
        if created_release {
            if let Err(cleanup_error) =
                rollback_created_release(gh, owner, repo, release.id, &input.tag)
            {
                return Err(EucliReleaseError::Gh(format!(
                    "{upload_error}; rollback of the newly created release failed: {cleanup_error}"
                )));
            }
        }
        return Err(upload_error);
    }

    let assets = gh.list_release_assets(owner, repo, release.id)?;
    let uploaded = assets
        .iter()
        .find(|asset| asset.name == input.asset_name)
        .ok_or_else(|| {
            EucliReleaseError::Gh(format!(
                "uploaded asset `{}` was not found when re-listing release {}",
                input.asset_name, release.id
            ))
        })?;
    Ok(UploadedRelease {
        release_id: release.id,
        tag: input.tag.clone(),
        created_release,
        uploaded_asset_id: uploaded.id,
        release_url: release.html_url,
        asset_url: uploaded.browser_download_url.clone(),
    })
}

/// Rolls back a release or asset created by [`ensure_release_asset`].
pub fn cleanup_uploaded_release<R: GhRunner>(
    gh: &R,
    owner: &str,
    repo: &str,
    uploaded: &UploadedRelease,
) -> Result<()> {
    if uploaded.created_release && uploaded.release_id > 0 {
        return rollback_created_release(gh, owner, repo, uploaded.release_id, &uploaded.tag);
    }
    if uploaded.uploaded_asset_id > 0 {
        gh.delete_release_asset(owner, repo, uploaded.uploaded_asset_id)?;
    }
    Ok(())
}

/// Deletes a freshly created release and its tag, collecting both failures.
fn rollback_created_release<R: GhRunner>(
    gh: &R,
    owner: &str,
    repo: &str,
    release_id: u64,
    tag: &str,
) -> Result<()> {
    let mut failures = Vec::new();
    if let Err(error) = gh.delete_release(owner, repo, release_id) {
        failures.push(format!("delete release {release_id}: {error}"));
    }
    if let Err(error) = gh.delete_tag(owner, repo, tag) {
        failures.push(format!("delete tag {tag}: {error}"));
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(EucliReleaseError::Gh(failures.join("; ")))
    }
}

/// Runs `gh`, optionally feeding bytes to its stdin, and captures its output.
fn run_gh(args: &[&str], stdin_bytes: Option<&[u8]>) -> Result<Output> {
    let program = gh_program();
    let resolved = common::resolve_executable_in_path(&program).ok_or_else(|| {
        EucliReleaseError::Gh(
            "gh CLI not found in PATH; install GitHub CLI and run `gh auth login`".to_string(),
        )
    })?;
    let mut command = Command::new(&resolved);
    command
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(if stdin_bytes.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        });
    let mut child = command.spawn().map_err(|error| match error.kind() {
        ErrorKind::NotFound => EucliReleaseError::Gh(
            "gh CLI not found in PATH; install GitHub CLI and run `gh auth login`".to_string(),
        ),
        _ => EucliReleaseError::Gh(format!(
            "failed to launch gh CLI ({}): {error}",
            resolved.display()
        )),
    })?;
    if let Some(bytes) = stdin_bytes {
        let mut stdin = child.stdin.take().ok_or_else(|| {
            EucliReleaseError::Gh("failed to open the gh CLI stdin pipe".to_string())
        })?;
        if let Err(error) = stdin.write_all(bytes) {
            drop(stdin);
            let _ = child.kill();
            let _ = child.wait();
            return Err(EucliReleaseError::Gh(format!(
                "failed to write to gh CLI stdin: {error}"
            )));
        }
    }
    child
        .wait_with_output()
        .map_err(|error| EucliReleaseError::Gh(format!("failed to wait for gh CLI: {error}")))
}

/// Returns the configured `gh` program name or explicit path.
///
/// `EUCLI_RELEASE_GH_BIN` takes precedence when it is non-empty after trimming;
/// otherwise the plain `gh` program name is resolved through `PATH`.
fn gh_program() -> String {
    std::env::var(EUCLI_RELEASE_GH_BIN_ENV)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| GH_PROGRAM.to_string())
}

fn output_text(output: &Output) -> String {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let combined = format!("{}\n{}", stdout.trim(), stderr.trim());
    let trimmed = combined.trim();
    if trimmed.is_empty() {
        output.status.to_string()
    } else {
        trimmed.to_string()
    }
}

fn gh_error(action: &str, output: &Output) -> EucliReleaseError {
    EucliReleaseError::Gh(format!("{action} failed: {}", output_text(output)))
}

fn ensure_success(action: &str, output: Output) -> Result<Output> {
    if output.status.success() {
        Ok(output)
    } else {
        Err(gh_error(action, &output))
    }
}

fn output_mentions(output: &Output, needles: &[&str]) -> bool {
    let text = output_text(output).to_lowercase();
    needles.iter().any(|needle| text.contains(needle))
}

fn is_not_found(output: &Output) -> bool {
    output_mentions(output, &["404", "not found"])
}

fn is_conflict(output: &Output) -> bool {
    output_mentions(output, &["409", "conflict", "does not match"])
}

fn parse_json(action: &str, output: &Output) -> Result<Value> {
    serde_json::from_slice(&output.stdout)
        .map_err(|error| EucliReleaseError::Gh(format!("{action} returned invalid JSON: {error}")))
}

fn release_from_json(action: &str, value: &Value) -> Result<GhRelease> {
    Ok(GhRelease {
        id: json_u64(value, "id", action)?,
        tag_name: json_string(value, "tag_name", action)?,
        html_url: json_string(value, "html_url", action)?,
        upload_url: json_string(value, "upload_url", action)?,
    })
}

fn asset_from_json(action: &str, value: &Value) -> Result<GhReleaseAsset> {
    Ok(GhReleaseAsset {
        id: json_u64(value, "id", action)?,
        name: json_string(value, "name", action)?,
        browser_download_url: json_string(value, "browser_download_url", action)?,
    })
}

fn json_u64(value: &Value, field: &str, action: &str) -> Result<u64> {
    value.get(field).and_then(Value::as_u64).ok_or_else(|| {
        EucliReleaseError::Gh(format!(
            "{action} response is missing numeric field `{field}`"
        ))
    })
}

fn json_string(value: &Value, field: &str, action: &str) -> Result<String> {
    value
        .get(field)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| {
            EucliReleaseError::Gh(format!(
                "{action} response is missing string field `{field}`"
            ))
        })
}

/// Percent-encodes one URL path segment, keeping only RFC 3986 unreserved bytes.
fn encode_path_segment(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                encoded.push(char::from(byte));
            }
            _ => {
                encoded.push('%');
                encoded.push(char::from(HEX[usize::from(byte >> 4)]));
                encoded.push(char::from(HEX[usize::from(byte & 0x0F)]));
            }
        }
    }
    encoded
}

/// Percent-encodes every segment of a repository path while keeping `/`.
fn encode_repo_path(path: &str) -> String {
    path.split('/')
        .map(encode_path_segment)
        .collect::<Vec<_>>()
        .join("/")
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    const MOCK_RELEASE_ID: u64 = 500;

    #[derive(Default)]
    struct MockState {
        release: Option<GhRelease>,
        assets: Vec<GhReleaseAsset>,
        next_asset_id: u64,
        fail_upload: bool,
        calls: Vec<String>,
    }

    /// In-memory [`GhRunner`] used to exercise the high-level helpers.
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

        fn with_existing_release(release: GhRelease, assets: Vec<GhReleaseAsset>) -> Self {
            Self {
                state: RefCell::new(MockState {
                    release: Some(release),
                    assets,
                    next_asset_id: 1000,
                    ..MockState::default()
                }),
            }
        }

        fn fail_upload(&self) {
            self.state.borrow_mut().fail_upload = true;
        }

        fn calls(&self) -> Vec<String> {
            self.state.borrow().calls.clone()
        }
    }

    impl GhRunner for MockGhRunner {
        fn check_auth(&self) -> Result<()> {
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
                id: MOCK_RELEASE_ID,
                tag_name: tag.to_string(),
                html_url: format!("https://github.com/{owner}/{repo}/releases/tag/{tag}"),
                upload_url: format!(
                    "https://uploads.github.com/repos/{owner}/{repo}/releases/{MOCK_RELEASE_ID}/assets{{?name,label}}"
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
            if state.fail_upload {
                return Err(EucliReleaseError::Gh(
                    "simulated upload failure".to_string(),
                ));
            }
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
            let matches = state
                .release
                .as_ref()
                .is_some_and(|release| release.id == release_id);
            if matches {
                state.release = None;
                state.assets.clear();
                Ok(())
            } else {
                Err(EucliReleaseError::Gh(format!(
                    "release {release_id} not found"
                )))
            }
        }

        fn delete_tag(&self, _owner: &str, _repo: &str, tag: &str) -> Result<()> {
            self.state
                .borrow_mut()
                .calls
                .push(format!("delete_tag:{tag}"));
            Ok(())
        }

        fn delete_release_asset(&self, _owner: &str, _repo: &str, asset_id: u64) -> Result<()> {
            let mut state = self.state.borrow_mut();
            state.calls.push(format!("delete_asset:{asset_id}"));
            let before = state.assets.len();
            state.assets.retain(|asset| asset.id != asset_id);
            if state.assets.len() == before {
                return Err(EucliReleaseError::Gh(format!(
                    "release asset {asset_id} not found"
                )));
            }
            Ok(())
        }

        fn get_repo_file(
            &self,
            _owner: &str,
            _repo: &str,
            _path: &str,
            _branch: &str,
        ) -> Result<Option<RemoteFile>> {
            unimplemented!("repository file reads are not used by release-flow tests")
        }

        #[allow(clippy::too_many_arguments)]
        fn put_repo_file(
            &self,
            _owner: &str,
            _repo: &str,
            _path: &str,
            _branch: &str,
            _message: &str,
            _content: &str,
            _sha: Option<&str>,
        ) -> Result<String> {
            unimplemented!("repository file writes are not used by release-flow tests")
        }
    }

    fn existing_release(id: u64, tag: &str) -> GhRelease {
        GhRelease {
            id,
            tag_name: tag.to_string(),
            html_url: format!("https://github.com/owner/repo/releases/tag/{tag}"),
            upload_url: format!(
                "https://uploads.github.com/repos/owner/repo/releases/{id}/assets{{?name,label}}"
            ),
        }
    }

    fn existing_asset(id: u64, name: &str) -> GhReleaseAsset {
        GhReleaseAsset {
            id,
            name: name.to_string(),
            browser_download_url: format!(
                "https://github.com/owner/repo/releases/download/vapp-1.0.0/{name}"
            ),
        }
    }

    fn asset_input(asset_name: &str, force: bool) -> EnsureAssetInput {
        EnsureAssetInput {
            tag: "vapp-1.0.0".to_string(),
            name: "App 1.0.0".to_string(),
            body: "Release notes".to_string(),
            asset_name: asset_name.to_string(),
            asset_path: PathBuf::from(asset_name),
            force,
        }
    }

    #[test]
    fn ensure_release_asset_creates_release_and_uploads_asset() {
        let gh = MockGhRunner::new();
        let uploaded =
            ensure_release_asset(&gh, "owner", "repo", &asset_input("app.zip", false)).unwrap();

        assert!(uploaded.created_release);
        assert_eq!(uploaded.release_id, MOCK_RELEASE_ID);
        assert_eq!(uploaded.tag, "vapp-1.0.0");
        assert_eq!(uploaded.uploaded_asset_id, 1000);
        assert_eq!(
            uploaded.release_url,
            "https://github.com/owner/repo/releases/tag/vapp-1.0.0"
        );
        assert_eq!(
            uploaded.asset_url,
            "https://github.com/owner/repo/releases/download/vapp-1.0.0/app.zip"
        );

        let calls = gh.calls();
        assert!(calls.contains(&"get_release_by_tag:vapp-1.0.0".to_string()));
        assert!(calls.contains(&"create_release:vapp-1.0.0".to_string()));
        assert!(calls.contains(&"upload:vapp-1.0.0:app.zip:clobber=false".to_string()));
    }

    #[test]
    fn ensure_release_asset_rejects_existing_asset_without_force() {
        let gh = MockGhRunner::with_existing_release(
            existing_release(7, "vapp-1.0.0"),
            vec![existing_asset(11, "app.zip")],
        );

        let error =
            ensure_release_asset(&gh, "owner", "repo", &asset_input("app.zip", false)).unwrap_err();
        assert!(matches!(error, EucliReleaseError::Validation(_)));
        assert!(error.to_string().contains("already exists"));
        assert!(error.to_string().contains("--force"));

        let calls = gh.calls();
        assert!(!calls.iter().any(|call| call.starts_with("upload:")));
        assert!(!calls.iter().any(|call| call.starts_with("delete_release:")));
        assert_eq!(gh.state.borrow().assets.len(), 1);
    }

    #[test]
    fn ensure_release_asset_force_overwrites_existing_asset() {
        let gh = MockGhRunner::with_existing_release(
            existing_release(7, "vapp-1.0.0"),
            vec![existing_asset(11, "app.zip")],
        );

        let uploaded =
            ensure_release_asset(&gh, "owner", "repo", &asset_input("app.zip", true)).unwrap();
        assert!(!uploaded.created_release);
        assert_eq!(uploaded.release_id, 7);
        assert_eq!(uploaded.uploaded_asset_id, 1000);
        assert_eq!(
            uploaded.asset_url,
            "https://github.com/owner/repo/releases/download/vapp-1.0.0/app.zip"
        );

        let state = gh.state.borrow();
        assert_eq!(state.assets.len(), 1);
        assert_eq!(state.assets[0].id, 1000);
        assert_eq!(state.assets[0].name, "app.zip");
        assert!(state
            .calls
            .contains(&"upload:vapp-1.0.0:app.zip:clobber=true".to_string()));
    }

    #[test]
    fn ensure_release_asset_rolls_back_created_release_when_upload_fails() {
        let gh = MockGhRunner::new();
        gh.fail_upload();

        let error =
            ensure_release_asset(&gh, "owner", "repo", &asset_input("app.zip", false)).unwrap_err();
        assert!(matches!(error, EucliReleaseError::Gh(_)));
        assert!(error.to_string().contains("simulated upload failure"));

        let state = gh.state.borrow();
        assert!(state.release.is_none());
        assert!(state.assets.is_empty());
        assert!(state
            .calls
            .contains(&format!("delete_release:{MOCK_RELEASE_ID}")));
        assert!(state.calls.contains(&"delete_tag:vapp-1.0.0".to_string()));
    }

    #[test]
    fn cleanup_uploaded_release_deletes_created_release_and_tag() {
        let gh = MockGhRunner::with_existing_release(
            existing_release(MOCK_RELEASE_ID, "vapp-1.0.0"),
            Vec::new(),
        );
        let uploaded = UploadedRelease {
            release_id: MOCK_RELEASE_ID,
            tag: "vapp-1.0.0".to_string(),
            created_release: true,
            uploaded_asset_id: 1000,
            release_url: "https://github.com/owner/repo/releases/tag/vapp-1.0.0".to_string(),
            asset_url: "https://github.com/owner/repo/releases/download/vapp-1.0.0/app.zip"
                .to_string(),
        };

        cleanup_uploaded_release(&gh, "owner", "repo", &uploaded).unwrap();

        let state = gh.state.borrow();
        assert!(state.release.is_none());
        assert!(state
            .calls
            .contains(&format!("delete_release:{MOCK_RELEASE_ID}")));
        assert!(state.calls.contains(&"delete_tag:vapp-1.0.0".to_string()));
        assert!(!state
            .calls
            .iter()
            .any(|call| call.starts_with("delete_asset:")));
    }

    #[test]
    fn cleanup_uploaded_release_deletes_only_uploaded_asset_for_existing_release() {
        let gh = MockGhRunner::with_existing_release(
            existing_release(7, "vapp-1.0.0"),
            vec![existing_asset(42, "app.zip")],
        );
        let uploaded = UploadedRelease {
            release_id: 7,
            tag: "vapp-1.0.0".to_string(),
            created_release: false,
            uploaded_asset_id: 42,
            release_url: "https://github.com/owner/repo/releases/tag/vapp-1.0.0".to_string(),
            asset_url: "https://github.com/owner/repo/releases/download/vapp-1.0.0/app.zip"
                .to_string(),
        };

        cleanup_uploaded_release(&gh, "owner", "repo", &uploaded).unwrap();

        let state = gh.state.borrow();
        assert!(state.release.is_some());
        assert!(state.assets.is_empty());
        assert!(state.calls.contains(&"delete_asset:42".to_string()));
        assert!(!state
            .calls
            .iter()
            .any(|call| call.starts_with("delete_release:")));
    }

    #[cfg(windows)]
    #[test]
    fn run_gh_spawns_cmd_shim_with_query_arguments_and_piped_stdin() {
        use std::fs;
        use std::sync::Mutex;

        static ENV_LOCK: Mutex<()> = Mutex::new(());
        let _lock = ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        let dir = tempfile::tempdir().unwrap();
        let shim = dir.path().join("gh shim.cmd");
        fs::write(
            &shim,
            "@echo off\r\nset \"INPUT=\"\r\nset /p INPUT=\r\necho ARGS:%*\r\necho INPUT:%INPUT%\r\n",
        )
        .unwrap();
        std::env::set_var(EUCLI_RELEASE_GH_BIN_ENV, &shim);

        let output = run_gh(
            &[
                "api",
                "repos/owner/repo/contents/catalog.json?ref=main",
                "-f",
                "state=open",
            ],
            Some(b"line-from-stdin\n"),
        );

        std::env::remove_var(EUCLI_RELEASE_GH_BIN_ENV);
        let output = output.expect("the .cmd shim should spawn and exit");
        assert!(
            output.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            stdout.contains("repos/owner/repo/contents/catalog.json?ref=main"),
            "{stdout}"
        );
        assert!(stdout.contains("state=open"), "{stdout}");
        assert!(stdout.contains("INPUT:line-from-stdin"), "{stdout}");
    }

    #[test]
    fn encode_path_segment_escapes_reserved_characters() {
        assert_eq!(encode_path_segment("v1.0.0"), "v1.0.0");
        assert_eq!(encode_path_segment("app/v1.0.0"), "app%2Fv1.0.0");
        assert_eq!(encode_path_segment("a b+c"), "a%20b%2Bc");
        assert_eq!(encode_repo_path("catalogs/main.json"), "catalogs/main.json");
        assert_eq!(
            encode_repo_path("my catalogs/main.json"),
            "my%20catalogs/main.json"
        );
    }
}

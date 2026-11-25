# T03 — Implement Multi-Target Config & `gh` CLI Backend (`src/config.rs`, `src/gh.rs`)

## Objective
Implement `src/config.rs` and `src/gh.rs` completely according to `docs/ARCHITECTURE.md` (Sections 2 & 3) and the exact public types/signatures already declared in those files.

## Scope
**ONLY edit `src/config.rs` and `src/gh.rs`.** Do NOT modify any other file.

## Functional Requirements

### Part A: `src/config.rs`
1. **`resolve_config_path(explicit: Option<&Path>) -> Result<PathBuf>`**
   - Priority 1: `explicit` if `Some(p)`.
   - Priority 2: `EUCLI_RELEASE_CONFIG` env var if non-empty after trim.
   - Priority 3: `<config_dir>/config.toml`, where `<config_dir>` is `EUCLI_RELEASE_CONFIG_DIR` (if non-empty) else `dirs::config_dir()?.join("eucli-release")`.
2. **`load_config(path: &Path) -> Result<ReleaseConfig>`**
   - If `!path.exists()`, return `Ok(ReleaseConfig::default())`.
   - Parse TOML; validate each target (`owner`, `repo`, `branch`, `catalog_file`, `tag_template` non-empty; target name passes `common::is_safe_id`).
   - If `default_target` is `Some(ref name)` and `!targets.contains_key(name)`, return `Err(EucliReleaseError::Config(...))`.
3. **`save_config(path: &Path, config: &ReleaseConfig) -> Result<()>`**
   - Create parent dirs automatically, serialize with `toml::to_string_pretty`, write UTF-8 file.
4. **`resolve_target<'a>(config: &'a ReleaseConfig, name: Option<&str>) -> Result<(&'a str, &'a TargetConfig)>`**
   - Pick explicit `name` if `Some(n)`, else `config.default_target.as_deref()`, else if `config.targets.len() == 1` pick the sole target, else return `Err(EucliReleaseError::TargetNotFound(...))`.
   - Look up in `config.targets`; if missing return `Err(EucliReleaseError::TargetNotFound(...))`.
5. **`add_target`, `remove_target`, `set_default_target`**
   - Validate target name (`common::is_safe_id`) and non-empty `owner`/`repo`/`branch`/`catalog_file`/`tag_template`.
   - When adding: if `set_default` OR `config.default_target.is_none()`, set `config.default_target = Some(name.to_string())`.
   - When removing: if removed target was `default_target`, clear `default_target` to `None`.
   - Persist via `save_config`.

### Part B: `src/gh.rs`
1. **`CliGhRunner` implementing `GhRunner`**:
   - Helper `run_gh(args: &[&str], stdin_bytes: Option<&[u8]>) -> Result<Output>`:
     - Spawns `Command::new("gh").args(args)`. If `gh` fails to spawn (`ErrorKind::NotFound`), return clear `EucliReleaseError::Gh("gh CLI not found in PATH; install GitHub CLI and run `gh auth login`".into())`.
     - If `stdin_bytes` is `Some`, pipe stdin and write bytes cleanly before waiting.
   - `check_auth`: runs `gh auth status`. On non-zero exit, return `EucliReleaseError::Gh(...)` instructing user to run `gh auth login`.
   - `get_release_by_tag`: runs `gh api repos/{owner}/{repo}/releases/tags/{tag}` (URL-encode tag safely). If exit non-zero and stderr/stdout indicates HTTP 404 (`404` / `Not Found`), return `Ok(None)`. Otherwise parse `id`, `tag_name`, `html_url`, `upload_url`.
   - `create_release`: runs `gh api -X POST repos/{owner}/{repo}/releases --input -` with JSON `{ "tag_name": tag, "name": name, "body": body, "draft": false, "prerelease": false }`.
   - `list_release_assets`: paginate `page = 1..=10` (`per_page=100`) on `repos/{owner}/{repo}/releases/{release_id}/assets`; stop when batch `< 100`.
   - `upload_release_asset`: runs `gh release upload <tag> <asset_path> --repo <owner>/<repo>` (adding `"--clobber"` when `clobber == true`).
   - `delete_release`: `gh api -X DELETE repos/{owner}/{repo}/releases/{release_id}`.
   - `delete_tag`: `gh api -X DELETE repos/{owner}/{repo}/git/refs/tags/{encoded_tag}` (treat 404 as `Ok(())`).
   - `delete_release_asset`: `gh api -X DELETE repos/{owner}/{repo}/releases/assets/{asset_id}`.
   - `get_repo_file`: `gh api repos/{owner}/{repo}/contents/{encoded_path}?ref={encoded_branch}`. On 404 return `Ok(None)`. Verify `encoding == "base64"`, strip whitespace from `content`, decode standard base64 into UTF-8 string, return `Ok(Some(RemoteFile { content, sha }))`.
   - `put_repo_file`: base64-encode `content.as_bytes()`, send JSON `{ message, content: b64, branch, sha? }` to `gh api -X PUT repos/{owner}/{repo}/contents/{encoded_path} --input -`. If GitHub returns HTTP 409 (`409` / `Conflict` / `does not match`), return `Err(EucliReleaseError::Conflict(...))`! Otherwise extract `commit.html_url`.

2. **High-level release helpers (`ensure_release_asset`, `cleanup_uploaded_release`)**:
   - `ensure_release_asset`:
     1. Call `gh.get_release_by_tag(owner, repo, &input.tag)?`.
     2. If `None`, call `gh.create_release(...)`, mark `created_release = true`.
     3. Call `gh.list_release_assets(owner, repo, release.id)?`.
     4. If an asset with `name == input.asset_name` already exists and `!input.force`, return error refusing overwrite (and if `created_release` was true, clean up).
     5. Call `gh.upload_release_asset(owner, repo, &input.tag, &input.asset_path, input.force)`.
        - If upload fails and `created_release == true`: clean up created release + tag before returning error.
     6. Re-list assets to locate the uploaded asset (`name == input.asset_name`) to capture `uploaded_asset_id` and `browser_download_url`.
     7. Return `UploadedRelease`.
   - `cleanup_uploaded_release`:
     - If `uploaded.created_release && uploaded.release_id > 0`: delete release AND delete tag (collect errors from both so one failure doesn't skip the other).
     - Else if `uploaded.uploaded_asset_id > 0`: delete uploaded release asset.

## Unit Tests Required
- In `src/config.rs`: load missing config, add/remove/set-default targets, TOML round-trip, default target resolution, validation errors on invalid target names or dangling `default_target`.
- In `src/gh.rs`: implement a `MockGhRunner` (using `RefCell`) and test:
  - `ensure_release_asset` creating a new release + uploading asset.
  - `ensure_release_asset` reusing existing release, rejecting duplicate asset when `force == false`, overwriting when `force == true`.
  - `ensure_release_asset` rollback (deletes created release + tag when upload fails).
  - `cleanup_uploaded_release` for newly created release vs existing release asset.

## Verification
```powershell
cargo test config
cargo test gh
cargo clippy --all-targets -- -D warnings
```
Note: annotate `put_repo_file` in `GhRunner` (and its impl) with `#[allow(clippy::too_many_arguments)]` so `clippy -D warnings` passes cleanly.
All tests MUST pass with zero warnings in `src/config.rs` and `src/gh.rs`.

## Git Commit
Stage `src/config.rs` and `src/gh.rs`, commit with message:
`feat(config,gh): implement multi-target config and gh CLI backend`

# T09 — Strip FastWindow Domain Code, Enforce Pure Portable Config & Extend `GhRunner` (`eucli-release-cli`)

## Objective
Refactor `eucli-release-cli` to become 100% business-agnostic and pure portable according to `docs/ARCHITECTURE.md` (v2):
1. Remove all FastWindow-specific modules (`src/manifest.rs`, `src/deps.rs`, `src/packager.rs`, `src/verify.rs`, `src/catalog.rs`) and drop unused `dirs` and `zip` crates from `Cargo.toml`.
2. Clean up `src/error.rs` and `src/common.rs` (remove FastWindow-specific `CatalogIcon`, `STORE_ICON_DIR`, `store_icon_package_path`, `build_catalog_icon`, `read_version`).
3. Implement pure portable `src/config.rs` with split `release_repo` / `index_repo` and `IndexMode` (`AggregateArray`, `PerItemFile`, `None`).
4. Extend `src/gh.rs` with `delete_repo_file` (for `per-item-file` unpublish) and multi-asset `ensure_release_assets` / `cleanup_uploaded_release`.
5. Put clean compile-ready stubs in `src/index.rs`, `src/ops.rs`, and `src/cli.rs` (and remove old FastWindow-coupled `tests/cli_integration.rs` so T11 replaces it cleanly) so `T10` (`src/index.rs`) and `T11` (`src/ops.rs` + `src/cli.rs` + `tests/cli_integration.rs`) build cleanly without conflicts.

Read `docs/ARCHITECTURE.md` thoroughly before making edits.

## Scope
Edit/create/delete ONLY:
- `Cargo.toml`, `Cargo.lock`
- Delete: `src/manifest.rs`, `src/deps.rs`, `src/packager.rs`, `src/verify.rs`, `src/catalog.rs`, `tests/cli_integration.rs`
- Edit: `src/lib.rs`, `src/error.rs`, `src/common.rs`, `src/config.rs`, `src/gh.rs`, `src/ops.rs`, `src/cli.rs`
- Create stub: `src/index.rs`

## Detailed Requirements

### 1. `Cargo.toml`
- Dependencies: `clap` (`derive`), `serde` (`derive`), `serde_json`, `toml`, `thiserror`, `sha2`, `hex`, `base64`, `time` (`formatting`).
- Dev-dependencies: `tempfile`.
- Remove `dirs` and `zip`.

### 2. `src/error.rs`
Clean generic `EucliReleaseError`:
- `Validation(String)`
- `Config(String)`
- `TargetNotFound(String)`
- `Index(String)`
- `Gh(String)`
- `Conflict(String)`
- `ExeDirNotFound` (`"cannot determine executable directory for portable config"`)
- `Io { context: String, #[source] source: std::io::Error }`

### 3. `src/common.rs`
Keep ONLY generic utilities + their unit tests:
- `ArtifactFacts { pub path: PathBuf, pub file_name: String, pub size_bytes: u64, pub sha256: String }`
- `is_safe_id`, `parse_semver_strict`, `compare_semver_strict`, `normalize_relative_path`, `sha256_file_hex`, `artifact_facts`, `now_rfc3339_utc`, `render_tag`, `parse_owner_repo(spec: &str) -> Result<(String, String)>` (validates `"owner/repo"` with two non-empty segments, no spaces/extra slashes), `resolve_executable_in_path` (keeping Windows `.exe`/`.cmd`/`.bat` shim support + its tests!).
- Remove `CatalogIcon`, `STORE_ICON_DIR`, `CATALOG_ICON_MAX_DATA_URL_LEN`, `store_icon_package_path`, `build_catalog_icon`, `read_version`.

### 4. `src/config.rs` (FULL IMPLEMENTATION + UNIT TESTS)
- Pure portable `resolve_config_path(explicit: Option<&Path>) -> Result<PathBuf>`:
  - If `Some(p)` -> `Ok(p.to_path_buf())`.
  - Else -> `std::env::current_exe()?.parent().ok_or(ExeDirNotFound)?.join("config.toml")`.
  - **NO `%APPDATA%`, NO `dirs`, NO `EUCLI_RELEASE_CONFIG` / `EUCLI_RELEASE_CONFIG_DIR` env vars.**
- `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)] #[serde(rename_all = "kebab-case")] pub enum IndexMode { AggregateArray, PerItemFile, None }`
- `TargetConfig` struct matching `docs/ARCHITECTURE.md` Section 2 with clean helper methods:
  - `pub fn effective_index_owner(&self) -> &str` (returns `index_owner` if `Some`, else `&self.release_owner`)
  - `pub fn effective_index_repo(&self) -> &str` (returns `index_repo` if `Some`, else `&self.release_repo`)
- Validation in `validate_target`:
  - `release_owner`, `release_repo`, `tag_template`, `index_branch` non-empty.
  - If `index_owner`/`index_repo` is `Some`, must be non-empty.
  - When `IndexMode::AggregateArray`: `index_file` must be `Some` and pass `normalize_relative_path`; `array_field` and `id_field` non-empty.
  - When `IndexMode::PerItemFile`: `index_file_template` must be `Some`, non-empty, and contain `"{id}"`.
- Full CRUD: `load_config`, `save_config`, `resolve_target`, `add_target`, `remove_target`, `set_default_target`.

### 5. `src/gh.rs` (EXTEND EXISTING IMPLEMENTATION + UNIT TESTS)
- Keep existing Windows `.cmd`/`.bat` shim resolution and `EUCLI_RELEASE_GH_BIN` override.
- Add to `GhRunner` trait & `CliGhRunner`:
  - `#[allow(clippy::too_many_arguments)]` on `put_repo_file` and `delete_repo_file`.
  - `fn delete_repo_file(&self, owner: &str, repo: &str, path: &str, branch: &str, message: &str, sha: &str) -> Result<String>;`
    - Calls `gh api -X DELETE repos/{owner}/{repo}/contents/{encoded_path} --input -` with `{ "message": message, "sha": sha, "branch": branch }`.
    - On 409 Conflict -> `EucliReleaseError::Conflict`. Returns `commit.html_url`.
- Add multi-asset upload support:
  - `EnsureAssetsInput { pub tag: String, pub name: String, pub body: String, pub assets: Vec<AssetUploadSpec>, pub force: bool }` where `AssetUploadSpec { pub asset_name: String, pub asset_path: PathBuf }`
  - `UploadedAsset { pub id: u64, pub name: String, pub browser_download_url: String }`
  - `UploadedRelease { pub release_id: u64, pub tag: String, pub created_release: bool, pub uploaded_assets: Vec<UploadedAsset>, pub release_url: String }`
  - `pub fn ensure_release_assets<R: GhRunner>(gh: &R, owner: &str, repo: &str, input: &EnsureAssetsInput) -> Result<UploadedRelease>`:
    - Rejects empty `input.assets` or duplicate `asset_name`s.
    - Checks existing assets before uploading any; if any collides and `!input.force`, refuses before uploading (cleaning up freshly created release if needed).
    - Uploads assets sequentially; if any upload fails, rolls back freshly created release + tag OR deletes already-uploaded assets from this call!
  - `pub fn cleanup_uploaded_release<R: GhRunner>(gh: &R, owner: &str, repo: &str, uploaded: &UploadedRelease) -> Result<()>`:
    - If `created_release`: deletes release + tag.
    - Else: deletes every asset in `uploaded.uploaded_assets`.

### 6. `src/index.rs` Stub (exact public interface for T10)
Declare exact public types and `todo!()` stub functions:
- `UploadedAssetMeta { pub name: String, #[serde(rename = "downloadUrl")] pub download_url: String, pub sha256: String, #[serde(rename = "sizeBytes")] pub size_bytes: u64 }` (`Debug, Clone, PartialEq, Eq, Serialize, Deserialize`)
- `ReleaseContext { pub id: String, pub version: String, pub tag: String, pub release_url: String, pub generated_at: String, pub assets: Vec<UploadedAssetMeta> }`
- `RemovedIndexItem { pub id: String, pub version: Option<String>, pub entry: serde_json::Value }`
- Functions:
  - `pub fn render_entry_template(template: &serde_json::Value, ctx: &ReleaseContext) -> Result<serde_json::Value>`
  - `pub fn build_default_entry(ctx: &ReleaseContext, name: Option<&str>, description: Option<&str>) -> serde_json::Value`
  - `pub fn render_per_item_path(template: &str, id: &str, version: &str) -> Result<String>`
  - `pub fn assert_aggregate_version_policy(existing: Option<&serde_json::Value>, target: &TargetConfig, id: &str, new_version: &str) -> Result<()>`
  - `pub fn upsert_aggregate_index(existing: Option<&serde_json::Value>, target: &TargetConfig, id: &str, new_version: &str, entry: serde_json::Value, generated_at: &str) -> Result<serde_json::Value>`
  - `pub fn remove_aggregate_index(existing: &serde_json::Value, target: &TargetConfig, id: &str, generated_at: &str) -> Result<(serde_json::Value, RemovedIndexItem)>`
  - `pub fn assert_per_item_version_policy(existing: Option<&serde_json::Value>, target: &TargetConfig, id: &str, new_version: &str) -> Result<()>`

### 7. `src/ops.rs` & `src/cli.rs` Stubs
- `src/ops.rs`: empty stub module (for T11).
- `src/cli.rs`: `run_from_args` stub returning 0 (for T11).
- `src/lib.rs`: export `cli`, `common`, `config`, `error`, `gh`, `index`, `ops`.

## Verification
```powershell
cargo fmt --check
cargo test
cargo clippy --all-targets -- -D warnings
```
All 3 commands MUST pass with zero warnings.

## Git Commit
Stage explicit modified/deleted/created paths and commit with message:
`refactor: strip FastWindow domain code and generalize config and gh backend`

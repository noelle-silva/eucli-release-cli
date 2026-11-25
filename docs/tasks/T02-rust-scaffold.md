# T02 — Rust Crate Scaffold, Shared Common Module & Interfaces (`eucli-release-cli`)

## Objective
Initialize the Rust crate for `eucli-release` with `Cargo.toml`, `src/error.rs`, a **fully implemented and tested** `src/common.rs`, and compile-ready module stubs (`config.rs`, `gh.rs`, `manifest.rs`, `deps.rs`, `catalog.rs`, `packager.rs`, `verify.rs`, `ops.rs`, `cli.rs`) with exact shared types and public signatures so Phase 3 tasks (`T03`, `T04`, `T05`, `T06`) can run in parallel with **zero merge conflicts**.

Read `docs/ARCHITECTURE.md` thoroughly first.

## Files to Create

### 1. `Cargo.toml`
- `[package]`
  - `name = "eucli-release-cli"`
  - `version = "0.1.0"`
  - `edition = "2021"`
- `[[bin]]`
  - `name = "eucli-release"`
  - `path = "src/main.rs"`
- `[dependencies]`
  - `clap = { version = "4", features = ["derive"] }`
  - `serde = { version = "1", features = ["derive"] }`
  - `serde_json = "1"`
  - `toml = "0.8"`
  - `dirs = "5"`
  - `thiserror = "2"`
  - `sha2 = "0.10"`
  - `hex = "0.4"`
  - `base64 = "0.22"`
  - `zip = { version = "2", default-features = false, features = ["deflate"] }`
  - `time = { version = "0.3", features = ["formatting"] }`
  - `tempfile = "3"`

### 2. `src/error.rs`
Define `pub type Result<T> = std::result::Result<T, EucliReleaseError>;` and `#[derive(Debug, thiserror::Error)] pub enum EucliReleaseError`:
- `#[error("validation error: {0}")] Validation(String)`
- `#[error("config error: {0}")] Config(String)`
- `#[error("target not found: {0}")] TargetNotFound(String)`
- `#[error("manifest error: {0}")] Manifest(String)`
- `#[error("catalog error: {0}")] Catalog(String)`
- `#[error("package error: {0}")] Package(String)`
- `#[error("verification failed: {0}")] Verification(String)`
- `#[error("gh CLI error: {0}")] Gh(String)`
- `#[error("conflict updating remote catalog: {0}")] Conflict(String)`
- `#[error("cannot determine default config directory")] ConfigDirNotFound`
- `#[error("io error ({context}): {source}")] Io { context: String, #[source] source: std::io::Error }`

### 3. `src/common.rs` (FULL IMPLEMENTATION + UNIT TESTS)
Implement and export:
- `pub const CATALOG_ICON_MAX_DATA_URL_LEN: usize = 200_000;`
- `pub const STORE_ICON_DIR: &str = "assets";`
- `pub struct CatalogIcon { #[serde(rename = "type")] pub icon_type: String, #[serde(rename = "dataUrl")] pub data_url: String }` (`Debug, Clone, PartialEq, Eq, Serialize, Deserialize`)
- `pub struct ArtifactFacts { pub path: PathBuf, pub file_name: String, pub size_bytes: u64, pub sha256: String }` (`Debug, Clone, PartialEq, Eq, Serialize`)
- `pub fn is_safe_id(value: &str) -> bool` — trimmed non-empty, all chars `[A-Za-z0-9_-]`.
- `pub fn parse_semver_strict(raw: &str) -> Option<String>` — trimmed `x.y.z` where each segment is `"0"` or starts with `'1'..='9'` followed by ASCII digits.
- `pub fn compare_semver_strict(left: &str, right: &str) -> Result<std::cmp::Ordering>`
- `pub fn normalize_relative_path(value: &str, field: &str) -> Result<String>` — trim, replace `\` with `/`, reject empty, leading `/`, Windows drive prefix (`^[A-Za-z]:`), and segments `""`, `"."`, `".."`.
- `pub fn store_icon_package_path(icon_relative: &str) -> String` — `"assets/<basename>"` using forward slash.
- `pub fn sha256_file_hex(path: &Path) -> Result<String>` — streaming SHA-256 lowercase hex.
- `pub fn read_version(root: &Path, version_source: &str) -> Result<String>`
- `pub fn build_catalog_icon(root: &Path, icon_rel: &str) -> Result<CatalogIcon>`
- `pub fn artifact_facts(artifact_path: &Path) -> Result<ArtifactFacts>`
- `pub fn now_rfc3339_utc() -> String` — using `time::OffsetDateTime::now_utc().format(&time::format_description::well_known::Rfc3339)`
- `pub fn render_tag(template: &str, id: &str, version: &str) -> String` — replaces `{id}` and `{version}`.

Include thorough unit tests in `src/common.rs` covering every function and edge case (leading zeros in semver, unsafe relative paths, icon too large / empty / unsupported ext, sha256 accuracy, versionSource errors).

### 4. `src/lib.rs`
Export all modules:
```rust
pub mod catalog;
pub mod cli;
pub mod common;
pub mod config;
pub mod deps;
pub mod error;
pub mod gh;
pub mod manifest;
pub mod ops;
pub mod packager;
pub mod verify;
```

### 5. Exact Shared Types & Stub Signatures in Remaining Modules
Create each file with its exact public types and `todo!()` stub functions (with `#[allow(unused_variables)]` where needed so `cargo check` has zero warnings):

- **`src/config.rs`**:
  - `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)] #[serde(rename_all = "kebab-case")] pub enum CatalogFormat { FastWindowV2, GenericV1 }`
  - `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct TargetConfig { pub owner: String, pub repo: String, #[serde(default = "default_branch")] pub branch: String, #[serde(default = "default_catalog_file")] pub catalog_file: String, #[serde(default = "default_catalog_format")] pub catalog_format: CatalogFormat, #[serde(default = "default_tag_template")] pub tag_template: String }`
  - `#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)] pub struct ReleaseConfig { #[serde(default)] pub default_target: Option<String>, #[serde(default)] pub targets: BTreeMap<String, TargetConfig> }`
  - Functions:
    - `pub fn resolve_config_path(explicit: Option<&Path>) -> Result<PathBuf>`
    - `pub fn load_config(path: &Path) -> Result<ReleaseConfig>`
    - `pub fn save_config(path: &Path, config: &ReleaseConfig) -> Result<()>`
    - `pub fn resolve_target<'a>(config: &'a ReleaseConfig, name: Option<&str>) -> Result<(&'a str, &'a TargetConfig)>`
    - `pub fn add_target(path: &Path, name: &str, target: TargetConfig, set_default: bool) -> Result<()>`
    - `pub fn remove_target(path: &Path, name: &str) -> Result<TargetConfig>`
    - `pub fn set_default_target(path: &Path, name: &str) -> Result<()>`

- **`src/gh.rs`**:
  - Structs:
    - `GhRelease { pub id: u64, pub tag_name: String, pub html_url: String, pub upload_url: String }`
    - `GhReleaseAsset { pub id: u64, pub name: String, pub browser_download_url: String }`
    - `RemoteFile { pub content: String, pub sha: String }`
    - `EnsureAssetInput { pub tag: String, pub name: String, pub body: String, pub asset_name: String, pub asset_path: PathBuf, pub force: bool }`
    - `UploadedRelease { pub release_id: u64, pub tag: String, pub created_release: bool, pub uploaded_asset_id: u64, pub release_url: String, pub asset_url: String }`
  - Trait `pub trait GhRunner`:
    - `fn check_auth(&self) -> Result<()>;`
    - `fn get_release_by_tag(&self, owner: &str, repo: &str, tag: &str) -> Result<Option<GhRelease>>;`
    - `fn create_release(&self, owner: &str, repo: &str, tag: &str, name: &str, body: &str) -> Result<GhRelease>;`
    - `fn list_release_assets(&self, owner: &str, repo: &str, release_id: u64) -> Result<Vec<GhReleaseAsset>>;`
    - `fn upload_release_asset(&self, owner: &str, repo: &str, tag: &str, asset_path: &Path, clobber: bool) -> Result<()>;`
    - `fn delete_release(&self, owner: &str, repo: &str, release_id: u64) -> Result<()>;`
    - `fn delete_tag(&self, owner: &str, repo: &str, tag: &str) -> Result<()>;`
    - `fn delete_release_asset(&self, owner: &str, repo: &str, asset_id: u64) -> Result<()>;`
    - `fn get_repo_file(&self, owner: &str, repo: &str, path: &str, branch: &str) -> Result<Option<RemoteFile>>;`
    - `fn put_repo_file(&self, owner: &str, repo: &str, path: &str, branch: &str, message: &str, content: &str, sha: Option<&str>) -> Result<String>;`
  - `pub struct CliGhRunner;` (implements `GhRunner`)
  - High-level helpers:
    - `pub fn ensure_release_asset<R: GhRunner>(gh: &R, owner: &str, repo: &str, input: &EnsureAssetInput) -> Result<UploadedRelease>`
    - `pub fn cleanup_uploaded_release<R: GhRunner>(gh: &R, owner: &str, repo: &str, uploaded: &UploadedRelease) -> Result<()>`

- **`src/manifest.rs`**:
  - `pub const MANIFEST_FILE_NAME: &str = "fw-app.json";`
  - `pub const APP_TYPE_DESKTOP: &str = "desktop-app";`
  - `pub const APP_TYPE_SERVICE: &str = "service-app";`
  - Structs (`Debug, Clone, PartialEq, Eq, Serialize, Deserialize`):
    - `AppCommand { pub id: String, pub title: String }`
    - `ReservedNameExemption { pub name: String, pub reason: String }`
    - `ManifestFacts { pub app_type: String, pub id: String, pub name: String, pub description: String, pub version_source: String, pub executable: String, pub icon: String, pub service: Option<serde_json::Value>, pub commands: Vec<AppCommand>, pub reserved_name_exemptions: Vec<ReservedNameExemption> }`
  - Functions:
    - `pub fn locate_protocol_dir(app_dir: &Path) -> Result<PathBuf>`
    - `pub fn read_manifest_raw(protocol_dir: &Path) -> Result<serde_json::Value>`
    - `pub fn parse_reserved_name_exemptions(value: Option<&serde_json::Value>) -> Result<Vec<ReservedNameExemption>>`
    - `pub fn is_reserved_name_exempted(exemptions: &[ReservedNameExemption], name: &str) -> bool`
    - `pub fn parse_manifest_facts(raw: &serde_json::Value) -> Result<ManifestFacts>`
    - `pub fn load_manifest_facts(protocol_dir: &Path) -> Result<ManifestFacts>`

- **`src/deps.rs`**:
  - Structs (`Debug, Clone, PartialEq, Eq, Serialize`):
    - `DepEntryStatus { Ok, Loose, Drift, Unbound }`
    - `DepEntry { pub package_name: String, pub crate_name: String, pub crate_version: String, pub declared_range: String, pub installed_version: String, pub status: DepEntryStatus, pub suggested_range: Option<String> }`
    - `AppDepStatus { Ok, Loose, Failing, Skipped, Unavailable }`
    - `AppDepReport { pub app_name: String, pub app_dir: String, pub status: AppDepStatus, pub detail: String, pub entries: Vec<DepEntry> }`
  - Functions:
    - `pub fn crate_name_for_npm_package(package_name: &str) -> String`
    - `pub fn minor_of(version: &str) -> Option<String>`
    - `pub fn range_crosses_minor(range: &str) -> bool`
    - `pub fn read_crate_versions(cargo_lock_path: &Path) -> Result<BTreeMap<String, String>>`
    - `pub fn inspect_app_deps(app_name: &str, app_dir: &Path) -> AppDepReport`

- **`src/catalog.rs`**:
  - Structs (`Debug, Clone, PartialEq, Serialize, Deserialize`):
    - `GenericAsset { pub name: String, pub platform: String, #[serde(rename = "downloadUrl")] pub download_url: String, pub sha256: String, #[serde(rename = "sizeBytes")] pub size_bytes: u64 }`
    - `GenericCatalogItem { pub id: String, pub name: String, pub description: String, pub version: String, pub tag: String, pub assets: Vec<GenericAsset> }`
    - `RemovedEntry { pub id: String, pub name: String, pub version: String }`
  - Functions:
    - `pub fn assert_fw_catalog_shape(catalog: &serde_json::Value) -> Result<()>`
    - `pub fn assert_fw_publish_version_policy(catalog: &serde_json::Value, app_id: &str, version: &str) -> Result<()>`
    - `pub fn upsert_fw_app(catalog: &serde_json::Value, app_entry: serde_json::Value, generated_at: &str) -> Result<serde_json::Value>`
    - `pub fn remove_fw_app(catalog: &serde_json::Value, app_id: &str, generated_at: &str) -> Result<(serde_json::Value, RemovedEntry)>`
    - `pub fn assert_generic_catalog_shape(catalog: &serde_json::Value) -> Result<()>`
    - `pub fn assert_generic_publish_version_policy(catalog: &serde_json::Value, item_id: &str, version: &str) -> Result<()>`
    - `pub fn upsert_generic_item(catalog: &serde_json::Value, item: &GenericCatalogItem, generated_at: &str) -> Result<serde_json::Value>`
    - `pub fn remove_generic_item(catalog: &serde_json::Value, item_id: &str, generated_at: &str) -> Result<(serde_json::Value, RemovedEntry)>`
    - `pub fn empty_generic_catalog(generated_at: &str) -> serde_json::Value`

- **`src/packager.rs`**:
  - `#[derive(Debug, Clone, Copy, PartialEq, Eq)] pub enum PackageForm { Archive, Exploded }`
  - `#[derive(Debug, Clone, PartialEq, Eq, Serialize)] #[serde(rename_all = "camelCase")] pub struct PackResult { pub path: PathBuf, pub name: String, pub sha256: Option<String>, pub size_bytes: Option<u64> }`
  - Functions:
    - `pub fn unpack_zip_safe(archive_path: &Path, target_dir: &Path) -> Result<()>`
    - `pub fn pack_zip_dir(source_dir: &Path, target_path: &Path) -> Result<()>`
    - `pub fn overlay_copy_tree(source_dir: &Path, target_dir: &Path) -> Result<()>`
    - `pub fn pack_store_package(app_dir: &Path, raw_zip: &Path, form: PackageForm, out_dir: Option<&Path>) -> Result<PackResult>`

- **`src/verify.rs`**:
  - Structs (`Debug, Clone, PartialEq, Eq, Serialize`):
    - `VerifyCheck { pub name: String, pub ok: bool, #[serde(skip_serializing_if = "Option::is_none")] pub detail: Option<String> }`
    - `CatalogCheckResult { pub id: String, pub version: String, pub sha256: String, #[serde(rename = "downloadUrl")] pub download_url: String }`
    - `VerifyResult { #[serde(rename = "appId")] pub app_id: String, pub version: String, pub artifact: ArtifactFacts, pub checks: Vec<VerifyCheck>, pub catalog: Option<CatalogCheckResult> }`
  - Functions:
    - `pub fn latest_artifact_in_dist(protocol_dir: &Path) -> Result<PathBuf>`
    - `pub fn verify_store_package(app_dir: &Path, zip_path: Option<&Path>, catalog_path: Option<&Path>) -> Result<VerifyResult>`

- **`src/ops.rs`**:
  - Stub module (implemented in T07).
- **`src/cli.rs`**:
  - `pub fn run_from_args<I, T>(args: I) -> i32 where I: IntoIterator<Item = T>, T: Into<std::ffi::OsString> + Clone` (stub returning 0).
- **`src/main.rs`**:
  - Calls `std::process::exit(eucli_release_cli::cli::run_from_args(std::env::args_os()));`

## Verification
```powershell
cargo check --all-targets
cargo test
```
Both MUST pass with zero warnings.

## Git Commit
Stage `Cargo.toml`, `Cargo.lock`, and `src/`, commit on the current branch with message:
`feat: scaffold Rust crate, common utilities, and module interfaces`

# T06 — Implement Store Packager & Offline Verifier (`src/packager.rs`, `src/verify.rs`)

## Objective
Implement `src/packager.rs` and `src/verify.rs` with 100% parity with `buildStorePackage` in `legacy/app-template/fast-window-dev-tool.mjs`, `legacy/modules/fast-window-dev-verify.mjs`, and `docs/ARCHITECTURE.md` (Section 7).

## Scope
**ONLY edit `src/packager.rs` and `src/verify.rs`.** Do NOT modify any other file.

## Parallel-Build Note
During Phase 3, `src/manifest.rs` is being implemented in parallel on another branch (so `crate::manifest::load_manifest_facts` is currently a `todo!()` stub on this branch!).
Therefore:
- In `src/packager.rs` and `src/verify.rs`, call `crate::manifest::*`? **WAIT — NO!** If `src/manifest.rs` is still `todo!()` on this branch, calling `crate::manifest::load_manifest_facts` in unit tests would panic during Phase 3!
- Instead, define a clean private helper `load_local_manifest(app_dir: &Path) -> Result<(PathBuf, ManifestFacts)>` inside `src/packager.rs` (or a small shared helper used by `verify.rs` via `crate::packager::...`) that parses `fw-app.json` directly for T06's tests, OR wait:
  - In `src/packager.rs`, implement `pub(crate) fn read_app_manifest_for_pack(app_dir: &Path) -> Result<(PathBuf, crate::manifest::ManifestFacts)>` (self-contained JSON parser validating required fields: `type`, `id`, `name`, `description`, `versionSource`, `package.windowsExecutable`, `package.icon`, `service` desktop/service consistency, `commands`, `reservedNameExemptions`) so BOTH `packager.rs` and `verify.rs` compile AND pass 100% of their unit tests in complete isolation during Phase 3!
  - In Phase 4 (`T07`), we can optionally swap that call to `crate::manifest::load_manifest_facts` once both branches are merged into `main`.

## Functional Requirements

### Part A: `src/packager.rs`
1. **`unpack_zip_safe(archive_path: &Path, target_dir: &Path) -> Result<()>`**
   - Open archive with `zip::ZipArchive::new`.
   - For every entry:
     - Normalize `\` to `/`, check safety (reject absolute paths `/`, `C:`, `..` traversal — use `entry.enclosed_name()` plus explicit checks).
     - If directory entry (`is_dir()`): `create_dir_all`.
     - If file entry: `create_dir_all` on parent, stream entry contents to destination file.
2. **`pack_zip_dir(source_dir: &Path, target_path: &Path) -> Result<()>`**
   - Recursively collect all regular files under `source_dir`, sorted lexicographically by forward-slash relative path.
   - Create parent dirs of `target_path`.
   - Write ZIP using `zip::ZipWriter` with `SimpleFileOptions::default().compression_method(CompressionMethod::Deflated)`.
3. **`overlay_copy_tree(source_dir: &Path, target_dir: &Path) -> Result<()>`**
   - If `target_dir` exists and is not a directory -> `Err(EucliReleaseError::Package(...))`.
   - Recursively create dirs and copy files from `source_dir` into `target_dir`, **overwriting matching files while preserving all unrelated existing files and directories inside `target_dir`**.
4. **`pack_store_package(app_dir: &Path, raw_zip: &Path, form: PackageForm, out_dir: Option<&Path>) -> Result<PackResult>`**
   - Resolve protocol dir (`<app_dir>/.fast-window-dev-protocol` if `fw-app.json` is there, else `<app_dir>`).
   - Read manifest facts and read concrete version via `common::read_version(app_dir, &manifest.version_source)?`.
   - Verify icon file at `<app_dir>/<manifest.icon>` exists and is a file.
   - Determine output dir:
     - If `out_dir` is `Some(d)`: if relative, resolve relative to `protocol_dir`; if absolute, use directly.
     - If `out_dir` is `None`: `protocol_dir.join("dist")`.
   - Create `tempfile::tempdir()`, unpack `raw_zip` into temp dir via `unpack_zip_safe`.
   - Copy icon file into `<temp_dir>/assets/<icon_basename>` (`common::store_icon_package_path(&manifest.icon)`).
   - Build store `fw-app.json`:
     - `type`, `id`, `name`, optional non-empty `description`, `version`, `package: { windowsExecutable, icon: "assets/<basename>" }`, optional `service` (if `Some`), optional `commands` (only include if `!commands.is_empty()`).
     - Write formatted pretty JSON + `\n` to `<temp_dir>/fw-app.json`.
   - If `form == PackageForm::Exploded`:
     - Call `overlay_copy_tree(temp_dir.path(), &resolved_out_dir)?`.
     - Return `PackResult { path: resolved_out_dir, name: dir_name, sha256: None, size_bytes: None }`.
   - If `form == PackageForm::Archive`:
     - Target file = `resolved_out_dir.join(raw_zip_file_name)`.
     - Call `pack_zip_dir(temp_dir.path(), &target_path)?`.
     - Compute `facts = common::artifact_facts(&target_path)?`.
     - Return `PackResult { path: target_path, name: facts.file_name, sha256: Some(facts.sha256), size_bytes: Some(facts.size_bytes) }`.

### Part B: `src/verify.rs`
1. **`latest_artifact_in_dist(protocol_dir: &Path) -> Result<PathBuf>`**
   - Inspect `<protocol_dir>/dist` directory.
   - Collect all regular files whose name does NOT start with `'.'`.
   - If none exist or dir unreadable -> `Err(EucliReleaseError::Verification(...))`.
   - Sort by `modified` timestamp descending, tie-break by filename ascending, return first path.
2. **`verify_store_package(app_dir: &Path, zip_path: Option<&Path>, catalog_path: Option<&Path>) -> Result<VerifyResult>`**
   - Resolve `protocol_dir`, load manifest facts, read `version` via `common::read_version`.
   - Determine `target_zip`: explicit `zip_path` if `Some`, else `latest_artifact_in_dist(&protocol_dir)?`.
   - Compute `artifact = common::artifact_facts(&target_zip)?`.
   - Unpack `artifact.path` safely into `tempfile::tempdir()`.
   - Run checks in order:
     1. **`packaged-manifest`**: Read `<temp_dir>/fw-app.json`, verify exact match on:
        - `type`, `id`, `name`, `description`
        - `commands` (normalized: absent/`null` in packaged JSON equals empty `[]`; compare trimmed `{ id, title }`)
        - `service` (absent/`null` equals `None`, otherwise exact JSON equality)
        - `package.windowsExecutable`
        - `package.icon == common::store_icon_package_path(&manifest.icon)`
        - `version == expected_version`
     2. **`icon`**: Verify `<temp_dir>/<packaged_icon>` exists and is a non-empty regular file (`size > 0`).
     3. **`windows-executable`**: Verify `<temp_dir>/<manifest.executable>` exists.
     4. **`no-reserved-data-dir`**: If `<temp_dir>/data` exists and `"data"` is NOT listed in `manifest.reserved_name_exemptions`, return `Err(EucliReleaseError::Verification(...))`.
     5. **`catalog-entry`** (only if `catalog_path` is `Some(p)`): Read local catalog JSON, find app entry in `apps` matching `manifest.id`, verify `entry.version == version` and `entry.platforms.windows.sha256` (case-insensitive) == `artifact.sha256`.
   - Return `VerifyResult` with all `checks` recorded.

## Unit Tests Required
- In `src/packager.rs`:
  - Archive packaging writes `assets/<icon>` + store `fw-app.json` (with concrete version, without `versionSource`), computes valid SHA-256.
  - Exploded packaging overlays files into target dir while preserving unrelated existing files/subdirs.
  - Custom relative and absolute `out_dir` handling.
  - Rejects desktop-app with `service`, rejects missing icon, rejects zip path traversal (`../evil`).
- In `src/verify.rs`:
  - Port ALL verification test cases from `legacy/tests/store-ops.test.mjs`: valid package passes, missing commands normalized to `[]`, default dist latest-mtime selection, explicit `--zip` priority, tampered manifest / version mismatch / unrewritten icon path / missing icon / empty icon / missing exe / service mismatch / unexempted `data/` dir rejected, exempted `data/` dir passes, optional local `--catalog` pass and mismatch rejection.

## Verification
```powershell
cargo test packager
cargo test verify
cargo clippy --all-targets
```
All tests MUST pass with zero warnings in `src/packager.rs` and `src/verify.rs`.

## Git Commit
Stage `src/packager.rs` and `src/verify.rs`, commit with message:
`feat(packager,verify): implement store packager and offline verifier`

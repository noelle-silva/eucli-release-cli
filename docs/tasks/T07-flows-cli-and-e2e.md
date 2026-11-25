# T07 — Implement Publish/Unpublish Flows, CLI Wiring, Integration Tests & README (`eucli-release-cli`)

## Objective
Implement `src/ops.rs`, `src/cli.rs`, finalize `src/main.rs`, consolidate `packager.rs`/`verify.rs` to use `crate::manifest::load_manifest_facts`, add comprehensive integration tests in `tests/cli_integration.rs`, and write `README.md`.

Read `docs/ARCHITECTURE.md` (especially Sections 3, 6, 7, 8) and inspect all existing `src/*.rs` modules first.

## Scope
Edit/create ONLY:
- `src/ops.rs`
- `src/cli.rs`
- `src/main.rs`
- `src/packager.rs` & `src/verify.rs` (ONLY to replace any temporary local manifest helper with `crate::manifest::load_manifest_facts` / `crate::manifest::locate_protocol_dir` so manifest validation has a single source of truth)
- `tests/cli_integration.rs`
- `README.md`

## Functional Requirements

### 1. `src/ops.rs`
Implement high-level transactional operations generic over `R: GhRunner`:

1. **`resolve_app_dir_via_eucli_run(app_id: &str) -> Result<PathBuf>`**
   - Spawns `eucli-run path <app_id>` (if `EUCLI_RUN_BIN` env var is set, use that executable path instead of `"eucli-run"` — very convenient for testing!).
   - Validates exit code 0 and non-empty existing directory path.

2. **`publish_fast_window_app<R: GhRunner>(gh: &R, target: &TargetConfig, app_dir: &Path, zip_path: Option<&Path>, force: bool, dry_run: bool) -> Result<PublishResult>`**
   - Ensure `target.catalog_format == CatalogFormat::FastWindowV2`.
   - Locate `protocol_dir`, load `manifest = manifest::load_manifest_facts(&protocol_dir)?`, read `version = common::read_version(app_dir, &manifest.version_source)?`, build `icon = common::build_catalog_icon(app_dir, &manifest.icon)?`.
   - Resolve `zip`: explicit `zip_path` or `verify::latest_artifact_in_dist(&protocol_dir)?`.
   - Run offline `verify::verify_store_package(app_dir, Some(&zip), None)?` BEFORE touching GitHub (fail fast on broken packages!).
   - Compute `artifact = common::artifact_facts(&zip)?`.
   - Call `gh.check_auth()?`.
   - Fetch remote catalog via `gh.get_repo_file(&target.owner, &target.repo, &target.catalog_file, &target.branch)?` (must exist for `fast-window-v2`).
   - Check version policy via `catalog::assert_fw_publish_version_policy(&remote_catalog, &manifest.id, &version)?`.
   - Render `tag = common::render_tag(&target.tag_template, &manifest.id, &version)`.
   - Compute `download_url = format!("https://github.com/{}/{}/releases/download/{}/{}", target.owner, target.repo, tag, artifact.file_name)`.
   - Compute `catalog_url = format!("https://raw.githubusercontent.com/{}/{}/{}/{}", target.owner, target.repo, target.branch, target.catalog_file)`.
   - If `dry_run`: return `PublishResult` with `dry_run: true`, empty `release_url` and `catalog_commit_url` without mutating GitHub!
   - Upload release asset via `gh::ensure_release_asset(...)`.
   - Update remote catalog with up to 3 attempts on `EucliReleaseError::Conflict`:
     - On retry: re-fetch remote catalog, re-check version policy, rebuild `upsert_fw_app`, call `gh.put_repo_file(...)`.
     - If catalog update fails permanently: call `gh::cleanup_uploaded_release(...)` to roll back the release/asset cleanly! If cleanup also fails, include both errors in returned error message.
   - Return `PublishResult`.

3. **`publish_generic_item<R: GhRunner>(gh: &R, target: &TargetConfig, input: &GenericPublishInput) -> Result<PublishResult>`**
   - Ensure `target.catalog_format == CatalogFormat::GenericV1`.
   - Validate `common::is_safe_id(&input.id)` and `common::parse_semver_strict(&input.version)`.
   - Compute `artifact = common::artifact_facts(&input.file)?`.
   - Call `gh.check_auth()?`.
   - Fetch remote catalog (if `None`, initialize via `catalog::empty_generic_catalog(&now)`).
   - Check `catalog::assert_generic_publish_version_policy(...)`.
   - Render `tag`, `download_url`, `catalog_url`.
   - Handle `dry_run` cleanly.
   - Upload release asset + update remote catalog with 409 Conflict retry (up to 3 times) + atomic rollback on failure.

4. **`unpublish_entry<R: GhRunner>(gh: &R, target: &TargetConfig, id: &str, dry_run: bool) -> Result<UnpublishResult>`**
   - Validate `common::is_safe_id(id)`.
   - Call `gh.check_auth()?`.
   - Fetch remote catalog (must exist).
   - Dispatch based on `target.catalog_format`:
     - `FastWindowV2`: `catalog::remove_fw_app`
     - `GenericV1`: `catalog::remove_generic_item`
   - If `dry_run`: return `UnpublishResult { id, removed, dry_run: true, catalog_url, catalog_commit_url: None }`.
   - Else write updated catalog with 409 Conflict retry (up to 3 times) and commit message `format!("Remove {} entry ({})", target.catalog_file, id)`.

### 2. `src/cli.rs` & `src/main.rs`
Implement all subcommands from `docs/ARCHITECTURE.md` Section 8 using `clap` derive:
- Global: `--config <PATH>`, `--target <NAME>`
- `target`:
  - `list [--json]`
  - `show [NAME] [--json]`
  - `add <NAME> --owner <OWNER> --repo <REPO> [--branch main] [--catalog-file catalog.json] [--format fast-window-v2|generic-v1] [--tag-template "v{id}-{version}"] [--default]`
  - `remove <NAME>`
  - `set-default <NAME>`
- `pack --app-dir <DIR> --input <RAW_ZIP> [--form archive|exploded] [--out-dir <DIR>] [--json]`
- `verify (--app-dir <DIR> | --app <ID>) [--zip <ZIP>] [--catalog <LOCAL_CATALOG>] [--json]`
- `publish`:
  - Supports either FastWindow app mode (`--app-dir <DIR>` or `--app <ID>`, optional `--zip <ZIP>`) OR Generic mode (`--id <ID> --version <VER> --file <FILE>` plus optional `--name`, `--description`, `--platform`).
  - Validates mutually exclusive / required flag combinations cleanly.
  - Supports `--force`, `--dry-run`, `--json`.
- `unpublish (--id <ID> | --app-dir <DIR> | --app <ID>) [--dry-run] [--json]`
- `check-deps (--app-dir <DIR> | --registry <PATH>) [--json]`
  - If `--registry <PATH>` is given: supports BOTH `eucli-run` v1 `registry.json` (`{ "version": 1, "repos": { id: { "path": ... } } }`) AND legacy `app-registry.json` (`{ "apps": { id: path } }`)!
  - Exits with code `1` if any app has `AppDepStatus::Failing` or `AppDepStatus::Unavailable`, else `0`.

### 3. Tests
- Unit tests in `src/ops.rs` using a mock `GhRunner`:
  - FastWindow publish end-to-end (success, `--dry-run`, version downgrade rejected before upload, 409 conflict retry succeeds on 2nd try, permanent catalog write failure triggers atomic release rollback!).
  - Generic publish end-to-end (creating brand new catalog when remote file is 404, bumping version, rollback on failure).
  - Unpublish for both `fast-window-v2` and `generic-v1` (live and `--dry-run`).
- Integration tests in `tests/cli_integration.rs` invoking `env!("CARGO_BIN_EXE_eucli-release")`:
  - `target add / list / show / set-default / remove` lifecycle with `--config`.
  - `pack` (archive & exploded) + `verify` (passing & failing cases, including `--catalog`).
  - `check-deps` against both `--app-dir` and `--registry` (both v1 and legacy registry JSON formats).

### 4. `README.md`
Concise usage guide covering installation (`cargo install --path .`), `gh` prerequisite (`gh auth login`), multi-target `config.toml` setup, FastWindow & Generic publish workflows, `pack` / `verify` / `unpublish` / `check-deps` examples, and integration with `eucli-run`.

## Verification
```powershell
cargo test
cargo clippy --all-targets -- -D warnings
cargo build --release
```
All tests and clippy checks MUST pass with zero warnings.

## Git Commit
Stage all modified/created files and commit on the current branch with message:
`feat(cli,ops): wire publish/unpublish flows, CLI, integration tests, and README`

# T11 — Implement Generic Ops, CLI, Integration Tests & README (`eucli-release-cli`)

## Objective
Implement `src/ops.rs`, `src/cli.rs`, `tests/cli_integration.rs`, and update `README.md` for the fully generic, pure portable `eucli-release` CLI according to `docs/ARCHITECTURE.md` (v2).

Read `docs/ARCHITECTURE.md` and inspect `src/config.rs`, `src/gh.rs`, and `src/index.rs` first.

## Scope
Edit/create ONLY:
- `src/ops.rs`
- `src/cli.rs`
- `tests/cli_integration.rs`
- `README.md`

## Functional Requirements

### 1. `src/ops.rs`
Implement transactional operations generic over `R: GhRunner`:
1. **`PublishInput`**:
   - `id: String`, `version: String`, `assets: Vec<PathBuf>` (non-empty), `entry: Option<serde_json::Value>`, `name: Option<String>`, `description: Option<String>`, `tag_override: Option<String>`, `no_index: bool`, `force: bool`, `dry_run: bool`
2. **`PublishResult`** (`Serialize`, `camelCase`):
   - `id`, `version`, `tag`, `release_repo`, `index_repo: Option<String>`, `index_path: Option<String>`, `index_url: Option<String>`, `release_url: Option<String>`, `index_commit_url: Option<String>`, `assets: Vec<UploadedAssetMeta>`, `entry: Option<serde_json::Value>`, `dry_run: bool`
3. **`publish<R: GhRunner>(gh: &R, target: &TargetConfig, input: &PublishInput) -> Result<PublishResult>`**:
   - Validate `is_safe_id(&input.id)` and `parse_semver_strict(&input.version)`.
   - Validate `!input.assets.is_empty()` and collect `artifact_facts` for every asset (reject duplicate filenames).
   - Determine `tag = input.tag_override.unwrap_or_else(|| render_tag(&target.tag_template, &input.id, &input.version))`.
   - Compute deterministic `download_url = format!("https://github.com/{}/{}/releases/download/{}/{}", target.release_owner, target.release_repo, tag, facts.file_name)` for each asset.
   - Determine effective index mode: `IndexMode::None` if `input.no_index`, else `target.index_mode`.
   - Call `gh.check_auth()?`.
   - **Pre-flight index check** (before touching GitHub Releases!):
     - If `AggregateArray`: fetch `index_file`, parse JSON if present, run `index::assert_aggregate_version_policy`.
     - If `PerItemFile`: compute `per_item_path = index::render_per_item_path(...)`, fetch remote file, parse JSON if present, run `index::assert_per_item_version_policy`.
   - Build `ReleaseContext` and render `entry` (via `render_entry_template` if `input.entry` is `Some`, else `build_default_entry`).
   - If `input.dry_run`: return `PublishResult` with `dry_run: true`, `release_url: None`, `index_commit_url: None`, no GitHub writes!
   - Upload release + all assets to `target.release_owner/target.release_repo` via `gh::ensure_release_assets`.
   - If `effective_mode != IndexMode::None`:
     - Update `target.effective_index_owner()/target.effective_index_repo()@target.index_branch` with up to 3 attempts on `EucliReleaseError::Conflict` (re-fetching remote file and re-checking version policy on every retry).
     - Format JSON with `serde_json::to_string_pretty(&next) + "\n"`.
     - Commit message: `format!("Update {} ({} {})", path, input.id, input.version)`.
     - On permanent failure: call `gh::cleanup_uploaded_release(gh, &target.release_owner, &target.release_repo, &uploaded)`! If rollback also fails, report both errors together.
   - Return `PublishResult`.
4. **`unpublish<R: GhRunner>(gh: &R, target: &TargetConfig, id: &str, dry_run: bool) -> Result<UnpublishResult>`**:
   - Validate `is_safe_id(id)` and `target.index_mode != IndexMode::None`.
   - Call `gh.check_auth()?`.
   - `AggregateArray`: fetch remote file (must exist), remove item via `remove_aggregate_index`, if `dry_run` return preview else `put_repo_file` with 409 retry (up to 3 attempts).
   - `PerItemFile`: compute path via `render_per_item_path(tpl, id, "")`, fetch remote file (must exist), parse entry, if `dry_run` return preview else `gh.delete_repo_file(...)` with 409 retry (up to 3 attempts).
5. **`inspect_index<R: GhRunner>(gh: &R, target: &TargetConfig, id: Option<&str>) -> Result<serde_json::Value>`**:
   - Read-only fetch of remote index file (for `AggregateArray`, optionally filter single item when `id` is `Some`; for `PerItemFile`, require `id` is `Some`).

### 2. `src/cli.rs`
Implement all subcommands from `docs/ARCHITECTURE.md` Section 6:
- Global: `--config <PATH>`, `--target <NAME>`
- `target`: `list`, `show`, `add`, `remove`, `set-default`
  - `add` parses `--release-repo owner/repo` and optional `--index-repo owner/repo` via `common::parse_owner_repo`.
- `publish`:
  - `--id`, `--version`, `--asset <FILE>` (repeatable, required >= 1), `--entry <FILE>` / `--entry-json <JSON>` (mutually exclusive), `--name`, `--description`, `--release-repo <owner/repo>`, `--index-repo <owner/repo>`, `--index-branch <branch>`, `--tag <tag>`, `--no-index`, `--force`, `--dry-run`, `--json`.
  - Ad-hoc release without config target: if `--target` is not set AND `--release-repo` IS set (and `--no-index` or `--index-repo` is given, or defaults `index_mode = None` when `--no-index` else if `--index-repo` given without target error cleanly unless `--no-index` or a target exists), construct an ephemeral `TargetConfig` cleanly!
- `unpublish`: `--id`, `--index-repo`, `--index-branch`, `--dry-run`, `--json`.
- `index show`: `[--id <ID>] [--json]`.

### 3. Tests
- Unit tests in `src/ops.rs` (with `MockGhRunner`):
  - `aggregate-array` publish with custom `--entry` (FastWindow-like structure with `{{downloadUrl}}`/`{{sha256}}`/`{{sizeBytes}}`, preserving sibling `host`/`plugins` fields!), 409 conflict retry, permanent failure rollback.
  - `per-item-file` publish to a DIFFERENT `index_repo` than `release_repo`!
  - `per-item-file` unpublish (calls `delete_repo_file`), plus `dry_run`.
  - `--no-index` release-only publish with multiple assets.
- Integration tests in `tests/cli_integration.rs` invoking compiled `eucli-release`:
  - Pure portable config test: copy binary to temp dir, run `target add` / `target list` WITHOUT `--config`, verify `<copied_exe_dir>/config.toml` is created right next to binary!
  - `target` full lifecycle (both `aggregate-array` and `per-item-file` targets, split release/index repos).
  - CLI validation errors (mutually exclusive `--entry` & `--entry-json`, invalid `--release-repo`, missing `--asset`).

### 4. `README.md`
Rewrite `README.md` for v2: 100% generic positioning, pure portable config next to exe, `gh` prerequisite, both index modes (`aggregate-array` & `per-item-file`), split release/index repo examples, `--entry` placeholder reference, and all subcommands.

## Verification
```powershell
cargo fmt --check
cargo test
cargo clippy --all-targets -- -D warnings
cargo build --release
```
All 4 commands MUST pass with zero warnings.

## Git Commit
Stage explicit paths (`src/ops.rs`, `src/cli.rs`, `tests/cli_integration.rs`, `README.md`) and commit with message:
`feat(ops,cli): implement generic dual-mode release ops, CLI, and integration tests`

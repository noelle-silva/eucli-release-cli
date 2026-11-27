# `eucli-release` Architecture & Specification (v2 — Pure Generic, Portable)

`eucli-release` is a standalone, single-binary, **100% business-agnostic** Rust CLI tool for **transactional GitHub Release publishing and static JSON index repository updates**, built on top of the local **`gh` (GitHub CLI)** binary.

It contains **ZERO** domain-specific logic (no FastWindow, no `fw-app.json`, no Tauri, no ZIP unpacking). Domain tools (such as `fw-release-protocol`) prepare/verify their own artifacts and JSON entries, then invoke `eucli-release` as their generic release transaction engine.

---

## 1. Binary & Crate Identity

- Package name: `eucli-release-cli`
- Binary name: `eucli-release` (Windows: `eucli-release.exe`)
- Rust edition: `2021`
- Dependencies: `clap` (derive), `serde` (derive), `serde_json`, `toml`, `thiserror`, `sha2`, `hex`, `base64`, `time` (formatting)
- Dev-dependencies: `tempfile`
- **Removed** (moved to `fw-release-protocol` or dropped for pure portable mode): `dirs`, `zip`, `src/manifest.rs`, `src/deps.rs`, `src/packager.rs`, `src/verify.rs`, `src/catalog.rs`.

---

## 2. Pure Portable Configuration (`config.toml`)

**Pure portable mode ONLY** (no `%APPDATA%`, no `dirs::config_dir`, no config-dir env vars):
- Priority 1: Explicit CLI flag `--config <PATH>`
- Priority 2: `<dir_of_current_exe>/config.toml` (via `std::env::current_exe()?.parent()`)

### `config.toml` Schema

Supports **split Release repository and Index repository** (they may be the same repo or two different repos) and **two standard index modes**:

```toml
default_target = "fast-window"

# Mode A: Single-file aggregate JSON array (e.g., catalog.json)
[targets.fast-window]
release_owner = "noelle-silva"
release_repo = "fast-window-plugins-download"
tag_template = "v{id}-{version}"
index_owner = "noelle-silva"
index_repo = "fast-window-plugins-download"
index_branch = "main"
index_mode = "aggregate-array"
index_file = "catalog.json"
array_field = "apps"
id_field = "id"
version_field = "version"
sort_by = "name"
timestamp_field = "generatedAt"
require_existing_index = true

# Mode B: One JSON file per item (e.g., manifests/{id}.json) in a separate index repo
[targets.my-tools]
release_owner = "noelle-silva"
release_repo = "my-tools-releases"
tag_template = "{id}-v{version}"
index_owner = "noelle-silva"
index_repo = "eucli-index"
index_branch = "main"
index_mode = "per-item-file"
index_file_template = "manifests/{id}.json"
version_field = "version"
```

Field rules:
- `release_owner`, `release_repo`: required non-empty strings (target GitHub repo for Releases & asset uploads).
- `tag_template`: default `"v{id}-{version}"` (supports `{id}`, `{version}`).
- `index_owner`, `index_repo`: optional strings; when omitted, default to `release_owner` and `release_repo`.
- `index_branch`: default `"main"`.
- `index_mode`: enum `IndexMode`:
  - `AggregateArray` (`"aggregate-array"`) — updates an array inside a single JSON file (`index_file`).
  - `PerItemFile` (`"per-item-file"`) — writes/deletes one JSON file per item (`index_file_template`, e.g. `"manifests/{id}.json"`).
  - `None` (`"none"`) — GitHub Release only, no index repository update.
- `index_file`: required when `index_mode == AggregateArray` (safe relative path).
- `array_field`: default `"items"` when `index_mode == AggregateArray`.
- `id_field`: default `"id"`.
- `version_field`: optional `Option<String>` (default `Some("version")`). When `Some(f)`, enforces strict ascending SemVer (`new > existing`); `--force` allows overwriting existing release asset, NOT silent catalog downgrade.
- `sort_by`: optional `Option<String>` (for `AggregateArray`, sorts array entries by this string field ascending, falling back to `id_field`).
- `timestamp_field`: optional `Option<String>` (for `AggregateArray`, refreshes `root[timestamp_field] = now_rfc3339_utc()`).
- `require_existing_index`: `bool` (default `false`). When `true` in `AggregateArray` mode, refuses to auto-create a brand new empty file if remote `index_file` returns 404.
- `index_file_template`: required when `index_mode == PerItemFile` (must contain `{id}`, rendered path must be safe relative path).

---

## 3. GitHub Backend (`src/gh.rs`)

Powered by local `gh` CLI (with Windows `.exe` -> `.cmd` -> `.bat` `PATH` shim resolution & optional `EUCLI_RELEASE_GH_BIN` override for testing).
`GhRunner` trait supports:
- `check_auth`
- `get_release_by_tag`, `create_release`, `list_release_assets`, `upload_release_asset`, `delete_release`, `delete_tag`, `delete_release_asset`
- `get_repo_file`, `put_repo_file` (with HTTP 409 -> `EucliReleaseError::Conflict`), `delete_repo_file` (needed for `per-item-file` unpublish via `gh api -X DELETE repos/{owner}/{repo}/contents/{path} --input -` with `{ message, sha, branch }`)

---

## 4. Generic Index Engine (`src/index.rs`)

### Placeholder Rendering (`render_entry_template`)
Given a user-supplied JSON entry (`Value`) and `ReleaseContext { id, version, tag, release_url, generated_at, assets }`:
- Primary asset = `assets[0]` (when at least 1 asset is uploaded):
  - `{{id}}`, `{{version}}`, `{{tag}}`, `{{releaseUrl}}`, `{{generatedAt}}`
  - `{{downloadUrl}}`, `{{sha256}}`, `{{fileName}}`
  - Exact string `"{{sizeBytes}}"` -> JSON integer `Value::Number(primary.size_bytes.into())`
- Multi-asset indexed placeholders also supported: `{{assets[0].downloadUrl}}`, `{{assets[1].sha256}}`, `"{{assets[0].sizeBytes}}"`, etc.
- Exact string `"{{assets}}"` -> JSON array of all uploaded asset objects `[{ name, downloadUrl, sha256, sizeBytes }]`.

### Default Entry Builder (`build_default_entry`)
When `--entry` / `--entry-json` is NOT supplied, builds a clean generic entry:
```json
{
  "id": "<id>",
  "name": "<name or id>",
  "description": "<optional>",
  "version": "<version>",
  "tag": "<tag>",
  "updatedAt": "<generated_at>",
  "assets": [
    {
      "name": "<file_name>",
      "downloadUrl": "<download_url>",
      "sha256": "<sha256>",
      "sizeBytes": 12345
    }
  ]
}
```

### Mode A: `aggregate-array`
- Preserves ALL top-level fields of the existing JSON object verbatim (never drops unknown fields like `catalogVersion`, `host`, `plugins`!).
- Validates `root[array_field]` is a JSON array (if remote was 404 and `!require_existing_index`, initializes `{ "<array_field>": [] }`).
- Enforces strict ascending SemVer if `version_field` is `Some(vf)` and an entry with matching `id_field == id` already exists.
- Upserts entry (replacing existing item with matching `id_field`), sorts array by `sort_by` (fallback `id_field`) ascending, updates `root[timestamp_field]` if configured.
- Remove: finds matching item by `id_field` (errors if absent), removes it, refreshes `timestamp_field`, returns `(next_root, removed_value)`.

### Mode B: `per-item-file`
- Path: `render_template(index_file_template, id, version)` validated via `normalize_relative_path`.
- If remote file already exists and `version_field` is `Some(vf)`, enforces strict ascending SemVer against existing JSON's `vf`.
- Returns rendered entry JSON directly as the new file content.
- Remove: verifies remote file exists, deletes it via `gh.delete_repo_file` (with `sha` optimistic concurrency).

---

## 5. Atomic Publish & Unpublish Transactions (`src/ops.rs`)

- **`publish`**:
  1. Resolve target (from `config.toml` or ad-hoc `--release-repo owner/repo`). Apply optional CLI overrides (`--release-repo`, `--index-repo`, `--index-branch`, `--tag`).
  2. Validate `id`, `version` (strict SemVer), and compute `artifact_facts` for all `--asset <PATH>` files (1 or more).
  3. Check `gh.check_auth()`.
  4. Pre-flight check remote index (if `index_mode != None`): read existing index file and validate SemVer policy BEFORE uploading any GitHub Release!
  5. If `--dry-run`: render entry & preview result without mutating GitHub.
  6. Upload release + all assets to `release_owner/release_repo` (if uploading asset #2 fails, roll back newly created release / previously uploaded assets!).
  7. If `index_mode != None`: update index repo (`index_owner/index_repo@index_branch`) with up to 3 attempts on HTTP 409 Conflict.
  8. If index write fails permanently: roll back ALL uploaded assets / newly created release cleanly!
- **`unpublish`**:
  - Supports `aggregate-array` (removes item from JSON array and PUTs with 409 retry) and `per-item-file` (DELETEs item file via Contents API). Supports `--dry-run`.

---

## 6. CLI Interface (`eucli-release`)

Global flags:
- `--config <PATH>`
- `--target <NAME>`

Subcommands:
1. `eucli-release target list|show|add|remove|set-default`
   - `add <NAME> --release-repo <owner/repo> [--index-repo <owner/repo>] [--index-branch main] [--index-mode aggregate-array|per-item-file|none] [--index-file <path>] [--index-file-template <tpl>] [--array-field items] [--id-field id] [--version-field version] [--sort-by <field>] [--timestamp-field <field>] [--require-existing-index] [--tag-template "v{id}-{version}"] [--default]`
2. `eucli-release publish --id <ID> --version <X.Y.Z> --asset <FILE>... [--entry <JSON_FILE> | --entry-json <JSON>] [--name <NAME>] [--description <DESC>] [--release-repo <owner/repo>] [--index-repo <owner/repo>] [--index-branch <BRANCH>] [--tag <TAG>] [--no-index] [--force] [--dry-run] [--json]`
3. `eucli-release unpublish --id <ID> [--index-repo <owner/repo>] [--index-branch <BRANCH>] [--dry-run] [--json]`
4. `eucli-release index show [--id <ID>] [--json]` — Read-only inspection of current remote index file (or single item in `per-item-file` mode).

---

## 7. Rust Module Layout

```text
src/
├── lib.rs
├── main.rs
├── error.rs
├── common.rs
├── config.rs
├── gh.rs
├── index.rs
├── ops.rs
└── cli.rs
```

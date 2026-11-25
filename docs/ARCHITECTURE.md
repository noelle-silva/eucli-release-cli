# `eucli-release` Architecture & Specification

`eucli-release` is a standalone, single-binary Rust CLI tool for **multi-target GitHub Release publishing and static JSON catalog repository management** built on top of the local **`gh` (GitHub CLI)** binary.

It also owns FastWindow's app-store domain rules (`fw-app.json` manifest validation, store ZIP / exploded packaging, offline verification, catalog v2 schema, and Tauri frontend/Rust dependency parity checking) cleanly separated from `eucli-run` and the `fast-window` host repository.

---

## 1. Binary & Crate Identity

- Package name: `eucli-release-cli`
- Binary name: `eucli-release` (Windows: `eucli-release.exe`)
- Rust edition: `2021`
- Dependencies:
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
  - `tempfile = "3"` (used at runtime for packaging & verification temp extraction dirs as well as tests)

---

## 2. Configuration (`config.toml`)

Config file resolution priority:
1. Explicit CLI flag `--config <PATH>`
2. Environment variable `EUCLI_RELEASE_CONFIG` (if set and non-empty)
3. `<config_dir>/config.toml`, where `<config_dir>` is:
   - `EUCLI_RELEASE_CONFIG_DIR` env var (if set and non-empty), else
   - `dirs::config_dir().join("eucli-release")`

### `config.toml` Schema

```toml
default_target = "fast-window"

[targets.fast-window]
owner = "noelle-silva"
repo = "fast-window-plugins-download"
branch = "main"
catalog_file = "catalog.json"
catalog_format = "fast-window-v2"
tag_template = "v{id}-{version}"

[targets.my-tools]
owner = "noelle-silva"
repo = "my-tools-releases"
branch = "main"
catalog_file = "releases.json"
catalog_format = "generic-v1"
tag_template = "{id}-v{version}"
```

- `catalog_format`: enum `CatalogFormat`:
  - `FastWindowV2` (`"fast-window-v2"`)
  - `GenericV1` (`"generic-v1"`)
- `tag_template`: template supporting `{id}` and `{version}` placeholders. Default: `"v{id}-{version}"`.
- `targets` stored in `BTreeMap<String, TargetConfig>` for deterministic TOML output.
- No hardcoded GitHub owner/repo inside source code; targets are configured via `config.toml` (managed with `eucli-release target add/remove/list/show`).

---

## 3. GitHub Backend (`gh` CLI Prerequisite)

`eucli-release` assumes `gh` (GitHub CLI) is installed and authenticated (`gh auth status`).
All GitHub interactions go through a mockable `GhRunner` trait (`src/gh.rs`):

- **Auth check**: runs `gh auth status` (returns error with clear remediation if `gh` is missing or not logged in).
- **Release lookup**: `gh api repos/{owner}/{repo}/releases/tags/{tag}` -> `Option<GhRelease>` (`None` on HTTP 404).
- **Release creation**: `gh api -X POST repos/{owner}/{repo}/releases --input -` with `{ tag_name, name, body, draft: false, prerelease: false }` -> returns `GhRelease { id, tag_name, html_url, upload_url }`.
- **Release asset list**: `gh api repos/{owner}/{repo}/releases/{release_id}/assets?per_page=100&page={p}` (paginated up to 10 pages).
- **Release asset upload**:
  - Refuse overwrite if an asset with identical `asset_name` exists and `force == false`.
  - When `force == true` and asset exists: upload via `gh release upload <tag> <file> --repo <owner/repo> --clobber` (or delete old + upload). Note: `gh release upload <tag> <file_path> --repo <owner/repo> [--clobber]` handles binary upload cleanly and natively! After upload, re-query assets to get `uploaded_asset_id` and `browser_download_url`.
- **Release rollback**:
  - If release was freshly created: `gh api -X DELETE repos/{owner}/{repo}/releases/{release_id}` AND `gh api -X DELETE repos/{owner}/{repo}/git/refs/tags/{tag}` (ignore 404 on tag).
  - Else if an asset was newly uploaded to an existing release: `gh api -X DELETE repos/{owner}/{repo}/releases/assets/{asset_id}`.
- **Remote Catalog GET**:
  - `gh api repos/{owner}/{repo}/contents/{catalog_file}?ref={branch}` -> decodes base64 `content` into JSON + extracts blob `sha`. Returns `None` on 404.
- **Remote Catalog PUT (Optimistic Concurrency)**:
  - Encodes pretty JSON (`serde_json::to_string_pretty` + `"\n"`) as standard base64.
  - `gh api -X PUT repos/{owner}/{repo}/contents/{catalog_file} --input -` with `{ message, content, branch, sha? }`.
  - Returns `commit.html_url`.
  - On HTTP 409 Conflict during catalog update flows, caller retries fetch-mutate-put up to 3 times.

---

## 4. Shared Value Rules (`src/common.rs`)

Exact parity with `legacy/modules/fast-window-dev-store-common.mjs`:
- `is_safe_id(value: &str) -> bool`: trimmed value non-empty and matches `^[A-Za-z0-9_-]+$`.
- `parse_semver_strict(raw: &str) -> Option<String>`: trimmed value matches `^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$` (3 numeric segments, no leading zeros).
- `compare_semver_strict(left: &str, right: &str) -> Result<std::cmp::Ordering>`: validates both via `parse_semver_strict` and compares `(major, minor, patch)`.
- `normalize_relative_path(value: &str, field: &str) -> Result<String>`: trims, replaces `\` with `/`, rejects empty, absolute (`/`, `C:`), and segments `""`, `"."`, `".."`.
- `sha256_file_hex(path: &Path) -> Result<String>`: streaming SHA-256 lowercase 64-char hex.
- `read_version(root: &Path, version_source: &str) -> Result<String>`: reads JSON file at `root/version_source`, extracts string `"version"`, validates via `parse_semver_strict`.
- `build_catalog_icon(root: &Path, icon_rel: &str) -> Result<CatalogIcon>`: validates `.png` (`image/png`) or `.svg` (`image/svg+xml`), non-empty file, base64 data URL `data:<mime>;base64,<b64>`, length `<= 200_000`. Returns `CatalogIcon { icon_type: "data", data_url }`.
- `artifact_facts(artifact_path: &Path) -> Result<ArtifactFacts>`: verifies existing non-empty file, returns `{ path, file_name, size_bytes, sha256 }`.
- `now_rfc3339_utc() -> String`: current UTC timestamp in RFC3339 format (e.g. `2026-11-25T10:00:00.000Z`).

---

## 5. App Manifest (`fw-app.json`) & Dependency Parity (`src/manifest.rs`, `src/deps.rs`)

### `fw-app.json` Whitelist Rules (100% parity with `legacy/modules/fast-window-dev-app-manifest.mjs`)
- Located at `<app_dir>/.fast-window-dev-protocol/fw-app.json` (fallback `<app_dir>/fw-app.json` if protocol subdir absent).
- Strict key whitelists at every level (any unknown key is rejected):
  - Top-level: `type`, `id`, `name`, `description`, `versionSource`, `package`, `service`, `commands`, `reservedNameExemptions`
  - `package`: `windowsExecutable`, `icon`
  - `commands[*]`: `id`, `title`
  - `service`: `start`, `ready`, `stop`
  - `service.start`: `args`, `environment`
  - `service.ready`: `type`, `match`, `timeoutSeconds`
  - `service.stop`: `type`
  - `reservedNameExemptions[*]`: `name`, `reason`
- `type` MUST be `"desktop-app"` or `"service-app"`.
- `desktop-app`: MUST NOT have `service`.
- `service-app`: MUST have `service`:
  - `ready`: required; `type == "log"`, `match` non-empty trimmed string, `timeoutSeconds` optional positive integer (`> 0`).
  - `stop`: required; `type == "terminate"`.
  - `start`: optional; `args` optional array of strings; `environment` optional map of strings where key is non-empty and contains no `'='` or `'\0'`, and value contains no `'\0'`.
- `package.windowsExecutable`: relative safe path ending in `.exe` (case-insensitive).
- `package.icon`: relative safe path ending in `.png` or `.svg` (case-insensitive).
- `commands`: optional array; unique `is_safe_id(id)`, non-empty `title`, `title.chars().count() <= 80`.
- `reservedNameExemptions`: optional array of `{ name, reason }`; `name` non-empty single segment (not `.`, `..`, no `/`, `\`), no duplicates, `reason` non-empty.

### Dependency Parity (`src/deps.rs`, 100% parity with `legacy/modules/fast-window-dev-dependency-parity.mjs`)
- Compares `@tauri-apps/*` in `<app_dir>/package.json` (`dependencies` + `devDependencies`) against `src-tauri/Cargo.lock`:
  - `@tauri-apps/api` and `@tauri-apps/cli` -> Rust crate `tauri`
  - `@tauri-apps/plugin-X` -> Rust crate `tauri-plugin-X`
  - Status per package: `Unbound` (crate missing), `Drift` (installed version in `node_modules` has different `major.minor` than crate), `Loose` (range is neither `~...` nor exact `x.y.z`), `Ok`.

---

## 6. Catalog Schemas (`src/catalog.rs`)

### Format 1: `fast-window-v2` (100% parity with `legacy/modules/fast-window-dev-store-catalog.mjs`)
- JSON object with `catalogVersion == 2`, `generatedAt`, optional `host` (strictly validated: `id == "fast-window"`, `name` non-empty, strict semver `version`, `platforms.windows.installerType == "msi"`, `https://` `downloadUrl`, 64-hex `sha256`, optional non-negative `sizeBytes`), `apps` array, `plugins` array.
- `apps` and `plugins` sorted by `name` ascending.
- Version policy: if app `id` already exists, new version MUST be strictly greater (`cmp == Greater`); equal or lower returns an error.
- `upsert_fw_app` & `remove_fw_app`.

### Format 2: `generic-v1`
```json
{
  "catalogVersion": 1,
  "generatedAt": "2026-11-25T10:00:00Z",
  "items": [
    {
      "id": "my-tool",
      "name": "My Tool",
      "description": "Tool description",
      "version": "1.0.0",
      "tag": "my-tool-v1.0.0",
      "assets": [
        {
          "name": "my-tool_1.0.0_windows-x64.zip",
          "platform": "windows",
          "downloadUrl": "https://github.com/owner/repo/releases/download/my-tool-v1.0.0/my-tool_1.0.0_windows-x64.zip",
          "sha256": "...",
          "sizeBytes": 12345
        }
      ]
    }
  ]
}
```
- `items` sorted by `id` ascending.
- Same strict SemVer ascending policy (no overwrite/downgrade unless `force`? Version policy strictly rejects overwrite/downgrade just like `fast-window-v2`!).
- `upsert_generic_item` & `remove_generic_item`.

---

## 7. Store Packager & Offline Verifier (`src/packager.rs`, `src/verify.rs`)

- **Packager (`pack_store_package`)**:
  - Reads source `fw-app.json` and `versionSource`.
  - Unpacks input raw `.zip` into temp dir (rejecting unsafe paths `/`, `C:`, `..`).
  - Copies icon file to `assets/<basename>` inside unpacked tree.
  - Writes store `fw-app.json` (with concrete `version`, `package.icon = "assets/<basename>"`, omitting `versionSource` and `reservedNameExemptions`, preserving `type`, `id`, `name`, optional `description`, `package`, optional `service`, optional non-empty `commands`).
  - If `form == Exploded`: overlay-copies tree into `out_dir` (overwriting matching files, preserving unrelated files/dirs in `out_dir`).
  - If `form == Archive`: packs tree deterministically (sorted paths, deflate) into `<out_dir>/<input_zip_filename>` and computes `sha256` & `size_bytes`.
- **Verifier (`verify_store_package`)**:
  - Offline checks on store `.zip` (if `--zip` omitted, picks most-recently-modified file in `<protocol_dir>/dist`):
    1. Unpacks zip safely to temp dir.
    2. Parses inner `fw-app.json` and compares semantically against source manifest + `versionSource` (normalized commands, exact `service`, exact `windowsExecutable`, `icon == "assets/<basename>"`, exact `version`).
    3. Icon file exists inside package and is non-empty.
    4. Executable file exists inside package.
    5. Reserved `data` directory absent inside package unless explicitly listed in `reservedNameExemptions`.
    6. Optional: if `--catalog <local.json>` given, checks matching app entry version & `platforms.windows.sha256`.

---

## 8. CLI Interface (`eucli-release`)

Global options:
- `--config <PATH>`
- `--target <NAME>`

Subcommands:
1. `eucli-release target <list|add|remove|show|set-default>`
2. `eucli-release pack --app-dir <DIR> --input <RAW_ZIP> [--form archive|exploded] [--out-dir <DIR>] [--json]`
3. `eucli-release verify --app-dir <DIR> [--zip <ZIP>] [--catalog <CATALOG_JSON>] [--json]`
4. `eucli-release publish`
   - FastWindow mode: `--app-dir <DIR>` (or `--app <ID>`, resolved via `eucli-run path <ID>`) + `--zip <STORE_ZIP>` (defaults to latest in `dist/`) + `[--force] [--dry-run] [--json]`
   - Generic mode: `--id <ID> --version <X.Y.Z> --file <FILE> [--name <NAME>] [--description <DESC>] [--platform <PLATFORM>] [--force] [--dry-run] [--json]`
5. `eucli-release unpublish (--id <ID> | --app-dir <DIR> | --app <ID>) [--dry-run] [--json]`
6. `eucli-release check-deps (--app-dir <DIR> | --registry <PATH>) [--json]`

---

## 9. Rust Module Layout

```text
src/
├── lib.rs
├── main.rs
├── error.rs      # EucliReleaseError
├── common.rs     # SemVer, safe ID, safe relative path, SHA-256, version reader, icon builder, artifact facts
├── config.rs     # Multi-target config.toml CRUD & path resolution
├── gh.rs         # GhRunner trait + real gh CLI backend (releases + contents API)
├── manifest.rs   # fw-app.json strict parser & validator
├── deps.rs       # Tauri npm vs Cargo.lock minor version parity checker
├── catalog.rs    # fast-window-v2 & generic-v1 catalog operations
├── packager.rs   # Store package builder (archive ZIP & exploded overlay)
├── verify.rs     # Offline store package verifier
├── ops.rs        # High-level publish & unpublish flows with atomic rollback & 409 retry
└── cli.rs        # clap CLI definitions and handlers
```

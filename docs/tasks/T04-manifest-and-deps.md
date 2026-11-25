# T04 — Implement App Manifest Validator & Dependency Parity (`src/manifest.rs`, `src/deps.rs`)

## Objective
Implement `src/manifest.rs` and `src/deps.rs` with 100% behavioral parity with `legacy/modules/fast-window-dev-app-manifest.mjs`, `legacy/modules/fast-window-dev-dependency-parity.mjs`, and `docs/ARCHITECTURE.md` (Section 5).

## Scope
**ONLY edit `src/manifest.rs` and `src/deps.rs`.** Do NOT modify any other file.

## Functional Requirements

### Part A: `src/manifest.rs`
1. **`locate_protocol_dir(app_dir: &Path) -> Result<PathBuf>`**
   - Check `<app_dir>/.fast-window-dev-protocol/fw-app.json`: if file exists, return `<app_dir>/.fast-window-dev-protocol`.
   - Else check `<app_dir>/fw-app.json`: if file exists, return `<app_dir>`.
   - Else return `Err(EucliReleaseError::Manifest(...))`.
2. **`read_manifest_raw(protocol_dir: &Path) -> Result<serde_json::Value>`**
   - Read `<protocol_dir>/fw-app.json` and parse JSON. Missing or malformed JSON -> `Err(EucliReleaseError::Manifest(...))`.
3. **`parse_reserved_name_exemptions(value: Option<&serde_json::Value>) -> Result<Vec<ReservedNameExemption>>`**
   - `None` or `Some(Value::Null)` -> `Ok(vec![])`.
   - Must be JSON array; each element must be object with ONLY keys `"name"` and `"reason"`.
   - `name`: trimmed non-empty string, not `"."`, not `".."`, contains no `'/'` or `'\\'`, no duplicates (case-sensitive `HashSet`).
   - `reason`: trimmed non-empty string.
4. **`is_reserved_name_exempted(exemptions: &[ReservedNameExemption], name: &str) -> bool`**
   - `exemptions.iter().any(|e| e.name == name)`.
5. **`parse_manifest_facts(raw: &serde_json::Value) -> Result<ManifestFacts>`**
   - Exact strict key whitelists (any extra/unknown key at any level MUST fail with `EucliReleaseError::Manifest`):
     - Top-level: `["type", "id", "name", "description", "versionSource", "package", "service", "commands", "reservedNameExemptions"]`
     - `package`: `["windowsExecutable", "icon"]`
     - `commands[*]`: `["id", "title"]`
     - `service`: `["start", "ready", "stop"]`
     - `service.start`: `["args", "environment"]`
     - `service.ready`: `["type", "match", "timeoutSeconds"]`
     - `service.stop`: `["type"]`
   - `type`: must be `"desktop-app"` or `"service-app"`.
   - `id`: trimmed, must pass `common::is_safe_id`.
   - `name`, `description`: required non-empty trimmed strings.
   - `versionSource`: validated via `common::normalize_relative_path`.
   - `package.windowsExecutable`: `common::normalize_relative_path` AND lowercase ends with `".exe"`.
   - `package.icon`: `common::normalize_relative_path` AND lowercase ends with `".png"` or `".svg"`.
   - `service`:
     - If `desktop-app`: `service` key MUST be absent (or error; note in legacy `service !== undefined` throws — reject `Some(_)` including `Null`!).
     - If `service-app`: `service` MUST be JSON object matching whitelists:
       - `start` (optional): if present, object; `args` optional array of strings; `environment` optional object where every key is non-empty and has no `'='` or `'\0'`, every value is string with no `'\0'`.
       - `ready` (required): object; `type` trimmed == `"log"`; `match` non-empty trimmed string; `timeoutSeconds` optional positive integer (`u64 > 0`, reject floats/strings/0/negative).
       - `stop` (required): object; `type` trimmed == `"terminate"`.
   - `commands`: optional array; each item object with `id` (trimmed, passes `is_safe_id`, unique) and `title` (trimmed non-empty, `title.chars().count() <= 80`).
   - `reservedNameExemptions`: parsed via `parse_reserved_name_exemptions`.
6. **`load_manifest_facts(protocol_dir: &Path) -> Result<ManifestFacts>`**: reads + parses.

### Part B: `src/deps.rs`
Exact parity with `legacy/modules/fast-window-dev-dependency-parity.mjs`:
1. **`crate_name_for_npm_package(package_name: &str) -> String`**
   - Strip prefix `"@tauri-apps/"`; if suffix is `"api"` or `"cli"` return `"tauri"`, else `format!("tauri-{suffix}")`.
2. **`minor_of(version: &str) -> Option<String>`**
   - Split by `'.'`; if >= 2 segments, return `Some(format!("{}.{}", parts[0], parts[1]))`, else `None`.
3. **`range_crosses_minor(range: &str) -> bool`**
   - Trim; if starts with `'~'` -> `false`; if exact `d+.d+.d+` (3 ASCII digit segments) -> `false`; else `true`.
4. **`read_crate_versions(cargo_lock_path: &Path) -> Result<BTreeMap<String, String>>`**
   - Split file by `"[[package]]"`, extract first `name = "..."` and `version = "..."` per block, keep first occurrence per crate name.
5. **`inspect_app_deps(app_name: &str, app_dir: &Path) -> AppDepReport`**
   - If `!app_dir.is_dir()` -> `Unavailable`.
   - Check `<app_dir>/package.json` and `<app_dir>/src-tauri/Cargo.lock`: if either missing -> `Skipped` ("not a Tauri Node app").
   - Merge `dependencies` and `devDependencies` from `package.json`, filter keys starting with `"@tauri-apps/"`, sort keys. If empty -> `Skipped`.
   - For each package: look up crate in `Cargo.lock`, check installed version in `node_modules/@tauri-apps/<subpkg>/package.json`.
     - Crate missing -> `Unbound`, `suggested_range: None`.
     - Else compute `suggested_range = Some(format!("~{minor}.0"))`.
     - If installed version present and `minor_of(installed) != minor_of(crate)` -> `Drift`.
     - Else if `range_crosses_minor(declared_range)` -> `Loose`, else `Ok`.
   - App status: `Failing` if any `Drift`, else `Loose` if any `Loose`, else `Ok`.

## Unit Tests Required
- Port ALL test cases from `legacy/tests/app-manifest.test.mjs` into `src/manifest.rs` tests.
- Port ALL test cases from `legacy/tests/dependency-parity.test.mjs` into `src/deps.rs` tests.

## Verification
```powershell
cargo test manifest
cargo test deps
cargo clippy --all-targets
```
All tests MUST pass with zero warnings in `src/manifest.rs` and `src/deps.rs`.

## Git Commit
Stage `src/manifest.rs` and `src/deps.rs`, commit with message:
`feat(manifest,deps): implement fw-app.json validator and Tauri dep parity checker`

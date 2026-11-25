# T05 — Implement Dual-Format Static Catalog Engine (`src/catalog.rs`)

## Objective
Implement `src/catalog.rs` supporting BOTH **`fast-window-v2`** (100% parity with `legacy/modules/fast-window-dev-store-catalog.mjs`) and **`generic-v1`** (for arbitrary future repositories) according to `docs/ARCHITECTURE.md` (Section 6).

## Scope
**ONLY edit `src/catalog.rs`.** Do NOT modify any other file.

## Functional Requirements

### Part A: `fast-window-v2` Catalog
1. **`assert_fw_catalog_shape(catalog: &serde_json::Value) -> Result<()>`**
   - Must be JSON object.
   - `catalogVersion` must equal integer `2`.
   - `apps` must be JSON array.
   - `plugins` must be JSON array.
2. **Host entry normalization (private helper `normalize_host_entry`)**:
   - If `host` key is absent: omit `host` from rebuilt catalog.
   - If `host` key is present:
     - Must be JSON object.
     - `id == "fast-window"`, `name` non-empty trimmed string, `version` valid via `common::parse_semver_strict`.
     - `platforms.windows` must be JSON object:
       - `installerType == "msi"`
       - `downloadUrl` trimmed string starting with `"https://"`
       - `sha256` trimmed lowercase 64-char hex (`[a-f0-9]{64}`)
       - `sizeBytes` optional non-negative integer (`u64`)
     - Reconstruct clean normalized host JSON object.
3. **`assert_fw_publish_version_policy(catalog: &serde_json::Value, app_id: &str, version: &str) -> Result<()>`**
   - Check `catalog.apps` for an entry whose trimmed `id == app_id`.
   - If not found -> `Ok(())` (first release allowed).
   - Compare `common::compare_semver_strict(version, published_version)?`:
     - `Ordering::Equal` -> `Err(EucliReleaseError::Catalog(...))` ("version already published, overwrite forbidden").
     - `Ordering::Less` -> `Err(EucliReleaseError::Catalog(...))` ("version must increase").
     - `Ordering::Greater` -> `Ok(())`.
4. **`upsert_fw_app(catalog: &serde_json::Value, app_entry: serde_json::Value, generated_at: &str) -> Result<serde_json::Value>`**
   - Validate shape via `assert_fw_catalog_shape`.
   - Extract `app_id` from `app_entry["id"]` (must be non-empty string passing `is_safe_id`).
   - Filter out any existing app with matching `id`, append `app_entry`, sort `apps` and `plugins` by `name` ascending (string comparison, missing name treated as `""`).
   - Rebuild catalog object preserving normalized `host` (if present), setting `catalogVersion: 2`, `generatedAt: generated_at`.
5. **`remove_fw_app(catalog: &serde_json::Value, app_id: &str, generated_at: &str) -> Result<(serde_json::Value, RemovedEntry)>`**
   - Validate shape and `common::is_safe_id(app_id)`.
   - Find existing app with matching `id`; if not found return `Err(EucliReleaseError::Catalog(...))`.
   - Remove it, rebuild sorted catalog with updated `generatedAt`, and return `(next_catalog, RemovedEntry { id, name, version })`.

### Part B: `generic-v1` Catalog
1. **`empty_generic_catalog(generated_at: &str) -> serde_json::Value`**
   - Returns `{ "catalogVersion": 1, "generatedAt": generated_at, "items": [] }`.
2. **`assert_generic_catalog_shape(catalog: &serde_json::Value) -> Result<()>`**
   - Must be JSON object with `catalogVersion == 1` and `items` as JSON array.
3. **`assert_generic_publish_version_policy(catalog: &serde_json::Value, item_id: &str, version: &str) -> Result<()>`**
   - Validate shape; find existing item in `items` with trimmed `id == item_id`.
   - If absent -> `Ok(())`.
   - Else enforce `compare_semver_strict(version, published_version)? == Ordering::Greater` (equal/lower returns `Err(EucliReleaseError::Catalog(...))`).
4. **`upsert_generic_item(catalog: &serde_json::Value, item: &GenericCatalogItem, generated_at: &str) -> Result<serde_json::Value>`**
   - Validate shape, validate `common::is_safe_id(&item.id)`, validate `parse_semver_strict(&item.version)`.
   - Replace existing item with same `id` (or append), sort `items` by `id` ascending.
   - Return `{ "catalogVersion": 1, "generatedAt": generated_at, "items": sorted_items }`.
5. **`remove_generic_item(catalog: &serde_json::Value, item_id: &str, generated_at: &str) -> Result<(serde_json::Value, RemovedEntry)>`**
   - Validate shape and `common::is_safe_id(item_id)`.
   - Find existing item; if absent return `Err(EucliReleaseError::Catalog(...))`.
   - Remove it, rebuild sorted catalog, return `(next_catalog, RemovedEntry)`.

## Unit Tests Required
- Port ALL test cases from `legacy/tests/store-catalog.test.mjs` for `fast-window-v2` (shape validation, host preservation & bad host rejection, name sorting, upsert replace, remove & missing id error, version policy first/bump/same/downgrade).
- Add thorough tests for `generic-v1` (empty init, shape validation, upsert & sorting by id, version policy, remove & missing id error).

## Verification
```powershell
cargo test catalog
cargo clippy --all-targets
```
All tests MUST pass with zero warnings in `src/catalog.rs`.

## Git Commit
Stage `src/catalog.rs`, commit with message:
`feat(catalog): implement fast-window-v2 and generic-v1 catalog operations`

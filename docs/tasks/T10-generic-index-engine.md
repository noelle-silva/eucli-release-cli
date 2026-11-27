# T10 — Implement Generic Dual-Mode Static Index Engine (`src/index.rs`)

## Objective
Implement `src/index.rs` completely according to `docs/ARCHITECTURE.md` (Section 4) and the exact public types/signatures already declared in `src/index.rs`.

## Scope
**ONLY edit `src/index.rs`.** Do NOT modify any other file.

## Functional Requirements

1. **`render_entry_template(template: &serde_json::Value, ctx: &ReleaseContext) -> Result<serde_json::Value>`**
   - Recursively traverse `template`:
     - `Value::Array`: render each element.
     - `Value::Object`: render each value (keep keys as-is).
     - `Value::String(s)`:
       - If `s == "{{assets}}"`: serialize `ctx.assets` to `Value::Array` of `{ name, downloadUrl, sha256, sizeBytes }`.
       - If `s == "{{sizeBytes}}"`: require non-empty `ctx.assets`, return `Value::Number(ctx.assets[0].size_bytes.into())`.
       - If `s` matches exact `"{{assets[N].sizeBytes}}"` (where `N` is usize index): validate `N < ctx.assets.len()`, return `Value::Number(ctx.assets[N].size_bytes.into())`.
       - Otherwise perform string replacements across `s`:
         - `{{id}}` -> `ctx.id`
         - `{{version}}` -> `ctx.version`
         - `{{tag}}` -> `ctx.tag`
         - `{{releaseUrl}}` -> `ctx.release_url`
         - `{{generatedAt}}` -> `ctx.generated_at`
         - If `ctx.assets` is non-empty: `{{downloadUrl}}`, `{{sha256}}`, `{{fileName}}`, `{{sizeBytes}}` (as decimal string when embedded inside a larger string).
         - For every index `i` in `0..ctx.assets.len()`: `{{assets[i].downloadUrl}}`, `{{assets[i].sha256}}`, `{{assets[i].fileName}}`, `{{assets[i].name}}`, `{{assets[i].sizeBytes}}`.
       - If any `{{downloadUrl}}` / `{{sha256}}` / `{{fileName}}` / `{{sizeBytes}}` / `{{assets[...]}}` placeholder remains unresolved (e.g. out-of-bounds index or empty assets), return `Err(EucliReleaseError::Index(...))`.
     - Other primitives (`Null`, `Bool`, `Number`): clone verbatim.

2. **`build_default_entry(ctx: &ReleaseContext, name: Option<&str>, description: Option<&str>) -> serde_json::Value`**
   - Build JSON object:
     - `"id"`: `ctx.id`
     - `"name"`: `name.filter(|s| !s.trim().is_empty()).map(str::trim).unwrap_or(&ctx.id)`
     - `"description"`: included only when `description` is `Some(d)` and `!d.trim().is_empty()`
     - `"version"`: `ctx.version`
     - `"tag"`: `ctx.tag`
     - `"updatedAt"`: `ctx.generated_at`
     - `"assets"`: array of `{ name, downloadUrl, sha256, sizeBytes }` from `ctx.assets`

3. **`render_per_item_path(template: &str, id: &str, version: &str) -> Result<String>`**
   - Validate `common::is_safe_id(id)`.
   - Replace `{id}` with `id` and `{version}` with `version`.
   - Validate result via `common::normalize_relative_path(&rendered, "index_file_template")`.

4. **`assert_aggregate_version_policy(existing: Option<&serde_json::Value>, target: &TargetConfig, id: &str, new_version: &str) -> Result<()>`**
   - Validate `common::parse_semver_strict(new_version)` (else `EucliReleaseError::Index`).
   - If `existing` is `None`:
     - If `target.require_existing_index`: return `Err(EucliReleaseError::Index("remote index file does not exist and require_existing_index is true".into()))`.
     - Else: return `Ok(())`.
   - Validate `existing` is JSON object and `existing[&target.array_field]` is JSON array.
   - If `target.version_field` is `None`: return `Ok(())`.
   - Find item in array whose `item[&target.id_field]` (trimmed string) == `id`.
   - If not found -> `Ok(())`.
   - Extract `published_version` string at `item[vf]`; enforce `compare_semver_strict(new_version, published_version)? == Ordering::Greater` (Equal -> overwrite forbidden error; Less -> downgrade forbidden error).

5. **`upsert_aggregate_index(existing: Option<&serde_json::Value>, target: &TargetConfig, id: &str, new_version: &str, entry: serde_json::Value, generated_at: &str) -> Result<serde_json::Value>`**
   - Call `assert_aggregate_version_policy(existing, target, id, new_version)?`.
   - Validate `entry` is a JSON object whose `entry[&target.id_field]` trimmed equals `id`.
   - Start from cloned `existing` object (preserving ALL sibling keys like `catalogVersion`, `host`, `plugins` verbatim!), or `{ "<array_field>": [] }` if `existing` is `None`.
   - Filter out existing element with matching `id_field`, push `entry`.
   - Sort array ascending by string value at `sort_by` (if configured, else `id_field`), tie-breaking by `id_field`.
   - If `target.timestamp_field` is `Some(ts)` and `!ts.trim().is_empty()`: set `root[ts] = Value::String(generated_at.to_string())`.
   - Return updated `Value`.

6. **`remove_aggregate_index(existing: &serde_json::Value, target: &TargetConfig, id: &str, generated_at: &str) -> Result<(serde_json::Value, RemovedIndexItem)>`**
   - Validate `common::is_safe_id(id)` and `existing` object + `array_field` array.
   - Find matching item by `id_field`; if absent return `Err(EucliReleaseError::Index(...))`.
   - Extract optional version string from `target.version_field`.
   - Remove it, preserve all other top-level fields and array ordering, refresh `timestamp_field` if configured.
   - Return `(next_root, RemovedIndexItem { id, version, entry })`.

7. **`assert_per_item_version_policy(existing: Option<&serde_json::Value>, target: &TargetConfig, id: &str, new_version: &str) -> Result<()>`**
   - Validate `parse_semver_strict(new_version)`.
   - If `existing` is `None` or `target.version_field` is `None`: return `Ok(())`.
   - Require `existing` is JSON object; extract `existing[vf]` string; enforce `compare_semver_strict(new_version, published)? == Ordering::Greater`.

## Unit Tests Required (in `src/index.rs`)
Cover thoroughly:
- `render_entry_template`: nested objects/arrays, exact `"{{sizeBytes}}"` becomes JSON number, embedded `"size={{sizeBytes}}"` becomes string, `"{{assets}}"` array, multi-asset `{{assets[1].sha256}}`, unresolved placeholder fails cleanly.
- `build_default_entry`: with and without `name`/`description`.
- `render_per_item_path`: valid path, rejects traversal (`../evil`).
- `aggregate-array`: preserves unknown top-level fields (`catalogVersion`, `host`, `plugins`), auto-creates when `None` & `!require_existing_index`, rejects when `None` & `require_existing_index`, enforces SemVer ascending (first ok, bump ok, same/downgrade rejected), sorts by `sort_by`, refreshes `timestamp_field`, `remove_aggregate_index` works and rejects missing id.
- `per-item-file`: version policy on absent file, bump allowed, same/downgrade rejected.

## Verification
```powershell
cargo fmt --check
cargo test index
cargo clippy --all-targets -- -D warnings
```
All 3 commands MUST pass with zero warnings.

## Git Commit
Stage `src/index.rs` and commit with message:
`feat(index): implement generic aggregate-array and per-item-file index engine`

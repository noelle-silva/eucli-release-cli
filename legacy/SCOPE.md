# Legacy Baseline Scope

## Snapshot Origin

- **Origin path**: `E:\eucli-project\fast-window-series\fast-window-dev-space\fast-window\.fast-window-dev-protocol`
- **Snapshot date**: 2026-11-25
- **Migration**: verbatim copy of the source tree into `legacy/` (relative directory structure preserved, file contents unchanged).
- **Excluded**: `.env`, `.env.local`, `app-registry.json`, and `dist/` artifacts (none were present at snapshot time).

## Files In `eucli-release` Scope

The following legacy files define the behavior that will be Rustified into `eucli-release`:

| Legacy file | Responsibility carried forward |
| --- | --- |
| `modules/fast-window-dev-app-manifest.mjs` | `fw-app.json` strict key whitelists, `desktop-app` / `service-app` validation, package path rules, commands and reserved-name exemptions |
| `modules/fast-window-dev-store-common.mjs` | Safe ID, strict SemVer, safe relative path, SHA-256, version source reader, catalog icon builder, artifact facts, UTC timestamp |
| `modules/fast-window-dev-store-catalog.mjs` | `fast-window-v2` catalog schema, host entry validation, app/plugin sorting, version policy, upsert/remove |
| `modules/fast-window-dev-store-remote.mjs` | Remote catalog fetch / optimistic-concurrency write (GitHub Contents API) |
| `modules/github-release-assets.mjs` | GitHub Release lookup, creation, asset listing, upload/clobber, rollback |
| `modules/fast-window-dev-release.mjs` | Publish flow: store package validation, release upload, catalog write-back, rollback |
| `modules/fast-window-dev-unpublish.mjs` | Unpublish flow: catalog entry removal with dry-run support |
| `modules/fast-window-dev-verify.mjs` | Offline store package verification (structure, manifest, icon, executable, version, digest, optional local catalog cross-check) |
| `modules/fast-window-dev-dependency-parity.mjs` | `@tauri-apps/*` npm vs `src-tauri/Cargo.lock` crate minor-version parity |
| `app-template/fast-window-dev-tool.mjs` | Store packaging primitives: `buildStorePackage`, `overlayCopyTree`, `parseReservedNameExemptions`, and the zero-dependency ZIP helpers (`unpackZip`, `packZipDirectory`) |

## Files Retained Only for Test Parity

The remaining registry/dispatch modules are **not** part of `eucli-release`'s scope. They are kept intact verbatim only so all 66 legacy tests remain runnable until the legacy code is retired:

- `fast-window-dev-tool.mjs` (central dispatch CLI entry)
- `modules/fast-window-dev-app-registry.mjs`
- `modules/fast-window-dev-cli-args.mjs`
- `modules/fast-window-dev-dispatch.mjs`
- `modules/fast-window-dev-template-check.mjs`
- `fast-window-dev-receipt-contract.md`
- `README.md`
- `app-template/README.md`
- `app-template/fast-window-dev-protocol.json`
- `tests/` (all legacy test suites)

## Verification

Run from the repository root:

```powershell
node --test legacy/tests/*.test.mjs
```

Expected result at snapshot time: 66 tests pass, 0 failures.

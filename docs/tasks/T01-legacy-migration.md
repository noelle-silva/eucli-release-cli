# T01 — Legacy Protocol Baseline Migration (`eucli-release-cli`)

## Objective
Perform a verbatim baseline migration of the existing `.fast-window-dev-protocol` JS codebase into `legacy/` inside this repository so the historical release/store/verification logic and full test suite are preserved in git before Rustification begins.

## Source Directory
`E:\eucli-project\fast-window-series\fast-window-dev-space\fast-window\.fast-window-dev-protocol`

## Deliverables

1. Copy the following files and subdirectories verbatim into `legacy/` (preserving relative directory structure):
   - `legacy/fast-window-dev-tool.mjs`
   - `legacy/fast-window-dev-receipt-contract.md`
   - `legacy/README.md`
   - `legacy/.gitignore`
   - `legacy/app-template/` (all files inside)
   - `legacy/modules/` (all files inside)
   - `legacy/tests/` (all files inside)
   - **DO NOT** copy any `.env`, `.env.local`, `app-registry.json`, or `dist/` artifacts if any exist.

2. Create `legacy/SCOPE.md` documenting:
   - The origin path and date of this verbatim snapshot.
   - Which legacy files correspond to **`eucli-release`**'s scope:
     - `modules/fast-window-dev-app-manifest.mjs`
     - `modules/fast-window-dev-store-common.mjs`
     - `modules/fast-window-dev-store-catalog.mjs`
     - `modules/fast-window-dev-store-remote.mjs`
     - `modules/github-release-assets.mjs`
     - `modules/fast-window-dev-release.mjs`
     - `modules/fast-window-dev-unpublish.mjs`
     - `modules/fast-window-dev-verify.mjs`
     - `modules/fast-window-dev-dependency-parity.mjs`
     - `app-template/fast-window-dev-tool.mjs` (`buildStorePackage`, `overlayCopyTree`, `parseReservedNameExemptions`, ZIP helpers)
   - Note that the remaining registry/dispatch modules are kept intact only so all 66 legacy tests remain runnable verbatim until legacy retirement.

## Verification
Run from repository root:
```powershell
node --test legacy/tests/*.test.mjs
```
All 66 tests MUST pass (`fail 0`).

## Git Commit
Stage `legacy/` and commit on the current branch with message:
`chore: migrate legacy fast-window-dev-protocol baseline`

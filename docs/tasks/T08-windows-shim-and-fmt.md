# T08 — Fix Windows `.cmd`/`.bat` Shim Resolution for `gh` & `eucli-run` + Formatting (`eucli-release-cli`)

## Background (Acceptance Finding)
During real-world smoke testing on Windows, `eucli-release unpublish --app ai-draw --dry-run --json` failed with:
`error: gh CLI error: gh CLI not found in PATH; install GitHub CLI and run 'gh auth login'`

Root cause: On Windows, `gh` (and potentially `eucli-run`) is frequently installed as a `.cmd` shim in `PATH` (for example `E:\dev\shims\gh.cmd`). `std::process::Command::new("gh")` only probes `.exe` via `CreateProcessW` and returns `ErrorKind::NotFound` for `.cmd`/`.bat` shims.

In addition, T07 reported 5 minor `cargo fmt` diffs in `src/deps.rs` and `src/manifest.rs`.

## Scope
Edit ONLY:
- `src/common.rs` (add shared executable `PATH` resolver helper)
- `src/gh.rs` (use the shared resolver for `gh`, plus optional `EUCLI_RELEASE_GH_BIN` override)
- `src/ops.rs` (use the shared resolver for `eucli-run` when `EUCLI_RUN_BIN` is not an explicit path)
- `src/deps.rs` and `src/manifest.rs` (formatting ONLY via `cargo fmt`, zero logic changes)

## Functional Requirements

1. **`src/common.rs`: `pub fn resolve_executable_in_path(program: &str) -> Option<PathBuf>`**
   - Let `candidate = Path::new(program)`.
   - If `program` already contains a path separator (`/` or `\`) or is absolute:
     - Return `Some(candidate.to_path_buf())` if `candidate.is_file()`.
     - On Windows, if `candidate.extension().is_none()`, also probe `.exe`, `.cmd`, `.bat` extensions on `candidate`.
     - Otherwise return `None`.
   - Else search directories in `std::env::var_os("PATH")` via `std::env::split_paths`:
     - On **Windows (`#[cfg(windows)]`)**:
       - If `candidate.extension().is_some()`: check `dir.join(candidate).is_file()`.
       - Else check in order: `format!("{program}.exe")`, `format!("{program}.cmd")`, `format!("{program}.bat")`, and bare `program` (check `is_file()`).
     - On **Unix (`#[cfg(not(windows))]`)**:
       - Check `dir.join(program).is_file()`.
   - Return the first matching `PathBuf`, or `None`.

2. **`src/gh.rs`: Use `resolve_executable_in_path` in `run_gh`**
   - Determine program name: if `std::env::var("EUCLI_RELEASE_GH_BIN")` is non-empty after trim, use that; otherwise `"gh"`.
   - Resolve via `crate::common::resolve_executable_in_path(&program)`:
     - If `None`: return `Err(EucliReleaseError::Gh("gh CLI not found in PATH; install GitHub CLI and run `gh auth login`".to_string()))`.
     - If `Some(resolved_path)`: spawn `Command::new(&resolved_path)`.
   - Verify on Windows that invoking a `.cmd` shim with query arguments (like `repos/owner/repo/contents/catalog.json?ref=main`) and piped stdin works cleanly!

3. **`src/ops.rs`: Use `resolve_executable_in_path` in `resolve_app_dir_via_eucli_run`**
   - Resolve `bin` (`EUCLI_RUN_BIN` if non-empty, else `"eucli-run"`) via `crate::common::resolve_executable_in_path(&bin)` before spawning (falling back cleanly to descriptive error if not found).

4. **Formatting cleanup**
   - Run `cargo fmt` so the entire repository passes `cargo fmt --check` cleanly.

## Unit Tests Required
- In `src/common.rs`:
  - `resolve_executable_in_path` with an explicit path and with a simulated `.cmd` file on Windows (or `.exe` precedence over `.cmd` when both exist in the same directory; test via an internal helper `resolve_executable_in_dirs(program, dirs)` so tests never mutate global `PATH`!).
- In `src/gh.rs`:
  - On Windows (`#[cfg(windows)]`), test spawning a temporary `.cmd` shim via `EUCLI_RELEASE_GH_BIN` or `run_gh` helper with arguments containing `=` and `?` plus piped stdin, confirming exit 0 and intact stdout!

## Verification
```powershell
cargo fmt --check
cargo test
cargo clippy --all-targets -- -D warnings
cargo build --release
```
All 4 commands MUST pass with zero warnings and zero errors.

## Git Commit
Stage all modified files and commit on the current branch with message:
`fix(gh,ops): resolve Windows .cmd/.bat shims in PATH and run cargo fmt`

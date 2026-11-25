//! Tauri npm vs `Cargo.lock` minor-version dependency parity checker.
//!
//! Mirrors `legacy/modules/fast-window-dev-dependency-parity.mjs`: every
//! `@tauri-apps/*` frontend package must share the same `major.minor` version
//! as its Rust crate. The checker only reports; narrowing ranges and
//! reinstalling dependencies stay the app's decision.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::Value;

use crate::error::{EucliReleaseError, Result};

/// npm scope of the frontend packages that must track Tauri crate versions.
const NPM_SCOPE: &str = "@tauri-apps/";

/// Crate lock file location relative to an app directory.
const CARGO_LOCK_RELATIVE_PATH: &str = "src-tauri/Cargo.lock";

const DETAIL_MISSING_APP_DIR: &str = "app directory does not exist";
const DETAIL_NOT_A_TAURI_NODE_APP: &str = "not a Tauri Node app";
const DETAIL_NO_TAURI_PACKAGES: &str = "no @tauri-apps dependencies";

/// Per-package dependency status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum DepEntryStatus {
    Ok,
    Loose,
    Drift,
    Unbound,
}

/// One npm package compared against its Rust crate counterpart.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DepEntry {
    pub package_name: String,
    pub crate_name: String,
    pub crate_version: String,
    pub declared_range: String,
    pub installed_version: String,
    pub status: DepEntryStatus,
    pub suggested_range: Option<String>,
}

/// Aggregate dependency status for one app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum AppDepStatus {
    Ok,
    Loose,
    Failing,
    Skipped,
    Unavailable,
}

/// Dependency report for one app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AppDepReport {
    pub app_name: String,
    pub app_dir: String,
    pub status: AppDepStatus,
    pub detail: String,
    pub entries: Vec<DepEntry>,
}

/// Maps an `@tauri-apps/*` npm package name to its Rust crate name.
///
/// `@tauri-apps/api` and `@tauri-apps/cli` track the core `tauri` crate;
/// plugins map to `tauri-plugin-<name>`.
pub fn crate_name_for_npm_package(package_name: &str) -> String {
    let suffix = package_name.strip_prefix(NPM_SCOPE).unwrap_or(package_name);
    if suffix == "api" || suffix == "cli" {
        "tauri".to_string()
    } else {
        format!("tauri-{suffix}")
    }
}

/// Returns the `major.minor` prefix of a version, if present.
pub fn minor_of(version: &str) -> Option<String> {
    let mut parts = version.split('.');
    let major = parts.next()?;
    let minor = parts.next()?;
    Some(format!("{major}.{minor}"))
}

/// Returns `true` when the declared range can cross a minor version boundary.
///
/// `~` ranges and exact `x.y.z` versions stay inside one minor line; every
/// other range (including `^` and wildcards) may cross it.
pub fn range_crosses_minor(range: &str) -> bool {
    let text = range.trim();
    if text.starts_with('~') {
        return false;
    }
    !is_exact_three_digit_version(text)
}

/// Reads `name -> version` pairs from a `Cargo.lock` file.
///
/// A crate may appear in several versions; the first occurrence wins because
/// the outermost declaration is the one the app directly depends on.
pub fn read_crate_versions(cargo_lock_path: &Path) -> Result<BTreeMap<String, String>> {
    let text = fs::read_to_string(cargo_lock_path).map_err(|source| EucliReleaseError::Io {
        context: format!("read Cargo.lock {}", cargo_lock_path.display()),
        source,
    })?;

    let mut versions = BTreeMap::new();
    for block in text.split("[[package]]") {
        if let (Some(name), Some(version)) = (
            find_lock_field(block, "name"),
            find_lock_field(block, "version"),
        ) {
            versions.entry(name).or_insert(version);
        }
    }
    Ok(versions)
}

/// Inspects one app directory and reports its dependency parity.
pub fn inspect_app_deps(app_name: &str, app_dir: &Path) -> AppDepReport {
    let report = |status: AppDepStatus, detail: String, entries: Vec<DepEntry>| AppDepReport {
        app_name: app_name.to_string(),
        app_dir: app_dir.display().to_string(),
        status,
        detail,
        entries,
    };

    if !app_dir.is_dir() {
        return report(
            AppDepStatus::Unavailable,
            DETAIL_MISSING_APP_DIR.to_string(),
            Vec::new(),
        );
    }

    let package_path = app_dir.join("package.json");
    let cargo_lock_path = app_dir.join(CARGO_LOCK_RELATIVE_PATH);
    if !package_path.is_file() || !cargo_lock_path.is_file() {
        return report(
            AppDepStatus::Skipped,
            DETAIL_NOT_A_TAURI_NODE_APP.to_string(),
            Vec::new(),
        );
    }

    let declared = match read_declared_tauri_deps(&package_path) {
        Ok(declared) => declared,
        Err(error) => return report(AppDepStatus::Unavailable, error.to_string(), Vec::new()),
    };
    if declared.is_empty() {
        return report(
            AppDepStatus::Skipped,
            DETAIL_NO_TAURI_PACKAGES.to_string(),
            Vec::new(),
        );
    }

    let crates = match read_crate_versions(&cargo_lock_path) {
        Ok(crates) => crates,
        Err(error) => return report(AppDepStatus::Unavailable, error.to_string(), Vec::new()),
    };

    let entries = declared
        .into_iter()
        .map(|(package_name, declared_range)| {
            inspect_entry(app_dir, &crates, package_name, declared_range)
        })
        .collect::<Vec<_>>();
    let status = aggregate_status(&entries);
    report(status, String::new(), entries)
}

/// Reads `<app_dir>/package.json` and merges `dependencies` with
/// `devDependencies` (the latter wins on duplicate keys), keeping only
/// `@tauri-apps/*` packages in sorted order.
fn read_declared_tauri_deps(package_path: &Path) -> Result<BTreeMap<String, String>> {
    let package = read_json_file(package_path)?;
    let mut declared = BTreeMap::new();
    for field in ["dependencies", "devDependencies"] {
        let Some(dependencies) = package.get(field).and_then(Value::as_object) else {
            continue;
        };
        for (name, range) in dependencies {
            if name.starts_with(NPM_SCOPE) {
                let range = range.as_str().unwrap_or("").to_string();
                declared.insert(name.clone(), range);
            }
        }
    }
    Ok(declared)
}

fn inspect_entry(
    app_dir: &Path,
    crates: &BTreeMap<String, String>,
    package_name: String,
    declared_range: String,
) -> DepEntry {
    let crate_name = crate_name_for_npm_package(&package_name);
    let crate_version = crates.get(&crate_name).cloned().unwrap_or_default();
    let installed_version = read_installed_version(app_dir, &package_name);

    let mut entry = DepEntry {
        package_name,
        crate_name,
        crate_version: crate_version.clone(),
        declared_range,
        installed_version,
        status: DepEntryStatus::Unbound,
        suggested_range: None,
    };

    if crate_version.is_empty() {
        return entry;
    }

    entry.suggested_range = Some(suggested_range(&crate_version));
    let installed_matches = entry.installed_version.is_empty()
        || minor_of(&entry.installed_version) == minor_of(&crate_version);
    entry.status = if !installed_matches {
        DepEntryStatus::Drift
    } else if range_crosses_minor(&entry.declared_range) {
        DepEntryStatus::Loose
    } else {
        DepEntryStatus::Ok
    };
    entry
}

/// Reads the actually installed version from
/// `node_modules/<package>/package.json`; anything unreadable counts as not
/// installed, which cannot drift.
fn read_installed_version(app_dir: &Path, package_name: &str) -> String {
    let path = installed_manifest_path(app_dir, package_name);
    let Ok(text) = fs::read_to_string(path) else {
        return String::new();
    };
    let Ok(package) = serde_json::from_str::<Value>(&text) else {
        return String::new();
    };
    package
        .get("version")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn installed_manifest_path(app_dir: &Path, package_name: &str) -> PathBuf {
    let mut path = app_dir.join("node_modules");
    for segment in package_name.split('/') {
        path.push(segment);
    }
    path.push("package.json");
    path
}

fn suggested_range(crate_version: &str) -> String {
    match minor_of(crate_version) {
        Some(minor) => format!("~{minor}.0"),
        None => format!("~{crate_version}.0"),
    }
}

fn aggregate_status(entries: &[DepEntry]) -> AppDepStatus {
    if entries
        .iter()
        .any(|entry| entry.status == DepEntryStatus::Drift)
    {
        AppDepStatus::Failing
    } else if entries
        .iter()
        .any(|entry| entry.status == DepEntryStatus::Loose)
    {
        AppDepStatus::Loose
    } else {
        AppDepStatus::Ok
    }
}

fn read_json_file(path: &Path) -> Result<Value> {
    let text = fs::read_to_string(path).map_err(|source| EucliReleaseError::Io {
        context: format!("read {}", path.display()),
        source,
    })?;
    serde_json::from_str(&text).map_err(|error| {
        EucliReleaseError::Validation(format!("failed to parse {}: {error}", path.display()))
    })
}

/// Extracts the first `key = "value"` field inside one `[[package]]` block.
fn find_lock_field(block: &str, key: &str) -> Option<String> {
    let prefix = format!("{key} = \"");
    block.lines().find_map(|line| {
        let value = line.trim_start().strip_prefix(&prefix)?;
        let end = value.find('"')?;
        (end > 0).then(|| value[..end].to_string())
    })
}

/// Matches the `d+.d+.d+` shape used by exact version ranges.
fn is_exact_three_digit_version(text: &str) -> bool {
    let mut segments = text.split('.');
    let (Some(major), Some(minor), Some(patch)) =
        (segments.next(), segments.next(), segments.next())
    else {
        return false;
    };
    if segments.next().is_some() {
        return false;
    }
    [major, minor, patch]
        .iter()
        .all(|segment| !segment.is_empty() && segment.bytes().all(|byte| byte.is_ascii_digit()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::tempdir;

    fn write_cargo_lock(app_dir: &Path, crates: &[(&str, &str)]) {
        let cargo_dir = app_dir.join("src-tauri");
        fs::create_dir_all(&cargo_dir).unwrap();
        let blocks = crates
            .iter()
            .map(|(name, version)| {
                format!("[[package]]\nname = \"{name}\"\nversion = \"{version}\"\n")
            })
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(cargo_dir.join("Cargo.lock"), blocks).unwrap();
    }

    fn write_installed(app_dir: &Path, package_name: &str, version: &str) {
        let mut dir = app_dir.join("node_modules");
        for segment in package_name.split('/') {
            dir.push(segment);
        }
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("package.json"),
            json!({ "name": package_name, "version": version }).to_string(),
        )
        .unwrap();
    }

    /// Builds an app directory wired into the protocol with the given
    /// `package.json` dependencies, installed packages and locked crates.
    fn create_app(
        root: &Path,
        name: &str,
        dependencies: &[(&str, &str)],
        installed: &[(&str, &str)],
        crates: &[(&str, &str)],
    ) -> PathBuf {
        let app_dir = root.join(name);
        fs::create_dir_all(&app_dir).unwrap();
        let dependencies = dependencies
            .iter()
            .map(|(package, range)| ((*package).to_string(), Value::String((*range).to_string())))
            .collect::<serde_json::Map<String, Value>>();
        let package = json!({ "name": format!("app-{name}"), "dependencies": dependencies });
        fs::write(app_dir.join("package.json"), package.to_string()).unwrap();
        write_cargo_lock(&app_dir, crates);
        for (package_name, version) in installed {
            write_installed(&app_dir, package_name, version);
        }
        app_dir
    }

    fn entry_statuses(report: &AppDepReport) -> Vec<DepEntryStatus> {
        report
            .entries
            .iter()
            .map(|entry| entry.status.clone())
            .collect()
    }

    #[test]
    fn package_name_mapping_and_minor_judgement() {
        assert_eq!(crate_name_for_npm_package("@tauri-apps/api"), "tauri");
        assert_eq!(crate_name_for_npm_package("@tauri-apps/cli"), "tauri");
        assert_eq!(
            crate_name_for_npm_package("@tauri-apps/plugin-clipboard-manager"),
            "tauri-plugin-clipboard-manager"
        );
        assert_eq!(minor_of("2.11.5"), Some("2.11".to_string()));
        assert_eq!(minor_of("2.11"), Some("2.11".to_string()));
        assert_eq!(minor_of("2"), None);
        assert_eq!(minor_of(""), None);

        assert!(!range_crosses_minor("~2.11.0"));
        assert!(!range_crosses_minor("2.11.1"));
        assert!(range_crosses_minor("^2.11.0"));
        assert!(range_crosses_minor("*"));
    }

    #[test]
    fn range_crossing_rules_trim_and_require_exact_three_segments() {
        assert!(!range_crosses_minor("  ~2.11.0  "));
        assert!(!range_crosses_minor(" 2.11.1 "));
        assert!(range_crosses_minor(">=2.11.0"));
        assert!(range_crosses_minor("2.11"));
        assert!(range_crosses_minor("2.11.1.0"));
        assert!(range_crosses_minor("2.x.1"));
        assert!(range_crosses_minor(""));
        assert!(range_crosses_minor("latest"));
    }

    #[test]
    fn installed_minor_mismatch_is_drift_and_wide_range_is_loose() {
        let root = tempdir().unwrap();

        let drift_dir = create_app(
            root.path(),
            "drift",
            &[("@tauri-apps/api", "~2.11.0")],
            &[("@tauri-apps/api", "2.12.5")],
            &[("tauri", "2.11.1")],
        );
        let drifted = inspect_app_deps("drift", &drift_dir);
        assert_eq!(drifted.app_name, "drift");
        assert_eq!(drifted.app_dir, drift_dir.display().to_string());
        assert_eq!(drifted.status, AppDepStatus::Failing);
        assert_eq!(drifted.detail, "");
        assert_eq!(entry_statuses(&drifted), vec![DepEntryStatus::Drift]);
        assert_eq!(drifted.entries[0].crate_name, "tauri");
        assert_eq!(drifted.entries[0].crate_version, "2.11.1");
        assert_eq!(drifted.entries[0].declared_range, "~2.11.0");
        assert_eq!(drifted.entries[0].installed_version, "2.12.5");
        assert_eq!(
            drifted.entries[0].suggested_range.as_deref(),
            Some("~2.11.0")
        );

        let loose_dir = create_app(
            root.path(),
            "loose",
            &[("@tauri-apps/api", "^2.11.0")],
            &[("@tauri-apps/api", "2.11.1")],
            &[("tauri", "2.11.1")],
        );
        let loose = inspect_app_deps("loose", &loose_dir);
        assert_eq!(loose.status, AppDepStatus::Loose);
        assert_eq!(entry_statuses(&loose), vec![DepEntryStatus::Loose]);

        let ok_dir = create_app(
            root.path(),
            "ok",
            &[
                ("@tauri-apps/api", "~2.11.0"),
                ("@tauri-apps/plugin-clipboard-manager", "~2.3.0"),
            ],
            &[
                ("@tauri-apps/api", "2.11.1"),
                ("@tauri-apps/plugin-clipboard-manager", "2.3.3"),
            ],
            &[
                ("tauri", "2.11.1"),
                ("tauri-plugin-clipboard-manager", "2.3.2"),
            ],
        );
        let ok = inspect_app_deps("ok", &ok_dir);
        assert_eq!(ok.status, AppDepStatus::Ok);
        assert_eq!(
            entry_statuses(&ok),
            vec![DepEntryStatus::Ok, DepEntryStatus::Ok]
        );
        assert_eq!(ok.entries[0].package_name, "@tauri-apps/api");
        assert_eq!(
            ok.entries[1].package_name,
            "@tauri-apps/plugin-clipboard-manager"
        );
    }

    #[test]
    fn missing_crate_is_unbound_and_non_tauri_apps_are_skipped() {
        let root = tempdir().unwrap();

        let unbound_dir = create_app(
            root.path(),
            "unbound",
            &[("@tauri-apps/api", "~2.11.0")],
            &[("@tauri-apps/api", "2.11.1")],
            &[],
        );
        let unbound = inspect_app_deps("unbound", &unbound_dir);
        assert_eq!(unbound.status, AppDepStatus::Ok);
        assert_eq!(entry_statuses(&unbound), vec![DepEntryStatus::Unbound]);
        assert_eq!(unbound.entries[0].crate_version, "");
        assert_eq!(unbound.entries[0].suggested_range, None);

        let plain_dir = root.path().join("plain");
        fs::create_dir_all(&plain_dir).unwrap();
        fs::write(
            plain_dir.join("package.json"),
            json!({ "dependencies": { "react": "^18.0.0" } }).to_string(),
        )
        .unwrap();
        let plain = inspect_app_deps("plain", &plain_dir);
        assert_eq!(plain.status, AppDepStatus::Skipped);
        assert_eq!(plain.detail, DETAIL_NOT_A_TAURI_NODE_APP);
        assert!(plain.entries.is_empty());

        let node_only_dir = root.path().join("node-only");
        fs::create_dir_all(&node_only_dir).unwrap();
        fs::write(
            node_only_dir.join("package.json"),
            json!({ "dependencies": { "react": "^18.0.0" } }).to_string(),
        )
        .unwrap();
        write_cargo_lock(&node_only_dir, &[("tauri", "2.11.1")]);
        let node_only = inspect_app_deps("node-only", &node_only_dir);
        assert_eq!(node_only.status, AppDepStatus::Skipped);
        assert_eq!(node_only.detail, DETAIL_NO_TAURI_PACKAGES);
        assert!(node_only.entries.is_empty());
    }

    #[test]
    fn app_status_aggregates_failing_loose_skipped_and_unavailable() {
        let root = tempdir().unwrap();

        let failing_dir = create_app(
            root.path(),
            "failing",
            &[("@tauri-apps/api", "~2.11.0")],
            &[("@tauri-apps/api", "2.12.5")],
            &[("tauri", "2.11.0")],
        );
        let loose_dir = create_app(
            root.path(),
            "loose",
            &[("@tauri-apps/api", "^2.11.0")],
            &[("@tauri-apps/api", "2.11.1")],
            &[("tauri", "2.11.0")],
        );
        let plain_dir = root.path().join("plain");
        fs::create_dir_all(&plain_dir).unwrap();
        fs::write(
            plain_dir.join("package.json"),
            json!({ "dependencies": { "react": "^18.0.0" } }).to_string(),
        )
        .unwrap();
        let gone_dir = root.path().join("gone");

        let statuses = [
            ("failing", inspect_app_deps("failing", &failing_dir).status),
            ("loose", inspect_app_deps("loose", &loose_dir).status),
            ("plain", inspect_app_deps("plain", &plain_dir).status),
            ("gone", inspect_app_deps("gone", &gone_dir).status),
        ];
        assert_eq!(
            statuses,
            [
                ("failing", AppDepStatus::Failing),
                ("loose", AppDepStatus::Loose),
                ("plain", AppDepStatus::Skipped),
                ("gone", AppDepStatus::Unavailable),
            ]
        );
    }

    #[test]
    fn dev_dependencies_are_merged_and_override_dependencies() {
        let root = tempdir().unwrap();
        let app_dir = root.path().join("merged");
        fs::create_dir_all(&app_dir).unwrap();
        fs::write(
            app_dir.join("package.json"),
            json!({
                "dependencies": {
                    "@tauri-apps/api": "~2.11.0",
                    "react": "^18.0.0",
                },
                "devDependencies": {
                    "@tauri-apps/api": "^2.12.0",
                    "@tauri-apps/cli": "~2.11.0",
                },
            })
            .to_string(),
        )
        .unwrap();
        write_cargo_lock(&app_dir, &[("tauri", "2.11.1")]);

        let report = inspect_app_deps("merged", &app_dir);
        assert_eq!(report.status, AppDepStatus::Loose);
        assert_eq!(
            entry_statuses(&report),
            vec![DepEntryStatus::Loose, DepEntryStatus::Ok]
        );
        assert_eq!(report.entries[0].package_name, "@tauri-apps/api");
        assert_eq!(report.entries[0].declared_range, "^2.12.0");
        assert_eq!(report.entries[0].crate_name, "tauri");
        assert_eq!(report.entries[1].package_name, "@tauri-apps/cli");
        assert_eq!(report.entries[1].declared_range, "~2.11.0");
        assert_eq!(report.entries[1].crate_name, "tauri");
    }

    #[test]
    fn a_missing_installed_version_cannot_drift() {
        let root = tempdir().unwrap();
        let app_dir = create_app(
            root.path(),
            "uninstalled",
            &[("@tauri-apps/api", "~2.11.0")],
            &[],
            &[("tauri", "2.11.1")],
        );

        let report = inspect_app_deps("uninstalled", &app_dir);
        assert_eq!(report.status, AppDepStatus::Ok);
        assert_eq!(entry_statuses(&report), vec![DepEntryStatus::Ok]);
        assert_eq!(report.entries[0].installed_version, "");
        assert_eq!(
            report.entries[0].suggested_range.as_deref(),
            Some("~2.11.0")
        );
    }

    #[test]
    fn unreadable_installed_manifest_counts_as_not_installed() {
        let root = tempdir().unwrap();
        let app_dir = create_app(
            root.path(),
            "broken-install",
            &[("@tauri-apps/api", "~2.11.0")],
            &[],
            &[("tauri", "2.11.1")],
        );
        let installed_dir = app_dir.join("node_modules").join("@tauri-apps").join("api");
        fs::create_dir_all(&installed_dir).unwrap();
        fs::write(installed_dir.join("package.json"), b"{ not json").unwrap();

        let report = inspect_app_deps("broken-install", &app_dir);
        assert_eq!(report.status, AppDepStatus::Ok);
        assert_eq!(report.entries[0].installed_version, "");
    }

    #[test]
    fn malformed_package_json_is_unavailable() {
        let root = tempdir().unwrap();
        let app_dir = root.path().join("broken");
        fs::create_dir_all(&app_dir).unwrap();
        fs::write(app_dir.join("package.json"), b"{ not json").unwrap();
        write_cargo_lock(&app_dir, &[]);

        let report = inspect_app_deps("broken", &app_dir);
        assert_eq!(report.status, AppDepStatus::Unavailable);
        assert!(report.detail.contains("package.json"));
        assert!(report.entries.is_empty());
    }

    #[test]
    fn read_crate_versions_keeps_first_occurrence_per_crate() {
        let root = tempdir().unwrap();
        let lock = root.path().join("Cargo.lock");
        fs::write(
            &lock,
            concat!(
                "version = 3\n\n",
                "[[package]]\nname = \"tauri\"\nversion = \"2.11.1\"\ndependencies = []\n\n",
                "[[package]]\nname = \"serde\"\nversion = \"1.0.0\"\n\n",
                "[[package]]\nname = \"tauri\"\nversion = \"2.10.0\"\n\n",
                "[[package]]\nname = \"nameless\"\n",
            ),
        )
        .unwrap();

        let versions = read_crate_versions(&lock).unwrap();
        assert_eq!(versions.len(), 2);
        assert_eq!(versions.get("tauri").map(String::as_str), Some("2.11.1"));
        assert_eq!(versions.get("serde").map(String::as_str), Some("1.0.0"));
        assert!(!versions.contains_key("nameless"));
    }

    #[test]
    fn read_crate_versions_reports_missing_file() {
        let root = tempdir().unwrap();
        assert!(matches!(
            read_crate_versions(&root.path().join("missing.lock")),
            Err(EucliReleaseError::Io { .. })
        ));
    }
}

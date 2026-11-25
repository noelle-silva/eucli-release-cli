//! Offline store package verifier.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::Serialize;
use serde_json::{json, Value};

use crate::common::{self, ArtifactFacts};
use crate::error::{EucliReleaseError, Result};
use crate::manifest::{ManifestFacts, MANIFEST_FILE_NAME};
use crate::packager::{read_app_manifest_for_pack, unpack_zip_safe, DIST_DIR_NAME};

/// Reserved directory name that must not appear in a store package.
const RESERVED_DATA_DIR_NAME: &str = "data";

/// Outcome of a single verification check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VerifyCheck {
    pub name: String,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Catalog entry facts confirmed by an optional local catalog check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CatalogCheckResult {
    pub id: String,
    pub version: String,
    pub sha256: String,
    #[serde(rename = "downloadUrl")]
    pub download_url: String,
}

/// Full verification result for one store package.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VerifyResult {
    #[serde(rename = "appId")]
    pub app_id: String,
    pub version: String,
    pub artifact: ArtifactFacts,
    pub checks: Vec<VerifyCheck>,
    pub catalog: Option<CatalogCheckResult>,
}

/// Picks the most recently modified non-hidden file in `<protocol_dir>/dist`.
pub fn latest_artifact_in_dist(protocol_dir: &Path) -> Result<PathBuf> {
    let dist_dir = protocol_dir.join(DIST_DIR_NAME);
    let entries = fs::read_dir(&dist_dir).map_err(|source| dist_unreadable(&dist_dir, source))?;

    let mut candidates = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|source| dist_unreadable(&dist_dir, source))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        let metadata = fs::metadata(&path).map_err(|source| artifact_unreadable(&path, source))?;
        if !metadata.is_file() {
            continue;
        }
        let modified = metadata
            .modified()
            .map_err(|source| artifact_unreadable(&path, source))?;
        candidates.push(DistCandidate {
            path,
            name,
            modified,
        });
    }

    if candidates.is_empty() {
        return Err(EucliReleaseError::Verification(format!(
            "dist directory has no artifact files: {} (use --zip to pick an artifact)",
            dist_dir.display()
        )));
    }

    // Newest modification time wins; equal timestamps fall back to name order.
    candidates.sort_by(|left, right| {
        right
            .modified
            .cmp(&left.modified)
            .then_with(|| left.name.cmp(&right.name))
    });
    Ok(candidates.remove(0).path)
}

/// One candidate artifact discovered in the protocol `dist` directory.
struct DistCandidate {
    path: PathBuf,
    name: String,
    modified: SystemTime,
}

fn dist_unreadable(dist_dir: &Path, source: std::io::Error) -> EucliReleaseError {
    EucliReleaseError::Verification(format!(
        "dist directory is not readable: {} (use --zip to pick an artifact): {source}",
        dist_dir.display()
    ))
}

fn artifact_unreadable(path: &Path, source: std::io::Error) -> EucliReleaseError {
    EucliReleaseError::Verification(format!(
        "dist artifact is not readable: {}: {source}",
        path.display()
    ))
}

/// Verifies a store package offline against its source manifest.
pub fn verify_store_package(
    app_dir: &Path,
    zip_path: Option<&Path>,
    catalog_path: Option<&Path>,
) -> Result<VerifyResult> {
    let (protocol_dir, manifest) = read_app_manifest_for_pack(app_dir)?;
    let version = common::read_version(app_dir, &manifest.version_source)?;

    let target_zip = match zip_path {
        Some(path) => path.to_path_buf(),
        None => latest_artifact_in_dist(&protocol_dir)?,
    };
    let artifact = common::artifact_facts(&target_zip)?;

    let temp_dir = tempfile::tempdir()
        .map_err(|source| io_error("create temporary verification directory", source))?;
    unpack_zip_safe(&artifact.path, temp_dir.path())?;

    let packaged = read_packaged_manifest(temp_dir.path())?;
    compare_packaged_manifest(&packaged, &manifest, &version)?;
    let mut checks = vec![VerifyCheck::passed("packaged-manifest", None)];

    let packaged_icon = common::normalize_relative_path(
        packaged
            .get("package")
            .and_then(|package| package.get("icon"))
            .and_then(Value::as_str)
            .unwrap_or_default(),
        "package.icon",
    )?;
    if !is_non_empty_file(&temp_dir.path().join(&packaged_icon)) {
        return Err(EucliReleaseError::Verification(format!(
            "store package is missing an icon or the icon is empty: {packaged_icon}"
        )));
    }
    checks.push(VerifyCheck::passed("icon", Some(packaged_icon)));

    if !temp_dir.path().join(&manifest.executable).exists() {
        return Err(EucliReleaseError::Verification(format!(
            "store package is missing the entry executable: {}",
            manifest.executable
        )));
    }
    checks.push(VerifyCheck::passed(
        "windows-executable",
        Some(manifest.executable.clone()),
    ));

    if temp_dir.path().join(RESERVED_DATA_DIR_NAME).exists()
        && !is_reserved_name_exempted(&manifest, RESERVED_DATA_DIR_NAME)
    {
        return Err(EucliReleaseError::Verification(format!(
            "store package must not contain the reserved data directory: {RESERVED_DATA_DIR_NAME}"
        )));
    }
    checks.push(VerifyCheck::passed("no-reserved-data-dir", None));

    let catalog = match catalog_path {
        Some(path) => {
            let result = verify_catalog_entry(path, &manifest, &version, &artifact.sha256)?;
            checks.push(VerifyCheck::passed(
                "catalog-entry",
                Some(result.id.clone()),
            ));
            Some(result)
        }
        None => None,
    };

    Ok(VerifyResult {
        app_id: manifest.id,
        version,
        artifact,
        checks,
        catalog,
    })
}

impl VerifyCheck {
    fn passed(name: &str, detail: Option<String>) -> Self {
        Self {
            name: name.to_string(),
            ok: true,
            detail,
        }
    }
}

fn read_packaged_manifest(package_root: &Path) -> Result<Value> {
    let path = package_root.join(MANIFEST_FILE_NAME);
    if !path.is_file() {
        return Err(EucliReleaseError::Verification(format!(
            "store package is missing {MANIFEST_FILE_NAME}"
        )));
    }
    let text = fs::read_to_string(&path)
        .map_err(|source| io_error(format!("read {}", path.display()), source))?;
    serde_json::from_str(&text).map_err(|error| {
        EucliReleaseError::Verification(format!(
            "parse packaged {MANIFEST_FILE_NAME} {}: {error}",
            path.display()
        ))
    })
}

fn compare_packaged_manifest(
    packaged: &Value,
    manifest: &ManifestFacts,
    version: &str,
) -> Result<()> {
    assert_same_json(
        packaged.get("type"),
        Some(&Value::String(manifest.app_type.clone())),
        "type",
    )?;
    assert_same_json(
        packaged.get("id"),
        Some(&Value::String(manifest.id.clone())),
        "id",
    )?;
    assert_same_json(
        packaged.get("name"),
        Some(&Value::String(manifest.name.clone())),
        "name",
    )?;
    assert_same_json(
        packaged.get("description"),
        Some(&Value::String(manifest.description.clone())),
        "description",
    )?;
    assert_same_json(
        Some(&normalize_packaged_commands(packaged.get("commands"))),
        Some(&json!(manifest.commands)),
        "commands",
    )?;
    assert_same_json(
        normalize_optional(packaged.get("service")),
        manifest.service.as_ref(),
        "service",
    )?;

    let packaged_package = packaged.get("package");
    assert_same_json(
        packaged_package.and_then(|package| package.get("windowsExecutable")),
        Some(&Value::String(manifest.executable.clone())),
        "package.windowsExecutable",
    )?;
    assert_same_json(
        packaged_package.and_then(|package| package.get("icon")),
        Some(&Value::String(common::store_icon_package_path(
            &manifest.icon,
        ))),
        "package.icon",
    )?;
    assert_same_text(
        packaged
            .get("version")
            .and_then(Value::as_str)
            .map(str::trim),
        Some(version),
        "version",
    )?;
    Ok(())
}

fn assert_same_text(actual: Option<&str>, expected: Option<&str>, field: &str) -> Result<()> {
    if actual == expected {
        return Ok(());
    }
    Err(EucliReleaseError::Verification(format!(
        "packaged manifest {field} does not match the source manifest: packaged={}, source={}",
        render_text(actual),
        render_text(expected)
    )))
}

fn assert_same_json(actual: Option<&Value>, expected: Option<&Value>, field: &str) -> Result<()> {
    let same = match (actual, expected) {
        (Some(actual), Some(expected)) => actual == expected,
        (None, None) => true,
        _ => false,
    };
    if same {
        return Ok(());
    }
    Err(EucliReleaseError::Verification(format!(
        "packaged manifest {field} does not match the source manifest: packaged={}, source={}",
        render_json(actual),
        render_json(expected)
    )))
}

fn normalize_optional(value: Option<&Value>) -> Option<&Value> {
    match value {
        None | Some(Value::Null) => None,
        Some(value) => Some(value),
    }
}

/// Commands are compared semantically: an absent or `null` list equals `[]`,
/// and both sides participate with trimmed `{ id, title }` fields.
fn normalize_packaged_commands(value: Option<&Value>) -> Value {
    match value {
        None | Some(Value::Null) => json!([]),
        Some(Value::Array(items)) => Value::Array(
            items
                .iter()
                .map(|item| {
                    json!({
                        "id": item
                            .get("id")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .trim(),
                        "title": item
                            .get("title")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .trim(),
                    })
                })
                .collect(),
        ),
        Some(other) => other.clone(),
    }
}

fn is_non_empty_file(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|metadata| metadata.is_file() && metadata.len() > 0)
}

fn is_reserved_name_exempted(manifest: &ManifestFacts, name: &str) -> bool {
    manifest
        .reserved_name_exemptions
        .iter()
        .any(|exemption| exemption.name == name)
}

fn verify_catalog_entry(
    catalog_path: &Path,
    manifest: &ManifestFacts,
    version: &str,
    sha256: &str,
) -> Result<CatalogCheckResult> {
    let text = fs::read_to_string(catalog_path).map_err(|source| {
        io_error(
            format!("read local catalog {}", catalog_path.display()),
            source,
        )
    })?;
    let catalog: Value = serde_json::from_str(&text).map_err(|error| {
        EucliReleaseError::Verification(format!(
            "parse local catalog {}: {error}",
            catalog_path.display()
        ))
    })?;

    let entry = catalog
        .get("apps")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|app| {
            app.get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .is_some_and(|id| id == manifest.id)
        })
        .ok_or_else(|| {
            EucliReleaseError::Verification(format!(
                "local catalog has no entry for app: {}",
                manifest.id
            ))
        })?;

    let entry_version = entry
        .get("version")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    if entry_version != version {
        return Err(EucliReleaseError::Verification(format!(
            "local catalog entry version does not match: catalog={entry_version}, expected={version}"
        )));
    }

    let windows = entry
        .get("platforms")
        .and_then(|platforms| platforms.get("windows"));
    let entry_sha256 = windows
        .and_then(|windows| windows.get("sha256"))
        .and_then(Value::as_str)
        .map(str::trim)
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    if entry_sha256 != sha256 {
        return Err(EucliReleaseError::Verification(format!(
            "local catalog entry sha256 does not match: catalog={entry_sha256}, artifact={sha256}"
        )));
    }

    Ok(CatalogCheckResult {
        id: manifest.id.clone(),
        version: entry_version.to_string(),
        sha256: entry_sha256,
        download_url: windows
            .and_then(|windows| windows.get("downloadUrl"))
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default()
            .to_string(),
    })
}

fn render_json(value: Option<&Value>) -> String {
    match value {
        Some(value) => value.to_string(),
        None => "absent".to_string(),
    }
}

fn render_text(value: Option<&str>) -> String {
    match value {
        Some(value) => format!("{value:?}"),
        None => "absent".to_string(),
    }
}

fn io_error(context: impl Into<String>, source: io::Error) -> EucliReleaseError {
    EucliReleaseError::Io {
        context: context.into(),
        source,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packager::PROTOCOL_DIR_NAME;
    use std::fs::{File, FileTimes};
    use std::time::Duration;
    use tempfile::TempDir;

    fn write_bytes(path: &Path, contents: &[u8]) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, contents).unwrap();
    }

    fn write_json(path: &Path, value: &Value) {
        let text = format!("{}\n", serde_json::to_string_pretty(value).unwrap());
        write_bytes(path, text.as_bytes());
    }

    fn source_manifest(options: &FixtureOptions) -> Value {
        let mut manifest = json!({
            "type": "desktop-app",
            "id": "sample-app",
            "name": "Sample App",
            "description": "Sample description",
            "versionSource": "release.json",
            "package": { "windowsExecutable": "sample-app.exe", "icon": "assets/icon.svg" },
            "commands": [{ "id": "open", "title": "Open" }]
        });
        if let Some(overrides) = &options.source_overrides {
            merge_object(manifest.as_object_mut().unwrap(), overrides);
        }
        manifest
    }

    fn merge_object(target: &mut serde_json::Map<String, Value>, overrides: &Value) {
        for (key, value) in overrides.as_object().unwrap() {
            target.insert(key.clone(), value.clone());
        }
    }

    #[derive(Default)]
    struct FixtureOptions {
        source_overrides: Option<Value>,
        packaged_overrides: Option<Value>,
        omit_packaged_manifest: bool,
        omit_packaged_commands: bool,
        omit_icon: bool,
        omit_exe: bool,
        empty_icon: bool,
        include_data_dir: bool,
        source_icon_path: Option<&'static str>,
        zip_name: Option<&'static str>,
    }

    struct Fixture {
        _root: TempDir,
        root: PathBuf,
        protocol_dir: PathBuf,
        zip_path: PathBuf,
    }

    fn create_fixture(options: FixtureOptions) -> Fixture {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_path_buf();
        let protocol_dir = root.join(PROTOCOL_DIR_NAME);
        write_bytes(&root.join("release.json"), br#"{"version":"1.2.3"}"#);
        let source_icon_path = options.source_icon_path.unwrap_or("assets/icon.svg");
        let icon_contents: &[u8] = if options.empty_icon {
            b""
        } else {
            b"<svg>icon</svg>"
        };
        write_bytes(&root.join(source_icon_path), icon_contents);

        let manifest = source_manifest(&options);
        write_json(&protocol_dir.join(MANIFEST_FILE_NAME), &manifest);

        let package_dir = root.join("package-src");
        fs::create_dir_all(package_dir.join("assets")).unwrap();
        if !options.omit_exe {
            write_bytes(&package_dir.join("sample-app.exe"), b"fake-exe");
        }
        if !options.omit_icon {
            write_bytes(&package_dir.join("assets/icon.svg"), icon_contents);
        }
        if options.include_data_dir {
            write_bytes(&package_dir.join("data/icudtl.dat"), b"x");
        }

        let mut packaged = json!({
            "type": manifest["type"],
            "id": manifest["id"],
            "name": manifest["name"],
            "description": manifest["description"],
            "version": "1.2.3",
            "package": manifest["package"],
            "commands": manifest["commands"],
        });
        if options.omit_packaged_commands {
            packaged.as_object_mut().unwrap().remove("commands");
        }
        if let Some(overrides) = &options.packaged_overrides {
            merge_object(packaged.as_object_mut().unwrap(), overrides);
        }
        if !options.omit_packaged_manifest {
            write_json(&package_dir.join(MANIFEST_FILE_NAME), &packaged);
        }

        let dist_dir = protocol_dir.join("dist");
        fs::create_dir_all(&dist_dir).unwrap();
        let zip_path = dist_dir.join(options.zip_name.unwrap_or("sample-app-1.2.3-windows.zip"));
        crate::packager::pack_zip_dir(&package_dir, &zip_path).unwrap();

        Fixture {
            _root: temp,
            root,
            protocol_dir,
            zip_path,
        }
    }

    fn check_names(result: &VerifyResult) -> Vec<&str> {
        result
            .checks
            .iter()
            .map(|check| check.name.as_str())
            .collect()
    }

    #[test]
    fn verifies_complete_store_package_and_reports_summary() {
        let fixture = create_fixture(FixtureOptions::default());
        let result = verify_store_package(&fixture.root, None, None).unwrap();

        assert_eq!(result.app_id, "sample-app");
        assert_eq!(result.version, "1.2.3");
        let sha256 = &result.artifact.sha256;
        assert_eq!(sha256.len(), 64);
        assert!(sha256
            .chars()
            .all(|ch| ch.is_ascii_digit() || ('a'..='f').contains(&ch)));
        assert_eq!(
            check_names(&result),
            [
                "packaged-manifest",
                "icon",
                "windows-executable",
                "no-reserved-data-dir",
            ]
        );
        assert!(result.checks.iter().all(|check| check.ok));
        assert_eq!(result.catalog, None);
    }

    #[test]
    fn missing_packaged_commands_normalize_to_empty_list() {
        let fixture = create_fixture(FixtureOptions {
            source_overrides: Some(json!({ "commands": [] })),
            omit_packaged_commands: true,
            ..FixtureOptions::default()
        });
        let result = verify_store_package(&fixture.root, None, None).unwrap();
        assert_eq!(result.app_id, "sample-app");
    }

    #[test]
    fn defaults_to_any_artifact_in_dist_without_name_guessing() {
        let fixture = create_fixture(FixtureOptions {
            zip_name: Some("sample-app_1.2.3_windows-x64.zip"),
            ..FixtureOptions::default()
        });
        let result = verify_store_package(&fixture.root, None, None).unwrap();
        assert_eq!(
            result.artifact.file_name,
            "sample-app_1.2.3_windows-x64.zip"
        );
    }

    #[test]
    fn picks_most_recently_modified_artifact() {
        let fixture = create_fixture(FixtureOptions::default());
        let stale_zip = fixture
            .protocol_dir
            .join("dist/sample-app-0.9.9-windows.zip");
        fs::copy(&fixture.zip_path, &stale_zip).unwrap();
        set_modified(&stale_zip, SystemTime::now() - Duration::from_secs(60));

        let result = verify_store_package(&fixture.root, None, None).unwrap();
        assert_eq!(result.artifact.file_name, "sample-app-1.2.3-windows.zip");
    }

    #[test]
    fn explicit_zip_takes_priority_over_dist_lookup() {
        let fixture = create_fixture(FixtureOptions {
            zip_name: Some("sample-app_1.2.3_windows-x64.zip"),
            ..FixtureOptions::default()
        });
        let result = verify_store_package(&fixture.root, Some(&fixture.zip_path), None).unwrap();
        assert_eq!(
            result.artifact.file_name,
            "sample-app_1.2.3_windows-x64.zip"
        );

        let missing = fixture.root.join("missing.zip");
        let error = verify_store_package(&fixture.root, Some(&missing), None).unwrap_err();
        assert!(matches!(error, EucliReleaseError::Io { .. }));
    }

    #[test]
    fn rejects_package_missing_packaged_manifest() {
        let fixture = create_fixture(FixtureOptions {
            omit_packaged_manifest: true,
            ..FixtureOptions::default()
        });
        let error = verify_store_package(&fixture.root, None, None).unwrap_err();
        assert!(matches!(error, EucliReleaseError::Verification(_)));
        assert!(error.to_string().contains(MANIFEST_FILE_NAME));
    }

    #[test]
    fn rejects_packaged_service_mismatch() {
        let fixture = create_fixture(FixtureOptions {
            packaged_overrides: Some(json!({
                "service": {
                    "ready": { "type": "log", "match": "is ready" },
                    "stop": { "type": "terminate" }
                }
            })),
            ..FixtureOptions::default()
        });
        let error = verify_store_package(&fixture.root, None, None).unwrap_err();
        assert!(matches!(error, EucliReleaseError::Verification(_)));
        assert!(error.to_string().contains("service"));
    }

    #[test]
    fn accepts_icon_rewritten_to_package_relative_path() {
        let fixture = create_fixture(FixtureOptions {
            source_icon_path: Some(".fast-window-dev-protocol/assets/icon.svg"),
            source_overrides: Some(json!({
                "package": {
                    "windowsExecutable": "sample-app.exe",
                    "icon": ".fast-window-dev-protocol/assets/icon.svg"
                }
            })),
            packaged_overrides: Some(json!({
                "package": {
                    "windowsExecutable": "sample-app.exe",
                    "icon": "assets/icon.svg"
                }
            })),
            ..FixtureOptions::default()
        });
        let result = verify_store_package(&fixture.root, None, None).unwrap();
        let icon_check = result
            .checks
            .iter()
            .find(|check| check.name == "icon")
            .expect("icon check");
        assert_eq!(icon_check.detail.as_deref(), Some("assets/icon.svg"));
    }

    #[test]
    fn rejects_unrewritten_icon_path() {
        let fixture = create_fixture(FixtureOptions {
            source_icon_path: Some(".fast-window-dev-protocol/assets/icon.svg"),
            source_overrides: Some(json!({
                "package": {
                    "windowsExecutable": "sample-app.exe",
                    "icon": ".fast-window-dev-protocol/assets/icon.svg"
                }
            })),
            packaged_overrides: Some(json!({
                "package": {
                    "windowsExecutable": "sample-app.exe",
                    "icon": ".fast-window-dev-protocol/assets/icon.svg"
                }
            })),
            ..FixtureOptions::default()
        });
        let error = verify_store_package(&fixture.root, None, None).unwrap_err();
        assert!(matches!(error, EucliReleaseError::Verification(_)));
        assert!(error.to_string().contains("package.icon"));
    }

    #[test]
    fn rejects_tampered_packaged_manifest() {
        let fixture = create_fixture(FixtureOptions {
            packaged_overrides: Some(json!({ "name": "Other App" })),
            ..FixtureOptions::default()
        });
        let error = verify_store_package(&fixture.root, None, None).unwrap_err();
        assert!(matches!(error, EucliReleaseError::Verification(_)));
        assert!(error.to_string().contains("name"));
    }

    #[test]
    fn rejects_version_mismatch() {
        let fixture = create_fixture(FixtureOptions {
            packaged_overrides: Some(json!({ "version": "9.9.9" })),
            ..FixtureOptions::default()
        });
        let error = verify_store_package(&fixture.root, None, None).unwrap_err();
        assert!(matches!(error, EucliReleaseError::Verification(_)));
        assert!(error.to_string().contains("version"));
    }

    #[test]
    fn rejects_package_missing_icon() {
        let fixture = create_fixture(FixtureOptions {
            omit_icon: true,
            ..FixtureOptions::default()
        });
        let error = verify_store_package(&fixture.root, None, None).unwrap_err();
        assert!(matches!(error, EucliReleaseError::Verification(_)));
        assert!(error.to_string().contains("icon"));
    }

    #[test]
    fn rejects_package_with_empty_icon() {
        let fixture = create_fixture(FixtureOptions {
            empty_icon: true,
            ..FixtureOptions::default()
        });
        let error = verify_store_package(&fixture.root, None, None).unwrap_err();
        assert!(matches!(error, EucliReleaseError::Verification(_)));
        assert!(error.to_string().contains("icon"));
    }

    #[test]
    fn rejects_package_missing_executable() {
        let fixture = create_fixture(FixtureOptions {
            omit_exe: true,
            ..FixtureOptions::default()
        });
        let error = verify_store_package(&fixture.root, None, None).unwrap_err();
        assert!(matches!(error, EucliReleaseError::Verification(_)));
        assert!(error.to_string().contains("executable"));
    }

    #[test]
    fn rejects_reserved_data_directory_unless_exempted() {
        let blocked = create_fixture(FixtureOptions {
            include_data_dir: true,
            ..FixtureOptions::default()
        });
        let error = verify_store_package(&blocked.root, None, None).unwrap_err();
        assert!(matches!(error, EucliReleaseError::Verification(_)));
        assert!(error.to_string().contains("data"));

        let allowed = create_fixture(FixtureOptions {
            include_data_dir: true,
            source_overrides: Some(json!({
                "reservedNameExemptions": [{ "name": "data", "reason": "runtime resources" }]
            })),
            ..FixtureOptions::default()
        });
        let result = verify_store_package(&allowed.root, None, None).unwrap();
        assert!(result
            .checks
            .iter()
            .any(|check| check.name == "no-reserved-data-dir" && check.ok));
    }

    #[test]
    fn optional_local_catalog_entry_is_verified() {
        let fixture = create_fixture(FixtureOptions::default());
        let sha256 = common::sha256_file_hex(&fixture.zip_path).unwrap();
        let catalog_path = fixture.root.join("catalog.json");
        write_json(
            &catalog_path,
            &json!({
                "catalogVersion": 2,
                "apps": [{
                    "id": "sample-app",
                    "name": "Sample App",
                    "version": "1.2.3",
                    "platforms": {
                        "windows": {
                            "downloadUrl": "https://example.com/sample-app-1.2.3-windows.zip",
                            "sha256": sha256
                        }
                    }
                }],
                "plugins": []
            }),
        );

        let result = verify_store_package(&fixture.root, None, Some(&catalog_path)).unwrap();
        let catalog = result.catalog.expect("catalog result");
        assert_eq!(catalog.id, "sample-app");
        assert_eq!(catalog.version, "1.2.3");
        assert_eq!(catalog.sha256, sha256);
        assert_eq!(
            catalog.download_url,
            "https://example.com/sample-app-1.2.3-windows.zip"
        );
        assert!(result
            .checks
            .iter()
            .any(|check| check.name == "catalog-entry" && check.ok));

        write_json(
            &catalog_path,
            &json!({
                "catalogVersion": 2,
                "apps": [{
                    "id": "sample-app",
                    "name": "Sample App",
                    "version": "1.2.3",
                    "platforms": {
                        "windows": {
                            "downloadUrl": "https://example.com/sample-app-1.2.3-windows.zip",
                            "sha256": "f".repeat(64)
                        }
                    }
                }],
                "plugins": []
            }),
        );
        let error = verify_store_package(&fixture.root, None, Some(&catalog_path)).unwrap_err();
        assert!(matches!(error, EucliReleaseError::Verification(_)));
        assert!(error.to_string().contains("sha256"));

        let version_mismatch = fixture.root.join("catalog-version-mismatch.json");
        write_json(
            &version_mismatch,
            &json!({
                "catalogVersion": 2,
                "apps": [{
                    "id": "sample-app",
                    "name": "Sample App",
                    "version": "9.9.9",
                    "platforms": {
                        "windows": {
                            "downloadUrl": "https://example.com/sample-app-1.2.3-windows.zip",
                            "sha256": common::sha256_file_hex(&fixture.zip_path).unwrap()
                        }
                    }
                }],
                "plugins": []
            }),
        );
        let error = verify_store_package(&fixture.root, None, Some(&version_mismatch)).unwrap_err();
        assert!(matches!(error, EucliReleaseError::Verification(_)));
        assert!(error.to_string().contains("version"));

        let missing_id = fixture.root.join("catalog-missing-id.json");
        write_json(
            &missing_id,
            &json!({ "catalogVersion": 2, "apps": [], "plugins": [] }),
        );
        let error = verify_store_package(&fixture.root, None, Some(&missing_id)).unwrap_err();
        assert!(matches!(error, EucliReleaseError::Verification(_)));
        assert!(error.to_string().contains("sample-app"));
    }

    #[test]
    fn latest_artifact_in_dist_ignores_hidden_and_directory_entries() {
        let temp = tempfile::tempdir().unwrap();
        let dist = temp.path().join(DIST_DIR_NAME);
        fs::create_dir_all(dist.join("nested")).unwrap();
        let now = SystemTime::now();
        write_bytes(&dist.join(".hidden.zip"), b"hidden");
        write_bytes(&dist.join("first.zip"), b"first");
        write_bytes(&dist.join("second.zip"), b"second");
        set_modified(&dist.join(".hidden.zip"), now);
        set_modified(&dist.join("first.zip"), now - Duration::from_secs(120));
        set_modified(&dist.join("second.zip"), now - Duration::from_secs(60));

        let latest = latest_artifact_in_dist(temp.path()).unwrap();
        assert_eq!(latest.file_name().unwrap(), "second.zip");
    }

    #[test]
    fn latest_artifact_in_dist_breaks_mtime_ties_by_name() {
        let temp = tempfile::tempdir().unwrap();
        let dist = temp.path().join(DIST_DIR_NAME);
        fs::create_dir_all(&dist).unwrap();
        let stamp = SystemTime::now() - Duration::from_secs(60);
        write_bytes(&dist.join("beta.zip"), b"beta");
        write_bytes(&dist.join("alpha.zip"), b"alpha");
        set_modified(&dist.join("beta.zip"), stamp);
        set_modified(&dist.join("alpha.zip"), stamp);

        let latest = latest_artifact_in_dist(temp.path()).unwrap();
        assert_eq!(latest.file_name().unwrap(), "alpha.zip");
    }

    fn set_modified(path: &Path, stamp: SystemTime) {
        let file = File::options().write(true).open(path).unwrap();
        file.set_times(FileTimes::new().set_modified(stamp))
            .unwrap();
    }

    #[test]
    fn latest_artifact_in_dist_requires_readable_dist() {
        let temp = tempfile::tempdir().unwrap();
        let error = latest_artifact_in_dist(temp.path()).unwrap_err();
        assert!(matches!(error, EucliReleaseError::Verification(_)));

        let dist = temp.path().join(DIST_DIR_NAME);
        fs::create_dir_all(&dist).unwrap();
        let error = latest_artifact_in_dist(temp.path()).unwrap_err();
        assert!(matches!(error, EucliReleaseError::Verification(_)));
    }
}

//! Store package builder: deterministic archive ZIP and exploded overlay.

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::Value;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::common;
use crate::error::{EucliReleaseError, Result};
use crate::manifest::{
    AppCommand, ManifestFacts, ReservedNameExemption, APP_TYPE_DESKTOP, APP_TYPE_SERVICE,
    MANIFEST_FILE_NAME,
};

/// Protocol subdirectory holding `fw-app.json` inside an app directory.
pub(crate) const PROTOCOL_DIR_NAME: &str = ".fast-window-dev-protocol";

/// Default output directory for packaged store artifacts.
pub(crate) const DIST_DIR_NAME: &str = "dist";

/// Maximum command title length accepted by the manifest protocol.
const COMMAND_TITLE_MAX_LENGTH: usize = 80;

/// Output form of a store package.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackageForm {
    Archive,
    Exploded,
}

/// Facts about a packaged store artifact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PackResult {
    pub path: PathBuf,
    pub name: String,
    pub sha256: Option<String>,
    pub size_bytes: Option<u64>,
}

/// Unpacks a ZIP archive while rejecting unsafe paths.
pub fn unpack_zip_safe(archive_path: &Path, target_dir: &Path) -> Result<()> {
    let file = fs::File::open(archive_path)
        .map_err(|source| io_error(format!("open archive {}", archive_path.display()), source))?;
    let mut archive = ZipArchive::new(file)
        .map_err(|error| zip_error(format!("open archive {}", archive_path.display()), error))?;
    fs::create_dir_all(target_dir)
        .map_err(|source| io_error(format!("create directory {}", target_dir.display()), source))?;

    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .map_err(|error| zip_error(format!("read archive entry #{index}"), error))?;
        let raw_name = entry.name().to_string();
        let Some(relative) = safe_zip_entry_path(&raw_name, entry.enclosed_name())? else {
            continue;
        };
        let destination = target_dir.join(&relative);

        if entry.is_dir() {
            fs::create_dir_all(&destination).map_err(|source| {
                io_error(
                    format!("create directory {}", destination.display()),
                    source,
                )
            })?;
            continue;
        }
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent).map_err(|source| {
                io_error(format!("create directory {}", parent.display()), source)
            })?;
        }
        let mut output = fs::File::create(&destination)
            .map_err(|source| io_error(format!("create {}", destination.display()), source))?;
        io::copy(&mut entry, &mut output)
            .map_err(|source| io_error(format!("extract {}", destination.display()), source))?;
    }
    Ok(())
}

/// Packs a directory into a deterministic deflated ZIP archive.
pub fn pack_zip_dir(source_dir: &Path, target_path: &Path) -> Result<()> {
    let mut files = Vec::new();
    collect_regular_files(source_dir, "", &mut files)?;
    files.sort_by(|left, right| left.relative.cmp(&right.relative));

    if let Some(parent) = target_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|source| {
                io_error(format!("create directory {}", parent.display()), source)
            })?;
        }
    }
    let file = fs::File::create(target_path)
        .map_err(|source| io_error(format!("create archive {}", target_path.display()), source))?;
    let mut writer = ZipWriter::new(file);
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

    for entry in files {
        writer
            .start_file(entry.relative.as_str(), options)
            .map_err(|error| zip_error(format!("start zip entry {}", entry.relative), error))?;
        let mut input = fs::File::open(&entry.absolute)
            .map_err(|source| io_error(format!("read {}", entry.absolute.display()), source))?;
        io::copy(&mut input, &mut writer)
            .map_err(|source| io_error(format!("write zip entry {}", entry.relative), source))?;
    }

    writer
        .finish()
        .map_err(|error| zip_error(format!("finish archive {}", target_path.display()), error))?;
    Ok(())
}

/// Overlay-copies a tree, overwriting matching files and preserving others.
pub fn overlay_copy_tree(source_dir: &Path, target_dir: &Path) -> Result<()> {
    if target_dir.exists() && !target_dir.is_dir() {
        return Err(EucliReleaseError::Package(format!(
            "exploded package target is not a directory: {}",
            target_dir.display()
        )));
    }
    fs::create_dir_all(target_dir)
        .map_err(|source| io_error(format!("create directory {}", target_dir.display()), source))?;
    copy_tree_overlay(source_dir, target_dir)
}

/// Builds a store package in the requested form.
pub fn pack_store_package(
    app_dir: &Path,
    raw_zip: &Path,
    form: PackageForm,
    out_dir: Option<&Path>,
) -> Result<PackResult> {
    let (protocol_dir, manifest) = read_app_manifest_for_pack(app_dir)?;
    let version = common::read_version(app_dir, &manifest.version_source)?;

    let icon_source = app_dir.join(&manifest.icon);
    ensure_icon_file(&icon_source, &manifest.icon)?;
    let resolved_out_dir = resolve_out_dir(&protocol_dir, out_dir);

    let temp_dir = tempfile::tempdir()
        .map_err(|source| io_error("create temporary package directory", source))?;
    unpack_zip_safe(raw_zip, temp_dir.path())?;

    let store_icon = common::store_icon_package_path(&manifest.icon);
    copy_icon_into_package(temp_dir.path(), &icon_source, &store_icon)?;
    write_store_manifest(temp_dir.path(), &manifest, &version, &store_icon)?;

    match form {
        PackageForm::Exploded => {
            overlay_copy_tree(temp_dir.path(), &resolved_out_dir)?;
            let name = file_name_of(&resolved_out_dir);
            Ok(PackResult {
                path: resolved_out_dir,
                name,
                sha256: None,
                size_bytes: None,
            })
        }
        PackageForm::Archive => {
            let zip_name = raw_zip.file_name().ok_or_else(|| {
                EucliReleaseError::Package(format!(
                    "input zip has no file name: {}",
                    raw_zip.display()
                ))
            })?;
            let target_path = resolved_out_dir.join(zip_name);
            pack_zip_dir(temp_dir.path(), &target_path)?;
            let facts = common::artifact_facts(&target_path)?;
            Ok(PackResult {
                path: target_path,
                name: facts.file_name,
                sha256: Some(facts.sha256),
                size_bytes: Some(facts.size_bytes),
            })
        }
    }
}

/// Reads the source app manifest and its protocol directory for packaging.
///
/// This self-contained reader mirrors the manifest rules T06 depends on so the
/// packager and verifier stay testable before [`crate::manifest`] loaders land;
/// T07 replaces it with `manifest::locate_protocol_dir` + `load_manifest_facts`.
pub(crate) fn read_app_manifest_for_pack(app_dir: &Path) -> Result<(PathBuf, ManifestFacts)> {
    let protocol_dir = locate_protocol_dir(app_dir)?;
    let manifest_path = protocol_dir.join(MANIFEST_FILE_NAME);
    let text = fs::read_to_string(&manifest_path).map_err(|error| {
        EucliReleaseError::Manifest(format!(
            "read manifest {}: {error}",
            manifest_path.display()
        ))
    })?;
    let raw: Value = serde_json::from_str(&text).map_err(|error| {
        EucliReleaseError::Manifest(format!(
            "parse manifest {}: {error}",
            manifest_path.display()
        ))
    })?;
    Ok((protocol_dir, parse_manifest_facts(&raw)?))
}

/// Store manifest written into a packaged artifact.
#[derive(Serialize)]
struct StoreManifest<'a> {
    #[serde(rename = "type")]
    app_type: &'a str,
    id: &'a str,
    name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<&'a str>,
    version: &'a str,
    package: StorePackageRef<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    service: Option<&'a Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    commands: Option<&'a [AppCommand]>,
}

/// `package` block of a store manifest.
#[derive(Serialize)]
struct StorePackageRef<'a> {
    #[serde(rename = "windowsExecutable")]
    windows_executable: &'a str,
    icon: &'a str,
}

/// A regular file collected from the package tree.
struct PackFile {
    relative: String,
    absolute: PathBuf,
}

fn safe_zip_entry_path(raw_name: &str, enclosed_name: Option<PathBuf>) -> Result<Option<PathBuf>> {
    if enclosed_name.is_none() {
        return Err(unsafe_zip_entry(raw_name));
    }
    let normalized = raw_name.replace('\\', "/");
    if normalized.starts_with('/') || has_windows_drive_prefix(&normalized) {
        return Err(unsafe_zip_entry(raw_name));
    }

    let mut segments = Vec::new();
    for segment in normalized.split('/') {
        match segment {
            // Empty and current-directory segments carry no traversal meaning.
            "" | "." => continue,
            ".." => return Err(unsafe_zip_entry(raw_name)),
            _ => segments.push(segment),
        }
    }
    if segments.is_empty() {
        return Ok(None);
    }
    Ok(Some(PathBuf::from(segments.join("/"))))
}

fn unsafe_zip_entry(raw_name: &str) -> EucliReleaseError {
    EucliReleaseError::Package(format!("zip entry has an unsafe path: {raw_name}"))
}

fn collect_regular_files(dir: &Path, prefix: &str, files: &mut Vec<PackFile>) -> Result<()> {
    let entries = fs::read_dir(dir)
        .map_err(|source| io_error(format!("read directory {}", dir.display()), source))?;
    for entry in entries {
        let entry = entry
            .map_err(|source| io_error(format!("read directory {}", dir.display()), source))?;
        let file_type = entry
            .file_type()
            .map_err(|source| io_error(format!("inspect {}", entry.path().display()), source))?;
        let name = entry.file_name().into_string().map_err(|name| {
            EucliReleaseError::Package(format!(
                "file name is not valid UTF-8: {}",
                Path::new(&name).display()
            ))
        })?;
        let relative = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        if file_type.is_dir() {
            collect_regular_files(&entry.path(), &relative, files)?;
        } else if file_type.is_file() {
            files.push(PackFile {
                relative,
                absolute: entry.path(),
            });
        }
    }
    Ok(())
}

fn copy_tree_overlay(source_dir: &Path, target_dir: &Path) -> Result<()> {
    let entries = fs::read_dir(source_dir)
        .map_err(|source| io_error(format!("read directory {}", source_dir.display()), source))?;
    for entry in entries {
        let entry = entry.map_err(|source| {
            io_error(format!("read directory {}", source_dir.display()), source)
        })?;
        let source_path = entry.path();
        let target = target_dir.join(entry.file_name());
        let file_type = entry
            .file_type()
            .map_err(|source| io_error(format!("inspect {}", source_path.display()), source))?;
        if file_type.is_dir() {
            fs::create_dir_all(&target).map_err(|source| {
                io_error(format!("create directory {}", target.display()), source)
            })?;
            copy_tree_overlay(&source_path, &target)?;
        } else if file_type.is_file() {
            fs::copy(&source_path, &target).map_err(|source_error| {
                io_error(
                    format!("copy {} to {}", source_path.display(), target.display()),
                    source_error,
                )
            })?;
        }
    }
    Ok(())
}

fn ensure_icon_file(icon_source: &Path, icon_relative: &str) -> Result<()> {
    let metadata = fs::metadata(icon_source).map_err(|source| {
        if source.kind() == io::ErrorKind::NotFound {
            EucliReleaseError::Package(format!("icon file not found: {icon_relative}"))
        } else {
            io_error(format!("read icon {}", icon_source.display()), source)
        }
    })?;
    if !metadata.is_file() {
        return Err(EucliReleaseError::Package(format!(
            "icon path is not a file: {icon_relative}"
        )));
    }
    Ok(())
}

fn resolve_out_dir(protocol_dir: &Path, out_dir: Option<&Path>) -> PathBuf {
    match out_dir {
        Some(dir) if dir.is_absolute() => dir.to_path_buf(),
        Some(dir) => protocol_dir.join(dir),
        None => protocol_dir.join(DIST_DIR_NAME),
    }
}

fn copy_icon_into_package(package_root: &Path, icon_source: &Path, store_icon: &str) -> Result<()> {
    let target = package_root.join(store_icon);
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)
            .map_err(|source| io_error(format!("create directory {}", parent.display()), source))?;
    }
    fs::copy(icon_source, &target).map_err(|source| {
        io_error(
            format!(
                "copy icon {} to {}",
                icon_source.display(),
                target.display()
            ),
            source,
        )
    })?;
    Ok(())
}

fn write_store_manifest(
    package_root: &Path,
    manifest: &ManifestFacts,
    version: &str,
    store_icon: &str,
) -> Result<()> {
    let commands = manifest.commands.as_slice();
    let store_manifest = StoreManifest {
        app_type: &manifest.app_type,
        id: &manifest.id,
        name: &manifest.name,
        description: (!manifest.description.is_empty()).then_some(manifest.description.as_str()),
        version,
        package: StorePackageRef {
            windows_executable: &manifest.executable,
            icon: store_icon,
        },
        service: manifest.service.as_ref(),
        commands: (!commands.is_empty()).then_some(commands),
    };
    let json = serde_json::to_string_pretty(&store_manifest).map_err(|error| {
        EucliReleaseError::Package(format!("serialize store manifest: {error}"))
    })?;
    let path = package_root.join(MANIFEST_FILE_NAME);
    fs::write(&path, format!("{json}\n"))
        .map_err(|source| io_error(format!("write manifest {}", path.display()), source))
}

fn locate_protocol_dir(app_dir: &Path) -> Result<PathBuf> {
    let nested = app_dir.join(PROTOCOL_DIR_NAME);
    if nested.join(MANIFEST_FILE_NAME).is_file() {
        return Ok(nested);
    }
    if app_dir.join(MANIFEST_FILE_NAME).is_file() {
        return Ok(app_dir.to_path_buf());
    }
    Err(EucliReleaseError::Manifest(format!(
        "no {MANIFEST_FILE_NAME} found in {} or {}",
        app_dir.display(),
        nested.display()
    )))
}

fn parse_manifest_facts(raw: &Value) -> Result<ManifestFacts> {
    let manifest = raw
        .as_object()
        .ok_or_else(|| manifest_error("manifest must be a JSON object"))?;

    let app_type = required_string(manifest.get("type"), "type")?;
    if app_type != APP_TYPE_DESKTOP && app_type != APP_TYPE_SERVICE {
        return Err(manifest_error(format!(
            "manifest type must be {APP_TYPE_DESKTOP} or {APP_TYPE_SERVICE}: {app_type}"
        )));
    }

    let id = required_string(manifest.get("id"), "id")?;
    if !common::is_safe_id(&id) {
        return Err(manifest_error(format!(
            "manifest id is not a safe identifier: {id}"
        )));
    }

    let package = manifest
        .get("package")
        .and_then(Value::as_object)
        .ok_or_else(|| manifest_error("manifest package must be a JSON object"))?;

    let executable = manifest_relative_path(
        package.get("windowsExecutable"),
        "package.windowsExecutable",
    )?;
    if !executable.to_ascii_lowercase().ends_with(".exe") {
        return Err(manifest_error(format!(
            "manifest package.windowsExecutable must end with .exe: {executable}"
        )));
    }

    let icon = manifest_relative_path(package.get("icon"), "package.icon")?;
    let lower_icon = icon.to_ascii_lowercase();
    if !lower_icon.ends_with(".png") && !lower_icon.ends_with(".svg") {
        return Err(manifest_error(format!(
            "manifest package.icon must be a .png or .svg file: {icon}"
        )));
    }

    // Desktop apps carry no service key at all; service apps must carry a raw
    // JSON object that is forwarded into the store manifest unchanged.
    let service = if app_type == APP_TYPE_DESKTOP {
        if manifest.contains_key("service") {
            return Err(manifest_error(
                "manifest type desktop-app must not declare a service",
            ));
        }
        None
    } else {
        let service = manifest
            .get("service")
            .ok_or_else(|| manifest_error("manifest type service-app must declare service"))?;
        if !service.is_object() {
            return Err(manifest_error("manifest service must be a JSON object"));
        }
        Some(service.clone())
    };

    Ok(ManifestFacts {
        app_type,
        id,
        name: required_string(manifest.get("name"), "name")?,
        description: required_string(manifest.get("description"), "description")?,
        version_source: manifest_relative_path(manifest.get("versionSource"), "versionSource")?,
        executable,
        icon,
        service,
        commands: parse_commands(manifest.get("commands"))?,
        reserved_name_exemptions: parse_reserved_name_exemptions(
            manifest.get("reservedNameExemptions"),
        )?,
    })
}

fn parse_commands(value: Option<&Value>) -> Result<Vec<AppCommand>> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    if value.is_null() {
        return Ok(Vec::new());
    }
    let items = value
        .as_array()
        .ok_or_else(|| manifest_error("manifest commands must be an array"))?;

    let mut commands = Vec::with_capacity(items.len());
    let mut seen = HashSet::new();
    for (index, item) in items.iter().enumerate() {
        let prefix = format!("commands[{index}]");
        let command = item
            .as_object()
            .ok_or_else(|| manifest_error(format!("manifest {prefix} must be an object")))?;
        let id = required_string(command.get("id"), &format!("{prefix}.id"))?;
        let title = required_string(command.get("title"), &format!("{prefix}.title"))?;
        if !common::is_safe_id(&id) {
            return Err(manifest_error(format!(
                "manifest {prefix}.id is not a safe identifier: {id}"
            )));
        }
        if !seen.insert(id.clone()) {
            return Err(manifest_error(format!(
                "manifest {prefix}.id is duplicated: {id}"
            )));
        }
        if title.chars().count() > COMMAND_TITLE_MAX_LENGTH {
            return Err(manifest_error(format!(
                "manifest {prefix}.title must be at most {COMMAND_TITLE_MAX_LENGTH} characters"
            )));
        }
        commands.push(AppCommand { id, title });
    }
    Ok(commands)
}

fn parse_reserved_name_exemptions(value: Option<&Value>) -> Result<Vec<ReservedNameExemption>> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    if value.is_null() {
        return Ok(Vec::new());
    }
    let items = value
        .as_array()
        .ok_or_else(|| manifest_error("manifest reservedNameExemptions must be an array"))?;

    let mut exemptions = Vec::with_capacity(items.len());
    let mut seen = HashSet::new();
    for (index, item) in items.iter().enumerate() {
        let prefix = format!("reservedNameExemptions[{index}]");
        let exemption = item
            .as_object()
            .ok_or_else(|| manifest_error(format!("manifest {prefix} must be an object")))?;
        let name = required_string(exemption.get("name"), &format!("{prefix}.name"))?;
        let reason = required_string(exemption.get("reason"), &format!("{prefix}.reason"))?;
        if name == "." || name == ".." || name.contains('/') || name.contains('\\') {
            return Err(manifest_error(format!(
                "manifest {prefix}.name must be a single directory name: {name}"
            )));
        }
        if !seen.insert(name.clone()) {
            return Err(manifest_error(format!(
                "manifest {prefix}.name is duplicated: {name}"
            )));
        }
        exemptions.push(ReservedNameExemption { name, reason });
    }
    Ok(exemptions)
}

fn required_string(value: Option<&Value>, field: &str) -> Result<String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
        .ok_or_else(|| manifest_error(format!("manifest {field} must be a non-empty string")))
}

fn manifest_relative_path(value: Option<&Value>, field: &str) -> Result<String> {
    common::normalize_relative_path(&required_string(value, field)?, field)
}

fn manifest_error(message: impl Into<String>) -> EucliReleaseError {
    EucliReleaseError::Manifest(message.into())
}

fn file_name_of(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn has_windows_drive_prefix(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn io_error(context: impl Into<String>, source: io::Error) -> EucliReleaseError {
    EucliReleaseError::Io {
        context: context.into(),
        source,
    }
}

fn zip_error(context: String, error: zip::result::ZipError) -> EucliReleaseError {
    match error {
        zip::result::ZipError::Io(source) => io_error(context, source),
        other => EucliReleaseError::Package(format!("{context}: {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read as _, Write as _};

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

    fn write_zip(path: &Path, entries: &[(&str, &[u8])]) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        let mut writer = ZipWriter::new(fs::File::create(path).unwrap());
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        for &(name, contents) in entries {
            writer.start_file(name, options).unwrap();
            writer.write_all(contents).unwrap();
        }
        writer.finish().unwrap();
    }

    fn read_zip_entry(path: &Path, name: &str) -> Vec<u8> {
        let file = fs::File::open(path).unwrap();
        let mut archive = ZipArchive::new(file).unwrap();
        let mut entry = archive.by_name(name).unwrap();
        let mut contents = Vec::new();
        entry.read_to_end(&mut contents).unwrap();
        contents
    }

    struct AppFixture {
        _root: tempfile::TempDir,
        app_dir: PathBuf,
        protocol_dir: PathBuf,
        raw_zip: PathBuf,
    }

    fn standard_app() -> AppFixture {
        let root = tempfile::tempdir().unwrap();
        let app_dir = root.path().join("app");
        let protocol_dir = app_dir.join(PROTOCOL_DIR_NAME);
        write_bytes(&app_dir.join("release.json"), br#"{"version":"1.2.3"}"#);
        write_bytes(&app_dir.join("assets/icon.svg"), b"<svg>icon</svg>");
        write_json(
            &protocol_dir.join(MANIFEST_FILE_NAME),
            &serde_json::json!({
                "type": "desktop-app",
                "id": "sample-app",
                "name": "Sample App",
                "description": "Sample description",
                "versionSource": "release.json",
                "package": {
                    "windowsExecutable": "sample-app.exe",
                    "icon": "assets/icon.svg"
                },
                "commands": [{ "id": "open", "title": "Open" }]
            }),
        );
        let raw_zip = root.path().join("source.zip");
        write_zip(
            &raw_zip,
            &[
                ("sample-app.exe", b"fake-exe"),
                ("assets/icon.svg", b"<svg>bundled</svg>"),
                ("README.txt", b"readme"),
            ],
        );
        AppFixture {
            _root: root,
            app_dir,
            protocol_dir,
            raw_zip,
        }
    }

    #[test]
    fn archive_pack_writes_store_manifest_icon_and_checksum() {
        let fixture = standard_app();
        let result = pack_store_package(
            &fixture.app_dir,
            &fixture.raw_zip,
            PackageForm::Archive,
            None,
        )
        .unwrap();

        let expected_path = fixture.protocol_dir.join("dist").join("source.zip");
        assert_eq!(result.path, expected_path);
        assert_eq!(result.name, "source.zip");
        assert_eq!(
            result.size_bytes,
            Some(fs::metadata(&expected_path).unwrap().len())
        );
        let sha256 = result.sha256.clone().expect("archive sha256");
        assert_eq!(sha256.len(), 64);
        assert!(sha256
            .chars()
            .all(|ch| ch.is_ascii_digit() || ('a'..='f').contains(&ch)));
        assert_eq!(sha256, common::sha256_file_hex(&expected_path).unwrap());

        let manifest: Value =
            serde_json::from_slice(&read_zip_entry(&expected_path, MANIFEST_FILE_NAME)).unwrap();
        assert_eq!(manifest["type"], "desktop-app");
        assert_eq!(manifest["id"], "sample-app");
        assert_eq!(manifest["name"], "Sample App");
        assert_eq!(manifest["description"], "Sample description");
        assert_eq!(manifest["version"], "1.2.3");
        assert!(manifest.get("versionSource").is_none());
        assert!(manifest.get("reservedNameExemptions").is_none());
        assert_eq!(manifest["package"]["windowsExecutable"], "sample-app.exe");
        assert_eq!(manifest["package"]["icon"], "assets/icon.svg");
        assert_eq!(
            manifest["commands"],
            serde_json::json!([{ "id": "open", "title": "Open" }])
        );

        assert_eq!(
            read_zip_entry(&expected_path, "assets/icon.svg"),
            b"<svg>icon</svg>"
        );
        assert_eq!(
            read_zip_entry(&expected_path, "sample-app.exe"),
            b"fake-exe"
        );
        assert_eq!(read_zip_entry(&expected_path, "README.txt"), b"readme");
    }

    #[test]
    fn archive_pack_omits_empty_commands_and_keeps_service_app_service() {
        let root = tempfile::tempdir().unwrap();
        let app_dir = root.path().join("app");
        let protocol_dir = app_dir.join(PROTOCOL_DIR_NAME);
        write_bytes(&app_dir.join("release.json"), br#"{"version":"1.0.0"}"#);
        write_bytes(&app_dir.join("app-icon.svg"), b"<svg/>");
        let service = serde_json::json!({
            "ready": { "type": "log", "match": "is ready" },
            "stop": { "type": "terminate" }
        });
        write_json(
            &protocol_dir.join(MANIFEST_FILE_NAME),
            &serde_json::json!({
                "type": "service-app",
                "id": "sample-service",
                "name": "Sample Service",
                "description": "Service description",
                "versionSource": "release.json",
                "package": {
                    "windowsExecutable": "sample-service.exe",
                    "icon": "app-icon.svg"
                },
                "service": service,
                "commands": []
            }),
        );
        let raw_zip = root.path().join("service.zip");
        write_zip(&raw_zip, &[("sample-service.exe", b"exe")]);

        let result = pack_store_package(&app_dir, &raw_zip, PackageForm::Archive, None).unwrap();
        let manifest: Value =
            serde_json::from_slice(&read_zip_entry(&result.path, MANIFEST_FILE_NAME)).unwrap();
        assert_eq!(manifest["type"], "service-app");
        assert_eq!(manifest["service"], service);
        assert!(manifest.get("commands").is_none());
    }

    #[test]
    fn exploded_pack_overlays_and_preserves_unrelated_files() {
        let fixture = standard_app();
        let out_dir = fixture.protocol_dir.join("dist/exploded");
        write_bytes(&out_dir.join("keep.txt"), b"keep");
        write_bytes(&out_dir.join("nested/keep.txt"), b"nested");
        write_bytes(&out_dir.join("sample-app.exe"), b"stale");

        let result = pack_store_package(
            &fixture.app_dir,
            &fixture.raw_zip,
            PackageForm::Exploded,
            Some(Path::new("dist/exploded")),
        )
        .unwrap();

        assert_eq!(result.path, out_dir);
        assert_eq!(result.name, "exploded");
        assert_eq!(result.sha256, None);
        assert_eq!(result.size_bytes, None);
        assert_eq!(
            fs::read(out_dir.join("sample-app.exe")).unwrap(),
            b"fake-exe"
        );
        assert_eq!(
            fs::read(out_dir.join("assets/icon.svg")).unwrap(),
            b"<svg>icon</svg>"
        );
        assert_eq!(fs::read(out_dir.join("keep.txt")).unwrap(), b"keep");
        assert_eq!(
            fs::read(out_dir.join("nested/keep.txt")).unwrap(),
            b"nested"
        );
        let manifest: Value =
            serde_json::from_slice(&fs::read(out_dir.join(MANIFEST_FILE_NAME)).unwrap()).unwrap();
        assert_eq!(manifest["version"], "1.2.3");
    }

    #[test]
    fn relative_out_dir_resolves_against_protocol_dir() {
        let fixture = standard_app();
        let result = pack_store_package(
            &fixture.app_dir,
            &fixture.raw_zip,
            PackageForm::Archive,
            Some(Path::new("custom-out")),
        )
        .unwrap();
        assert_eq!(
            result.path,
            fixture.protocol_dir.join("custom-out/source.zip")
        );
        assert!(result.path.is_file());
    }

    #[test]
    fn absolute_out_dir_is_used_verbatim() {
        let fixture = standard_app();
        let out_dir = tempfile::tempdir().unwrap();
        let result = pack_store_package(
            &fixture.app_dir,
            &fixture.raw_zip,
            PackageForm::Archive,
            Some(out_dir.path()),
        )
        .unwrap();
        assert_eq!(result.path, out_dir.path().join("source.zip"));
        assert!(result.path.is_file());
    }

    #[test]
    fn rejects_desktop_app_declaring_service() {
        let root = tempfile::tempdir().unwrap();
        let app_dir = root.path().join("app");
        let protocol_dir = app_dir.join(PROTOCOL_DIR_NAME);
        write_bytes(&app_dir.join("release.json"), br#"{"version":"1.2.3"}"#);
        write_bytes(&app_dir.join("icon.svg"), b"<svg/>");
        write_json(
            &protocol_dir.join(MANIFEST_FILE_NAME),
            &serde_json::json!({
                "type": "desktop-app",
                "id": "sample-app",
                "name": "Sample App",
                "description": "Sample description",
                "versionSource": "release.json",
                "package": { "windowsExecutable": "sample-app.exe", "icon": "icon.svg" },
                "service": {
                    "ready": { "type": "log", "match": "is ready" },
                    "stop": { "type": "terminate" }
                }
            }),
        );
        let raw_zip = root.path().join("raw.zip");
        write_zip(&raw_zip, &[("sample-app.exe", b"exe")]);

        let error = pack_store_package(&app_dir, &raw_zip, PackageForm::Archive, None).unwrap_err();
        assert!(matches!(error, EucliReleaseError::Manifest(_)));
    }

    #[test]
    fn rejects_missing_icon_file() {
        let root = tempfile::tempdir().unwrap();
        let app_dir = root.path().join("app");
        let protocol_dir = app_dir.join(PROTOCOL_DIR_NAME);
        write_bytes(&app_dir.join("release.json"), br#"{"version":"1.2.3"}"#);
        write_json(
            &protocol_dir.join(MANIFEST_FILE_NAME),
            &serde_json::json!({
                "type": "desktop-app",
                "id": "sample-app",
                "name": "Sample App",
                "description": "Sample description",
                "versionSource": "release.json",
                "package": {
                    "windowsExecutable": "sample-app.exe",
                    "icon": "assets/missing.svg"
                }
            }),
        );
        let raw_zip = root.path().join("raw.zip");
        write_zip(&raw_zip, &[("sample-app.exe", b"exe")]);

        let error = pack_store_package(&app_dir, &raw_zip, PackageForm::Archive, None).unwrap_err();
        assert!(matches!(error, EucliReleaseError::Package(_)));
        assert!(error.to_string().contains("icon"));
    }

    #[test]
    fn pack_zip_dir_is_deterministic_and_sorted() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("source");
        write_bytes(&source.join("b/second.txt"), b"second");
        write_bytes(&source.join("a/first.txt"), b"first");
        write_bytes(&source.join("root.txt"), b"root");

        let first = root.path().join("first.zip");
        let second = root.path().join("second.zip");
        pack_zip_dir(&source, &first).unwrap();
        pack_zip_dir(&source, &second).unwrap();
        assert_eq!(fs::read(&first).unwrap(), fs::read(&second).unwrap());

        let file = fs::File::open(&first).unwrap();
        let mut archive = ZipArchive::new(file).unwrap();
        let names: Vec<String> = (0..archive.len())
            .map(|index| archive.by_index(index).unwrap().name().to_string())
            .collect();
        assert_eq!(names, ["a/first.txt", "b/second.txt", "root.txt"]);
    }

    #[test]
    fn unpack_rejects_parent_directory_traversal() {
        let root = tempfile::tempdir().unwrap();
        let archive = root.path().join("evil.zip");
        write_zip(&archive, &[("../evil.txt", b"evil")]);
        let target = root.path().join("out");

        let error = unpack_zip_safe(&archive, &target).unwrap_err();
        assert!(matches!(error, EucliReleaseError::Package(_)));
        assert!(!root.path().join("evil.txt").exists());
    }

    #[test]
    fn unpack_rejects_absolute_and_drive_prefixed_entries() {
        let root = tempfile::tempdir().unwrap();
        for (index, name) in ["/absolute.txt", "C:/windows/evil.txt", "..\\evil.txt"]
            .into_iter()
            .enumerate()
        {
            let archive = root.path().join(format!("evil-{index}.zip"));
            write_zip(&archive, &[(name, b"evil")]);
            let target = root.path().join(format!("out-{index}"));
            let error = unpack_zip_safe(&archive, &target).unwrap_err();
            assert!(
                matches!(error, EucliReleaseError::Package(_)),
                "{name} should be rejected"
            );
        }
    }

    #[test]
    fn unpack_extracts_nested_entries_and_directory_markers() {
        let root = tempfile::tempdir().unwrap();
        let archive = root.path().join("bundle.zip");
        write_zip(
            &archive,
            &[
                ("nested/", b""),
                ("nested/file.bin", b"data"),
                ("root.txt", b"root"),
            ],
        );
        let target = root.path().join("out");

        unpack_zip_safe(&archive, &target).unwrap();
        assert_eq!(fs::read(target.join("nested/file.bin")).unwrap(), b"data");
        assert_eq!(fs::read(target.join("root.txt")).unwrap(), b"root");
        assert!(target.join("nested").is_dir());
    }

    #[test]
    fn overlay_copy_tree_rejects_non_directory_target() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("source");
        write_bytes(&source.join("file.txt"), b"data");
        let target = root.path().join("target-file");
        write_bytes(&target, b"not a directory");

        let error = overlay_copy_tree(&source, &target).unwrap_err();
        assert!(matches!(error, EucliReleaseError::Package(_)));
        assert_eq!(fs::read(&target).unwrap(), b"not a directory");
    }
}

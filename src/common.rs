//! Shared value rules: safe ids, strict SemVer, safe relative paths, hashing,
//! version reading, catalog icons, artifact facts and executable lookup.
//!
//! These rules are the single source of truth used by the manifest, catalog,
//! packager, verify, gh and ops modules.

use std::cmp::Ordering;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{EucliReleaseError, Result};

/// Maximum accepted length of a catalog icon data URL.
pub const CATALOG_ICON_MAX_DATA_URL_LEN: usize = 200_000;

/// Directory inside a store package that holds bundled assets (icons).
pub const STORE_ICON_DIR: &str = "assets";

/// Icon payload embedded in a FastWindow catalog app entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogIcon {
    #[serde(rename = "type")]
    pub icon_type: String,
    #[serde(rename = "dataUrl")]
    pub data_url: String,
}

/// Facts about a release artifact file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ArtifactFacts {
    pub path: PathBuf,
    pub file_name: String,
    pub size_bytes: u64,
    pub sha256: String,
}

/// Returns `true` when the trimmed value is non-empty and only contains
/// `[A-Za-z0-9_-]`.
pub fn is_safe_id(value: &str) -> bool {
    let trimmed = value.trim();
    !trimmed.is_empty()
        && trimmed
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
}

/// Parses a strict `x.y.z` SemVer with no leading zeros.
///
/// Returns the trimmed version on success and `None` on failure.
pub fn parse_semver_strict(raw: &str) -> Option<String> {
    let value = raw.trim();
    let mut segments = value.split('.');
    let major = segments.next()?;
    let minor = segments.next()?;
    let patch = segments.next()?;
    if segments.next().is_some() {
        return None;
    }
    if !is_strict_semver_segment(major)
        || !is_strict_semver_segment(minor)
        || !is_strict_semver_segment(patch)
    {
        return None;
    }
    Some(value.to_string())
}

/// Compares two strict `x.y.z` versions numerically.
///
/// Both inputs are validated first; invalid input is a [`EucliReleaseError::Validation`]
/// error.
pub fn compare_semver_strict(left: &str, right: &str) -> Result<Ordering> {
    let left = parse_semver_strict(left).ok_or_else(|| semver_error(left))?;
    let right = parse_semver_strict(right).ok_or_else(|| semver_error(right))?;
    for (a, b) in left.split('.').zip(right.split('.')) {
        // Strict SemVer segments have no leading zeros, so a longer segment is
        // always numerically greater and equal lengths compare lexicographically.
        let ordering = a.len().cmp(&b.len()).then_with(|| a.cmp(b));
        if ordering != Ordering::Equal {
            return Ok(ordering);
        }
    }
    Ok(Ordering::Equal)
}

/// Normalizes and validates a relative path.
///
/// Trims the input, converts `\` into `/` and rejects empty values, absolute
/// paths (leading `/` or a Windows drive prefix) and empty, `.` or `..`
/// segments.
pub fn normalize_relative_path(value: &str, field: &str) -> Result<String> {
    let normalized = value.trim().replace('\\', "/");
    if normalized.is_empty() {
        return Err(EucliReleaseError::Validation(format!(
            "{field} must not be empty"
        )));
    }
    if normalized.starts_with('/') || has_windows_drive_prefix(&normalized) {
        return Err(EucliReleaseError::Validation(format!(
            "{field} must be a relative path: {normalized}"
        )));
    }
    if normalized
        .split('/')
        .any(|segment| segment.is_empty() || segment == "." || segment == "..")
    {
        return Err(EucliReleaseError::Validation(format!(
            "{field} is unsafe: {normalized}"
        )));
    }
    Ok(normalized)
}

/// Maps an icon path to its location inside a store package: `assets/<basename>`.
pub fn store_icon_package_path(icon_relative: &str) -> String {
    let basename = icon_relative
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(icon_relative);
    format!("{STORE_ICON_DIR}/{basename}")
}

/// Streams the file through SHA-256 and returns lowercase hex.
pub fn sha256_file_hex(path: &Path) -> Result<String> {
    let mut file = fs::File::open(path)
        .map_err(|source| io_error(format!("open {}", path.display()), source))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|source| io_error(format!("read {}", path.display()), source))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex::encode(hasher.finalize()))
}

/// Reads `root/<version_source>`, extracts its string `version` field and
/// validates it as strict SemVer.
pub fn read_version(root: &Path, version_source: &str) -> Result<String> {
    let source = normalize_relative_path(version_source, "versionSource")?;
    let file = root.join(&source);
    let text = fs::read_to_string(&file)
        .map_err(|source| io_error(format!("read versionSource {}", file.display()), source))?;
    let payload: serde_json::Value = serde_json::from_str(&text).map_err(|error| {
        EucliReleaseError::Validation(format!(
            "versionSource {} is not valid JSON: {error}",
            file.display()
        ))
    })?;
    let raw = payload
        .get("version")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| {
            EucliReleaseError::Validation(format!(
                "versionSource {} must contain a string \"version\"",
                file.display()
            ))
        })?;
    parse_semver_strict(raw).ok_or_else(|| {
        let shown = raw.trim();
        let shown = if shown.is_empty() { "(empty)" } else { shown };
        EucliReleaseError::Validation(format!("versionSource version must be x.y.z: {shown}"))
    })
}

/// Builds a base64 data URL catalog icon from a `.png` or `.svg` file.
pub fn build_catalog_icon(root: &Path, icon_rel: &str) -> Result<CatalogIcon> {
    let icon = normalize_relative_path(icon_rel, "package.icon")?;
    let mime = icon_mime(&icon)?;
    let file = root.join(&icon);
    let metadata = fs::metadata(&file)
        .map_err(|source| io_error(format!("read icon {}", file.display()), source))?;
    if !metadata.is_file() || metadata.len() == 0 {
        return Err(EucliReleaseError::Validation(format!(
            "icon must be a non-empty file: {icon}"
        )));
    }
    let bytes = fs::read(&file)
        .map_err(|source| io_error(format!("read icon {}", file.display()), source))?;
    let data_url = format!(
        "data:{mime};base64,{}",
        base64::engine::general_purpose::STANDARD.encode(bytes)
    );
    if data_url.len() > CATALOG_ICON_MAX_DATA_URL_LEN {
        return Err(EucliReleaseError::Validation(format!(
            "icon data URL is too large: {icon}"
        )));
    }
    Ok(CatalogIcon {
        icon_type: "data".to_string(),
        data_url,
    })
}

/// Verifies that the artifact exists as a non-empty regular file and returns
/// its name, size and SHA-256.
pub fn artifact_facts(artifact_path: &Path) -> Result<ArtifactFacts> {
    if artifact_path.as_os_str().is_empty() {
        return Err(EucliReleaseError::Validation(
            "artifact path must not be empty".to_string(),
        ));
    }
    let metadata = fs::metadata(artifact_path)
        .map_err(|source| io_error(format!("read artifact {}", artifact_path.display()), source))?;
    if !metadata.is_file() || metadata.len() == 0 {
        return Err(EucliReleaseError::Validation(format!(
            "artifact must be a non-empty file: {}",
            artifact_path.display()
        )));
    }
    let file_name = artifact_path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| {
            EucliReleaseError::Validation(format!(
                "artifact path has no valid file name: {}",
                artifact_path.display()
            ))
        })?
        .to_string();
    Ok(ArtifactFacts {
        path: artifact_path.to_path_buf(),
        file_name,
        size_bytes: metadata.len(),
        sha256: sha256_file_hex(artifact_path)?,
    })
}

/// Returns the current UTC time formatted as RFC 3339.
pub fn now_rfc3339_utc() -> String {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .expect("RFC 3339 formatting is infallible")
}

/// Renders a release tag template, replacing `{id}` and `{version}`.
pub fn render_tag(template: &str, id: &str, version: &str) -> String {
    template.replace("{id}", id).replace("{version}", version)
}

/// Resolves an executable program to a concrete file.
///
/// `program` may be an explicit path (absolute or containing a `/` or `\`
/// separator), in which case that file is used directly. Otherwise every
/// directory in `PATH` is searched in order.
///
/// On Windows the `.exe`, `.cmd` and `.bat` extensions are probed in that
/// order, so shims installed by tools such as Scoop or npm resolve even though
/// `Command::new` alone only launches `.exe` images.
pub fn resolve_executable_in_path(program: &str) -> Option<PathBuf> {
    let dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();
    resolve_executable_in_dirs(program, &dirs)
}

/// Testable core of [`resolve_executable_in_path`]: searches `dirs` instead of
/// the process `PATH`.
fn resolve_executable_in_dirs(program: &str, dirs: &[PathBuf]) -> Option<PathBuf> {
    let candidate = Path::new(program);
    if candidate.is_absolute() || has_path_separator(program) {
        return resolve_explicit_executable(candidate);
    }
    dirs.iter()
        .find_map(|dir| resolve_program_in_dir(dir, program))
}

/// Resolves an explicit program path, probing the Windows executable
/// extensions when the path has none.
fn resolve_explicit_executable(candidate: &Path) -> Option<PathBuf> {
    if candidate.is_file() {
        return Some(candidate.to_path_buf());
    }
    #[cfg(windows)]
    {
        if candidate.extension().is_none() {
            return windows_extension_candidates(candidate).find(|path| path.is_file());
        }
    }
    None
}

#[cfg(windows)]
fn resolve_program_in_dir(dir: &Path, program: &str) -> Option<PathBuf> {
    let candidate = dir.join(program);
    if candidate.extension().is_some() {
        return candidate.is_file().then_some(candidate);
    }
    for extension in ["exe", "cmd", "bat"] {
        let path = candidate.with_extension(extension);
        if path.is_file() {
            return Some(path);
        }
    }
    candidate.is_file().then_some(candidate)
}

#[cfg(not(windows))]
fn resolve_program_in_dir(dir: &Path, program: &str) -> Option<PathBuf> {
    let candidate = dir.join(program);
    candidate.is_file().then_some(candidate)
}

/// Yields `candidate.exe`, `candidate.cmd` and `candidate.bat` in probe order.
#[cfg(windows)]
fn windows_extension_candidates(candidate: &Path) -> impl Iterator<Item = PathBuf> + '_ {
    ["exe", "cmd", "bat"]
        .into_iter()
        .map(|extension| candidate.with_extension(extension))
}

fn has_path_separator(program: &str) -> bool {
    program.contains(['/', '\\'])
}

fn is_strict_semver_segment(segment: &str) -> bool {
    match segment.as_bytes() {
        [] => false,
        [b'0'] => true,
        bytes => (b'1'..=b'9').contains(&bytes[0]) && bytes[1..].iter().all(u8::is_ascii_digit),
    }
}

fn semver_error(value: &str) -> EucliReleaseError {
    EucliReleaseError::Validation(format!("version must be x.y.z: {value}"))
}

fn has_windows_drive_prefix(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn icon_mime(icon: &str) -> Result<&'static str> {
    let extension = Path::new(icon)
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase());
    match extension.as_deref() {
        Some("png") => Ok("image/png"),
        Some("svg") => Ok("image/svg+xml"),
        _ => Err(EucliReleaseError::Validation(
            "package.icon must be a .png or .svg file".to_string(),
        )),
    }
}

fn io_error(context: String, source: std::io::Error) -> EucliReleaseError {
    EucliReleaseError::Io { context, source }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    fn write_file(path: &Path, contents: &[u8]) {
        fs::write(path, contents).expect("write test file");
    }

    #[test]
    fn is_safe_id_accepts_ascii_identifiers() {
        for value in ["a", "ABC", "a_b-1", "  spaced  ", "0", "-", "_", "My-App_2"] {
            assert!(is_safe_id(value), "{value:?} should be safe");
        }
    }

    #[test]
    fn is_safe_id_rejects_unsafe_values() {
        for value in ["", "   ", "a b", "a/b", "a.b", "a:b", "a\nb", "中文", "a+b"] {
            assert!(!is_safe_id(value), "{value:?} should be unsafe");
        }
    }

    #[test]
    fn parse_semver_strict_accepts_canonical_versions() {
        assert_eq!(parse_semver_strict("1.2.3"), Some("1.2.3".to_string()));
        assert_eq!(parse_semver_strict("0.0.0"), Some("0.0.0".to_string()));
        assert_eq!(
            parse_semver_strict(" 10.20.30 "),
            Some("10.20.30".to_string())
        );
        assert_eq!(
            parse_semver_strict("2026.11.25"),
            Some("2026.11.25".to_string())
        );
    }

    #[test]
    fn parse_semver_strict_rejects_leading_zeros() {
        for value in ["01.2.3", "1.02.3", "1.2.03", "00.0.0", "1.2.-3"] {
            assert_eq!(parse_semver_strict(value), None, "{value:?}");
        }
    }

    #[test]
    fn parse_semver_strict_rejects_malformed_versions() {
        for value in [
            "",
            "   ",
            "1",
            "1.2",
            "1.2.3.4",
            "1.2.3.",
            ".1.2.3",
            "1..3",
            "a.b.c",
            "1.2.x",
            "v1.2.3",
            "１.２.３",
        ] {
            assert_eq!(parse_semver_strict(value), None, "{value:?}");
        }
    }

    #[test]
    fn compare_semver_strict_orders_numerically() {
        assert_eq!(
            compare_semver_strict("1.2.3", "1.2.3").unwrap(),
            Ordering::Equal
        );
        assert_eq!(
            compare_semver_strict("1.2.3", "1.2.4").unwrap(),
            Ordering::Less
        );
        assert_eq!(
            compare_semver_strict("2.0.0", "1.99.99").unwrap(),
            Ordering::Greater
        );
        assert_eq!(
            compare_semver_strict(" 1.10.0 ", "1.9.9").unwrap(),
            Ordering::Greater
        );
        assert_eq!(
            compare_semver_strict("0.0.1", "0.0.0").unwrap(),
            Ordering::Greater
        );
    }

    #[test]
    fn compare_semver_strict_handles_huge_segments_without_overflow() {
        assert_eq!(
            compare_semver_strict("1.0.18446744073709551616", "1.0.18446744073709551615").unwrap(),
            Ordering::Greater
        );
        assert_eq!(
            compare_semver_strict(
                "999999999999999999999999.0.0",
                "1000000000000000000000000.0.0"
            )
            .unwrap(),
            Ordering::Less
        );
    }

    #[test]
    fn compare_semver_strict_rejects_invalid_input() {
        assert!(matches!(
            compare_semver_strict("1.2", "1.2.3"),
            Err(EucliReleaseError::Validation(_))
        ));
        assert!(matches!(
            compare_semver_strict("1.2.3", "01.2.3"),
            Err(EucliReleaseError::Validation(_))
        ));
    }

    #[test]
    fn normalize_relative_path_normalizes_separators() {
        assert_eq!(
            normalize_relative_path(" icons/logo.png ", "package.icon").unwrap(),
            "icons/logo.png"
        );
        assert_eq!(
            normalize_relative_path(r"icons\logo.png", "package.icon").unwrap(),
            "icons/logo.png"
        );
        assert_eq!(
            normalize_relative_path(r"a\b\c.txt", "versionSource").unwrap(),
            "a/b/c.txt"
        );
    }

    #[test]
    fn normalize_relative_path_rejects_unsafe_values() {
        for value in [
            "",
            "   ",
            "/etc/passwd",
            "C:/windows/system32",
            "c:file.txt",
            "//server/share",
            r"\\server\share",
            "a//b",
            "a/./b",
            "a/../b",
            "../escape",
            "..",
            ".",
            "dir/",
        ] {
            assert!(
                normalize_relative_path(value, "field").is_err(),
                "{value:?} should be rejected"
            );
        }
    }

    #[test]
    fn store_icon_package_path_uses_forward_slash_assets_dir() {
        assert_eq!(store_icon_package_path("icons/logo.png"), "assets/logo.png");
        assert_eq!(
            store_icon_package_path(r"icons\logo.png"),
            "assets/logo.png"
        );
        assert_eq!(store_icon_package_path("logo.svg"), "assets/logo.svg");
    }

    #[test]
    fn sha256_file_hex_matches_known_digests() {
        let dir = tempdir().unwrap();
        let abc = dir.path().join("abc.bin");
        write_file(&abc, b"abc");
        assert_eq!(
            sha256_file_hex(&abc).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );

        let empty = dir.path().join("empty.bin");
        write_file(&empty, b"");
        assert_eq!(
            sha256_file_hex(&empty).unwrap(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn sha256_file_hex_reports_missing_file_as_io_error() {
        let dir = tempdir().unwrap();
        let missing = dir.path().join("missing.bin");
        assert!(matches!(
            sha256_file_hex(&missing),
            Err(EucliReleaseError::Io { .. })
        ));
    }

    #[test]
    fn read_version_reads_nested_version_source() {
        let dir = tempdir().unwrap();
        fs::create_dir_all(dir.path().join("nested")).unwrap();
        write_file(
            &dir.path().join("nested/version.json"),
            br#"{"version": " 1.2.3 "}"#,
        );
        assert_eq!(
            read_version(dir.path(), "nested/version.json").unwrap(),
            "1.2.3"
        );
    }

    #[test]
    fn read_version_rejects_invalid_payloads() {
        let dir = tempdir().unwrap();

        assert!(matches!(
            read_version(dir.path(), "missing.json"),
            Err(EucliReleaseError::Io { .. })
        ));
        assert!(matches!(
            read_version(dir.path(), ""),
            Err(EucliReleaseError::Validation(_))
        ));
        assert!(matches!(
            read_version(dir.path(), "../version.json"),
            Err(EucliReleaseError::Validation(_))
        ));

        write_file(&dir.path().join("bad.json"), b"{ not json");
        assert!(matches!(
            read_version(dir.path(), "bad.json"),
            Err(EucliReleaseError::Validation(_))
        ));

        write_file(&dir.path().join("no-version.json"), br#"{"name": "x"}"#);
        assert!(matches!(
            read_version(dir.path(), "no-version.json"),
            Err(EucliReleaseError::Validation(_))
        ));

        write_file(&dir.path().join("numeric.json"), br#"{"version": 123}"#);
        assert!(matches!(
            read_version(dir.path(), "numeric.json"),
            Err(EucliReleaseError::Validation(_))
        ));

        write_file(
            &dir.path().join("leading-zero.json"),
            br#"{"version": "01.2.3"}"#,
        );
        assert!(matches!(
            read_version(dir.path(), "leading-zero.json"),
            Err(EucliReleaseError::Validation(_))
        ));

        write_file(
            &dir.path().join("empty-version.json"),
            br#"{"version": "  "}"#,
        );
        assert!(matches!(
            read_version(dir.path(), "empty-version.json"),
            Err(EucliReleaseError::Validation(_))
        ));
    }

    #[test]
    fn build_catalog_icon_encodes_png_data_url() {
        let dir = tempdir().unwrap();
        fs::create_dir_all(dir.path().join("icons")).unwrap();
        write_file(&dir.path().join("icons/logo.png"), b"PNGDATA");

        let icon = build_catalog_icon(dir.path(), "icons/logo.png").unwrap();
        assert_eq!(icon.icon_type, "data");
        let payload = icon
            .data_url
            .strip_prefix("data:image/png;base64,")
            .expect("png data URL prefix");
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(payload)
                .unwrap(),
            b"PNGDATA"
        );
    }

    #[test]
    fn build_catalog_icon_encodes_svg_data_url_case_insensitively() {
        let dir = tempdir().unwrap();
        write_file(&dir.path().join("logo.SVG"), b"<svg/>");

        let icon = build_catalog_icon(dir.path(), "logo.SVG").unwrap();
        let payload = icon
            .data_url
            .strip_prefix("data:image/svg+xml;base64,")
            .expect("svg data URL prefix");
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(payload)
                .unwrap(),
            b"<svg/>"
        );
    }

    #[test]
    fn build_catalog_icon_rejects_bad_inputs() {
        let dir = tempdir().unwrap();

        write_file(&dir.path().join("logo.jpg"), b"JPEG");
        assert!(matches!(
            build_catalog_icon(dir.path(), "logo.jpg"),
            Err(EucliReleaseError::Validation(_))
        ));

        write_file(&dir.path().join("empty.png"), b"");
        assert!(matches!(
            build_catalog_icon(dir.path(), "empty.png"),
            Err(EucliReleaseError::Validation(_))
        ));

        assert!(matches!(
            build_catalog_icon(dir.path(), "missing.png"),
            Err(EucliReleaseError::Io { .. })
        ));

        fs::create_dir_all(dir.path().join("dir.png")).unwrap();
        assert!(matches!(
            build_catalog_icon(dir.path(), "dir.png"),
            Err(EucliReleaseError::Validation(_))
        ));

        write_file(&dir.path().join("big.png"), &vec![0_u8; 150_000]);
        assert!(matches!(
            build_catalog_icon(dir.path(), "big.png"),
            Err(EucliReleaseError::Validation(_))
        ));

        assert!(matches!(
            build_catalog_icon(dir.path(), "../logo.png"),
            Err(EucliReleaseError::Validation(_))
        ));
    }

    #[test]
    fn artifact_facts_reports_file_metadata() {
        let dir = tempdir().unwrap();
        let artifact = dir.path().join("app.zip");
        write_file(&artifact, b"hello");

        let facts = artifact_facts(&artifact).unwrap();
        assert_eq!(facts.path, artifact);
        assert_eq!(facts.file_name, "app.zip");
        assert_eq!(facts.size_bytes, 5);
        assert_eq!(
            facts.sha256,
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
        );
    }

    #[test]
    fn artifact_facts_rejects_invalid_artifacts() {
        let dir = tempdir().unwrap();

        assert!(matches!(
            artifact_facts(Path::new("")),
            Err(EucliReleaseError::Validation(_))
        ));

        let missing = dir.path().join("missing.zip");
        assert!(matches!(
            artifact_facts(&missing),
            Err(EucliReleaseError::Io { .. })
        ));

        let empty = dir.path().join("empty.zip");
        write_file(&empty, b"");
        assert!(matches!(
            artifact_facts(&empty),
            Err(EucliReleaseError::Validation(_))
        ));

        let directory = dir.path().join("folder.zip");
        fs::create_dir_all(&directory).unwrap();
        assert!(matches!(
            artifact_facts(&directory),
            Err(EucliReleaseError::Validation(_))
        ));
    }

    #[test]
    fn catalog_icon_serializes_with_expected_keys() {
        let icon = CatalogIcon {
            icon_type: "data".to_string(),
            data_url: "data:image/png;base64,AA==".to_string(),
        };
        let json = serde_json::to_value(&icon).unwrap();
        assert_eq!(json["type"], "data");
        assert_eq!(json["dataUrl"], "data:image/png;base64,AA==");

        let parsed: CatalogIcon = serde_json::from_value(json).unwrap();
        assert_eq!(parsed, icon);
    }

    #[test]
    fn now_rfc3339_utc_returns_utc_timestamp() {
        let value = now_rfc3339_utc();
        assert!(value.ends_with('Z'), "{value}");
        let (date, time) = value.split_once('T').expect("date/time separator");
        let date_parts: Vec<&str> = date.split('-').collect();
        assert_eq!(date_parts.len(), 3, "{value}");
        assert_eq!(date_parts[0].len(), 4, "{value}");
        assert!(time.len() >= 9, "{value}");
    }

    #[test]
    fn render_tag_replaces_id_and_version_placeholders() {
        assert_eq!(render_tag("v{id}-{version}", "app", "1.2.3"), "vapp-1.2.3");
        assert_eq!(render_tag("{id}-v{version}", "app", "1.2.3"), "app-v1.2.3");
        assert_eq!(
            render_tag("{id}/{version}/{id}", "app", "1.2.3"),
            "app/1.2.3/app"
        );
        assert_eq!(render_tag("static-tag", "app", "1.2.3"), "static-tag");
    }

    #[test]
    fn resolve_executable_in_path_accepts_existing_explicit_path() {
        let dir = tempdir().unwrap();
        let executable = dir.path().join("tool");
        write_file(&executable, b"");

        assert_eq!(
            resolve_executable_in_path(executable.to_str().unwrap()),
            Some(executable)
        );
    }

    #[test]
    fn resolve_executable_in_path_rejects_missing_explicit_path() {
        let dir = tempdir().unwrap();
        let missing = dir.path().join("missing-tool");

        assert_eq!(resolve_executable_in_path(missing.to_str().unwrap()), None);
    }

    #[test]
    fn resolve_executable_in_dirs_returns_none_when_program_is_absent() {
        let dir = tempdir().unwrap();

        assert_eq!(
            resolve_executable_in_dirs("missing-tool", &[dir.path().to_path_buf()]),
            None
        );
        assert_eq!(resolve_executable_in_dirs("missing-tool", &[]), None);
    }

    #[test]
    fn resolve_executable_in_dirs_searches_directories_in_order() {
        let first = tempdir().unwrap();
        let second = tempdir().unwrap();
        let program = if cfg!(windows) { "tool.cmd" } else { "tool" };
        let executable = second.path().join(program);
        write_file(&executable, b"");

        assert_eq!(
            resolve_executable_in_dirs(
                "tool",
                &[first.path().to_path_buf(), second.path().to_path_buf()]
            ),
            Some(executable)
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn resolve_executable_in_dirs_matches_plain_program_on_unix() {
        let dir = tempdir().unwrap();
        let executable = dir.path().join("tool");
        write_file(&executable, b"");

        assert_eq!(
            resolve_executable_in_dirs("tool", &[dir.path().to_path_buf()]),
            Some(executable)
        );
        assert_eq!(
            resolve_executable_in_dirs("tool.cmd", &[dir.path().to_path_buf()]),
            None
        );
    }

    #[cfg(windows)]
    #[test]
    fn resolve_executable_in_dirs_finds_cmd_shim() {
        let dir = tempdir().unwrap();
        let shim = dir.path().join("gh.cmd");
        write_file(&shim, b"@echo off\r\n");

        assert_eq!(
            resolve_executable_in_dirs("gh", &[dir.path().to_path_buf()]),
            Some(shim)
        );
    }

    #[cfg(windows)]
    #[test]
    fn resolve_executable_in_dirs_prefers_exe_over_cmd() {
        let dir = tempdir().unwrap();
        write_file(&dir.path().join("gh.exe"), b"exe");
        write_file(&dir.path().join("gh.cmd"), b"cmd");

        assert_eq!(
            resolve_executable_in_dirs("gh", &[dir.path().to_path_buf()]),
            Some(dir.path().join("gh.exe"))
        );
    }

    #[cfg(windows)]
    #[test]
    fn resolve_executable_in_dirs_probes_exe_cmd_bat_in_order() {
        let dir = tempdir().unwrap();
        write_file(&dir.path().join("gh.bat"), b"bat");
        write_file(&dir.path().join("gh.cmd"), b"cmd");

        assert_eq!(
            resolve_executable_in_dirs("gh", &[dir.path().to_path_buf()]),
            Some(dir.path().join("gh.cmd"))
        );

        fs::remove_file(dir.path().join("gh.cmd")).unwrap();
        assert_eq!(
            resolve_executable_in_dirs("gh", &[dir.path().to_path_buf()]),
            Some(dir.path().join("gh.bat"))
        );
    }

    #[cfg(windows)]
    #[test]
    fn resolve_executable_in_dirs_honours_explicit_extension() {
        let dir = tempdir().unwrap();
        let shim = dir.path().join("gh.cmd");
        write_file(&shim, b"@echo off\r\n");
        write_file(&dir.path().join("gh.exe"), b"exe");

        assert_eq!(
            resolve_executable_in_dirs("gh.cmd", &[dir.path().to_path_buf()]),
            Some(shim)
        );
        assert_eq!(
            resolve_executable_in_dirs("gh.bat", &[dir.path().to_path_buf()]),
            None
        );
    }

    #[cfg(windows)]
    #[test]
    fn resolve_executable_in_path_probes_cmd_for_explicit_path_without_extension() {
        let dir = tempdir().unwrap();
        let shim = dir.path().join("gh.cmd");
        write_file(&shim, b"@echo off\r\n");
        let extensionless = dir.path().join("gh");

        assert_eq!(
            resolve_executable_in_path(extensionless.to_str().unwrap()),
            Some(shim)
        );
    }
}

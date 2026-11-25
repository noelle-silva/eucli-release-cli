//! Strict `fw-app.json` manifest parser and validator.
//!
//! Mirrors `legacy/modules/fast-window-dev-app-manifest.mjs`: every level has an
//! exact key whitelist and the `service` section only exists for `service-app`.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::common::{is_safe_id, normalize_relative_path};
use crate::error::{EucliReleaseError, Result};

/// Manifest file name inside the protocol directory.
pub const MANIFEST_FILE_NAME: &str = "fw-app.json";

/// Manifest `type` value for desktop applications.
pub const APP_TYPE_DESKTOP: &str = "desktop-app";

/// Manifest `type` value for service applications.
pub const APP_TYPE_SERVICE: &str = "service-app";

/// Protocol subdirectory that may hold the manifest.
const PROTOCOL_DIR_NAME: &str = ".fast-window-dev-protocol";

/// Maximum number of characters allowed in a command title.
const COMMAND_TITLE_MAX_CHARS: usize = 80;

// Protocol key whitelists: any field outside these lists is rejected so that
// retired fields can never linger in a manifest.
const MANIFEST_KEYS: &[&str] = &[
    "type",
    "id",
    "name",
    "description",
    "versionSource",
    "package",
    "service",
    "commands",
    "reservedNameExemptions",
];
const PACKAGE_KEYS: &[&str] = &["windowsExecutable", "icon"];
const COMMAND_KEYS: &[&str] = &["id", "title"];
const SERVICE_KEYS: &[&str] = &["start", "ready", "stop"];
const SERVICE_START_KEYS: &[&str] = &["args", "environment"];
const SERVICE_READY_KEYS: &[&str] = &["type", "match", "timeoutSeconds"];
const SERVICE_STOP_KEYS: &[&str] = &["type"];
const RESERVED_NAME_EXEMPTION_KEYS: &[&str] = &["name", "reason"];

/// A user-facing command exposed by the app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppCommand {
    pub id: String,
    pub title: String,
}

/// An allowed exception for a reserved name inside the store package.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReservedNameExemption {
    pub name: String,
    pub reason: String,
}

/// Validated manifest facts shared by packaging, verification and publishing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestFacts {
    pub app_type: String,
    pub id: String,
    pub name: String,
    pub description: String,
    pub version_source: String,
    pub executable: String,
    pub icon: String,
    pub service: Option<serde_json::Value>,
    pub commands: Vec<AppCommand>,
    pub reserved_name_exemptions: Vec<ReservedNameExemption>,
}

/// Locates the protocol directory that contains `fw-app.json`.
///
/// The dedicated protocol subdirectory wins; otherwise the app directory itself
/// is accepted when it holds the manifest.
pub fn locate_protocol_dir(app_dir: &Path) -> Result<PathBuf> {
    let protocol_dir = app_dir.join(PROTOCOL_DIR_NAME);
    if protocol_dir.join(MANIFEST_FILE_NAME).is_file() {
        return Ok(protocol_dir);
    }
    if app_dir.join(MANIFEST_FILE_NAME).is_file() {
        return Ok(app_dir.to_path_buf());
    }
    Err(manifest_error(format!(
        "manifest {MANIFEST_FILE_NAME} not found in {}",
        app_dir.display()
    )))
}

/// Reads `<protocol_dir>/fw-app.json` as raw JSON.
pub fn read_manifest_raw(protocol_dir: &Path) -> Result<serde_json::Value> {
    let path = protocol_dir.join(MANIFEST_FILE_NAME);
    let bytes = fs::read(&path).map_err(|error| {
        manifest_error(format!(
            "failed to read manifest {}: {error}",
            path.display()
        ))
    })?;
    serde_json::from_slice(&bytes).map_err(|error| {
        manifest_error(format!(
            "failed to parse manifest {}: {error}",
            path.display()
        ))
    })
}

/// Parses the optional `reservedNameExemptions` array.
pub fn parse_reserved_name_exemptions(
    value: Option<&serde_json::Value>,
) -> Result<Vec<ReservedNameExemption>> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    if value.is_null() {
        return Ok(Vec::new());
    }
    let items = value
        .as_array()
        .ok_or_else(|| manifest_error("reservedNameExemptions must be an array"))?;
    let mut seen = HashSet::new();
    let mut exemptions = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let field = format!("reservedNameExemptions[{index}]");
        let object = assert_object(item, &field)?;
        assert_known_keys(object, &field, RESERVED_NAME_EXEMPTION_KEYS)?;
        let name = required_text(object.get("name"), &format!("{field}.name"))?;
        let reason = required_text(object.get("reason"), &format!("{field}.reason"))?;
        if name == "." || name == ".." || name.contains('/') || name.contains('\\') {
            return Err(manifest_error(format!(
                "{field}.name must be a single directory name: {name}"
            )));
        }
        if !seen.insert(name.clone()) {
            return Err(manifest_error(format!(
                "{field}.name is duplicated: {name}"
            )));
        }
        exemptions.push(ReservedNameExemption { name, reason });
    }
    Ok(exemptions)
}

/// Returns `true` when `name` is explicitly exempted.
pub fn is_reserved_name_exempted(exemptions: &[ReservedNameExemption], name: &str) -> bool {
    exemptions.iter().any(|exemption| exemption.name == name)
}

/// Parses and validates a raw manifest document.
pub fn parse_manifest_facts(raw: &serde_json::Value) -> Result<ManifestFacts> {
    let manifest = assert_object(raw, "manifest")?;
    assert_known_keys(manifest, "manifest", MANIFEST_KEYS)?;

    let app_type = app_type_fact(manifest.get("type"))?;
    let id = id_fact(manifest.get("id"))?;
    let package = assert_object_field(manifest.get("package"), "package")?;
    assert_known_keys(package, "package", PACKAGE_KEYS)?;

    let name = required_text(manifest.get("name"), "name")?;
    let description = required_text(manifest.get("description"), "description")?;
    let version_source = path_fact(manifest.get("versionSource"), "versionSource")?;
    let executable = executable_fact(package.get("windowsExecutable"))?;
    let icon = icon_fact(package.get("icon"))?;
    let service = service_fact(&app_type, manifest.get("service"))?;
    let commands = commands_fact(manifest.get("commands"))?;
    let reserved_name_exemptions =
        parse_reserved_name_exemptions(manifest.get("reservedNameExemptions"))?;

    Ok(ManifestFacts {
        app_type,
        id,
        name,
        description,
        version_source,
        executable,
        icon,
        service,
        commands,
        reserved_name_exemptions,
    })
}

/// Reads and validates the manifest inside the protocol directory.
pub fn load_manifest_facts(protocol_dir: &Path) -> Result<ManifestFacts> {
    let raw = read_manifest_raw(protocol_dir)?;
    parse_manifest_facts(&raw)
}

fn app_type_fact(value: Option<&Value>) -> Result<String> {
    let app_type = trimmed_str(value);
    if app_type != APP_TYPE_DESKTOP && app_type != APP_TYPE_SERVICE {
        return Err(manifest_error(format!(
            "type must be {APP_TYPE_DESKTOP} or {APP_TYPE_SERVICE}: {}",
            shown_or_empty(app_type)
        )));
    }
    Ok(app_type.to_string())
}

fn id_fact(value: Option<&Value>) -> Result<String> {
    let id = trimmed_str(value);
    if !is_safe_id(id) {
        return Err(manifest_error(format!("id is invalid: {id}")));
    }
    Ok(id.to_string())
}

fn executable_fact(value: Option<&Value>) -> Result<String> {
    let executable = path_fact(value, "package.windowsExecutable")?;
    if !executable.to_ascii_lowercase().ends_with(".exe") {
        return Err(manifest_error(format!(
            "package.windowsExecutable must point to a .exe file: {executable}"
        )));
    }
    Ok(executable)
}

fn icon_fact(value: Option<&Value>) -> Result<String> {
    let icon = path_fact(value, "package.icon")?;
    let lower = icon.to_ascii_lowercase();
    if !lower.ends_with(".png") && !lower.ends_with(".svg") {
        return Err(manifest_error(
            "package.icon must be a .png or .svg file".to_string(),
        ));
    }
    Ok(icon)
}

/// Desktop apps must not carry a `service` section (not even `null`); service
/// apps must carry an object that matches the host service declaration rules.
fn service_fact(app_type: &str, service: Option<&Value>) -> Result<Option<Value>> {
    if app_type == APP_TYPE_DESKTOP {
        if service.is_some() {
            return Err(manifest_error(format!(
                "service must be absent when type is {APP_TYPE_DESKTOP}"
            )));
        }
        return Ok(None);
    }

    let service = service.ok_or_else(|| {
        manifest_error(format!(
            "service is required when type is {APP_TYPE_SERVICE}"
        ))
    })?;
    let object = assert_object(service, "service")?;
    assert_known_keys(object, "service", SERVICE_KEYS)?;
    parse_service_start(object.get("start"))?;
    parse_service_ready(object.get("ready"))?;
    parse_service_stop(object.get("stop"))?;
    Ok(Some(service.clone()))
}

fn parse_service_start(start: Option<&Value>) -> Result<()> {
    let Some(start) = start else {
        return Ok(());
    };
    let object = assert_object(start, "service.start")?;
    assert_known_keys(object, "service.start", SERVICE_START_KEYS)?;

    if let Some(args) = object.get("args") {
        let args = args
            .as_array()
            .ok_or_else(|| manifest_error("service.start.args must be an array of strings"))?;
        if !args.iter().all(Value::is_string) {
            return Err(manifest_error(
                "service.start.args must be an array of strings",
            ));
        }
    }

    let Some(environment) = object.get("environment") else {
        return Ok(());
    };
    let environment = assert_object(environment, "service.start.environment")?;
    for (key, value) in environment {
        if key.is_empty() || key.contains('=') || key.contains('\0') {
            return Err(manifest_error(format!(
                "service.start.environment has an invalid variable name: {key}"
            )));
        }
        match value.as_str() {
            Some(text) if !text.contains('\0') => {}
            _ => {
                return Err(manifest_error(format!(
                    "service.start.environment has an invalid value for variable: {key}"
                )))
            }
        }
    }
    Ok(())
}

fn parse_service_ready(ready: Option<&Value>) -> Result<()> {
    let ready = ready.ok_or_else(|| manifest_error("service.ready is required"))?;
    let object = assert_object(ready, "service.ready")?;
    assert_known_keys(object, "service.ready", SERVICE_READY_KEYS)?;

    let kind = trimmed_str(object.get("type"));
    if kind != "log" {
        return Err(manifest_error(format!(
            "service.ready.type must be log: {}",
            shown_or_empty(kind)
        )));
    }
    required_text(object.get("match"), "service.ready.match")?;

    if let Some(timeout) = object.get("timeoutSeconds") {
        match timeout.as_u64() {
            Some(seconds) if seconds > 0 => {}
            _ => {
                return Err(manifest_error(format!(
                    "service.ready.timeoutSeconds must be a positive integer: {timeout}"
                )))
            }
        }
    }
    Ok(())
}

fn parse_service_stop(stop: Option<&Value>) -> Result<()> {
    let stop = stop.ok_or_else(|| manifest_error("service.stop is required"))?;
    let object = assert_object(stop, "service.stop")?;
    assert_known_keys(object, "service.stop", SERVICE_STOP_KEYS)?;

    let kind = trimmed_str(object.get("type"));
    if kind != "terminate" {
        return Err(manifest_error(format!(
            "service.stop.type must be terminate: {}",
            shown_or_empty(kind)
        )));
    }
    Ok(())
}

fn commands_fact(value: Option<&Value>) -> Result<Vec<AppCommand>> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    let items = value
        .as_array()
        .ok_or_else(|| manifest_error("commands must be an array"))?;

    let mut seen = HashSet::new();
    let mut commands = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let field = format!("commands[{index}]");
        let object = assert_object(item, &field)?;
        assert_known_keys(object, &field, COMMAND_KEYS)?;

        let id = trimmed_str(object.get("id")).to_string();
        if !is_safe_id(&id) {
            return Err(manifest_error(format!("{field}.id is invalid: {id}")));
        }
        if !seen.insert(id.clone()) {
            return Err(manifest_error(format!(
                "{field}.id is duplicated: {id}"
            )));
        }
        let title = required_text(object.get("title"), &format!("{field}.title"))?;
        if title.chars().count() > COMMAND_TITLE_MAX_CHARS {
            return Err(manifest_error(format!(
                "{field}.title must not exceed {COMMAND_TITLE_MAX_CHARS} characters"
            )));
        }
        commands.push(AppCommand { id, title });
    }
    Ok(commands)
}

fn path_fact(value: Option<&Value>, field: &str) -> Result<String> {
    normalize_manifest_path(trimmed_str(value), field)
}

/// Normalizes a relative path and re-tags shared validation failures as
/// manifest errors so every invalid manifest reports the same error variant.
fn normalize_manifest_path(value: &str, field: &str) -> Result<String> {
    normalize_relative_path(value, field).map_err(|error| match error {
        EucliReleaseError::Validation(message) => manifest_error(message),
        other => other,
    })
}

fn assert_object<'a>(value: &'a Value, field: &str) -> Result<&'a Map<String, Value>> {
    value
        .as_object()
        .ok_or_else(|| manifest_error(format!("{field} must be a JSON object")))
}

fn assert_object_field<'a>(
    value: Option<&'a Value>,
    field: &str,
) -> Result<&'a Map<String, Value>> {
    value
        .and_then(Value::as_object)
        .ok_or_else(|| manifest_error(format!("{field} must be a JSON object")))
}

fn assert_known_keys(object: &Map<String, Value>, field: &str, allowed: &[&str]) -> Result<()> {
    for key in object.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(manifest_error(format!(
                "{field} contains unsupported field: {key}"
            )));
        }
    }
    Ok(())
}

fn required_text(value: Option<&Value>, field: &str) -> Result<String> {
    let text = trimmed_str(value);
    if text.is_empty() {
        return Err(manifest_error(format!("{field} must not be empty")));
    }
    Ok(text.to_string())
}

fn trimmed_str(value: Option<&Value>) -> &str {
    value.and_then(Value::as_str).map(str::trim).unwrap_or("")
}

fn shown_or_empty(text: &str) -> &str {
    if text.is_empty() {
        "(empty)"
    } else {
        text
    }
}

fn manifest_error(message: impl Into<String>) -> EucliReleaseError {
    EucliReleaseError::Manifest(message.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::tempdir;

    fn desktop_manifest() -> Value {
        json!({
            "type": APP_TYPE_DESKTOP,
            "id": "sample-app",
            "name": "Sample App",
            "description": "样例应用",
            "versionSource": "release.json",
            "package": { "windowsExecutable": "sample-app.exe", "icon": "assets/icon.svg" },
            "commands": [{ "id": "open", "title": "打开" }],
        })
    }

    fn service_manifest() -> Value {
        json!({
            "type": APP_TYPE_SERVICE,
            "id": "sample-service",
            "name": "Sample App",
            "description": "样例应用",
            "versionSource": "release.json",
            "package": { "windowsExecutable": "sample-app.exe", "icon": "assets/icon.svg" },
            "commands": [{ "id": "open", "title": "打开" }],
            "service": {
                "start": { "args": ["--port", "8080"], "environment": { "MODE": "prod" } },
                "ready": { "type": "log", "match": "is ready", "timeoutSeconds": 30 },
                "stop": { "type": "terminate" },
            },
        })
    }

    fn expect_manifest_error(raw: &Value) -> String {
        match parse_manifest_facts(raw) {
            Err(EucliReleaseError::Manifest(message)) => message,
            other => panic!("expected a manifest error for {raw}, got {other:?}"),
        }
    }

    fn assert_manifest_error_contains(raw: &Value, expected: &str) {
        let message = expect_manifest_error(raw);
        assert!(
            message.contains(expected),
            "expected {expected:?} in {message:?}"
        );
    }

    fn expect_exemptions_error(value: &Value) -> String {
        match parse_reserved_name_exemptions(Some(value)) {
            Err(EucliReleaseError::Manifest(message)) => message,
            other => panic!("expected a manifest error for {value}, got {other:?}"),
        }
    }

    fn with_service_patch(manifest: &mut Value, patch: Value) {
        let service = manifest
            .get_mut("service")
            .and_then(Value::as_object_mut)
            .expect("service object");
        for (key, value) in patch.as_object().expect("patch object") {
            service.insert(key.clone(), value.clone());
        }
    }

    fn without_service_key(manifest: &mut Value, key: &str) {
        manifest
            .get_mut("service")
            .and_then(Value::as_object_mut)
            .expect("service object")
            .remove(key);
    }

    #[test]
    fn desktop_manifest_extracts_normalized_facts() {
        let mut raw = desktop_manifest();
        raw["package"]["windowsExecutable"] = json!("bin\\sample-app.exe");

        let facts = parse_manifest_facts(&raw).unwrap();
        assert_eq!(facts.app_type, APP_TYPE_DESKTOP);
        assert_eq!(facts.executable, "bin/sample-app.exe");
        assert_eq!(facts.icon, "assets/icon.svg");
        assert_eq!(facts.service, None);
        assert_eq!(
            facts.commands,
            vec![AppCommand {
                id: "open".to_string(),
                title: "打开".to_string(),
            }]
        );
        assert_eq!(facts.reserved_name_exemptions, Vec::new());
    }

    #[test]
    fn service_manifest_keeps_service_section() {
        let raw = service_manifest();
        let facts = parse_manifest_facts(&raw).unwrap();
        assert_eq!(facts.service, Some(raw["service"].clone()));

        let mut minimal = service_manifest();
        without_service_key(&mut minimal, "start");
        minimal["service"]["ready"] = json!({ "type": "log", "match": "is ready" });
        assert!(parse_manifest_facts(&minimal).is_ok());
    }

    #[test]
    fn unknown_keys_are_rejected_at_every_level() {
        let mut raw = desktop_manifest();
        raw["displayMode"] = json!("default");
        assert_manifest_error_contains(&raw, "unsupported field: displayMode");

        let mut raw = desktop_manifest();
        raw["package"]["extra"] = json!(1);
        assert_manifest_error_contains(&raw, "unsupported field: extra");

        let mut raw = desktop_manifest();
        raw["commands"][0]["hotkey"] = json!("F1");
        assert_manifest_error_contains(&raw, "unsupported field: hotkey");

        let mut raw = service_manifest();
        raw["service"]["restart"] = json!(true);
        assert_manifest_error_contains(&raw, "unsupported field: restart");

        let mut raw = service_manifest();
        raw["service"]["ready"]["pattern"] = json!("x");
        assert_manifest_error_contains(&raw, "unsupported field: pattern");

        let mut raw = service_manifest();
        raw["service"]["start"]["cwd"] = json!("x");
        assert_manifest_error_contains(&raw, "unsupported field: cwd");

        let mut raw = service_manifest();
        raw["service"]["stop"]["signal"] = json!(9);
        assert_manifest_error_contains(&raw, "unsupported field: signal");
    }

    #[test]
    fn app_type_and_service_section_must_agree() {
        let mut raw = desktop_manifest();
        raw["service"] = service_manifest()["service"].clone();
        assert_manifest_error_contains(&raw, "service must be absent when type is desktop-app");

        // A `null` service section is still a present section for desktop apps.
        let mut raw = desktop_manifest();
        raw["service"] = Value::Null;
        assert_manifest_error_contains(&raw, "service must be absent when type is desktop-app");

        let mut raw = service_manifest();
        raw.as_object_mut().unwrap().remove("service");
        assert_manifest_error_contains(&raw, "service is required when type is service-app");

        let mut raw = service_manifest();
        raw["service"] = Value::Null;
        assert_manifest_error_contains(&raw, "service must be a JSON object");

        let mut raw = desktop_manifest();
        raw["type"] = json!("plugin");
        assert_manifest_error_contains(&raw, "type must be desktop-app or service-app");
    }

    #[test]
    fn service_declaration_matches_host_rules() {
        let cases = vec![
            (json!({}), Some("ready"), "service.ready is required"),
            (json!({}), Some("stop"), "service.stop is required"),
            (
                json!({ "ready": { "type": "http", "match": "ok" } }),
                None,
                "service.ready.type must be log",
            ),
            (
                json!({ "ready": { "type": "log", "match": "  " } }),
                None,
                "service.ready.match must not be empty",
            ),
            (
                json!({ "ready": { "type": "log", "match": "ok", "timeoutSeconds": 0 } }),
                None,
                "timeoutSeconds must be a positive integer",
            ),
            (
                json!({ "ready": { "type": "log", "match": "ok", "timeoutSeconds": 1.5 } }),
                None,
                "timeoutSeconds must be a positive integer",
            ),
            (
                json!({ "ready": { "type": "log", "match": "ok", "timeoutSeconds": -1 } }),
                None,
                "timeoutSeconds must be a positive integer",
            ),
            (
                json!({ "ready": { "type": "log", "match": "ok", "timeoutSeconds": "30" } }),
                None,
                "timeoutSeconds must be a positive integer",
            ),
            (
                json!({ "stop": { "type": "kill" } }),
                None,
                "service.stop.type must be terminate",
            ),
            (
                json!({ "start": { "args": ["ok", 1] } }),
                None,
                "service.start.args must be an array of strings",
            ),
            (
                json!({ "start": { "environment": { "A=B": "x" } } }),
                None,
                "invalid variable name: A=B",
            ),
            (
                json!({ "start": { "environment": { "": "x" } } }),
                None,
                "invalid variable name",
            ),
            (
                json!({ "start": { "environment": { "A": 1 } } }),
                None,
                "invalid value for variable: A",
            ),
            (
                json!({ "start": { "environment": { "A": "x\u{0}y" } } }),
                None,
                "invalid value for variable: A",
            ),
            (
                json!({ "start": Value::Null }),
                None,
                "service.start must be a JSON object",
            ),
        ];

        for (patch, remove, expected) in cases {
            let mut raw = service_manifest();
            if let Some(key) = remove {
                without_service_key(&mut raw, key);
            }
            with_service_patch(&mut raw, patch);
            assert_manifest_error_contains(&raw, expected);
        }
    }

    #[test]
    fn package_icon_and_version_source_paths_are_validated() {
        let mut raw = desktop_manifest();
        raw["package"]["windowsExecutable"] = json!("sample-app.bat");
        assert_manifest_error_contains(&raw, "must point to a .exe file");

        let mut raw = desktop_manifest();
        raw["package"]["windowsExecutable"] = json!("../sample-app.exe");
        assert_manifest_error_contains(&raw, "is unsafe");

        let mut raw = desktop_manifest();
        raw["package"]["icon"] = json!("assets/icon.ico");
        assert_manifest_error_contains(&raw, "must be a .png or .svg file");

        let mut raw = desktop_manifest();
        raw["package"]["icon"] = json!("C:/icon.png");
        assert_manifest_error_contains(&raw, "must be a relative path");

        let mut raw = desktop_manifest();
        raw.as_object_mut().unwrap().remove("package");
        assert_manifest_error_contains(&raw, "package must be a JSON object");

        let mut raw = desktop_manifest();
        raw["versionSource"] = json!("");
        assert_manifest_error_contains(&raw, "versionSource must not be empty");

        let mut raw = desktop_manifest();
        raw["name"] = json!(" ");
        assert_manifest_error_contains(&raw, "name must not be empty");

        let mut raw = desktop_manifest();
        raw["description"] = json!(" ");
        assert_manifest_error_contains(&raw, "description must not be empty");

        let mut raw = desktop_manifest();
        raw["id"] = json!("a/b");
        assert_manifest_error_contains(&raw, "id is invalid");
    }

    #[test]
    fn manifest_values_are_trimmed_and_extensions_case_insensitive() {
        let mut raw = desktop_manifest();
        raw["type"] = json!("  desktop-app  ");
        raw["id"] = json!("  sample-app  ");
        raw["name"] = json!("  Sample App  ");
        raw["description"] = json!("  description  ");
        raw["versionSource"] = json!("  release.json  ");
        raw["package"]["windowsExecutable"] = json!("  SAMPLE.EXE  ");
        raw["package"]["icon"] = json!("  ICON.SVG  ");

        let facts = parse_manifest_facts(&raw).unwrap();
        assert_eq!(facts.app_type, APP_TYPE_DESKTOP);
        assert_eq!(facts.id, "sample-app");
        assert_eq!(facts.name, "Sample App");
        assert_eq!(facts.description, "description");
        assert_eq!(facts.version_source, "release.json");
        assert_eq!(facts.executable, "SAMPLE.EXE");
        assert_eq!(facts.icon, "ICON.SVG");
    }

    #[test]
    fn commands_require_safe_unique_ids_and_bounded_titles() {
        let mut raw = desktop_manifest();
        raw.as_object_mut().unwrap().remove("commands");
        assert_eq!(parse_manifest_facts(&raw).unwrap().commands, Vec::new());

        let mut raw = desktop_manifest();
        raw["commands"] = json!({});
        assert_manifest_error_contains(&raw, "commands must be an array");

        let mut raw = desktop_manifest();
        raw["commands"] = Value::Null;
        assert_manifest_error_contains(&raw, "commands must be an array");

        let mut raw = desktop_manifest();
        raw["commands"] = json!([{ "id": "a", "title": "一" }, { "id": "a", "title": "二" }]);
        assert_manifest_error_contains(&raw, "commands[1].id is duplicated: a");

        let mut raw = desktop_manifest();
        raw["commands"] = json!([{ "id": "bad id", "title": "一" }]);
        assert_manifest_error_contains(&raw, "commands[0].id is invalid");

        let mut raw = desktop_manifest();
        raw["commands"] = json!([{ "id": "a", "title": "" }]);
        assert_manifest_error_contains(&raw, "commands[0].title must not be empty");

        let mut raw = desktop_manifest();
        raw["commands"] = json!([{ "id": "a", "title": "字".repeat(80) }]);
        let facts = parse_manifest_facts(&raw).unwrap();
        assert_eq!(facts.commands[0].title.chars().count(), 80);

        let mut raw = desktop_manifest();
        raw["commands"] = json!([{ "id": "a", "title": "字".repeat(81) }]);
        assert_manifest_error_contains(&raw, "must not exceed 80 characters");
    }

    #[test]
    fn reserved_name_exemptions_follow_template_rules() {
        let exemptions = json!([{ "name": "data", "reason": "Flutter 运行资源目录" }]);
        let mut raw = desktop_manifest();
        raw["reservedNameExemptions"] = exemptions;
        assert_eq!(
            parse_manifest_facts(&raw).unwrap().reserved_name_exemptions,
            vec![ReservedNameExemption {
                name: "data".to_string(),
                reason: "Flutter 运行资源目录".to_string(),
            }]
        );

        let mut raw = desktop_manifest();
        raw["reservedNameExemptions"] = json!([{ "name": "data" }]);
        assert_manifest_error_contains(
            &raw,
            "reservedNameExemptions[0].reason must not be empty",
        );
    }

    #[test]
    fn reserved_name_exemptions_accept_absent_null_and_empty() {
        assert_eq!(parse_reserved_name_exemptions(None).unwrap(), Vec::new());
        assert_eq!(
            parse_reserved_name_exemptions(Some(&Value::Null)).unwrap(),
            Vec::new()
        );
        let empty = json!([]);
        assert_eq!(
            parse_reserved_name_exemptions(Some(&empty)).unwrap(),
            Vec::new()
        );
    }

    #[test]
    fn reserved_name_exemptions_reject_bad_shapes() {
        let cases = vec![
            (
                json!({}),
                "reservedNameExemptions must be an array".to_string(),
            ),
            (
                json!([null]),
                "reservedNameExemptions[0] must be a JSON object".to_string(),
            ),
            (
                json!([[]]),
                "reservedNameExemptions[0] must be a JSON object".to_string(),
            ),
            (
                json!([{ "name": "data", "reason": "x", "extra": 1 }]),
                "reservedNameExemptions[0] contains unsupported field: extra".to_string(),
            ),
            (
                json!([{ "name": "", "reason": "x" }]),
                "reservedNameExemptions[0].name must not be empty".to_string(),
            ),
            (
                json!([{ "name": "data", "reason": " " }]),
                "reservedNameExemptions[0].reason must not be empty".to_string(),
            ),
            (
                json!([{ "name": ".", "reason": "x" }]),
                "reservedNameExemptions[0].name must be a single directory name: .".to_string(),
            ),
            (
                json!([{ "name": "..", "reason": "x" }]),
                "reservedNameExemptions[0].name must be a single directory name: ..".to_string(),
            ),
            (
                json!([{ "name": "a/b", "reason": "x" }]),
                "reservedNameExemptions[0].name must be a single directory name: a/b".to_string(),
            ),
            (
                json!([{ "name": "a\\b", "reason": "x" }]),
                "reservedNameExemptions[0].name must be a single directory name: a\\b".to_string(),
            ),
            (
                json!([
                    { "name": "data", "reason": "x" },
                    { "name": "data", "reason": "y" }
                ]),
                "reservedNameExemptions[1].name is duplicated: data".to_string(),
            ),
        ];

        for (value, expected) in cases {
            let message = expect_exemptions_error(&value);
            assert_eq!(message, expected);
        }
    }

    #[test]
    fn reserved_name_exemptions_trim_fields() {
        let value = json!([{ "name": "  data  ", "reason": "  because  " }]);
        assert_eq!(
            parse_reserved_name_exemptions(Some(&value)).unwrap(),
            vec![ReservedNameExemption {
                name: "data".to_string(),
                reason: "because".to_string(),
            }]
        );
    }

    #[test]
    fn reserved_name_lookup_is_exact() {
        let exemptions = vec![ReservedNameExemption {
            name: "data".to_string(),
            reason: "x".to_string(),
        }];
        assert!(is_reserved_name_exempted(&exemptions, "data"));
        assert!(!is_reserved_name_exempted(&exemptions, "Data"));
        assert!(!is_reserved_name_exempted(&exemptions, "data2"));
        assert!(!is_reserved_name_exempted(&[], "data"));
    }

    #[test]
    fn manifest_root_must_be_an_object() {
        for raw in [json!([]), json!("x"), Value::Null] {
            assert_manifest_error_contains(&raw, "manifest must be a JSON object");
        }
    }

    #[test]
    fn locate_protocol_dir_prefers_protocol_subdirectory() {
        let dir = tempdir().unwrap();
        let app_dir = dir.path();

        fs::write(app_dir.join(MANIFEST_FILE_NAME), b"{}").unwrap();
        assert_eq!(locate_protocol_dir(app_dir).unwrap(), app_dir.to_path_buf());

        let protocol_dir = app_dir.join(PROTOCOL_DIR_NAME);
        fs::create_dir_all(&protocol_dir).unwrap();
        fs::write(protocol_dir.join(MANIFEST_FILE_NAME), b"{}").unwrap();
        assert_eq!(locate_protocol_dir(app_dir).unwrap(), protocol_dir);
    }

    #[test]
    fn locate_protocol_dir_reports_missing_manifest() {
        let dir = tempdir().unwrap();
        assert!(matches!(
            locate_protocol_dir(dir.path()),
            Err(EucliReleaseError::Manifest(_))
        ));
    }

    #[test]
    fn read_manifest_reports_missing_and_malformed_files() {
        let dir = tempdir().unwrap();
        assert!(matches!(
            read_manifest_raw(dir.path()),
            Err(EucliReleaseError::Manifest(_))
        ));

        fs::write(dir.path().join(MANIFEST_FILE_NAME), b"{ not json").unwrap();
        assert!(matches!(
            read_manifest_raw(dir.path()),
            Err(EucliReleaseError::Manifest(_))
        ));
    }

    #[test]
    fn load_manifest_facts_reads_and_validates() {
        let dir = tempdir().unwrap();
        fs::write(
            dir.path().join(MANIFEST_FILE_NAME),
            serde_json::to_vec(&desktop_manifest()).unwrap(),
        )
        .unwrap();

        let facts = load_manifest_facts(dir.path()).unwrap();
        assert_eq!(facts.app_type, APP_TYPE_DESKTOP);
        assert_eq!(facts.id, "sample-app");
    }
}

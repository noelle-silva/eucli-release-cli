//! End-to-end tests that drive the compiled `eucli-release` binary.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{json, Value};
use tempfile::{tempdir, TempDir};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

/// Path to the binary under test.
const BINARY: &str = env!("CARGO_BIN_EXE_eucli-release");

/// Runs the binary with the given args and no extra environment.
fn run(args: &[&str]) -> Output {
    Command::new(BINARY)
        .args(args)
        .output()
        .expect("failed to run eucli-release")
}

/// Runs the binary with extra environment variables.
fn run_with_env(args: &[&str], env: &[(&str, &str)]) -> Output {
    let mut command = Command::new(BINARY);
    command.args(args);
    for (key, value) in env {
        command.env(key, value);
    }
    command.output().expect("failed to run eucli-release")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn assert_success(output: &Output) {
    assert!(
        output.status.success(),
        "expected success, got {:?}\nstdout: {}\nstderr: {}",
        output.status.code(),
        stdout(output),
        stderr(output)
    );
}

fn assert_failure(output: &Output) -> String {
    assert!(
        !output.status.success(),
        "expected failure, got success\nstdout: {}\nstderr: {}",
        stdout(output),
        stderr(output)
    );
    stderr(output)
}

fn parse_json<T: serde::de::DeserializeOwned>(output: &Output) -> T {
    serde_json::from_str(&stdout(output)).unwrap_or_else(|error| {
        panic!(
            "stdout is not valid JSON: {error}\nstdout: {}\nstderr: {}",
            stdout(output),
            stderr(output)
        )
    })
}

fn path_str(path: &Path) -> &str {
    path.to_str().expect("test paths are UTF-8")
}

fn write_bytes(path: &Path, contents: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, contents).unwrap();
}

fn write_json(path: &Path, value: &Value) {
    write_bytes(path, format!("{value}\n").as_bytes());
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
    use std::io::Read as _;
    let file = fs::File::open(path).unwrap();
    let mut archive = ZipArchive::new(file).unwrap();
    let mut entry = archive.by_name(name).unwrap();
    let mut contents = Vec::new();
    entry.read_to_end(&mut contents).unwrap();
    contents
}

/// A packaged app fixture: manifest, version source, icon and raw ZIP.
struct AppFixture {
    _root: TempDir,
    app_dir: PathBuf,
    protocol_dir: PathBuf,
    raw_zip: PathBuf,
}

fn create_app_fixture() -> AppFixture {
    let root = tempdir().unwrap();
    let app_dir = root.path().join("app");
    let protocol_dir = app_dir.join(".fast-window-dev-protocol");
    write_bytes(&app_dir.join("release.json"), br#"{"version":"1.2.3"}"#);
    write_bytes(&app_dir.join("assets/icon.svg"), b"<svg>icon</svg>");
    write_json(
        &protocol_dir.join("fw-app.json"),
        &json!({
            "type": "desktop-app",
            "id": "sample-app",
            "name": "Sample App",
            "description": "Sample description",
            "versionSource": "release.json",
            "package": {
                "windowsExecutable": "sample-app.exe",
                "icon": "assets/icon.svg",
            },
            "commands": [{ "id": "open", "title": "Open" }],
        }),
    );

    let raw_zip = root.path().join("raw/sample-app.zip");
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

// ---------------------------------------------------------------------------
// target lifecycle
// ---------------------------------------------------------------------------

#[test]
fn target_add_list_show_set_default_and_remove() {
    let root = tempdir().unwrap();
    let config = root.path().join("config.toml");
    let config_arg = path_str(&config);

    let output = run(&[
        "--config",
        config_arg,
        "target",
        "add",
        "fast-window",
        "--owner",
        "noelle-silva",
        "--repo",
        "fast-window-plugins-download",
    ]);
    assert_success(&output);
    assert!(stdout(&output).contains("fast-window"));
    assert!(stdout(&output).contains("(default)"));

    let output = run(&[
        "--config",
        config_arg,
        "target",
        "add",
        "my-tools",
        "--owner",
        "noelle-silva",
        "--repo",
        "my-tools-releases",
        "--branch",
        "dev",
        "--catalog-file",
        "releases.json",
        "--format",
        "generic-v1",
        "--tag-template",
        "{id}-v{version}",
    ]);
    assert_success(&output);

    let output = run(&["--config", config_arg, "target", "list", "--json"]);
    assert_success(&output);
    let config_json: Value = parse_json(&output);
    assert_eq!(config_json["default_target"], "fast-window");
    assert_eq!(
        config_json["targets"]["fast-window"]["catalog_format"],
        "fast-window-v2"
    );
    assert_eq!(config_json["targets"]["my-tools"]["branch"], "dev");
    assert_eq!(
        config_json["targets"]["my-tools"]["catalog_file"],
        "releases.json"
    );
    assert_eq!(
        config_json["targets"]["my-tools"]["catalog_format"],
        "generic-v1"
    );
    assert_eq!(
        config_json["targets"]["my-tools"]["tag_template"],
        "{id}-v{version}"
    );

    let on_disk = fs::read_to_string(&config).unwrap();
    assert!(
        on_disk.contains("catalog_format = \"generic-v1\""),
        "{on_disk}"
    );

    let output = run(&["--config", config_arg, "target", "list"]);
    assert_success(&output);
    let listing = stdout(&output);
    assert!(listing.contains("fast-window (default)"), "{listing}");
    assert!(listing.contains("my-tools"), "{listing}");

    let output = run(&["--config", config_arg, "target", "show", "--json"]);
    assert_success(&output);
    let shown: Value = parse_json(&output);
    assert_eq!(shown["name"], "fast-window");
    assert_eq!(shown["target"]["repo"], "fast-window-plugins-download");

    let output = run(&["--config", config_arg, "target", "show", "my-tools"]);
    assert_success(&output);
    let shown_text = stdout(&output);
    assert!(shown_text.contains("name: my-tools"), "{shown_text}");
    assert!(shown_text.contains("default: no"), "{shown_text}");

    let output = run(&["--config", config_arg, "target", "set-default", "my-tools"]);
    assert_success(&output);
    assert!(stdout(&output).contains("my-tools"));

    let output = run(&["--config", config_arg, "target", "list", "--json"]);
    assert_success(&output);
    let config_json: Value = parse_json(&output);
    assert_eq!(config_json["default_target"], "my-tools");

    let output = run(&["--config", config_arg, "target", "remove", "my-tools"]);
    assert_success(&output);

    let output = run(&["--config", config_arg, "target", "list", "--json"]);
    assert_success(&output);
    let config_json: Value = parse_json(&output);
    assert!(config_json["targets"].get("my-tools").is_none());
    assert_eq!(config_json["default_target"], Value::Null);

    let error = assert_failure(&run(&[
        "--config", config_arg, "target", "show", "my-tools",
    ]));
    assert!(error.contains("target not found"), "{error}");

    let error = assert_failure(&run(&[
        "--config", config_arg, "target", "add", "bad name", "--owner", "owner", "--repo", "repo",
    ]));
    assert!(error.contains("must match"), "{error}");
}

#[test]
fn target_show_without_targets_reports_missing_selection() {
    let root = tempdir().unwrap();
    let config = root.path().join("config.toml");

    let error = assert_failure(&run(&["--config", path_str(&config), "target", "show"]));
    assert!(error.contains("no target selected"), "{error}");
}

// ---------------------------------------------------------------------------
// pack + verify
// ---------------------------------------------------------------------------

#[test]
fn pack_archive_and_verify_pass() {
    let fixture = create_app_fixture();

    let output = run(&[
        "pack",
        "--app-dir",
        path_str(&fixture.app_dir),
        "--input",
        path_str(&fixture.raw_zip),
        "--json",
    ]);
    assert_success(&output);
    let packed: Value = parse_json(&output);
    let packed_path = PathBuf::from(packed["path"].as_str().expect("packed path"));
    assert_eq!(
        packed_path,
        fixture.protocol_dir.join("dist").join("sample-app.zip")
    );
    assert_eq!(packed["name"], "sample-app.zip");
    assert_eq!(
        packed["sha256"].as_str().map(str::len),
        Some(64),
        "{packed}"
    );

    let manifest: Value =
        serde_json::from_slice(&read_zip_entry(&packed_path, "fw-app.json")).unwrap();
    assert_eq!(manifest["version"], "1.2.3");
    assert_eq!(manifest["package"]["icon"], "assets/icon.svg");
    assert!(manifest.get("versionSource").is_none());
    assert_eq!(
        read_zip_entry(&packed_path, "assets/icon.svg"),
        b"<svg>icon</svg>"
    );

    let output = run(&["verify", "--app-dir", path_str(&fixture.app_dir), "--json"]);
    assert_success(&output);
    let verified: Value = parse_json(&output);
    assert_eq!(verified["appId"], "sample-app");
    assert_eq!(verified["version"], "1.2.3");
    assert_eq!(verified["artifact"]["sha256"], packed["sha256"]);
    let checks: Vec<&str> = verified["checks"]
        .as_array()
        .expect("checks array")
        .iter()
        .map(|check| check["name"].as_str().expect("check name"))
        .collect();
    assert_eq!(
        checks,
        [
            "packaged-manifest",
            "icon",
            "windows-executable",
            "no-reserved-data-dir",
        ]
    );
    assert!(verified["catalog"].is_null());

    let output = run(&[
        "verify",
        "--app-dir",
        path_str(&fixture.app_dir),
        "--zip",
        path_str(&packed_path),
    ]);
    assert_success(&output);
    assert!(stdout(&output).contains("verification passed"));
}

#[test]
fn pack_exploded_overlays_into_out_dir() {
    let fixture = create_app_fixture();
    let out_dir = fixture.protocol_dir.join("dist/exploded");
    write_bytes(&out_dir.join("keep.txt"), b"keep");

    let output = run(&[
        "pack",
        "--app-dir",
        path_str(&fixture.app_dir),
        "--input",
        path_str(&fixture.raw_zip),
        "--form",
        "exploded",
        "--out-dir",
        path_str(&out_dir),
        "--json",
    ]);
    assert_success(&output);
    let packed: Value = parse_json(&output);
    assert_eq!(PathBuf::from(packed["path"].as_str().unwrap()), out_dir);
    assert!(packed["sha256"].is_null());
    assert_eq!(fs::read(out_dir.join("keep.txt")).unwrap(), b"keep");
    assert_eq!(
        fs::read(out_dir.join("sample-app.exe")).unwrap(),
        b"fake-exe"
    );
    assert!(out_dir.join("fw-app.json").is_file());
}

#[test]
fn verify_rejects_tampered_package_and_catalog_mismatch() {
    let fixture = create_app_fixture();
    let tampered_dir = fixture.protocol_dir.join("tampered");
    write_bytes(&tampered_dir.join("sample-app.exe"), b"fake-exe");
    write_bytes(&tampered_dir.join("assets/icon.svg"), b"<svg>icon</svg>");
    write_json(
        &tampered_dir.join("fw-app.json"),
        &json!({
            "type": "desktop-app",
            "id": "sample-app",
            "name": "Wrong Name",
            "description": "Sample description",
            "version": "1.2.3",
            "package": { "windowsExecutable": "sample-app.exe", "icon": "assets/icon.svg" },
            "commands": [{ "id": "open", "title": "Open" }],
        }),
    );
    let tampered_zip = fixture.protocol_dir.join("tampered.zip");
    write_zip(
        &tampered_zip,
        &[
            (
                "fw-app.json",
                fs::read(tampered_dir.join("fw-app.json"))
                    .unwrap()
                    .as_slice(),
            ),
            ("sample-app.exe", b"fake-exe"),
            ("assets/icon.svg", b"<svg>icon</svg>"),
        ],
    );

    let error = assert_failure(&run(&[
        "verify",
        "--app-dir",
        path_str(&fixture.app_dir),
        "--zip",
        path_str(&tampered_zip),
    ]));
    assert!(error.contains("name"), "{error}");

    let output = run(&[
        "pack",
        "--app-dir",
        path_str(&fixture.app_dir),
        "--input",
        path_str(&fixture.raw_zip),
        "--json",
    ]);
    assert_success(&output);
    let packed: Value = parse_json(&output);

    let catalog_path = fixture.app_dir.join("catalog.json");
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
                        "downloadUrl": "https://example.com/sample-app.zip",
                        "sha256": packed["sha256"],
                    }
                },
            }],
            "plugins": [],
        }),
    );

    let output = run(&[
        "verify",
        "--app-dir",
        path_str(&fixture.app_dir),
        "--catalog",
        path_str(&catalog_path),
        "--json",
    ]);
    assert_success(&output);
    let verified: Value = parse_json(&output);
    assert_eq!(verified["catalog"]["id"], "sample-app");
    assert_eq!(verified["catalog"]["sha256"], packed["sha256"]);

    write_json(
        &catalog_path,
        &json!({
            "catalogVersion": 2,
            "apps": [{
                "id": "sample-app",
                "name": "Sample App",
                "version": "9.9.9",
                "platforms": {
                    "windows": {
                        "downloadUrl": "https://example.com/sample-app.zip",
                        "sha256": packed["sha256"],
                    }
                },
            }],
            "plugins": [],
        }),
    );
    let error = assert_failure(&run(&[
        "verify",
        "--app-dir",
        path_str(&fixture.app_dir),
        "--catalog",
        path_str(&catalog_path),
    ]));
    assert!(error.contains("version"), "{error}");
}

#[test]
fn verify_resolves_app_id_through_eucli_run_bin() {
    let fixture = create_app_fixture();
    let output = run(&[
        "pack",
        "--app-dir",
        path_str(&fixture.app_dir),
        "--input",
        path_str(&fixture.raw_zip),
    ]);
    assert_success(&output);

    let resolver = FakeEucliRun::new(&fixture.app_dir);
    let output = run_with_env(
        &["verify", "--app", "sample-app", "--json"],
        &[("EUCLI_RUN_BIN", path_str(resolver.path()))],
    );
    assert_success(&output);
    let verified: Value = parse_json(&output);
    assert_eq!(verified["appId"], "sample-app");
}

/// Creates a tiny resolver script that prints a fixed app directory for
/// `path <id>`, mimicking `eucli-run`.
struct FakeEucliRun {
    _root: TempDir,
    script: PathBuf,
}

impl FakeEucliRun {
    fn new(app_dir: &Path) -> Self {
        let root = tempdir().unwrap();
        let script = root.path().join("eucli-run.cmd");
        let contents = format!("@echo {}\r\n", app_dir.display());
        fs::write(&script, contents).unwrap();
        Self {
            _root: root,
            script,
        }
    }

    fn path(&self) -> &Path {
        &self.script
    }
}

// ---------------------------------------------------------------------------
// check-deps
// ---------------------------------------------------------------------------

fn write_dep_app(
    app_dir: &Path,
    package: Value,
    crates: &[(&str, &str)],
    installed: &[(&str, &str)],
) {
    write_json(&app_dir.join("package.json"), &package);
    let blocks = crates
        .iter()
        .map(|(name, version)| format!("[[package]]\nname = \"{name}\"\nversion = \"{version}\"\n"))
        .collect::<Vec<_>>()
        .join("\n");
    write_bytes(&app_dir.join("src-tauri/Cargo.lock"), blocks.as_bytes());
    for (package_name, version) in installed {
        let mut dir = app_dir.join("node_modules");
        for segment in package_name.split('/') {
            dir.push(segment);
        }
        write_json(
            &dir.join("package.json"),
            &json!({ "name": package_name, "version": version }),
        );
    }
}

#[test]
fn check_deps_app_dir_reports_ok_and_failing() {
    let root = tempdir().unwrap();

    let ok_dir = root.path().join("ok-app");
    write_dep_app(
        &ok_dir,
        json!({ "dependencies": { "@tauri-apps/api": "~2.11.0" } }),
        &[("tauri", "2.11.1")],
        &[("@tauri-apps/api", "2.11.2")],
    );
    let output = run(&["check-deps", "--app-dir", path_str(&ok_dir), "--json"]);
    assert_success(&output);
    let reports: Value = parse_json(&output);
    assert_eq!(reports[0]["app_name"], "ok-app");
    assert_eq!(reports[0]["status"], "Ok");
    assert_eq!(reports[0]["entries"][0]["status"], "Ok");

    let failing_dir = root.path().join("failing-app");
    write_dep_app(
        &failing_dir,
        json!({ "dependencies": { "@tauri-apps/api": "~2.11.0" } }),
        &[("tauri", "2.11.1")],
        &[("@tauri-apps/api", "2.12.0")],
    );
    let output = run(&["check-deps", "--app-dir", path_str(&failing_dir), "--json"]);
    assert_eq!(output.status.code(), Some(1));
    let reports: Value = parse_json(&output);
    assert_eq!(reports[0]["status"], "Failing");
    assert_eq!(reports[0]["entries"][0]["status"], "Drift");

    let unavailable_dir = root.path().join("missing-app");
    let output = run(&[
        "check-deps",
        "--app-dir",
        path_str(&unavailable_dir),
        "--json",
    ]);
    assert_eq!(output.status.code(), Some(1));
    let reports: Value = parse_json(&output);
    assert_eq!(reports[0]["status"], "Unavailable");

    let output = run(&["check-deps", "--app-dir", path_str(&ok_dir)]);
    assert_success(&output);
    assert!(
        stdout(&output).contains("[ok         ] ok-app"),
        "{}",
        stdout(&output)
    );
}

#[test]
fn check_deps_registry_supports_both_formats() {
    let root = tempdir().unwrap();
    let ok_dir = root.path().join("ok-app");
    write_dep_app(
        &ok_dir,
        json!({ "dependencies": { "@tauri-apps/api": "~2.11.0" } }),
        &[("tauri", "2.11.1")],
        &[("@tauri-apps/api", "2.11.2")],
    );
    let failing_dir = root.path().join("failing-app");
    write_dep_app(
        &failing_dir,
        json!({ "dependencies": { "@tauri-apps/api": "~2.11.0" } }),
        &[("tauri", "2.11.1")],
        &[("@tauri-apps/api", "2.13.0")],
    );

    let v1_registry = root.path().join("registry.json");
    write_json(
        &v1_registry,
        &json!({
            "version": 1,
            "repos": {
                "ok-app": { "path": path_str(&ok_dir) },
                "failing-app": { "path": path_str(&failing_dir) },
            },
        }),
    );

    let output = run(&["check-deps", "--registry", path_str(&v1_registry), "--json"]);
    assert_eq!(output.status.code(), Some(1));
    let reports: Value = parse_json(&output);
    let names: Vec<&str> = reports
        .as_array()
        .unwrap()
        .iter()
        .map(|report| report["app_name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["failing-app", "ok-app"]);
    assert_eq!(reports[0]["status"], "Failing");
    assert_eq!(reports[1]["status"], "Ok");

    let legacy_registry = root.path().join("app-registry.json");
    write_json(
        &legacy_registry,
        &json!({ "apps": { "ok-app": path_str(&ok_dir) } }),
    );
    let output = run(&["check-deps", "--registry", path_str(&legacy_registry)]);
    assert_success(&output);
    assert!(stdout(&output).contains("ok-app"), "{}", stdout(&output));

    let broken_registry = root.path().join("broken.json");
    write_json(&broken_registry, &json!({ "unexpected": {} }));
    let error = assert_failure(&run(&[
        "check-deps",
        "--registry",
        path_str(&broken_registry),
    ]));
    assert!(error.contains("registry"), "{error}");

    let invalid_entry = root.path().join("invalid-entry.json");
    write_json(
        &invalid_entry,
        &json!({ "version": 1, "repos": { "bad": { "path": 42 } } }),
    );
    let error = assert_failure(&run(&[
        "check-deps",
        "--registry",
        path_str(&invalid_entry),
    ]));
    assert!(error.contains("must provide"), "{error}");
}

// ---------------------------------------------------------------------------
// CLI validation
// ---------------------------------------------------------------------------

#[test]
fn publish_and_unpublish_validate_flag_combinations() {
    let root = tempdir().unwrap();
    let config = root.path().join("config.toml");
    write_bytes(
        &config,
        b"default_target = \"store\"\n\n[targets.store]\nowner = \"acme\"\nrepo = \"store\"\n",
    );

    let error = assert_failure(&run(&["--config", path_str(&config), "publish"]));
    assert!(error.contains("--app-dir"), "{error}");

    let error = assert_failure(&run(&[
        "--config",
        path_str(&config),
        "publish",
        "--id",
        "tool",
        "--version",
        "1.0.0",
    ]));
    assert!(error.contains("--file"), "{error}");

    let error = assert_failure(&run(&[
        "--config",
        path_str(&config),
        "publish",
        "--app-dir",
        path_str(root.path()),
        "--id",
        "tool",
    ]));
    assert!(error.contains("cannot be mixed"), "{error}");

    let error = assert_failure(&run(&["--config", path_str(&config), "unpublish"]));
    assert!(error.contains("--id"), "{error}");
}

#[test]
fn verify_and_check_deps_require_a_source() {
    let error = assert_failure(&run(&["verify"]));
    assert!(error.contains("--app-dir"), "{error}");

    let error = assert_failure(&run(&["check-deps"]));
    assert!(error.contains("--registry"), "{error}");
}

#[test]
fn missing_config_target_reports_available_targets() {
    let root = tempdir().unwrap();
    let config = root.path().join("config.toml");
    write_bytes(
        &config,
        b"default_target = \"store\"\n\n[targets.store]\nowner = \"acme\"\nrepo = \"store\"\n",
    );

    let error = assert_failure(&run(&[
        "--config",
        path_str(&config),
        "--target",
        "missing",
        "unpublish",
        "--id",
        "demo",
    ]));
    assert!(error.contains("target not found"), "{error}");
    assert!(error.contains("store"), "{error}");
}

//! End-to-end tests that drive the compiled `eucli-release` binary.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;
use tempfile::tempdir;

/// Path to the binary under test.
const BINARY: &str = env!("CARGO_BIN_EXE_eucli-release");

/// Runs the binary with the given args.
fn run(args: &[&str]) -> Output {
    Command::new(BINARY)
        .args(args)
        .output()
        .expect("failed to run eucli-release")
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

/// Copies the compiled binary into `dir`, returning its new path.
fn copy_binary_into(dir: &Path) -> PathBuf {
    let file_name = Path::new(BINARY)
        .file_name()
        .expect("binary file name")
        .to_os_string();
    let copy = dir.join(file_name);
    fs::copy(BINARY, &copy).expect("copy binary");
    copy
}

// ---------------------------------------------------------------------------
// pure portable config
// ---------------------------------------------------------------------------

#[test]
fn portable_config_is_created_next_to_the_executable() {
    let root = tempdir().unwrap();
    let exe = copy_binary_into(root.path());
    let portable_config = root.path().join("config.toml");
    assert!(!portable_config.exists());

    let output = Command::new(&exe)
        .args(["target", "add", "store", "--release-repo", "acme/store"])
        .output()
        .expect("run copied binary");
    assert_success(&output);

    assert!(
        portable_config.is_file(),
        "config.toml should be created next to the executable at {}",
        portable_config.display()
    );
    let raw = fs::read_to_string(&portable_config).unwrap();
    assert!(raw.contains("release_repo = \"store\""), "{raw}");

    let output = Command::new(&exe)
        .args(["target", "list", "--json"])
        .output()
        .expect("run copied binary");
    assert_success(&output);
    let config: Value = parse_json(&output);
    assert_eq!(config["default_target"], "store");
    assert_eq!(config["targets"]["store"]["release_owner"], "acme");
    assert_eq!(config["targets"]["store"]["release_repo"], "store");
}

// ---------------------------------------------------------------------------
// target lifecycle
// ---------------------------------------------------------------------------

#[test]
fn target_lifecycle_covers_both_index_modes_with_split_repositories() {
    let root = tempdir().unwrap();
    let config = root.path().join("config.toml");
    let config_arg = path_str(&config);

    let output = run(&[
        "--config",
        config_arg,
        "target",
        "add",
        "fast-window",
        "--release-repo",
        "noelle-silva/fast-window-plugins-download",
        "--index-mode",
        "aggregate-array",
        "--index-file",
        "catalog.json",
        "--array-field",
        "apps",
        "--sort-by",
        "name",
        "--timestamp-field",
        "generatedAt",
        "--require-existing-index",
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
        "--release-repo",
        "noelle-silva/my-tools-releases",
        "--index-repo",
        "noelle-silva/eucli-index",
        "--index-mode",
        "per-item-file",
        "--index-file-template",
        "manifests/{id}.json",
        "--tag-template",
        "{id}-v{version}",
    ]);
    assert_success(&output);
    assert!(!stdout(&output).contains("(default)"));

    let output = run(&["--config", config_arg, "target", "list", "--json"]);
    assert_success(&output);
    let config_json: Value = parse_json(&output);
    assert_eq!(config_json["default_target"], "fast-window");
    assert_eq!(
        config_json["targets"]["fast-window"]["index_mode"],
        "aggregate-array"
    );
    assert_eq!(
        config_json["targets"]["fast-window"]["index_file"],
        "catalog.json"
    );
    assert_eq!(config_json["targets"]["fast-window"]["array_field"], "apps");
    assert_eq!(
        config_json["targets"]["my-tools"]["index_mode"],
        "per-item-file"
    );
    assert_eq!(
        config_json["targets"]["my-tools"]["index_file_template"],
        "manifests/{id}.json"
    );
    assert_eq!(
        config_json["targets"]["my-tools"]["index_owner"],
        "noelle-silva"
    );
    assert_eq!(
        config_json["targets"]["my-tools"]["index_repo"],
        "eucli-index"
    );
    assert_eq!(
        config_json["targets"]["my-tools"]["release_repo"],
        "my-tools-releases"
    );
    assert_eq!(
        config_json["targets"]["my-tools"]["tag_template"],
        "{id}-v{version}"
    );

    let on_disk = fs::read_to_string(&config).unwrap();
    assert!(
        on_disk.contains("index_mode = \"aggregate-array\""),
        "{on_disk}"
    );
    assert!(
        on_disk.contains("index_mode = \"per-item-file\""),
        "{on_disk}"
    );
    assert!(
        on_disk.contains("index_file_template = \"manifests/{id}.json\""),
        "{on_disk}"
    );

    let output = run(&["--config", config_arg, "target", "list"]);
    assert_success(&output);
    let listing = stdout(&output);
    assert!(listing.contains("fast-window (default)"), "{listing}");
    assert!(listing.contains("my-tools"), "{listing}");
    assert!(
        listing.contains("index=noelle-silva/eucli-index@main"),
        "{listing}"
    );

    let output = run(&["--config", config_arg, "target", "show", "--json"]);
    assert_success(&output);
    let shown: Value = parse_json(&output);
    assert_eq!(shown["name"], "fast-window");
    assert_eq!(shown["default"], true);
    assert_eq!(
        shown["target"]["release_repo"],
        "fast-window-plugins-download"
    );

    let output = run(&["--config", config_arg, "target", "show", "my-tools"]);
    assert_success(&output);
    let shown_text = stdout(&output);
    assert!(shown_text.contains("name: my-tools"), "{shown_text}");
    assert!(shown_text.contains("default: no"), "{shown_text}");
    assert!(
        shown_text.contains("index_mode: per-item-file"),
        "{shown_text}"
    );
    assert!(
        shown_text.contains("index_repo: noelle-silva/eucli-index"),
        "{shown_text}"
    );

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
}

#[test]
fn target_add_rejects_invalid_arguments() {
    let root = tempdir().unwrap();
    let config = root.path().join("config.toml");
    let config_arg = path_str(&config);

    let error = assert_failure(&run(&[
        "--config",
        config_arg,
        "target",
        "add",
        "bad name",
        "--release-repo",
        "acme/store",
    ]));
    assert!(error.contains("must match"), "{error}");

    let error = assert_failure(&run(&[
        "--config",
        config_arg,
        "target",
        "add",
        "store",
        "--release-repo",
        "not-an-owner-repo",
    ]));
    assert!(error.contains("owner/repo"), "{error}");

    let error = assert_failure(&run(&[
        "--config",
        config_arg,
        "target",
        "add",
        "store",
        "--release-repo",
        "acme/store",
        "--index-repo",
        "owner",
    ]));
    assert!(error.contains("owner/repo"), "{error}");

    let error = assert_failure(&run(&[
        "--config",
        config_arg,
        "target",
        "add",
        "store",
        "--release-repo",
        "acme/store",
        "--index-mode",
        "aggregate-array",
    ]));
    assert!(error.contains("index_file"), "{error}");

    let error = assert_failure(&run(&[
        "--config",
        config_arg,
        "target",
        "add",
        "store",
        "--release-repo",
        "acme/store",
        "--index-mode",
        "per-item-file",
        "--index-file-template",
        "manifests/latest.json",
    ]));
    assert!(error.contains("{id}"), "{error}");

    assert!(!config.exists(), "invalid adds must not create the config");
}

#[test]
fn missing_target_reports_available_targets() {
    let root = tempdir().unwrap();
    let config = root.path().join("config.toml");
    write_bytes(
        &config,
        b"default_target = \"store\"\n\n[targets.store]\nrelease_owner = \"acme\"\nrelease_repo = \"store\"\n",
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

// ---------------------------------------------------------------------------
// CLI validation
// ---------------------------------------------------------------------------

#[test]
fn publish_rejects_mutually_exclusive_and_invalid_arguments() {
    let root = tempdir().unwrap();
    let config = root.path().join("config.toml");
    write_bytes(
        &config,
        b"default_target = \"store\"\n\n[targets.store]\nrelease_owner = \"acme\"\nrelease_repo = \"store\"\n",
    );
    let config_arg = path_str(&config);
    let artifact = root.path().join("tool.zip");
    write_bytes(&artifact, b"zip-bytes");
    let entry = root.path().join("entry.json");
    write_bytes(&entry, br#"{"id": "{{id}}"}"#);

    let error = assert_failure(&run(&[
        "--config",
        config_arg,
        "publish",
        "--id",
        "tool",
        "--version",
        "1.0.0",
    ]));
    assert!(error.contains("--asset"), "{error}");

    let error = assert_failure(&run(&[
        "--config",
        config_arg,
        "publish",
        "--id",
        "tool",
        "--version",
        "1.0.0",
        "--asset",
        path_str(&artifact),
        "--entry",
        path_str(&entry),
        "--entry-json",
        "{}",
    ]));
    assert!(
        error.contains("--entry") && error.contains("--entry-json"),
        "{error}"
    );

    let error = assert_failure(&run(&[
        "--config",
        config_arg,
        "publish",
        "--id",
        "tool",
        "--version",
        "1.0.0",
        "--asset",
        path_str(&artifact),
        "--release-repo",
        "not-a-repo",
    ]));
    assert!(error.contains("owner/repo"), "{error}");

    let error = assert_failure(&run(&[
        "--config",
        config_arg,
        "publish",
        "--id",
        "tool",
        "--version",
        "1.0",
        "--asset",
        path_str(&artifact),
    ]));
    assert!(error.contains("version must be x.y.z"), "{error}");

    let error = assert_failure(&run(&[
        "--config",
        config_arg,
        "publish",
        "--id",
        "../escape",
        "--version",
        "1.0.0",
        "--asset",
        path_str(&artifact),
    ]));
    assert!(error.contains("id must match"), "{error}");

    let output = run(&["--config", config_arg, "unpublish"]);
    let error = assert_failure(&output);
    assert!(error.contains("--id"), "{error}");
}

#[test]
fn ad_hoc_publish_requires_release_repo_and_rejects_index_overrides() {
    let root = tempdir().unwrap();
    let config = root.path().join("config.toml");
    let config_arg = path_str(&config);
    let artifact = root.path().join("tool.zip");
    write_bytes(&artifact, b"zip-bytes");

    let error = assert_failure(&run(&[
        "--config",
        config_arg,
        "publish",
        "--id",
        "tool",
        "--version",
        "1.0.0",
        "--asset",
        path_str(&artifact),
    ]));
    assert!(error.contains("no target selected"), "{error}");

    let error = assert_failure(&run(&[
        "--config",
        config_arg,
        "publish",
        "--id",
        "tool",
        "--version",
        "1.0.0",
        "--asset",
        path_str(&artifact),
        "--release-repo",
        "acme/tools",
        "--index-repo",
        "acme/index",
    ]));
    assert!(error.contains("--no-index"), "{error}");

    assert!(!config.exists(), "validation must run before config writes");
}

#[test]
fn index_show_without_index_target_reports_clean_error() {
    let root = tempdir().unwrap();
    let config = root.path().join("config.toml");
    write_bytes(
        &config,
        b"default_target = \"store\"\n\n[targets.store]\nrelease_owner = \"acme\"\nrelease_repo = \"store\"\n",
    );

    let error = assert_failure(&run(&["--config", path_str(&config), "index", "show"]));
    assert!(error.contains("index_mode = none"), "{error}");
}

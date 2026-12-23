//! End-to-end tests driving the stateless `eucli-release` binary.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use tempfile::tempdir;

const BINARY: &str = env!("CARGO_BIN_EXE_eucli-release");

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

fn assert_failure(output: &Output) -> String {
    assert!(
        !output.status.success(),
        "expected failure, got success\nstdout: {}\nstderr: {}",
        stdout(output),
        stderr(output)
    );
    stderr(output)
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

#[test]
fn help_exposes_only_stateless_subcommands() {
    let output = run(&["--help"]);
    assert!(output.status.success());
    let text = stdout(&output);
    assert!(text.contains("publish"), "{text}");
    assert!(text.contains("unpublish"), "{text}");
    assert!(text.contains("index"), "{text}");
    assert!(!text.contains("target "), "{text}");
    assert!(!text.contains("--config"), "{text}");
}

#[test]
fn publish_requires_release_repo_and_validates_index_flag_combinations() {
    let root = tempdir().unwrap();
    let artifact = root.path().join("tool.zip");
    write_bytes(&artifact, b"zip-bytes");

    let err = assert_failure(&run(&[
        "publish",
        "--id",
        "tool",
        "--version",
        "1.0.0",
        "--asset",
        path_str(&artifact),
    ]));
    assert!(err.contains("--release-repo"), "{err}");

    let err = assert_failure(&run(&[
        "publish",
        "--release-repo",
        "acme/tool",
        "--id",
        "tool",
        "--version",
        "1.0.0",
        "--asset",
        path_str(&artifact),
        "--index-repo",
        "acme/index",
    ]));
    assert!(err.contains("--index-mode"), "{err}");

    let err = assert_failure(&run(&[
        "publish",
        "--release-repo",
        "acme/tool",
        "--id",
        "tool",
        "--version",
        "1.0.0",
        "--asset",
        path_str(&artifact),
        "--index-mode",
        "aggregate-array",
    ]));
    assert!(err.contains("--index-repo"), "{err}");

    let err = assert_failure(&run(&[
        "publish",
        "--release-repo",
        "acme/tool",
        "--id",
        "tool",
        "--version",
        "1.0.0",
        "--asset",
        path_str(&artifact),
        "--index-repo",
        "acme/index",
        "--index-mode",
        "aggregate-history",
        "--index-file",
        "index.json",
        "--scope-field",
        "invalid-no-equals",
    ]));
    assert!(err.contains("key=value"), "{err}");
}

#[test]
fn unpublish_and_index_show_require_explicit_index_repo_and_mode() {
    let err = assert_failure(&run(&["unpublish", "--id", "demo"]));
    assert!(err.contains("--index-repo"), "{err}");

    let err = assert_failure(&run(&["index", "show", "--index-repo", "acme/index"]));
    assert!(err.contains("--index-mode"), "{err}");

    let err = assert_failure(&run(&[
        "unpublish",
        "--id",
        "demo",
        "--version",
        "1.0.0",
        "--index-repo",
        "acme/index",
        "--index-mode",
        "aggregate-array",
        "--index-file",
        "catalog.json",
    ]));
    assert!(err.contains("aggregate-history"), "{err}");
}

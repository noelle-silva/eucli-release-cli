//! `clap` CLI definitions and handlers.
//!
//! Every subcommand is a thin adapter: it validates flag combinations, resolves
//! paths and targets, then delegates to the domain modules (`packager`,
//! `verify`, `ops`, `deps`, `config`). Failures always exit non-zero; the
//! `check-deps` command additionally reports parity failures through its exit
//! code while still printing the full report.

use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use clap::{ArgGroup, Args, Parser, Subcommand, ValueEnum};
use serde::Serialize;
use serde_json::{json, Value};

use crate::config::{self, CatalogFormat, TargetConfig};
use crate::deps::{self, AppDepReport, AppDepStatus, DepEntry, DepEntryStatus};
use crate::error::{EucliReleaseError, Result};
use crate::gh::CliGhRunner;
use crate::manifest;
use crate::ops::{self, GenericPublishInput, PublishResult, UnpublishResult};
use crate::packager::{self, PackResult, PackageForm};
use crate::verify::{self, VerifyResult};

/// Command-line surface of `eucli-release`.
#[derive(Debug, Parser)]
#[command(
    name = "eucli-release",
    about = "Publish GitHub releases and maintain static JSON catalogs",
    version
)]
struct Cli {
    /// Path to the config file (defaults to the platform config directory).
    #[arg(long, global = true, value_name = "PATH")]
    config: Option<PathBuf>,

    /// Configured target name to operate on.
    #[arg(long, global = true, value_name = "NAME")]
    target: Option<String>,

    #[command(subcommand)]
    command: Commands,
}

/// All subcommands exposed by the binary.
#[derive(Debug, Subcommand)]
enum Commands {
    /// Manage publish targets stored in the config file.
    Target(TargetArgs),
    /// Build a store package from a raw artifact ZIP.
    Pack(PackArgs),
    /// Verify a store package offline against its source manifest.
    Verify(VerifyArgs),
    /// Publish a FastWindow app or a generic item.
    Publish(PublishArgs),
    /// Remove an entry from the remote catalog.
    Unpublish(UnpublishArgs),
    /// Check Tauri npm/Rust dependency parity.
    CheckDeps(CheckDepsArgs),
}

/// `target` subcommand family.
#[derive(Debug, Args)]
struct TargetArgs {
    #[command(subcommand)]
    command: TargetCommand,
}

/// Individual `target` actions.
#[derive(Debug, Subcommand)]
enum TargetCommand {
    /// List configured targets.
    List {
        /// Print the raw config document as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Show one configured target.
    Show {
        /// Target name; defaults to the configured default target.
        name: Option<String>,
        /// Print the target as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Add or replace a target.
    Add {
        name: String,
        #[arg(long)]
        owner: String,
        #[arg(long)]
        repo: String,
        #[arg(long, default_value = "main")]
        branch: String,
        #[arg(long = "catalog-file", default_value = "catalog.json")]
        catalog_file: String,
        #[arg(long = "format", value_enum, default_value = "fast-window-v2")]
        format: CatalogFormatArg,
        #[arg(long = "tag-template", default_value = "v{id}-{version}")]
        tag_template: String,
        /// Make this target the default one.
        #[arg(long = "default")]
        is_default: bool,
    },
    /// Remove a target.
    Remove { name: String },
    /// Select the default target.
    SetDefault { name: String },
}

/// `pack` options.
#[derive(Debug, Args)]
struct PackArgs {
    /// Application directory holding `.fast-window-dev-protocol/fw-app.json`.
    #[arg(long = "app-dir", value_name = "DIR")]
    app_dir: PathBuf,
    /// Raw artifact ZIP to package.
    #[arg(long, value_name = "RAW_ZIP")]
    input: PathBuf,
    /// Package form to produce.
    #[arg(long, value_enum, default_value = "archive")]
    form: PackageFormArg,
    /// Output directory (defaults to `<protocol_dir>/dist`).
    #[arg(long = "out-dir", value_name = "DIR")]
    out_dir: Option<PathBuf>,
    /// Print the package result as JSON.
    #[arg(long)]
    json: bool,
}

/// `verify` options.
#[derive(Debug, Args)]
#[command(group(ArgGroup::new("app_source").args(["app_dir", "app"]).required(true)))]
struct VerifyArgs {
    /// Application directory to verify.
    #[arg(long = "app-dir", value_name = "DIR", conflicts_with = "app")]
    app_dir: Option<PathBuf>,
    /// Registered app id, resolved through `eucli-run path <ID>`.
    #[arg(long, value_name = "ID")]
    app: Option<String>,
    /// Store package ZIP (defaults to the latest artifact in `dist/`).
    #[arg(long, value_name = "ZIP")]
    zip: Option<PathBuf>,
    /// Local catalog file whose entry must match the artifact.
    #[arg(long, value_name = "LOCAL_CATALOG")]
    catalog: Option<PathBuf>,
    /// Print the verification result as JSON.
    #[arg(long)]
    json: bool,
}

/// `publish` options covering both FastWindow and generic modes.
#[derive(Debug, Args)]
struct PublishArgs {
    /// FastWindow app directory.
    #[arg(long = "app-dir", value_name = "DIR", conflicts_with = "app")]
    app_dir: Option<PathBuf>,
    /// Registered FastWindow app id, resolved through `eucli-run path <ID>`.
    #[arg(long, value_name = "ID")]
    app: Option<String>,
    /// FastWindow store package ZIP (defaults to the latest artifact in `dist/`).
    #[arg(long, value_name = "ZIP")]
    zip: Option<PathBuf>,

    /// Generic item id.
    #[arg(long, value_name = "ID")]
    id: Option<String>,
    /// Generic item version (`x.y.z`).
    #[arg(long, value_name = "VER")]
    version: Option<String>,
    /// Generic artifact file to upload.
    #[arg(long, value_name = "FILE")]
    file: Option<PathBuf>,
    /// Generic item display name (defaults to the id).
    #[arg(long, value_name = "NAME")]
    name: Option<String>,
    /// Generic item description.
    #[arg(long, value_name = "DESC")]
    description: Option<String>,
    /// Generic asset platform label (defaults to `windows`).
    #[arg(long, value_name = "PLATFORM")]
    platform: Option<String>,

    /// Overwrite an existing release asset.
    #[arg(long)]
    force: bool,
    /// Validate everything but do not touch GitHub.
    #[arg(long = "dry-run")]
    dry_run: bool,
    /// Print the publish result as JSON.
    #[arg(long)]
    json: bool,
}

/// `unpublish` options.
#[derive(Debug, Args)]
#[command(group(ArgGroup::new("entry_source").args(["id", "app_dir", "app"]).required(true)))]
struct UnpublishArgs {
    /// Catalog entry id to remove.
    #[arg(long, value_name = "ID")]
    id: Option<String>,
    /// Application directory whose manifest id is removed.
    #[arg(long = "app-dir", value_name = "DIR")]
    app_dir: Option<PathBuf>,
    /// Registered app id, resolved through `eucli-run path <ID>`.
    #[arg(long, value_name = "ID")]
    app: Option<String>,
    /// Report what would be removed without writing the catalog.
    #[arg(long = "dry-run")]
    dry_run: bool,
    /// Print the unpublish result as JSON.
    #[arg(long)]
    json: bool,
}

/// `check-deps` options.
#[derive(Debug, Args)]
#[command(group(ArgGroup::new("deps_source").args(["app_dir", "registry"]).required(true)))]
struct CheckDepsArgs {
    /// Single application directory to inspect.
    #[arg(long = "app-dir", value_name = "DIR")]
    app_dir: Option<PathBuf>,
    /// App registry file (`eucli-run` v1 `registry.json` or legacy `app-registry.json`).
    #[arg(long, value_name = "PATH")]
    registry: Option<PathBuf>,
    /// Print the dependency report as JSON.
    #[arg(long)]
    json: bool,
}

/// `--format` values accepted by `target add`.
#[derive(Debug, Clone, Copy, ValueEnum)]
enum CatalogFormatArg {
    #[value(name = "fast-window-v2")]
    FastWindowV2,
    #[value(name = "generic-v1")]
    GenericV1,
}

impl From<CatalogFormatArg> for CatalogFormat {
    fn from(value: CatalogFormatArg) -> Self {
        match value {
            CatalogFormatArg::FastWindowV2 => CatalogFormat::FastWindowV2,
            CatalogFormatArg::GenericV1 => CatalogFormat::GenericV1,
        }
    }
}

/// `--form` values accepted by `pack`.
#[derive(Debug, Clone, Copy, ValueEnum)]
enum PackageFormArg {
    Archive,
    Exploded,
}

impl From<PackageFormArg> for PackageForm {
    fn from(value: PackageFormArg) -> Self {
        match value {
            PackageFormArg::Archive => PackageForm::Archive,
            PackageFormArg::Exploded => PackageForm::Exploded,
        }
    }
}

/// Publish mode derived from the (optionally mixed) flags.
enum PublishMode {
    FastWindow {
        app_dir: Option<PathBuf>,
        app: Option<String>,
        zip: Option<PathBuf>,
    },
    Generic(GenericPublishInput),
}

/// Parses arguments and runs the requested command, returning the exit code.
pub fn run_from_args<I, T>(args: I) -> i32
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let cli = match Cli::try_parse_from(args) {
        Ok(cli) => cli,
        Err(error) => {
            let code = error.exit_code();
            let _ = error.print();
            return code;
        }
    };
    match execute(cli) {
        Ok(code) => code,
        Err(error) => {
            let _ = writeln!(std::io::stderr().lock(), "error: {error}");
            1
        }
    }
}

fn execute(cli: Cli) -> Result<i32> {
    let Cli {
        config: config_flag,
        target: target_name,
        command,
    } = cli;

    match command {
        // Purely local commands never resolve a config path, so they keep
        // working on machines without a config directory.
        Commands::Pack(args) => {
            run_pack(args)?;
            Ok(0)
        }
        Commands::Verify(args) => {
            run_verify(args)?;
            Ok(0)
        }
        Commands::CheckDeps(args) => run_check_deps(args),
        Commands::Target(args) => {
            let config_path = config::resolve_config_path(config_flag.as_deref())?;
            run_target_command(&config_path, args.command)?;
            Ok(0)
        }
        Commands::Publish(args) => {
            let config_path = config::resolve_config_path(config_flag.as_deref())?;
            run_publish(&config_path, target_name.as_deref(), args)?;
            Ok(0)
        }
        Commands::Unpublish(args) => {
            let config_path = config::resolve_config_path(config_flag.as_deref())?;
            run_unpublish(&config_path, target_name.as_deref(), args)?;
            Ok(0)
        }
    }
}

fn run_target_command(config_path: &Path, command: TargetCommand) -> Result<()> {
    match command {
        TargetCommand::List { json } => list_targets(config_path, json),
        TargetCommand::Show { name, json } => show_target(config_path, name.as_deref(), json),
        TargetCommand::Add {
            name,
            owner,
            repo,
            branch,
            catalog_file,
            format,
            tag_template,
            is_default,
        } => add_target(
            config_path,
            &name,
            TargetConfig {
                owner,
                repo,
                branch,
                catalog_file,
                catalog_format: format.into(),
                tag_template,
            },
            is_default,
        ),
        TargetCommand::Remove { name } => {
            config::remove_target(config_path, &name)?;
            print_line(&format!("removed target `{}`", name.trim()))
        }
        TargetCommand::SetDefault { name } => {
            config::set_default_target(config_path, &name)?;
            print_line(&format!("default target is now `{}`", name.trim()))
        }
    }
}

fn list_targets(config_path: &Path, json: bool) -> Result<()> {
    let config = config::load_config(config_path)?;
    if json {
        return print_json(&config);
    }
    if config.targets.is_empty() {
        return print_line("no targets configured");
    }
    for (name, target) in &config.targets {
        let marker = if config.default_target.as_deref() == Some(name.as_str()) {
            " (default)"
        } else {
            ""
        };
        print_line(&format!(
            "{name}{marker}  {}/{}@{}  {}  {}",
            target.owner,
            target.repo,
            target.branch,
            target.catalog_file,
            catalog_format_label(target.catalog_format)
        ))?;
    }
    Ok(())
}

fn show_target(config_path: &Path, name: Option<&str>, json: bool) -> Result<()> {
    let config = config::load_config(config_path)?;
    let (resolved_name, target) = config::resolve_target(&config, name)?;
    if json {
        return print_json(&json!({ "name": resolved_name, "target": target }));
    }
    let is_default = config.default_target.as_deref() == Some(resolved_name);
    print_line(&format!("name: {resolved_name}"))?;
    print_line(&format!("owner: {}", target.owner))?;
    print_line(&format!("repo: {}", target.repo))?;
    print_line(&format!("branch: {}", target.branch))?;
    print_line(&format!("catalog_file: {}", target.catalog_file))?;
    print_line(&format!(
        "catalog_format: {}",
        catalog_format_label(target.catalog_format)
    ))?;
    print_line(&format!("tag_template: {}", target.tag_template))?;
    print_line(&format!("default: {}", yes_no(is_default)))
}

fn add_target(
    config_path: &Path,
    name: &str,
    target: TargetConfig,
    set_default: bool,
) -> Result<()> {
    config::add_target(config_path, name, target, set_default)?;
    let config = config::load_config(config_path)?;
    let is_default = config.default_target.as_deref() == Some(name.trim());
    print_line(&format!(
        "added target `{}`{}",
        name.trim(),
        if is_default { " (default)" } else { "" }
    ))
}

fn run_pack(args: PackArgs) -> Result<()> {
    let result = packager::pack_store_package(
        &args.app_dir,
        &args.input,
        args.form.into(),
        args.out_dir.as_deref(),
    )?;
    if args.json {
        return print_json(&result);
    }
    print_pack_result(&result)
}

fn print_pack_result(result: &PackResult) -> Result<()> {
    print_line(&format!("package: {}", result.path.display()))?;
    if let Some(sha256) = &result.sha256 {
        print_line(&format!("sha256: {sha256}"))?;
    }
    if let Some(size_bytes) = result.size_bytes {
        print_line(&format!("size: {size_bytes} bytes"))?;
    }
    Ok(())
}

fn run_verify(args: VerifyArgs) -> Result<()> {
    let app_dir = resolve_app_dir(args.app_dir.as_deref(), args.app.as_deref())?;
    let result =
        verify::verify_store_package(&app_dir, args.zip.as_deref(), args.catalog.as_deref())?;
    if args.json {
        return print_json(&result);
    }
    print_verify_result(&result)
}

fn print_verify_result(result: &VerifyResult) -> Result<()> {
    print_line(&format!("app: {} {}", result.app_id, result.version))?;
    print_line(&format!(
        "artifact: {} ({} bytes, sha256 {})",
        result.artifact.file_name, result.artifact.size_bytes, result.artifact.sha256
    ))?;
    for check in &result.checks {
        match &check.detail {
            Some(detail) => print_line(&format!("[ok] {} ({detail})", check.name))?,
            None => print_line(&format!("[ok] {}", check.name))?,
        }
    }
    if let Some(catalog) = &result.catalog {
        print_line(&format!(
            "catalog entry: {} {} sha256 {}",
            catalog.id, catalog.version, catalog.sha256
        ))?;
    }
    print_line("verification passed")
}

fn run_publish(config_path: &Path, target_name: Option<&str>, args: PublishArgs) -> Result<()> {
    let mode = args.mode()?;
    let force = args.force;
    let dry_run = args.dry_run;
    let json = args.json;
    let target = load_target(config_path, target_name)?;

    let result = match mode {
        PublishMode::FastWindow { app_dir, app, zip } => {
            let app_dir = resolve_app_dir(app_dir.as_deref(), app.as_deref())?;
            ops::publish_fast_window_app(
                &CliGhRunner,
                &target,
                &app_dir,
                zip.as_deref(),
                force,
                dry_run,
            )?
        }
        PublishMode::Generic(input) => ops::publish_generic_item(&CliGhRunner, &target, &input)?,
    };

    if json {
        return print_json(&result);
    }
    print_publish_result(&result)
}

fn print_publish_result(result: &PublishResult) -> Result<()> {
    if result.dry_run {
        print_line(&format!(
            "dry run: {} {} would be published as tag {}",
            result.id, result.version, result.tag
        ))?;
    } else {
        print_line(&format!("published {} {}", result.id, result.version))?;
        print_line(&format!("release: {}", result.release_url))?;
        print_line(&format!("asset: {}", result.asset_url))?;
    }
    print_line(&format!(
        "artifact: {} ({} bytes, sha256 {})",
        result.file_name, result.size_bytes, result.sha256
    ))?;
    print_line(&format!("catalog: {}", result.catalog_url))?;
    if let Some(commit_url) = &result.catalog_commit_url {
        print_line(&format!("commit: {commit_url}"))?;
    }
    Ok(())
}

fn run_unpublish(config_path: &Path, target_name: Option<&str>, args: UnpublishArgs) -> Result<()> {
    let id = match (&args.id, &args.app_dir, &args.app) {
        (Some(id), _, _) => id.clone(),
        (None, app_dir, app) => manifest_id(resolve_app_dir(app_dir.as_deref(), app.as_deref())?)?,
    };
    let target = load_target(config_path, target_name)?;
    let result = ops::unpublish_entry(&CliGhRunner, &target, &id, args.dry_run)?;
    if args.json {
        return print_json(&result);
    }
    print_unpublish_result(&result)
}

fn print_unpublish_result(result: &UnpublishResult) -> Result<()> {
    let action = if result.dry_run {
        "would remove"
    } else {
        "removed"
    };
    print_line(&format!(
        "{action} {} ({} {}) from catalog",
        result.removed.id, result.removed.name, result.removed.version
    ))?;
    print_line(&format!("catalog: {}", result.catalog_url))?;
    if let Some(commit_url) = &result.catalog_commit_url {
        print_line(&format!("commit: {commit_url}"))?;
    }
    Ok(())
}

fn run_check_deps(args: CheckDepsArgs) -> Result<i32> {
    let reports = collect_dep_reports(&args)?;
    if args.json {
        print_json(&reports)?;
    } else {
        print_dep_reports(&reports)?;
    }

    let failing = reports
        .iter()
        .filter(|report| {
            matches!(
                report.status,
                AppDepStatus::Failing | AppDepStatus::Unavailable
            )
        })
        .count();
    if failing == 0 {
        return Ok(0);
    }
    let _ = writeln!(
        std::io::stderr().lock(),
        "error: dependency check failed for {failing} app(s)"
    );
    Ok(1)
}

fn collect_dep_reports(args: &CheckDepsArgs) -> Result<Vec<AppDepReport>> {
    match (&args.app_dir, &args.registry) {
        (Some(app_dir), None) => Ok(vec![deps::inspect_app_deps(
            &app_directory_name(app_dir),
            app_dir,
        )]),
        (None, Some(registry_path)) => Ok(read_registry_apps(registry_path)?
            .into_iter()
            .map(|(name, app_dir)| deps::inspect_app_deps(&name, &app_dir))
            .collect()),
        _ => Err(EucliReleaseError::Validation(
            "pass exactly one of --app-dir or --registry".to_string(),
        )),
    }
}

fn print_dep_reports(reports: &[AppDepReport]) -> Result<()> {
    if reports.is_empty() {
        return print_line("registry contains no apps");
    }
    for report in reports {
        print_line(&format!(
            "[{:<11}] {}  {}",
            app_dep_status_label(&report.status),
            report.app_name,
            describe_app_report(report)
        ))?;
    }
    Ok(())
}

fn describe_app_report(report: &AppDepReport) -> String {
    if !report.detail.is_empty() {
        return report.detail.clone();
    }
    if report.entries.is_empty() {
        return String::new();
    }
    report
        .entries
        .iter()
        .map(describe_dep_entry)
        .collect::<Vec<_>>()
        .join("; ")
}

fn describe_dep_entry(entry: &DepEntry) -> String {
    let suggestion = entry.suggested_range.as_deref().unwrap_or("-");
    match entry.status {
        DepEntryStatus::Drift => format!(
            "{} installed {} vs crate {} {} (suggest {suggestion})",
            entry.package_name, entry.installed_version, entry.crate_name, entry.crate_version
        ),
        DepEntryStatus::Loose => format!(
            "{} range {} can cross minors (suggest {suggestion})",
            entry.package_name, entry.declared_range
        ),
        DepEntryStatus::Unbound => {
            format!("{} has no crate {}", entry.package_name, entry.crate_name)
        }
        DepEntryStatus::Ok => format!(
            "{} {} vs crate {} {}",
            entry.package_name,
            if entry.installed_version.is_empty() {
                "not installed"
            } else {
                &entry.installed_version
            },
            entry.crate_name,
            entry.crate_version
        ),
    }
}

/// Reads app entries from either the `eucli-run` v1 `registry.json`
/// (`{ "version": 1, "repos": { id: { "path": ... } } }`) or the legacy
/// `app-registry.json` (`{ "apps": { id: path } }`).
fn read_registry_apps(registry_path: &Path) -> Result<Vec<(String, PathBuf)>> {
    let text = fs::read_to_string(registry_path).map_err(|source| EucliReleaseError::Io {
        context: format!("read registry {}", registry_path.display()),
        source,
    })?;
    let registry: Value = serde_json::from_str(&text).map_err(|error| {
        EucliReleaseError::Validation(format!(
            "registry {} is not valid JSON: {error}",
            registry_path.display()
        ))
    })?;

    let mut apps = Vec::new();
    if let Some(repos) = registry.get("repos").and_then(Value::as_object) {
        for (name, entry) in repos {
            let path = entry.get("path").and_then(Value::as_str).ok_or_else(|| {
                invalid_registry_entry(registry_path, name, "a string `path` field")
            })?;
            apps.push((name.clone(), registry_app_path(registry_path, name, path)?));
        }
    } else if let Some(entries) = registry.get("apps").and_then(Value::as_object) {
        for (name, entry) in entries {
            let path = entry.as_str().ok_or_else(|| {
                invalid_registry_entry(registry_path, name, "a string app directory")
            })?;
            apps.push((name.clone(), registry_app_path(registry_path, name, path)?));
        }
    } else {
        return Err(EucliReleaseError::Validation(format!(
            "registry {} must contain a `repos` (eucli-run v1) or `apps` (legacy) object",
            registry_path.display()
        )));
    }

    apps.sort_by(|left, right| left.0.cmp(&right.0));
    Ok(apps)
}

fn registry_app_path(registry_path: &Path, name: &str, path: &str) -> Result<PathBuf> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err(invalid_registry_entry(
            registry_path,
            name,
            "a non-empty app directory",
        ));
    }
    Ok(PathBuf::from(trimmed))
}

fn invalid_registry_entry(registry_path: &Path, name: &str, expected: &str) -> EucliReleaseError {
    EucliReleaseError::Validation(format!(
        "registry {} entry `{name}` must provide {expected}",
        registry_path.display()
    ))
}

/// Resolves an application directory from `--app-dir` or `--app` (via
/// `eucli-run path <ID>`). Clap enforces that at most one flag is present.
fn resolve_app_dir(app_dir: Option<&Path>, app: Option<&str>) -> Result<PathBuf> {
    match (app_dir, app) {
        (Some(app_dir), _) => Ok(app_dir.to_path_buf()),
        (None, Some(app)) => ops::resolve_app_dir_via_eucli_run(app),
        (None, None) => Err(EucliReleaseError::Validation(
            "pass either --app-dir or --app".to_string(),
        )),
    }
}

fn manifest_id(app_dir: PathBuf) -> Result<String> {
    let protocol_dir = manifest::locate_protocol_dir(&app_dir)?;
    Ok(manifest::load_manifest_facts(&protocol_dir)?.id)
}

fn load_target(config_path: &Path, target_name: Option<&str>) -> Result<TargetConfig> {
    let config = config::load_config(config_path)?;
    let (_, target) = config::resolve_target(&config, target_name)?;
    Ok(target.clone())
}

fn app_directory_name(app_dir: &Path) -> String {
    app_dir
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| app_dir.display().to_string())
}

fn catalog_format_label(format: CatalogFormat) -> &'static str {
    match format {
        CatalogFormat::FastWindowV2 => "fast-window-v2",
        CatalogFormat::GenericV1 => "generic-v1",
    }
}

fn app_dep_status_label(status: &AppDepStatus) -> &'static str {
    match status {
        AppDepStatus::Ok => "ok",
        AppDepStatus::Loose => "loose",
        AppDepStatus::Failing => "failing",
        AppDepStatus::Skipped => "skipped",
        AppDepStatus::Unavailable => "unavailable",
    }
}

fn yes_no(value: bool) -> &'static str {
    if value {
        "yes"
    } else {
        "no"
    }
}

fn print_json<T: Serialize>(value: &T) -> Result<()> {
    let text = serde_json::to_string_pretty(value).map_err(|error| {
        EucliReleaseError::Validation(format!("cannot serialize JSON output: {error}"))
    })?;
    print_line(&text)
}

fn print_line(text: &str) -> Result<()> {
    let mut stdout = std::io::stdout().lock();
    writeln!(stdout, "{text}").map_err(|source| EucliReleaseError::Io {
        context: "write to stdout".to_string(),
        source,
    })
}

impl PublishArgs {
    /// Validates the FastWindow / generic flag combination.
    fn mode(&self) -> Result<PublishMode> {
        let generic_flags = [
            ("--id", self.id.is_some()),
            ("--version", self.version.is_some()),
            ("--file", self.file.is_some()),
            ("--name", self.name.is_some()),
            ("--description", self.description.is_some()),
            ("--platform", self.platform.is_some()),
        ];
        let uses_generic = generic_flags.iter().any(|(_, present)| *present);
        let uses_fast_window = self.app_dir.is_some() || self.app.is_some() || self.zip.is_some();

        if uses_generic && uses_fast_window {
            return Err(EucliReleaseError::Validation(
                "FastWindow flags (--app-dir/--app/--zip) cannot be mixed with generic flags (--id/--version/--file/--name/--description/--platform)"
                    .to_string(),
            ));
        }

        if uses_generic {
            return Ok(PublishMode::Generic(GenericPublishInput {
                id: require_generic_flag("--id", self.id.as_deref())?,
                version: require_generic_flag("--version", self.version.as_deref())?,
                file: self
                    .file
                    .clone()
                    .ok_or_else(|| generic_flag_error("--file"))?,
                name: self.name.clone(),
                description: self.description.clone(),
                platform: self.platform.clone(),
                force: self.force,
                dry_run: self.dry_run,
            }));
        }

        if self.app_dir.is_none() && self.app.is_none() {
            return Err(EucliReleaseError::Validation(
                "pass either --app-dir/--app (FastWindow) or --id/--version/--file (generic)"
                    .to_string(),
            ));
        }

        Ok(PublishMode::FastWindow {
            app_dir: self.app_dir.clone(),
            app: self.app.clone(),
            zip: self.zip.clone(),
        })
    }
}

fn require_generic_flag(flag: &str, value: Option<&str>) -> Result<String> {
    value
        .map(|value| value.to_string())
        .ok_or_else(|| generic_flag_error(flag))
}

fn generic_flag_error(flag: &str) -> EucliReleaseError {
    EucliReleaseError::Validation(format!("generic publish requires {flag}"))
}

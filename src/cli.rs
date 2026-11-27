//! `clap` CLI definitions and handlers.
//!
//! Every subcommand is a thin adapter: it validates flag combinations, resolves
//! the portable config, then delegates to [`crate::ops`] or [`crate::config`].
//! Failures always exit non-zero.

use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use clap::{ArgGroup, Args, Parser, Subcommand, ValueEnum};
use serde::Serialize;
use serde_json::Value;

use crate::common;
use crate::config::{self, IndexMode, ReleaseConfig, TargetConfig};
use crate::error::{EucliReleaseError, Result};
use crate::gh::CliGhRunner;
use crate::ops::{self, PublishInput, PublishResult, UnpublishResult};

/// Command-line surface of `eucli-release`.
#[derive(Debug, Parser)]
#[command(
    name = "eucli-release",
    about = "Transactional GitHub Release publishing and static JSON index maintenance",
    version
)]
struct Cli {
    /// Path to the config file (defaults to `config.toml` next to the executable).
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
    /// Publish a release and update the configured index.
    Publish(PublishArgs),
    /// Remove one item from the configured index.
    Unpublish(UnpublishArgs),
    /// Inspect the remote index.
    Index(IndexArgs),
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
    Add(Box<AddTargetArgs>),
    /// Remove a target.
    Remove { name: String },
    /// Select the default target.
    SetDefault { name: String },
}

/// `target add` options.
#[derive(Debug, Args)]
struct AddTargetArgs {
    /// Target name (`[A-Za-z0-9_-]+`).
    name: String,
    /// Release repository (`owner/repo`) that receives Releases and assets.
    #[arg(long = "release-repo", value_name = "OWNER/REPO")]
    release_repo: String,
    /// Index repository (`owner/repo`); defaults to the release repository.
    #[arg(long = "index-repo", value_name = "OWNER/REPO")]
    index_repo: Option<String>,
    /// Index branch.
    #[arg(long = "index-branch", default_value = "main")]
    index_branch: String,
    /// Index update strategy.
    #[arg(long = "index-mode", value_enum, default_value = "none")]
    index_mode: IndexModeArg,
    /// Aggregate index file path (required for `aggregate-array`).
    #[arg(long = "index-file", value_name = "PATH")]
    index_file: Option<String>,
    /// Per-item index file template (required for `per-item-file`).
    #[arg(long = "index-file-template", value_name = "TPL")]
    index_file_template: Option<String>,
    /// Array field of the aggregate document.
    #[arg(long = "array-field", default_value = "items")]
    array_field: String,
    /// Id field of every index entry.
    #[arg(long = "id-field", default_value = "id")]
    id_field: String,
    /// Version field enforcing strict ascending SemVer (`none` disables it).
    #[arg(long = "version-field", default_value = "version")]
    version_field: String,
    /// Field used to sort the aggregate array ascending.
    #[arg(long = "sort-by", value_name = "FIELD")]
    sort_by: Option<String>,
    /// Field refreshed with the current timestamp on every write.
    #[arg(long = "timestamp-field", value_name = "FIELD")]
    timestamp_field: Option<String>,
    /// Refuse to auto-create a missing aggregate index file.
    #[arg(long = "require-existing-index")]
    require_existing_index: bool,
    /// Release tag template (`{id}` / `{version}` placeholders).
    #[arg(long = "tag-template", default_value = "v{id}-{version}")]
    tag_template: String,
    /// Make this target the default one.
    #[arg(long = "default")]
    is_default: bool,
}

/// `publish` options.
#[derive(Debug, Args)]
#[command(group(
    ArgGroup::new("entry_source")
        .args(["entry", "entry_json"])
        .multiple(false)
))]
struct PublishArgs {
    /// Item id (`[A-Za-z0-9_-]+`).
    #[arg(long, value_name = "ID")]
    id: String,
    /// Strict `x.y.z` version.
    #[arg(long, value_name = "X.Y.Z")]
    version: String,
    /// Artifact file uploaded as a release asset (repeatable).
    #[arg(long = "asset", value_name = "FILE", required = true)]
    assets: Vec<PathBuf>,
    /// JSON entry template file with `{{...}}` placeholders.
    #[arg(long, value_name = "FILE")]
    entry: Option<PathBuf>,
    /// Inline JSON entry template with `{{...}}` placeholders.
    #[arg(long = "entry-json", value_name = "JSON")]
    entry_json: Option<String>,
    /// Release display name (defaults to the tag).
    #[arg(long, value_name = "NAME")]
    name: Option<String>,
    /// Release description.
    #[arg(long, value_name = "DESC")]
    description: Option<String>,
    /// Ad-hoc release repository (`owner/repo`) overriding the target.
    #[arg(long = "release-repo", value_name = "OWNER/REPO")]
    release_repo: Option<String>,
    /// Ad-hoc index repository (`owner/repo`) overriding the target.
    #[arg(long = "index-repo", value_name = "OWNER/REPO")]
    index_repo: Option<String>,
    /// Index branch overriding the target.
    #[arg(long = "index-branch", value_name = "BRANCH")]
    index_branch: Option<String>,
    /// Explicit release tag overriding the tag template.
    #[arg(long, value_name = "TAG")]
    tag: Option<String>,
    /// Skip the index update even when the target configures one.
    #[arg(long = "no-index")]
    no_index: bool,
    /// Overwrite release assets that already exist for the tag.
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
struct UnpublishArgs {
    /// Index entry id to remove.
    #[arg(long, value_name = "ID")]
    id: String,
    /// Ad-hoc index repository (`owner/repo`) overriding the target.
    #[arg(long = "index-repo", value_name = "OWNER/REPO")]
    index_repo: Option<String>,
    /// Index branch overriding the target.
    #[arg(long = "index-branch", value_name = "BRANCH")]
    index_branch: Option<String>,
    /// Report what would be removed without writing the index.
    #[arg(long = "dry-run")]
    dry_run: bool,
    /// Print the unpublish result as JSON.
    #[arg(long)]
    json: bool,
}

/// `index` subcommand family.
#[derive(Debug, Args)]
struct IndexArgs {
    #[command(subcommand)]
    command: IndexCommand,
}

/// Individual `index` actions.
#[derive(Debug, Subcommand)]
enum IndexCommand {
    /// Read-only inspection of the remote index.
    Show {
        /// Single item id (required for `per-item-file` targets).
        #[arg(long, value_name = "ID")]
        id: Option<String>,
        /// Print the raw JSON document.
        #[arg(long)]
        json: bool,
    },
}

/// `--index-mode` values accepted by `target add`.
#[derive(Debug, Clone, Copy, ValueEnum)]
enum IndexModeArg {
    #[value(name = "aggregate-array")]
    AggregateArray,
    #[value(name = "per-item-file")]
    PerItemFile,
    #[value(name = "none")]
    None,
}

impl From<IndexModeArg> for IndexMode {
    fn from(value: IndexModeArg) -> Self {
        match value {
            IndexModeArg::AggregateArray => IndexMode::AggregateArray,
            IndexModeArg::PerItemFile => IndexMode::PerItemFile,
            IndexModeArg::None => IndexMode::None,
        }
    }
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
        Ok(()) => 0,
        Err(error) => {
            let _ = writeln!(std::io::stderr().lock(), "error: {error}");
            1
        }
    }
}

fn execute(cli: Cli) -> Result<()> {
    let Cli {
        config: config_flag,
        target: target_name,
        command,
    } = cli;
    let config_path = config::resolve_config_path(config_flag.as_deref())?;

    match command {
        Commands::Target(args) => run_target_command(&config_path, args.command),
        Commands::Publish(args) => run_publish(&config_path, target_name.as_deref(), args),
        Commands::Unpublish(args) => run_unpublish(&config_path, target_name.as_deref(), args),
        Commands::Index(args) => run_index(&config_path, target_name.as_deref(), args.command),
    }
}

fn run_target_command(config_path: &Path, command: TargetCommand) -> Result<()> {
    match command {
        TargetCommand::List { json } => list_targets(config_path, json),
        TargetCommand::Show { name, json } => show_target(config_path, name.as_deref(), json),
        TargetCommand::Add(args) => add_target(config_path, *args),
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
            "{name}{marker}  release={}/{}  index={}/{}@{}  mode={}{}",
            target.release_owner,
            target.release_repo,
            target.effective_index_owner(),
            target.effective_index_repo(),
            target.index_branch,
            index_mode_label(target.index_mode),
            index_location_suffix(target),
        ))?;
    }
    Ok(())
}

fn show_target(config_path: &Path, name: Option<&str>, json: bool) -> Result<()> {
    let config = config::load_config(config_path)?;
    let (resolved_name, target) = config::resolve_target(&config, name)?;
    if json {
        return print_json(&TargetView {
            name: resolved_name.to_string(),
            is_default: config.default_target.as_deref() == Some(resolved_name),
            target,
        });
    }
    let is_default = config.default_target.as_deref() == Some(resolved_name);
    print_line(&format!("name: {resolved_name}"))?;
    print_line(&format!(
        "release_repo: {}/{}",
        target.release_owner, target.release_repo
    ))?;
    print_line(&format!(
        "index_repo: {}/{}",
        target.effective_index_owner(),
        target.effective_index_repo()
    ))?;
    print_line(&format!("index_branch: {}", target.index_branch))?;
    print_line(&format!(
        "index_mode: {}",
        index_mode_label(target.index_mode)
    ))?;
    if let Some(index_file) = target.index_file.as_deref() {
        print_line(&format!("index_file: {index_file}"))?;
    }
    if let Some(template) = target.index_file_template.as_deref() {
        print_line(&format!("index_file_template: {template}"))?;
    }
    if target.index_mode == IndexMode::AggregateArray {
        print_line(&format!("array_field: {}", target.array_field))?;
        print_line(&format!(
            "sort_by: {}",
            target.sort_by.as_deref().unwrap_or("(id_field)")
        ))?;
        print_line(&format!(
            "timestamp_field: {}",
            target.timestamp_field.as_deref().unwrap_or("(none)")
        ))?;
        print_line(&format!(
            "require_existing_index: {}",
            yes_no(target.require_existing_index)
        ))?;
    }
    if target.index_mode != IndexMode::None {
        print_line(&format!("id_field: {}", target.id_field))?;
    }
    print_line(&format!(
        "version_field: {}",
        target.version_field.as_deref().unwrap_or("(disabled)")
    ))?;
    print_line(&format!("tag_template: {}", target.tag_template))?;
    print_line(&format!("default: {}", yes_no(is_default)))
}

fn add_target(config_path: &Path, args: AddTargetArgs) -> Result<()> {
    let (release_owner, release_repo) = common::parse_owner_repo(&args.release_repo)?;
    let (index_owner, index_repo) = match args.index_repo.as_deref() {
        Some(spec) => {
            let (owner, repo) = common::parse_owner_repo(spec)?;
            (Some(owner), Some(repo))
        }
        None => (None, None),
    };
    let target = TargetConfig {
        release_owner,
        release_repo,
        tag_template: args.tag_template,
        index_owner,
        index_repo,
        index_branch: args.index_branch,
        index_mode: args.index_mode.into(),
        index_file: args.index_file,
        array_field: args.array_field,
        id_field: args.id_field,
        version_field: version_field_setting(&args.version_field),
        sort_by: args.sort_by,
        timestamp_field: args.timestamp_field,
        require_existing_index: args.require_existing_index,
        index_file_template: args.index_file_template,
    };
    config::add_target(config_path, &args.name, target, args.is_default)?;

    let config = config::load_config(config_path)?;
    let is_default = config.default_target.as_deref() == Some(args.name.trim());
    print_line(&format!(
        "added target `{}`{}",
        args.name.trim(),
        if is_default { " (default)" } else { "" }
    ))
}

fn run_publish(config_path: &Path, target_name: Option<&str>, args: PublishArgs) -> Result<()> {
    let config = config::load_config(config_path)?;
    let overrides = TargetOverrides {
        release_repo: args.release_repo.clone(),
        index_repo: args.index_repo.clone(),
        index_branch: args.index_branch.clone(),
        no_index: args.no_index,
    };
    let target = overrides.resolve(&config, target_name)?;

    let input = PublishInput {
        id: args.id,
        version: args.version,
        assets: args.assets,
        entry: load_entry_template(args.entry.as_deref(), args.entry_json.as_deref())?,
        name: args.name,
        description: args.description,
        tag_override: args.tag,
        no_index: args.no_index,
        force: args.force,
        dry_run: args.dry_run,
    };
    let result = ops::publish(&CliGhRunner, &target, &input)?;
    if args.json {
        return print_json(&result);
    }
    print_publish_result(&result)
}

fn run_unpublish(config_path: &Path, target_name: Option<&str>, args: UnpublishArgs) -> Result<()> {
    let config = config::load_config(config_path)?;
    let overrides = TargetOverrides {
        index_repo: args.index_repo.clone(),
        index_branch: args.index_branch.clone(),
        ..TargetOverrides::default()
    };
    let target = overrides.resolve(&config, target_name)?;

    let result = ops::unpublish(&CliGhRunner, &target, &args.id, args.dry_run)?;
    if args.json {
        return print_json(&result);
    }
    print_unpublish_result(&result)
}

fn run_index(config_path: &Path, target_name: Option<&str>, command: IndexCommand) -> Result<()> {
    let IndexCommand::Show { id, json } = command;
    let config = config::load_config(config_path)?;
    let (_, target) = config::resolve_target(&config, target_name)?;
    let document = ops::inspect_index(&CliGhRunner, target, id.as_deref())?;
    if json {
        return print_json(&document);
    }
    print_index_summary(&document, target, id.as_deref())
}

/// Prints a compact human-readable summary of an index document.
///
/// Single-item documents (per-item-file, or an aggregate item selected with
/// `--id`) are printed as raw JSON; a whole aggregate document is summarized as
/// one line per entry.
fn print_index_summary(document: &Value, target: &TargetConfig, id: Option<&str>) -> Result<()> {
    if id.is_some() || target.index_mode != IndexMode::AggregateArray {
        return print_json(document);
    }
    let items = document
        .get(&target.array_field)
        .and_then(Value::as_array)
        .ok_or_else(|| {
            EucliReleaseError::Index(format!(
                "remote index field `{}` must be a JSON array",
                target.array_field
            ))
        })?;
    print_line(&format!(
        "index: {}/{}@{}  ({} entries)",
        target.effective_index_owner(),
        target.effective_index_repo(),
        target.index_branch,
        items.len()
    ))?;
    for item in items {
        let item_id = item
            .get(&target.id_field)
            .and_then(Value::as_str)
            .unwrap_or("(no id)");
        match target
            .version_field
            .as_deref()
            .and_then(|field| item.get(field))
            .and_then(Value::as_str)
        {
            Some(version) => print_line(&format!("  {item_id} {version}"))?,
            None => print_line(&format!("  {item_id}"))?,
        }
    }
    Ok(())
}

fn print_publish_result(result: &PublishResult) -> Result<()> {
    if result.dry_run {
        print_line(&format!(
            "dry run: {} {} would be published as tag {}",
            result.id, result.version, result.tag
        ))?;
    } else {
        print_line(&format!("published {} {}", result.id, result.version))?;
        if let Some(release_url) = &result.release_url {
            print_line(&format!("release: {release_url}"))?;
        }
    }
    print_line(&format!("release_repo: {}", result.release_repo))?;
    for asset in &result.assets {
        print_line(&format!(
            "asset: {} ({} bytes, sha256 {})",
            asset.download_url, asset.size_bytes, asset.sha256
        ))?;
    }
    if let (Some(index_repo), Some(index_path)) = (&result.index_repo, &result.index_path) {
        print_line(&format!("index: {index_repo}@{index_path}"))?;
    } else {
        print_line("index: (none)")?;
    }
    if let Some(index_url) = &result.index_url {
        print_line(&format!("index_url: {index_url}"))?;
    }
    if let Some(commit_url) = &result.index_commit_url {
        print_line(&format!("commit: {commit_url}"))?;
    }
    Ok(())
}

fn print_unpublish_result(result: &UnpublishResult) -> Result<()> {
    let action = if result.dry_run {
        "would remove"
    } else {
        "removed"
    };
    match &result.version {
        Some(version) => print_line(&format!("{action} {} {version}", result.id))?,
        None => print_line(&format!("{action} {}", result.id))?,
    }
    print_line(&format!(
        "index: {}@{}",
        result.index_repo, result.index_path
    ))?;
    print_line(&format!("index_url: {}", result.index_url))?;
    if let Some(commit_url) = &result.index_commit_url {
        print_line(&format!("commit: {commit_url}"))?;
    }
    Ok(())
}

/// Repository/branch flags that override a resolved target.
#[derive(Debug, Default)]
struct TargetOverrides {
    release_repo: Option<String>,
    index_repo: Option<String>,
    index_branch: Option<String>,
    no_index: bool,
}

impl TargetOverrides {
    /// Resolves the effective target: a configured target plus overrides, or an
    /// ephemeral release-only target built from `--release-repo`.
    ///
    /// An explicitly requested `--target` must exist. Only when no target can
    /// be selected from the config (no `--target`, no usable default) does an
    /// ad-hoc `--release-repo` fall back to an ephemeral release-only target.
    fn resolve(&self, config: &ReleaseConfig, target_name: Option<&str>) -> Result<TargetConfig> {
        match config::resolve_target(config, target_name) {
            Ok((_, target)) => {
                let mut target = target.clone();
                self.apply(&mut target)?;
                Ok(target)
            }
            Err(EucliReleaseError::TargetNotFound(_))
                if target_name.is_none() && self.release_repo.is_some() =>
            {
                self.ad_hoc_target()
            }
            Err(error) => Err(error),
        }
    }

    /// Builds an ephemeral, release-only target from ad-hoc `--release-repo`.
    ///
    /// Without a configured target there is nothing to infer an index mode
    /// from, so a lone `--index-repo` is rejected instead of silently ignored;
    /// `--no-index` makes the intent explicit and is always accepted.
    fn ad_hoc_target(&self) -> Result<TargetConfig> {
        let spec = self.release_repo.as_deref().ok_or_else(|| {
            EucliReleaseError::TargetNotFound(
                "no target selected; pass --target, configure default_target, or use --release-repo owner/repo"
                    .to_string(),
            )
        })?;
        let (release_owner, release_repo) = common::parse_owner_repo(spec)?;
        if self.index_repo.is_some() && !self.no_index {
            return Err(EucliReleaseError::Validation(
                "ad-hoc releases cannot update an index without a configured target; pass --no-index or configure a target"
                    .to_string(),
            ));
        }
        let mut target = TargetConfig {
            release_owner,
            release_repo,
            ..TargetConfig::default()
        };
        self.apply(&mut target)?;
        target.index_mode = IndexMode::None;
        Ok(target)
    }

    /// Applies the repository/branch overrides to a resolved target.
    fn apply(&self, target: &mut TargetConfig) -> Result<()> {
        if let Some(spec) = self.release_repo.as_deref() {
            let (owner, repo) = common::parse_owner_repo(spec)?;
            target.release_owner = owner;
            target.release_repo = repo;
        }
        if let Some(spec) = self.index_repo.as_deref() {
            let (owner, repo) = common::parse_owner_repo(spec)?;
            target.index_owner = Some(owner);
            target.index_repo = Some(repo);
        }
        if let Some(branch) = self.index_branch.as_deref() {
            target.index_branch = require_branch(branch)?.to_string();
        }
        Ok(())
    }
}

fn require_branch(raw: &str) -> Result<&str> {
    let branch = raw.trim();
    if branch.is_empty() {
        return Err(EucliReleaseError::Validation(
            "index branch must not be empty".to_string(),
        ));
    }
    Ok(branch)
}

/// Loads the entry template from `--entry` or `--entry-json`.
fn load_entry_template(entry: Option<&Path>, entry_json: Option<&str>) -> Result<Option<Value>> {
    match (entry, entry_json) {
        (Some(_), Some(_)) => Err(EucliReleaseError::Validation(
            "--entry and --entry-json cannot be used together".to_string(),
        )),
        (Some(path), None) => {
            let text = fs::read_to_string(path).map_err(|source| EucliReleaseError::Io {
                context: format!("read entry template {}", path.display()),
                source,
            })?;
            let value = parse_entry_json(&text, &format!("entry template {}", path.display()))?;
            Ok(Some(value))
        }
        (None, Some(text)) => Ok(Some(parse_entry_json(text, "--entry-json")?)),
        (None, None) => Ok(None),
    }
}

fn parse_entry_json(text: &str, origin: &str) -> Result<Value> {
    serde_json::from_str(text).map_err(|error| {
        EucliReleaseError::Validation(format!("{origin} is not valid JSON: {error}"))
    })
}

/// Renders the `version_field` flag, where `none` disables the policy.
fn version_field_setting(raw: &str) -> Option<String> {
    let value = raw.trim();
    if value.eq_ignore_ascii_case("none") {
        None
    } else {
        Some(value.to_string())
    }
}

fn index_mode_label(mode: IndexMode) -> &'static str {
    match mode {
        IndexMode::AggregateArray => "aggregate-array",
        IndexMode::PerItemFile => "per-item-file",
        IndexMode::None => "none",
    }
}

fn index_location_suffix(target: &TargetConfig) -> String {
    match target.index_mode {
        IndexMode::AggregateArray => target
            .index_file
            .as_deref()
            .map(|file| format!(" {file}"))
            .unwrap_or_default(),
        IndexMode::PerItemFile => target
            .index_file_template
            .as_deref()
            .map(|template| format!(" {template}"))
            .unwrap_or_default(),
        IndexMode::None => String::new(),
    }
}

fn yes_no(value: bool) -> &'static str {
    if value {
        "yes"
    } else {
        "no"
    }
}

/// JSON shape of `target show`.
#[derive(Debug, Serialize)]
struct TargetView<'a> {
    name: String,
    #[serde(rename = "default")]
    is_default: bool,
    target: &'a TargetConfig,
}

fn print_json<T: Serialize>(value: &T) -> Result<()> {
    let text = serde_json::to_string_pretty(value).map_err(|error| {
        EucliReleaseError::Validation(format!("serialize JSON output: {error}"))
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::tempdir;

    fn empty_config() -> ReleaseConfig {
        ReleaseConfig::default()
    }

    fn store_config() -> ReleaseConfig {
        let mut config = ReleaseConfig::default();
        config.targets.insert(
            "store".to_string(),
            TargetConfig {
                release_owner: "acme".to_string(),
                release_repo: "store".to_string(),
                ..TargetConfig::default()
            },
        );
        config.default_target = Some("store".to_string());
        config
    }

    #[test]
    fn ad_hoc_target_defaults_to_release_only() {
        let overrides = TargetOverrides {
            release_repo: Some("acme/tools".to_string()),
            no_index: true,
            ..TargetOverrides::default()
        };
        let target = overrides.resolve(&empty_config(), None).unwrap();
        assert_eq!(target.release_owner, "acme");
        assert_eq!(target.release_repo, "tools");
        assert_eq!(target.index_mode, IndexMode::None);
    }

    #[test]
    fn ad_hoc_target_defaults_to_release_only_without_no_index() {
        let overrides = TargetOverrides {
            release_repo: Some("acme/tools".to_string()),
            ..TargetOverrides::default()
        };
        let target = overrides.resolve(&empty_config(), None).unwrap();
        assert_eq!(target.index_mode, IndexMode::None);
    }

    #[test]
    fn ad_hoc_target_rejects_index_repo_without_target() {
        let overrides = TargetOverrides {
            release_repo: Some("acme/tools".to_string()),
            index_repo: Some("acme/index".to_string()),
            ..TargetOverrides::default()
        };
        let error = overrides.resolve(&empty_config(), None).unwrap_err();
        assert!(matches!(error, EucliReleaseError::Validation(_)));
        assert!(error.to_string().contains("--no-index"), "{error}");
    }

    #[test]
    fn ad_hoc_target_accepts_no_index_with_index_repo() {
        let overrides = TargetOverrides {
            release_repo: Some("acme/tools".to_string()),
            index_repo: Some("acme/index".to_string()),
            no_index: true,
            ..TargetOverrides::default()
        };
        let target = overrides.resolve(&empty_config(), None).unwrap();
        assert_eq!(target.index_mode, IndexMode::None);
    }

    #[test]
    fn configured_target_keeps_its_index_mode_when_no_index_is_set() {
        // `--no-index` is applied by `ops::publish`, so target resolution must
        // leave the configured mode untouched for dry-run reporting.
        let mut config = store_config();
        let store = config.targets.get_mut("store").unwrap();
        store.index_mode = IndexMode::AggregateArray;
        store.index_file = Some("catalog.json".to_string());

        let overrides = TargetOverrides {
            no_index: true,
            ..TargetOverrides::default()
        };
        let target = overrides.resolve(&config, None).unwrap();
        assert_eq!(target.index_mode, IndexMode::AggregateArray);
    }

    #[test]
    fn target_overrides_require_release_repo_when_nothing_is_configured() {
        let error = TargetOverrides::default()
            .resolve(&empty_config(), None)
            .unwrap_err();
        assert!(matches!(error, EucliReleaseError::TargetNotFound(_)));
    }

    #[test]
    fn explicit_target_wins_over_ad_hoc_release_repo() {
        let overrides = TargetOverrides {
            release_repo: Some("other/elsewhere".to_string()),
            index_repo: Some("other/index".to_string()),
            index_branch: Some("dev".to_string()),
            no_index: false,
        };
        let target = overrides.resolve(&store_config(), Some("store")).unwrap();
        assert_eq!(target.release_owner, "other");
        assert_eq!(target.release_repo, "elsewhere");
        assert_eq!(target.index_owner.as_deref(), Some("other"));
        assert_eq!(target.index_repo.as_deref(), Some("index"));
        assert_eq!(target.index_branch, "dev");
    }

    #[test]
    fn configured_target_resolution_rejects_unknown_explicit_target() {
        let overrides = TargetOverrides {
            release_repo: Some("acme/tools".to_string()),
            ..TargetOverrides::default()
        };
        let error = overrides
            .resolve(&store_config(), Some("missing"))
            .unwrap_err();
        assert!(matches!(error, EucliReleaseError::TargetNotFound(_)));
        assert!(error.to_string().contains("missing"), "{error}");
    }

    #[test]
    fn target_overrides_reject_invalid_repository_specs() {
        let overrides = TargetOverrides {
            release_repo: Some("not-a-repo".to_string()),
            ..TargetOverrides::default()
        };
        assert!(matches!(
            overrides.resolve(&store_config(), Some("store")),
            Err(EucliReleaseError::Validation(_))
        ));

        let overrides = TargetOverrides {
            index_repo: Some("owner/".to_string()),
            ..TargetOverrides::default()
        };
        assert!(matches!(
            overrides.resolve(&store_config(), Some("store")),
            Err(EucliReleaseError::Validation(_))
        ));

        let overrides = TargetOverrides {
            index_branch: Some("   ".to_string()),
            ..TargetOverrides::default()
        };
        assert!(matches!(
            overrides.resolve(&store_config(), Some("store")),
            Err(EucliReleaseError::Validation(_))
        ));
    }

    #[test]
    fn entry_template_loading_handles_both_sources() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("entry.json");
        fs::write(&path, r#"{"id": "{{id}}"}"#).unwrap();

        let template = load_entry_template(Some(&path), None).unwrap().unwrap();
        assert_eq!(template, json!({"id": "{{id}}"}));

        let template = load_entry_template(None, Some(r#"{"x": 1}"#))
            .unwrap()
            .unwrap();
        assert_eq!(template, json!({"x": 1}));

        assert_eq!(load_entry_template(None, None).unwrap(), None);

        let error = load_entry_template(Some(&path), Some("{}")).unwrap_err();
        assert!(matches!(error, EucliReleaseError::Validation(_)));

        let invalid = load_entry_template(None, Some("not-json")).unwrap_err();
        assert!(invalid.to_string().contains("not valid JSON"), "{invalid}");

        let missing = load_entry_template(Some(&dir.path().join("absent.json")), None).unwrap_err();
        assert!(matches!(missing, EucliReleaseError::Io { .. }));
    }

    #[test]
    fn version_field_setting_supports_disabling() {
        assert_eq!(
            version_field_setting("version"),
            Some("version".to_string())
        );
        assert_eq!(version_field_setting(" none "), None);
        assert_eq!(version_field_setting("NONE"), None);
    }

    #[test]
    fn index_helpers_describe_targets() {
        let aggregate = TargetConfig {
            index_mode: IndexMode::AggregateArray,
            index_file: Some("catalog.json".to_string()),
            ..TargetConfig::default()
        };
        assert_eq!(index_mode_label(aggregate.index_mode), "aggregate-array");
        assert_eq!(index_location_suffix(&aggregate), " catalog.json");

        let per_item = TargetConfig {
            index_mode: IndexMode::PerItemFile,
            index_file_template: Some("manifests/{id}.json".to_string()),
            ..TargetConfig::default()
        };
        assert_eq!(index_mode_label(per_item.index_mode), "per-item-file");
        assert_eq!(index_location_suffix(&per_item), " manifests/{id}.json");

        let release_only = TargetConfig::default();
        assert_eq!(index_mode_label(release_only.index_mode), "none");
        assert_eq!(index_location_suffix(&release_only), "");
    }
}

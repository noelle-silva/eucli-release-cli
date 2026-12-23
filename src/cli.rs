//! Stateless `clap` CLI definitions and handlers.
//!
//! `eucli-release` stores zero persistent configuration or target registry.
//! Every invocation receives its release repository, optional index repository
//! and index layout rules explicitly from the caller.

use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use clap::{ArgGroup, Args, Parser, Subcommand, ValueEnum};
use serde::Serialize;
use serde_json::Value;

use crate::common;
use crate::config::{IndexMode, TargetConfig};
use crate::error::{EucliReleaseError, Result};
use crate::gh::CliGhRunner;
use crate::ops::{self, PublishInput, PublishResult, UnpublishResult};

/// Command-line surface of `eucli-release`.
#[derive(Debug, Parser)]
#[command(
    name = "eucli-release",
    about = "Stateless transactional GitHub Release publisher and static JSON index maintainer",
    version
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

/// All subcommands exposed by the binary.
#[derive(Debug, Subcommand)]
enum Commands {
    /// Publish a release to a source repository and optionally update a static index repository.
    Publish(Box<PublishArgs>),
    /// Remove one item (or version) from a static index repository.
    Unpublish(Box<UnpublishArgs>),
    /// Inspect a remote static index repository without modifying anything.
    Index(IndexArgs),
}

/// Shared index layout options passed explicitly on every index-touching call.
#[derive(Debug, Args, Clone)]
struct IndexSpecArgs {
    /// Index repository (`owner/repo`).
    #[arg(long = "index-repo", value_name = "OWNER/REPO")]
    index_repo: Option<String>,
    /// Index branch.
    #[arg(long = "index-branch", default_value = "main", value_name = "BRANCH")]
    index_branch: String,
    /// Index update strategy.
    #[arg(long = "index-mode", value_enum)]
    index_mode: Option<IndexModeArg>,
    /// Aggregate index file path (required for `aggregate-array` and `aggregate-history`).
    #[arg(long = "index-file", value_name = "PATH")]
    index_file: Option<String>,
    /// Per-item index file template (required for `per-item-file`, must contain `{id}`).
    #[arg(long = "index-file-template", value_name = "TPL")]
    index_file_template: Option<String>,
    /// Array field of the aggregate index document.
    #[arg(long = "array-field", default_value = "items", value_name = "FIELD")]
    array_field: String,
    /// Identifier field of every index entry.
    #[arg(long = "id-field", default_value = "id", value_name = "FIELD")]
    id_field: String,
    /// Composite scope match (`KEY=VALUE`, repeatable, e.g. `--scope-field kind=tool`).
    #[arg(long = "scope-field", value_name = "KEY=VALUE")]
    scope_fields: Vec<String>,
    /// Nested versions array field for `aggregate-history`.
    #[arg(
        long = "versions-field",
        default_value = "versions",
        value_name = "FIELD"
    )]
    versions_field: String,
    /// Optional history array field attached to each `aggregate-array` item (e.g. `versions`).
    #[arg(long = "history-field", value_name = "FIELD")]
    history_field: Option<String>,
    /// Version field enforcing strict ascending SemVer (`none` disables version checks).
    #[arg(
        long = "version-field",
        default_value = "version",
        value_name = "FIELD|none"
    )]
    version_field: String,
    /// Field used to sort aggregate entries ascending.
    #[arg(long = "sort-by", value_name = "FIELD")]
    sort_by: Option<String>,
    /// Root timestamp field refreshed with RFC 3339 UTC on every write.
    #[arg(long = "timestamp-field", value_name = "FIELD")]
    timestamp_field: Option<String>,
    /// Refuse to auto-create a missing aggregate index file.
    #[arg(long = "require-existing-index")]
    require_existing_index: bool,
}

#[derive(Debug, Args)]
#[command(group(
    ArgGroup::new("entry_source")
        .args(["entry", "entry_json"])
        .multiple(false)
))]
#[command(group(
    ArgGroup::new("history_entry_source")
        .args(["history_entry", "history_entry_json"])
        .multiple(false)
))]
#[command(group(
    ArgGroup::new("item_meta_source")
        .args(["item_meta", "item_meta_json"])
        .multiple(false)
))]
struct PublishArgs {
    /// Release repository (`owner/repo`) that receives the GitHub Release and assets.
    #[arg(long = "release-repo", value_name = "OWNER/REPO")]
    release_repo: String,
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
    /// Optional custom history-record JSON template file (used with `--history-field`).
    #[arg(long = "history-entry", value_name = "FILE")]
    history_entry: Option<PathBuf>,
    /// Optional inline custom history-record JSON template (used with `--history-field`).
    #[arg(long = "history-entry-json", value_name = "JSON")]
    history_entry_json: Option<String>,
    /// Optional outer item metadata JSON template file (used with `aggregate-history`).
    #[arg(long = "item-meta", value_name = "FILE")]
    item_meta: Option<PathBuf>,
    /// Optional inline outer item metadata JSON template (used with `aggregate-history`).
    #[arg(long = "item-meta-json", value_name = "JSON")]
    item_meta_json: Option<String>,
    /// Release display name (defaults to the tag).
    #[arg(long, value_name = "NAME")]
    name: Option<String>,
    /// Release description.
    #[arg(long, value_name = "DESC")]
    description: Option<String>,
    /// Release tag template (`{id}` / `{version}` placeholders).
    #[arg(
        long = "tag-template",
        default_value = "v{id}-{version}",
        value_name = "TPL"
    )]
    tag_template: String,
    /// Explicit release tag overriding `--tag-template`.
    #[arg(long, value_name = "TAG")]
    tag: Option<String>,
    /// Skip index update even when index arguments are passed.
    #[arg(long = "no-index")]
    no_index: bool,
    /// Overwrite release assets that already exist for the tag.
    #[arg(long)]
    force: bool,
    /// Validate everything without mutating GitHub.
    #[arg(long = "dry-run")]
    dry_run: bool,
    /// Print the publish result as JSON.
    #[arg(long)]
    json: bool,
    #[command(flatten)]
    index: IndexSpecArgs,
}

#[derive(Debug, Args)]
struct UnpublishArgs {
    /// Index entry id to remove.
    #[arg(long, value_name = "ID")]
    id: String,
    /// Optional specific `x.y.z` version to remove (only for `aggregate-history`).
    #[arg(long, value_name = "X.Y.Z")]
    version: Option<String>,
    /// Report what would be removed without writing the index.
    #[arg(long = "dry-run")]
    dry_run: bool,
    /// Print the unpublish result as JSON.
    #[arg(long)]
    json: bool,
    #[command(flatten)]
    index: IndexSpecArgs,
}

#[derive(Debug, Args)]
struct IndexArgs {
    #[command(subcommand)]
    command: IndexCommand,
}

#[derive(Debug, Subcommand)]
enum IndexCommand {
    /// Read-only inspection of a remote static index.
    Show(Box<IndexShowArgs>),
}

#[derive(Debug, Args)]
struct IndexShowArgs {
    /// Single item id (required for `per-item-file`).
    #[arg(long, value_name = "ID")]
    id: Option<String>,
    /// Print the raw JSON document.
    #[arg(long)]
    json: bool,
    #[command(flatten)]
    index: IndexSpecArgs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum IndexModeArg {
    #[value(name = "aggregate-array")]
    AggregateArray,
    #[value(name = "aggregate-history")]
    AggregateHistory,
    #[value(name = "per-item-file")]
    PerItemFile,
    #[value(name = "none")]
    None,
}

impl From<IndexModeArg> for IndexMode {
    fn from(value: IndexModeArg) -> Self {
        match value {
            IndexModeArg::AggregateArray => IndexMode::AggregateArray,
            IndexModeArg::AggregateHistory => IndexMode::AggregateHistory,
            IndexModeArg::PerItemFile => IndexMode::PerItemFile,
            IndexModeArg::None => IndexMode::None,
        }
    }
}

/// Parses arguments and runs the requested command, returning the process exit code.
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
    match cli.command {
        Commands::Publish(args) => run_publish(*args),
        Commands::Unpublish(args) => run_unpublish(*args),
        Commands::Index(args) => match args.command {
            IndexCommand::Show(show) => run_index_show(*show),
        },
    }
}

fn run_publish(args: PublishArgs) -> Result<()> {
    let target = build_publish_target(&args)?;
    let input = PublishInput {
        id: args.id,
        version: args.version,
        assets: args.assets,
        entry: load_json_template(
            args.entry.as_deref(),
            args.entry_json.as_deref(),
            "--entry",
            "--entry-json",
        )?,
        history_entry: load_json_template(
            args.history_entry.as_deref(),
            args.history_entry_json.as_deref(),
            "--history-entry",
            "--history-entry-json",
        )?,
        item_meta: load_json_template(
            args.item_meta.as_deref(),
            args.item_meta_json.as_deref(),
            "--item-meta",
            "--item-meta-json",
        )?,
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

fn run_unpublish(args: UnpublishArgs) -> Result<()> {
    let target = build_index_only_target(&args.index)?;
    let result = ops::unpublish(
        &CliGhRunner,
        &target,
        &args.id,
        args.version.as_deref(),
        args.dry_run,
    )?;
    if args.json {
        return print_json(&result);
    }
    print_unpublish_result(&result)
}

fn run_index_show(args: IndexShowArgs) -> Result<()> {
    let target = build_index_only_target(&args.index)?;
    let document = ops::inspect_index(&CliGhRunner, &target, args.id.as_deref())?;
    if args.json {
        return print_json(&document);
    }
    print_index_summary(&document, &target, args.id.as_deref())
}

fn build_publish_target(args: &PublishArgs) -> Result<TargetConfig> {
    let (release_owner, release_repo) = common::parse_owner_repo(&args.release_repo)?;
    let scope_fields = parse_scope_fields(&args.index.scope_fields)?;

    let (index_owner, index_repo, index_mode) = if args.no_index {
        (None, None, IndexMode::None)
    } else if let Some(spec) = args.index.index_repo.as_deref() {
        let (owner, repo) = common::parse_owner_repo(spec)?;
        let mode: IndexMode = args
            .index
            .index_mode
            .map(Into::into)
            .ok_or_else(|| {
                EucliReleaseError::Validation(
                    "--index-repo requires --index-mode (aggregate-array, aggregate-history, or per-item-file)"
                        .to_string(),
                )
            })?;
        if mode == IndexMode::None {
            return Err(EucliReleaseError::Validation(
                "--index-repo cannot be paired with --index-mode none; pass --no-index or omit --index-repo"
                    .to_string(),
            ));
        }
        (Some(owner), Some(repo), mode)
    } else {
        if let Some(mode_arg) = args.index.index_mode {
            if mode_arg != IndexModeArg::None {
                return Err(EucliReleaseError::Validation(
                    "--index-mode requires --index-repo <owner/repo>".to_string(),
                ));
            }
        }
        if args.index.index_file.is_some()
            || args.index.index_file_template.is_some()
            || args.index.history_field.is_some()
            || !scope_fields.is_empty()
        {
            return Err(EucliReleaseError::Validation(
                "index layout flags require --index-repo <owner/repo> and --index-mode".to_string(),
            ));
        }
        (None, None, IndexMode::None)
    };

    let target = TargetConfig {
        release_owner,
        release_repo,
        tag_template: args.tag_template.clone(),
        index_owner,
        index_repo,
        index_branch: args.index.index_branch.clone(),
        index_mode,
        index_file: args.index.index_file.clone(),
        array_field: args.index.array_field.clone(),
        id_field: args.index.id_field.clone(),
        scope_fields,
        versions_field: args.index.versions_field.clone(),
        history_field: args.index.history_field.clone(),
        version_field: version_field_setting(&args.index.version_field),
        sort_by: args.index.sort_by.clone(),
        timestamp_field: args.index.timestamp_field.clone(),
        require_existing_index: args.index.require_existing_index,
        index_file_template: args.index.index_file_template.clone(),
    };
    target.validate_for_publish()?;
    Ok(target)
}

fn build_index_only_target(args: &IndexSpecArgs) -> Result<TargetConfig> {
    let spec = args.index_repo.as_deref().ok_or_else(|| {
        EucliReleaseError::Validation("this command requires --index-repo <owner/repo>".to_string())
    })?;
    let (index_owner, index_repo) = common::parse_owner_repo(spec)?;
    let index_mode: IndexMode = args
        .index_mode
        .map(Into::into)
        .ok_or_else(|| {
            EucliReleaseError::Validation(
                "this command requires --index-mode (aggregate-array, aggregate-history, or per-item-file)"
                    .to_string(),
            )
        })?;
    let scope_fields = parse_scope_fields(&args.scope_fields)?;
    let target = TargetConfig {
        release_owner: String::new(),
        release_repo: String::new(),
        tag_template: "v{id}-{version}".to_string(),
        index_owner: Some(index_owner),
        index_repo: Some(index_repo),
        index_branch: args.index_branch.clone(),
        index_mode,
        index_file: args.index_file.clone(),
        array_field: args.array_field.clone(),
        id_field: args.id_field.clone(),
        scope_fields,
        versions_field: args.versions_field.clone(),
        history_field: args.history_field.clone(),
        version_field: version_field_setting(&args.version_field),
        sort_by: args.sort_by.clone(),
        timestamp_field: args.timestamp_field.clone(),
        require_existing_index: args.require_existing_index,
        index_file_template: args.index_file_template.clone(),
    };
    target.validate_for_index()?;
    Ok(target)
}

fn parse_scope_fields(raw_list: &[String]) -> Result<Vec<(String, String)>> {
    let mut parsed = Vec::with_capacity(raw_list.len());
    for raw in raw_list {
        let (key, value) = raw.split_once('=').ok_or_else(|| {
            EucliReleaseError::Validation(format!(
                "--scope-field must be in `key=value` form: {raw:?}"
            ))
        })?;
        let key = key.trim();
        let value = value.trim();
        if key.is_empty() || value.is_empty() {
            return Err(EucliReleaseError::Validation(format!(
                "--scope-field must have non-empty key and value: {raw:?}"
            )));
        }
        parsed.push((key.to_string(), value.to_string()));
    }
    Ok(parsed)
}

fn load_json_template(
    file: Option<&Path>,
    inline: Option<&str>,
    file_flag: &str,
    inline_flag: &str,
) -> Result<Option<Value>> {
    match (file, inline) {
        (Some(_), Some(_)) => Err(EucliReleaseError::Validation(format!(
            "{file_flag} and {inline_flag} cannot be used together"
        ))),
        (Some(path), None) => {
            let text = fs::read_to_string(path).map_err(|source| EucliReleaseError::Io {
                context: format!("read {file_flag} {}", path.display()),
                source,
            })?;
            let value = parse_json_str(&text, &format!("{file_flag} {}", path.display()))?;
            Ok(Some(value))
        }
        (None, Some(text)) => Ok(Some(parse_json_str(text, inline_flag)?)),
        (None, None) => Ok(None),
    }
}

fn parse_json_str(text: &str, origin: &str) -> Result<Value> {
    serde_json::from_str(text).map_err(|error| {
        EucliReleaseError::Validation(format!("{origin} is not valid JSON: {error}"))
    })
}

fn version_field_setting(raw: &str) -> Option<String> {
    let value = raw.trim();
    if value.eq_ignore_ascii_case("none") {
        None
    } else {
        Some(value.to_string())
    }
}

fn print_index_summary(document: &Value, target: &TargetConfig, id: Option<&str>) -> Result<()> {
    if id.is_some()
        || !matches!(
            target.index_mode,
            IndexMode::AggregateArray | IndexMode::AggregateHistory
        )
    {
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
        if target.index_mode == IndexMode::AggregateHistory {
            let count = item
                .get(&target.versions_field)
                .and_then(Value::as_array)
                .map(Vec::len)
                .unwrap_or(0);
            let latest = item
                .get(&target.versions_field)
                .and_then(Value::as_array)
                .and_then(|list| list.last())
                .and_then(|v| {
                    target
                        .version_field
                        .as_deref()
                        .and_then(|f| v.get(f))
                        .and_then(Value::as_str)
                })
                .unwrap_or("-");
            let scope = item
                .get("kind")
                .and_then(Value::as_str)
                .map(|k| format!("{k}:"))
                .unwrap_or_default();
            print_line(&format!(
                "  {scope}{item_id} latest={latest} ({count} versions)"
            ))?;
        } else {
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

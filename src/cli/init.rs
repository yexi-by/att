use std::path::{Component, Path, PathBuf};

use clap::Args;
use serde_json::json;

use crate::cli::{Cli, CommandOutput};
use crate::db::Database;
use crate::db::repo::InitProjectParams;
use crate::error::{AttError, AttResult};
use crate::ir::{AdapterKind, EngineFlavor};
use crate::language::normalize_bcp47;

#[derive(Debug, Args)]
pub struct InitArgs {
    /// Human-readable project name
    #[arg(long)]
    pub name: String,

    /// Source asset adapter
    #[arg(long, value_enum)]
    pub adapter: AdapterKind,

    /// Engine flavor (required for rpg_maker: mv | mz; forbidden for jsonl)
    #[arg(long, value_enum)]
    pub flavor: Option<EngineFlavor>,

    /// Source language BCP-47 tag (e.g. ja, en)
    #[arg(long)]
    pub source_lang: String,

    /// Target language BCP-47 tag (e.g. zh-Hans)
    #[arg(long)]
    pub target_lang: String,

    /// Source game or JSONL directory
    #[arg(long)]
    pub source: PathBuf,
}

pub fn run(cli: &Cli, args: &InitArgs) -> AttResult<CommandOutput> {
    if cli.config.is_some() {
        let _ = crate::config::AppConfig::load(cli.config.as_deref(), false)?;
    }

    let name = args.name.trim();
    if name.is_empty() {
        return Err(AttError::validation(
            "invalid_project_name",
            "project `--name` cannot be empty",
        ));
    }

    let source_lang = normalize_bcp47(&args.source_lang)?;
    let target_lang = normalize_bcp47(&args.target_lang)?;
    if source_lang == target_lang {
        return Err(AttError::validation(
            "same_source_and_target_lang",
            format!("`--source-lang` and `--target-lang` must differ (both `{source_lang}`)"),
        ));
    }

    if args.source.as_os_str().is_empty() || args.source.to_string_lossy().trim().is_empty() {
        return Err(AttError::validation(
            "invalid_source_root",
            "`--source` cannot be empty",
        ));
    }
    if !args.source.exists() {
        return Err(AttError::validation(
            "source_not_found",
            format!("source path does not exist: {}", args.source.display()),
        ));
    }
    if args.adapter == AdapterKind::RpgMaker && !args.source.is_dir() {
        return Err(AttError::validation(
            "invalid_source_root",
            format!(
                "`--source` must be a directory for `rpg_maker`: {}",
                args.source.display()
            ),
        ));
    }

    let engine_flavor = match (args.adapter, args.flavor) {
        (AdapterKind::RpgMaker, Some(flavor)) => Some(flavor),
        (AdapterKind::RpgMaker, None) => detect_rpgm_flavor(&args.source)?,
        (AdapterKind::Jsonl, Some(flavor)) => {
            return Err(AttError::validation(
                "invalid_flavor",
                format!("`--flavor {flavor}` is not allowed when `--adapter jsonl`"),
            ));
        }
        (AdapterKind::Jsonl, None) => None,
    };

    let source_root = normalize_source_path(&args.source)?;

    let mut db = Database::open_or_create(&cli.db)?;
    let project = db.init_project(&InitProjectParams {
        name: name.to_string(),
        adapter: args.adapter,
        engine_flavor,
        source_lang,
        target_lang,
        source_root,
    })?;

    let data = json!({
        "project_id": project.project_id,
        "name": project.name,
        "adapter": project.adapter,
        "engine_flavor": project.engine_flavor,
        "source_lang": project.source_lang,
        "target_lang": project.target_lang,
        "source_root": project.source_root,
        "db_path": cli.db.to_string_lossy(),
    });

    let human = format!(
        "Initialized ATT 2.0 project `{}` (adapter={}, flavor={}, {} -> {}) at {}",
        project.name,
        project.adapter,
        project
            .engine_flavor
            .map_or_else(|| "-".to_string(), |f| f.to_string()),
        project.source_lang,
        project.target_lang,
        cli.db.display()
    );

    Ok(CommandOutput::new(data, human))
}

fn detect_rpgm_flavor(source: &Path) -> AttResult<Option<EngineFlavor>> {
    let has_www_data = source.join("www").join("data").is_dir();
    if has_www_data {
        return Ok(Some(EngineFlavor::Mv));
    }
    Err(AttError::validation(
        "missing_flavor",
        "`--flavor <mv|mz>` is required for `--adapter rpg_maker` when `www/data` is absent",
    ))
}

fn normalize_source_path(path: &Path) -> AttResult<String> {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let mut cleaned = PathBuf::new();
    for comp in abs.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                cleaned.pop();
            }
            other => cleaned.push(other.as_os_str()),
        }
    }
    Ok(cleaned.to_string_lossy().into_owned())
}

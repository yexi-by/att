use std::path::{Component, Path, PathBuf};

use clap::Args;
use serde_json::json;

use crate::cli::{Cli, CommandOutput};
use crate::db::repo::InitProjectParams;
use crate::db::{Database, ProjectLock};
use crate::error::{AttError, AttResult};
use crate::ir::{AdapterKind, EngineFlavor};
use crate::language::normalize_bcp47;

#[derive(Debug, Args)]
pub struct InitArgs {
    /// 人类可读的项目名称（初始化新项目时必填）
    #[arg(long, required_unless_present = "update_source")]
    pub name: Option<String>,

    /// 源资产适配器（初始化新项目时必填）
    #[arg(long, value_enum, required_unless_present = "update_source")]
    pub adapter: Option<AdapterKind>,

    /// 引擎版本（rpg_maker 必填：mv | mz；jsonl 禁用）
    #[arg(long, value_enum)]
    pub flavor: Option<EngineFlavor>,

    /// 源语言 BCP-47 标签（如 ja、en；初始化新项目时必填）
    #[arg(long, required_unless_present = "update_source")]
    pub source_lang: Option<String>,

    /// 目标语言 BCP-47 标签（如 zh-Hans；初始化新项目时必填）
    #[arg(long, required_unless_present = "update_source")]
    pub target_lang: Option<String>,

    /// 源游戏或 JSONL 目录
    #[arg(long)]
    pub source: PathBuf,

    /// 源游戏目录迁移路径后，安全更新已有项目的 source_root
    #[arg(long)]
    pub update_source: bool,
}

pub fn run(cli: &Cli, args: &InitArgs) -> AttResult<CommandOutput> {
    if cli.config.is_some() {
        let _ = crate::config::AppConfig::load(cli.config.as_deref(), false)?;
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

    if args.update_source {
        return run_update_source(cli, args);
    }

    let raw_name = args.name.as_deref().ok_or_else(|| {
        AttError::validation("invalid_arguments", "`--name` is required for `att init`")
    })?;
    let name = raw_name.trim();
    if name.is_empty() {
        return Err(AttError::validation(
            "invalid_project_name",
            "project `--name` cannot be empty",
        ));
    }

    let adapter = args.adapter.ok_or_else(|| {
        AttError::validation(
            "invalid_arguments",
            "`--adapter` is required for `att init`",
        )
    })?;
    let raw_source_lang = args.source_lang.as_deref().ok_or_else(|| {
        AttError::validation(
            "invalid_arguments",
            "`--source-lang` is required for `att init`",
        )
    })?;
    let raw_target_lang = args.target_lang.as_deref().ok_or_else(|| {
        AttError::validation(
            "invalid_arguments",
            "`--target-lang` is required for `att init`",
        )
    })?;

    let source_lang = normalize_bcp47(raw_source_lang)?;
    let target_lang = normalize_bcp47(raw_target_lang)?;
    if source_lang == target_lang {
        return Err(AttError::validation(
            "same_source_and_target_lang",
            format!("`--source-lang` and `--target-lang` must differ (both `{source_lang}`)"),
        ));
    }

    if adapter == AdapterKind::RpgMaker && !args.source.is_dir() {
        return Err(AttError::validation(
            "invalid_source_root",
            format!(
                "`--source` must be a directory for `rpg_maker`: {}",
                args.source.display()
            ),
        ));
    }

    let engine_flavor = match (adapter, args.flavor) {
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

    let _lock = ProjectLock::try_acquire(&cli.db)?;
    let mut db = Database::open_or_create(&cli.db)?;
    let project = db.init_project(&InitProjectParams {
        name: name.to_string(),
        adapter,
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

fn run_update_source(cli: &Cli, args: &InitArgs) -> AttResult<CommandOutput> {
    if !cli.db.is_file() {
        return Err(AttError::fatal(
            "db_not_found",
            format!("database not found: {}", cli.db.display()),
        ));
    }

    let _lock = ProjectLock::try_acquire(&cli.db)?;
    let mut db = Database::open_existing(&cli.db)?;
    let existing = db.get_project()?;

    if existing.adapter == AdapterKind::RpgMaker && !args.source.is_dir() {
        return Err(AttError::validation(
            "invalid_source_root",
            format!(
                "`--source` must be a directory for `rpg_maker`: {}",
                args.source.display()
            ),
        ));
    }

    // 若调用方在 --update-source 时同时传入了冻结元数据参数，须与既有项目严格一致
    if let Some(raw_name) = &args.name {
        let trimmed = raw_name.trim();
        if trimmed != existing.name {
            return Err(AttError::validation(
                "immutable_project_metadata",
                format!(
                    "`--name` (`{trimmed}`) does not match existing project name (`{}`)",
                    existing.name
                ),
            ));
        }
    }
    if let Some(adapter) = args.adapter
        && adapter != existing.adapter
    {
        return Err(AttError::validation(
            "immutable_project_metadata",
            format!(
                "`--adapter {adapter}` does not match existing project adapter (`{}`)",
                existing.adapter
            ),
        ));
    }
    if let Some(flavor) = args.flavor
        && Some(flavor) != existing.engine_flavor
    {
        return Err(AttError::validation(
            "immutable_project_metadata",
            format!(
                "`--flavor {flavor}` does not match existing project flavor (`{}`)",
                existing
                    .engine_flavor
                    .map_or_else(|| "none".to_string(), |f| f.to_string())
            ),
        ));
    }
    if let Some(raw_src_lang) = &args.source_lang {
        let norm = normalize_bcp47(raw_src_lang)?;
        if norm != existing.source_lang {
            return Err(AttError::validation(
                "immutable_project_metadata",
                format!(
                    "`--source-lang {norm}` does not match existing project source_lang (`{}`)",
                    existing.source_lang
                ),
            ));
        }
    }
    if let Some(raw_tgt_lang) = &args.target_lang {
        let norm = normalize_bcp47(raw_tgt_lang)?;
        if norm != existing.target_lang {
            return Err(AttError::validation(
                "immutable_project_metadata",
                format!(
                    "`--target-lang {norm}` does not match existing project target_lang (`{}`)",
                    existing.target_lang
                ),
            ));
        }
    }

    let new_source_root = normalize_source_path(&args.source)?;
    let (project, previous_source_root) =
        db.update_source_root(existing.project_id, &new_source_root)?;

    let data = json!({
        "project_id": project.project_id,
        "name": project.name,
        "adapter": project.adapter,
        "engine_flavor": project.engine_flavor,
        "source_lang": project.source_lang,
        "target_lang": project.target_lang,
        "previous_source_root": previous_source_root,
        "source_root": project.source_root,
        "updated_source": true,
        "db_path": cli.db.to_string_lossy(),
    });

    let human = format!(
        "Updated source_root for ATT 2.0 project `{}`: `{}` -> `{}`",
        project.name, previous_source_root, project.source_root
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

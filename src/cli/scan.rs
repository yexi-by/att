use std::path::PathBuf;

use clap::Args;
use serde_json::json;

use crate::adapter::atomic_write_bytes;
use crate::cli::{Cli, CommandOutput};
use crate::db::Database;
use crate::error::{AttError, AttResult};
use crate::ir::{AdapterKind, EngineFlavor, ResourceKind, RunCommand, RunStatus};

#[derive(Debug, Args)]
pub struct ScanArgs {
    /// 源 RPG Maker MV/MZ 游戏目录（省略时回退至已初始化项目）
    #[arg(long)]
    pub source: Option<PathBuf>,

    /// 显式覆盖引擎版本
    #[arg(long, value_enum)]
    pub flavor: Option<EngineFlavor>,

    /// 将 JSON 扫描报告写入文件而非 stdout
    #[arg(long)]
    pub out: Option<PathBuf>,

    /// 向指定目录生成 2.0 种子脚手架文件
    #[arg(long)]
    pub emit_scaffold: Option<PathBuf>,

    /// 将扫描报告保存到项目数据库的 resources 表
    #[arg(long)]
    pub save_to_db: bool,
}

pub fn run(cli: &Cli, args: &ScanArgs) -> AttResult<CommandOutput> {
    if cli.config.is_some() {
        let _ = crate::config::AppConfig::load(cli.config.as_deref(), false)?;
    }

    if let Some(out_path) = &args.out {
        if out_path.as_os_str().is_empty() || out_path.to_string_lossy().trim().is_empty() {
            return Err(AttError::validation(
                "invalid_out_path",
                "`--out` path cannot be empty",
            ));
        }
        if out_path.is_dir() {
            return Err(AttError::validation(
                "invalid_out_path",
                format!(
                    "`--out` must be a file path, not a directory: {}",
                    out_path.display()
                ),
            ));
        }
    }

    let mut db_and_project = None;
    let (source_root, flavor) = match &args.source {
        Some(src) => {
            if args.save_to_db {
                let db = Database::open_existing(&cli.db)?;
                let project = db.get_project()?;
                if project.adapter != AdapterKind::RpgMaker {
                    return Err(AttError::validation(
                        "unsupported_adapter",
                        format!(
                            "`att scan` only supports `rpg_maker` projects, got `{}`",
                            project.adapter
                        ),
                    ));
                }
                if let (Some(arg_f), Some(proj_f)) = (args.flavor, project.engine_flavor)
                    && arg_f != proj_f
                {
                    return Err(AttError::validation(
                        "flavor_mismatch",
                        format!(
                            "`--flavor {arg_f}` conflicts with initialized project flavor `{proj_f}`"
                        ),
                    ));
                }
                let eff_flavor = args.flavor.or(project.engine_flavor);
                db_and_project = Some((db, project));
                (src.clone(), eff_flavor)
            } else {
                (src.clone(), args.flavor)
            }
        }
        None => {
            let db = Database::open_existing(&cli.db)?;
            let project = db.get_project()?;
            if project.adapter != AdapterKind::RpgMaker {
                return Err(AttError::validation(
                    "unsupported_adapter",
                    format!(
                        "`att scan` only supports `rpg_maker` projects, got `{}`",
                        project.adapter
                    ),
                ));
            }
            if let (Some(arg_f), Some(proj_f)) = (args.flavor, project.engine_flavor)
                && arg_f != proj_f
            {
                return Err(AttError::validation(
                    "flavor_mismatch",
                    format!(
                        "`--flavor {arg_f}` conflicts with initialized project flavor `{proj_f}`"
                    ),
                ));
            }
            let src = PathBuf::from(&project.source_root);
            let eff_flavor = args.flavor.or(project.engine_flavor);
            db_and_project = Some((db, project));
            (src, eff_flavor)
        }
    };

    let report = crate::scan::scan_rpg_maker(&source_root, flavor, args.emit_scaffold.as_deref())?;
    let report_val = serde_json::to_value(&report)?;
    let pretty_json = serde_json::to_string_pretty(&report)?;

    if let Some(out_path) = &args.out {
        atomic_write_bytes(out_path, pretty_json.as_bytes())?;
    }

    if args.save_to_db {
        let (mut db, project) = db_and_project.expect("opened db when save_to_db is true");
        let run_id = db.start_run(project.project_id, RunCommand::Scan, None, None)?;
        let res = (|| -> AttResult<()> {
            db.upsert_resource(project.project_id, ResourceKind::ScanReport, &report_val)?;
            let stats = json!({
                "files_scanned": report.files_scanned,
                "canonical_maps_count": report.canonical_maps_count,
                "custom_json_candidates": report.custom_json_candidates.len(),
                "plugin_candidates": report.plugin_candidates.len(),
                "proper_nouns": report.proper_nouns.len(),
            });
            db.finish_run(run_id, RunStatus::Completed, &stats, None)?;
            Ok(())
        })();
        if let Err(err) = res {
            let _ = db.finish_run(
                run_id,
                RunStatus::Failed,
                &json!({}),
                Some(&err.to_string()),
            );
            return Err(err);
        }
    }

    let human = if let Some(out_path) = &args.out {
        format!(
            "Scanned {} file(s) (flavor={}); wrote report to {}",
            report.files_scanned,
            report.flavor,
            out_path.display()
        )
    } else {
        pretty_json
    };

    Ok(CommandOutput::new(report_val, human))
}

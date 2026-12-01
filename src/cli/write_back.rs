use std::collections::HashMap;
use std::path::{Path, PathBuf};

use clap::Args;
use serde_json::{Value, json};

use crate::adapter::{WriteBackInput, adapter_for, validate_isolated_target_root};
use crate::cli::{Cli, CommandOutput};
use crate::config::AppConfig;
use crate::db::{Database, ProjectLock};
use crate::error::{AttError, AttResult};
use crate::ir::{
    AdapterKind, EngineFlavor, ProtectedSpan, ResolvedUnit, ResourceKind, RunCommand, RunStatus,
    UnitStatus,
};
use crate::kernel::placeholders::{
    validate_restored_patch_text_for_unit, validate_translation_invariants,
};
use crate::layout::{
    LayoutOptions, LayoutRules, WriteBackUnit, apply_write_back_layout_with_spans,
};

#[derive(Debug, Args)]
pub struct WriteBackArgs {
    /// 隔离的目标输出目录
    #[arg(long)]
    pub out: PathBuf,

    /// layout-rules.toml (v2) 路径
    #[arg(long)]
    pub layout_rules: Option<PathBuf>,

    /// 禁用标点修复（symbol_repair）阶段
    #[arg(long)]
    pub no_symbol_repair: bool,

    /// 禁用 U+3000 续行缩进阶段
    #[arg(long)]
    pub no_continuation_indent: bool,
}

pub fn run(cli: &Cli, args: &WriteBackArgs) -> AttResult<CommandOutput> {
    if cli.config.is_some() {
        let _ = AppConfig::load(cli.config.as_deref(), false)?;
    }
    if !cli.db.is_file() {
        return Err(AttError::fatal(
            "db_not_found",
            format!("database not found: {}", cli.db.display()),
        ));
    }
    let _lock = ProjectLock::try_acquire(&cli.db)?;
    let mut db = Database::open_existing(&cli.db)?;
    let project = db.get_project()?;
    let (cfg, _) = AppConfig::load(cli.config.as_deref(), false)?;

    // 1. 在读取或写入前执行严格的目录隔离检查
    let source_must_be_dir = project.adapter == AdapterKind::RpgMaker;
    let (_canon_source, _resolved_target) = validate_isolated_target_root(
        Path::new(&project.source_root),
        &args.out,
        source_must_be_dir,
    )?;

    // 2. 加载待回写单元与受保护片段
    let resolved_units = db.load_resolved_units(project.project_id)?;
    let spans_by_unit = db.load_unit_protected_spans(project.project_id)?;

    // 2.5 排版前强不变量与占位符守卫（零文件写出前拦截脏数据）
    validate_write_back_units(
        "pre_layout",
        project.adapter,
        project.engine_flavor,
        &resolved_units,
        &spans_by_unit,
    )?;

    // 3. 在内存中加载并校验 LayoutRules（退出码 2 时零数据库与磁盘写入）
    let new_layout_rules: Option<LayoutRules> = match &args.layout_rules {
        Some(path) => {
            let bytes = std::fs::read(path).map_err(|err| {
                AttError::fatal(
                    "rule_read_failed",
                    format!(
                        "failed to read layout-rules file `{}`: {err}",
                        path.display()
                    ),
                )
            })?;
            Some(LayoutRules::parse_toml_bytes(&bytes)?)
        }
        None => None,
    };

    let effective_layout_rules: Option<LayoutRules> = match &new_layout_rules {
        Some(r) => Some(r.clone()),
        None => match db.get_resource(project.project_id, ResourceKind::LayoutRules)? {
            Some(res) => Some(LayoutRules::from_json_value(&res.content_json)?),
            None => None,
        },
    };

    if let Some(ref rules) = effective_layout_rules {
        rules.validate_against_units(&resolved_units)?;
    }

    // 4. 应用排版处理（symbol_repair + text_layout）
    let mut wb_units: Vec<WriteBackUnit> = resolved_units
        .into_iter()
        .map(|u| WriteBackUnit {
            output_text: u.final_text.clone(),
            resolved: u,
        })
        .collect();

    let layout_opts = LayoutOptions {
        repair_punctuation: cfg.write_back.repair_punctuation,
        continuation_indent: cfg.write_back.complete_continuation_whitespace,
        force_disable_symbol_repair: args.no_symbol_repair,
        force_disable_continuation_indent: args.no_continuation_indent,
    };

    let layout_warnings = apply_write_back_layout_with_spans(
        &mut wb_units,
        Some(&spans_by_unit),
        effective_layout_rules.as_ref(),
        layout_opts,
    )?;

    let final_units: Vec<ResolvedUnit> = wb_units
        .into_iter()
        .map(|wb| {
            let mut u = wb.resolved;
            u.final_text = wb.output_text;
            u
        })
        .collect();

    // 4.5 排版后强不变量与占位符守卫（防止排版阶段破坏占位符或单行约束）
    validate_write_back_units(
        "post_layout",
        project.adapter,
        project.engine_flavor,
        &final_units,
        &spans_by_unit,
    )?;

    let units_total = final_units.len();

    // 5. 执行 FormatAdapter::write_back 并提交数据库运行元数据
    let run_id = db.start_run(project.project_id, RunCommand::WriteBack, None, None)?;
    let adapter = adapter_for(project.adapter);
    let wb_res = adapter.write_back(WriteBackInput {
        source_root: Path::new(&project.source_root),
        target_root: &args.out,
        engine_flavor: project.engine_flavor,
        units: &final_units,
        adapter_config_json: &project.adapter_config_json,
    });

    let wb_report = match wb_res {
        Ok(r) => r,
        Err(err) => {
            let _ = db.finish_run(
                run_id,
                RunStatus::Failed,
                &json!({}),
                Some(&err.to_string()),
            );
            return Err(err);
        }
    };

    let commit_res = (|| -> AttResult<String> {
        if let Some(ref rules) = new_layout_rules {
            db.upsert_resource(
                project.project_id,
                ResourceKind::LayoutRules,
                &rules.to_json_value()?,
            )?;
        }
        let last_wb_at = db.mark_write_back_at(project.project_id)?;
        let stats_val = json!({
            "out_dir": args.out.to_string_lossy(),
            "files_written": wb_report.files_written,
            "units_written": wb_report.units_written,
            "files_copied": wb_report.files_copied,
            "units_fallback_source": wb_report.units_fallback_source,
            "roundtrip_verified": wb_report.roundtrip_verified,
            "units_total": units_total,
            "layout_warnings_count": layout_warnings.len(),
        });
        db.finish_run(run_id, RunStatus::Completed, &stats_val, None)?;
        Ok(last_wb_at)
    })();

    let last_write_back_at = match commit_res {
        Ok(ts) => ts,
        Err(err) => {
            let _ = db.finish_run(
                run_id,
                RunStatus::Failed,
                &json!({}),
                Some(&err.to_string()),
            );
            return Err(err);
        }
    };

    let data = json!({
        "run_id": run_id,
        "out_dir": args.out.to_string_lossy(),
        "files_written": wb_report.files_written,
        "units_written": wb_report.units_written,
        "files_copied": wb_report.files_copied,
        "units_fallback_source": wb_report.units_fallback_source,
        "roundtrip_verified": wb_report.roundtrip_verified,
        "units_total": units_total,
        "layout_warnings": layout_warnings,
        "adapter_warnings": wb_report.warnings,
        "last_write_back_at": last_write_back_at,
    });

    let mut warning_strings: Vec<String> = layout_warnings
        .iter()
        .map(|w| format!("{}: {}", w.code, w.message))
        .collect();
    for w in &wb_report.warnings {
        warning_strings.push(w.to_warning_line());
    }

    let human = format!(
        "Wrote back {} unit(s) across {} file(s) (copied={}, fallback_source={}, layout_warnings={}, adapter_warnings={}) to {}",
        wb_report.units_written,
        wb_report.files_written,
        wb_report.files_copied,
        wb_report.units_fallback_source,
        layout_warnings.len(),
        wb_report.warnings.len(),
        args.out.display()
    );

    let mut out = CommandOutput::new(data, human);
    out.warnings = warning_strings;
    Ok(out)
}

fn validate_write_back_units(
    stage: &'static str,
    adapter: AdapterKind,
    engine_flavor: Option<EngineFlavor>,
    units: &[ResolvedUnit],
    spans_by_unit: &HashMap<i64, Vec<ProtectedSpan>>,
) -> AttResult<()> {
    let mut violations: Vec<Value> = Vec::new();

    for unit in units {
        if !matches!(unit.status, UnitStatus::Translated | UnitStatus::Patched) {
            continue;
        }
        let spans = spans_by_unit
            .get(&unit.unit_id)
            .map_or(&[][..], Vec::as_slice);

        if let Err(msg) = validate_restored_patch_text_for_unit(
            adapter,
            engine_flavor,
            Some(unit.kind),
            unit.role,
            Some(&unit.locator_json),
            &unit.source_text,
            spans,
            &unit.final_text,
        ) {
            violations.push(json!({
                "unit_id": unit.unit_id,
                "stage": stage,
                "scope_key": unit.scope_key,
                "group_key": unit.group_key,
                "unit_key": unit.unit_key,
                "role": unit.role,
                "reason": "protected_span_mismatch",
                "message": msg,
            }));
        }

        if let Err(msg) =
            validate_translation_invariants(&unit.source_text, &unit.final_text, unit.role)
        {
            violations.push(json!({
                "unit_id": unit.unit_id,
                "stage": stage,
                "scope_key": unit.scope_key,
                "group_key": unit.group_key,
                "unit_key": unit.unit_key,
                "role": unit.role,
                "reason": "translation_invariant_violation",
                "message": msg,
            }));
        }
    }

    if !violations.is_empty() {
        let count = violations.len();
        return Err(AttError::validation_with_details(
            "write_back_validation_failed",
            format!(
                "write-back aborted: {count} validation violation(s) detected at `{stage}`; no files were written"
            ),
            json!({
                "stage": stage,
                "violation_count": count,
                "violations": violations,
            }),
        ));
    }

    Ok(())
}

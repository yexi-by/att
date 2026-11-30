use std::path::{Path, PathBuf};

use clap::Args;
use serde_json::json;

use crate::adapter::{WriteBackInput, adapter_for, validate_isolated_target_root};
use crate::cli::{Cli, CommandOutput};
use crate::config::AppConfig;
use crate::db::Database;
use crate::error::{AttError, AttResult};
use crate::ir::{AdapterKind, ResolvedUnit, ResourceKind, RunCommand, RunStatus};
use crate::layout::{
    LayoutOptions, LayoutRules, WriteBackUnit, apply_write_back_layout_with_spans,
};

#[derive(Debug, Args)]
pub struct WriteBackArgs {
    /// Isolated target output directory
    #[arg(long)]
    pub out: PathBuf,

    /// Path to layout-rules.toml (v2)
    #[arg(long)]
    pub layout_rules: Option<PathBuf>,

    /// Disable punctuation symbol_repair pass
    #[arg(long)]
    pub no_symbol_repair: bool,

    /// Disable U+3000 continuation indent pass
    #[arg(long)]
    pub no_continuation_indent: bool,
}

pub fn run(cli: &Cli, args: &WriteBackArgs) -> AttResult<CommandOutput> {
    let mut db = Database::open_existing(&cli.db)?;
    let project = db.get_project()?;
    let (cfg, _) = AppConfig::load(cli.config.as_deref(), false)?;

    // 1. Strict isolation guard before loading/writing anything
    let source_must_be_dir = project.adapter == AdapterKind::RpgMaker;
    let (_canon_source, _resolved_target) = validate_isolated_target_root(
        Path::new(&project.source_root),
        &args.out,
        source_must_be_dir,
    )?;

    // 2. Load resolved units & protected spans
    let resolved_units = db.load_resolved_units(project.project_id)?;
    let spans_by_unit = db.load_unit_protected_spans(project.project_id)?;

    // 3. Load & validate LayoutRules in memory (zero DB/disk writes on exit 2)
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

    // 4. Apply layout (symbol_repair + text_layout)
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
    let units_total = final_units.len();

    // 5. Execute FormatAdapter::write_back & commit DB run metadata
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
        "last_write_back_at": last_write_back_at,
    });

    let warning_strings: Vec<String> = layout_warnings
        .iter()
        .map(|w| format!("{}: {}", w.code, w.message))
        .collect();

    let human = format!(
        "Wrote back {} unit(s) across {} file(s) (copied={}, fallback_source={}, layout_warnings={}) to {}",
        wb_report.units_written,
        wb_report.files_written,
        wb_report.files_copied,
        wb_report.units_fallback_source,
        warning_strings.len(),
        args.out.display()
    );

    let mut out = CommandOutput::new(data, human);
    out.warnings = warning_strings;
    Ok(out)
}

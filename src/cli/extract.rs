use std::path::{Path, PathBuf};

use clap::Args;
use serde_json::{Value, json};

use crate::adapter::rpg_maker::rules::{ExtractRules, MvDialogueRules, RpgMakerAdapterConfig};
use crate::adapter::{ExtractContext, adapter_for};
use crate::cli::{Cli, CommandOutput};
use crate::config::AppConfig;
use crate::db::Database;
use crate::error::{AttError, AttResult};
use crate::ir::{AdapterKind, EngineFlavor, ResourceKind, RunCommand, RunStatus, UnitStatus};
use crate::kernel::placeholders::{PlaceholderRules, compile_protected_spans_with_context};
use crate::language::{AdmissionConfig, admit_unit_source};

#[derive(Debug, Args)]
pub struct ExtractArgs {
    /// Path to extract-rules.toml (v2)
    #[arg(long)]
    pub rules: Option<PathBuf>,

    /// Path to mv-dialogue.toml (v2)
    #[arg(long)]
    pub dialogue_rules: Option<PathBuf>,

    /// Path to placeholders.toml (v2)
    #[arg(long)]
    pub placeholders: Option<PathBuf>,

    /// Reset patched units whose source_hash changed during re-extraction
    #[arg(long)]
    pub reset_changed_patched: bool,
}

pub fn run(cli: &Cli, args: &ExtractArgs) -> AttResult<CommandOutput> {
    let mut db = Database::open_existing(&cli.db)?;
    let project = db.get_project()?;
    let _cfg = AppConfig::load(cli.config.as_deref(), false)?;

    // 1. Validate CLI options against project adapter & flavor (zero DB writes on error)
    if project.adapter == AdapterKind::Jsonl {
        if args.rules.is_some() {
            return Err(AttError::validation(
                "unsupported_option",
                "`--rules` is only supported for `rpg_maker` projects",
            ));
        }
        if args.dialogue_rules.is_some() {
            return Err(AttError::validation(
                "unsupported_option",
                "`--dialogue-rules` is only supported for `rpg_maker` MV projects",
            ));
        }
    } else if project.engine_flavor != Some(EngineFlavor::Mv) && args.dialogue_rules.is_some() {
        return Err(AttError::validation(
            "dialogue_rules_not_supported",
            "`--dialogue-rules` is only supported for `rpg_maker` MV projects",
        ));
    }

    // 2. Parse & validate rule snapshots in memory (zero DB writes on error)
    let new_extract_rules_json: Option<Value> = match &args.rules {
        Some(path) => {
            let bytes = read_rule_file(path, "extract-rules")?;
            let parsed = ExtractRules::parse_toml_bytes(&bytes)?;
            Some(parsed.to_json_value()?)
        }
        None => None,
    };

    let effective_extract_rules_json: Option<Value> = match &new_extract_rules_json {
        Some(v) => Some(v.clone()),
        None => match db.get_resource(project.project_id, ResourceKind::ExtractRules)? {
            Some(res) => {
                let _ = ExtractRules::from_json_value(&res.content_json)?;
                Some(res.content_json)
            }
            None => None,
        },
    };

    let effective_adapter_config_json: String = match project.adapter {
        AdapterKind::Jsonl => "{}".to_string(),
        AdapterKind::RpgMaker => {
            let mut rpgm_cfg = RpgMakerAdapterConfig::parse_json(&project.adapter_config_json)?;
            if let Some(path) = &args.dialogue_rules {
                let bytes = read_rule_file(path, "mv-dialogue")?;
                let parsed = MvDialogueRules::parse_toml_bytes(&bytes)?;
                rpgm_cfg.mv_dialogue = if parsed.rule.is_empty() {
                    None
                } else {
                    Some(parsed)
                };
            }
            rpgm_cfg.to_json_string()?
        }
    };

    let new_placeholder_rules: Option<PlaceholderRules> = match &args.placeholders {
        Some(path) => {
            let bytes = read_rule_file(path, "placeholders")?;
            Some(PlaceholderRules::parse_toml_bytes(&bytes)?)
        }
        None => None,
    };

    let effective_placeholder_rules: Option<PlaceholderRules> = match &new_placeholder_rules {
        Some(r) => Some(r.clone()),
        None => match db.get_resource(project.project_id, ResourceKind::PlaceholderRules)? {
            Some(res) => Some(PlaceholderRules::from_json_value(&res.content_json)?),
            None => None,
        },
    };

    // 3. Run adapter extraction (validates source files & physical path collisions; zero DB writes)
    let adapter = adapter_for(project.adapter);
    let ctx = ExtractContext {
        source_root: Path::new(&project.source_root),
        engine_flavor: project.engine_flavor,
        adapter_config_json: &effective_adapter_config_json,
        extract_rules_json: effective_extract_rules_json.as_ref(),
        placeholder_rules: effective_placeholder_rules.as_ref(),
    };
    let mut extract_out = adapter.extract(&ctx)?;

    // 4. Compile protected spans (with existing unit_id for `unit_ids` selector) and language admission
    let existing_unit_ids = db.load_existing_unit_ids(project.project_id)?;
    let admission_cfg = AdmissionConfig::default();

    for scope in &mut extract_out.scopes {
        for group in &mut scope.groups {
            for unit in &mut group.units {
                let existing_uid = existing_unit_ids
                    .get(&(
                        scope.scope_key.clone(),
                        group.group_key.clone(),
                        unit.unit_key.clone(),
                    ))
                    .copied();
                let compiled = compile_protected_spans_with_context(
                    project.adapter,
                    unit,
                    &scope.scope_key,
                    group.kind,
                    effective_placeholder_rules.as_ref(),
                    existing_uid,
                    project.engine_flavor,
                )?;
                unit.protected_spans = compiled.spans;
                let admitted = admit_unit_source(
                    &project.source_lang,
                    &unit.source_text,
                    &unit.protected_spans,
                    &admission_cfg,
                );
                unit.initial_status = if admitted {
                    UnitStatus::Pending
                } else {
                    UnitStatus::Skipped
                };
            }
        }
    }

    // 5. All validation & extraction succeeded; commit resources, adapter_config, IR, and run audit
    let run_id = db.start_run(project.project_id, RunCommand::Extract, None, None)?;
    let commit_res = (|| -> AttResult<_> {
        if let Some(ref rules_val) = new_extract_rules_json {
            db.upsert_resource(project.project_id, ResourceKind::ExtractRules, rules_val)?;
        }
        if let Some(ref ph_rules) = new_placeholder_rules {
            db.upsert_resource(
                project.project_id,
                ResourceKind::PlaceholderRules,
                &ph_rules.to_json_value()?,
            )?;
        }
        if args.dialogue_rules.is_some()
            || extract_out.adapter_config_json != project.adapter_config_json
        {
            db.update_adapter_config(project.project_id, &extract_out.adapter_config_json)?;
        }

        let stats = db.reextract_ir(
            project.project_id,
            &extract_out.scopes,
            args.reset_changed_patched,
        )?;
        let stats_val = serde_json::to_value(&stats)?;
        db.finish_run(run_id, RunStatus::Completed, &stats_val, None)?;
        Ok(stats)
    })();

    let stats = match commit_res {
        Ok(s) => s,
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
        "adapter": project.adapter,
        "engine_flavor": project.engine_flavor,
        "scopes_total": stats.scopes_total,
        "groups_total": stats.groups_total,
        "units_total": stats.units_total,
        "inserted": stats.inserted,
        "unchanged": stats.unchanged,
        "changed_reset": stats.changed_reset,
        "changed_patched_flagged": stats.changed_patched_flagged,
        "deleted_units": stats.deleted_units,
        "pending": stats.pending,
        "skipped": stats.skipped,
        "translated": stats.translated,
        "patched": stats.patched,
        "rejected": stats.rejected,
    });

    let human = format!(
        "Extracted {} scope(s), {} group(s), {} unit(s) (inserted={}, unchanged={}, reset={}, deleted={}; pending={}, skipped={})",
        stats.scopes_total,
        stats.groups_total,
        stats.units_total,
        stats.inserted,
        stats.unchanged,
        stats.changed_reset,
        stats.deleted_units,
        stats.pending,
        stats.skipped
    );

    Ok(CommandOutput::new(data, human))
}

fn read_rule_file(path: &Path, label: &str) -> AttResult<Vec<u8>> {
    std::fs::read(path).map_err(|err| {
        AttError::fatal(
            "rule_read_failed",
            format!("failed to read {label} file `{}`: {err}", path.display()),
        )
    })
}

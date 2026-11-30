use std::io::Read;
use std::path::Path;

use clap::Args;

use crate::cli::{Cli, CommandOutput};
use crate::db::Database;
use crate::db::repo::PatchEntry;
use crate::error::{AttError, AttResult};
use crate::kernel::placeholders::validate_restored_patch_text;

#[derive(Debug, Args)]
pub struct PatchArgs {
    /// Target unit_id for single-unit patch mode
    #[arg(long)]
    pub unit_id: Option<i64>,

    /// Replacement translated_text for single-unit patch mode
    #[arg(long)]
    pub text: Option<String>,

    /// Expected SHA-256 source_hash optimistic lock for single-unit mode
    #[arg(long)]
    pub expected_source_hash: Option<String>,

    /// Batch patch file path, or `-` for stdin (JSON array or JSONL)
    #[arg(long)]
    pub input: Option<String>,

    /// Validate patches and locks inside a rolled-back transaction without committing
    #[arg(long)]
    pub dry_run: bool,
}

pub fn run(cli: &Cli, args: &PatchArgs) -> AttResult<CommandOutput> {
    if cli.config.is_some() {
        let _ = crate::config::AppConfig::load(cli.config.as_deref(), false)?;
    }

    let entries = parse_patch_entries(args)?;

    let mut db = Database::open_existing(&cli.db)?;
    let project = db.get_project()?;
    let report = db.apply_patches(
        project.project_id,
        &entries,
        args.dry_run,
        &|unit, restored_text| validate_restored_patch_text(&unit.protected_spans, restored_text),
    )?;

    let data = serde_json::to_value(&report)?;
    let human = if report.dry_run {
        format!(
            "Dry-run validated {} patch(es); transaction rolled back (0 applied)",
            report.validated
        )
    } else {
        format!("Applied {} patch(es)", report.applied)
    };

    Ok(CommandOutput::new(data, human))
}

fn parse_patch_entries(args: &PatchArgs) -> AttResult<Vec<PatchEntry>> {
    let has_single_fields =
        args.unit_id.is_some() || args.text.is_some() || args.expected_source_hash.is_some();

    if has_single_fields && args.input.is_some() {
        return Err(AttError::validation(
            "invalid_arguments",
            "cannot combine `--unit-id`/`--text` with `--input`",
        ));
    }
    if !has_single_fields && args.input.is_none() {
        return Err(AttError::validation(
            "invalid_arguments",
            "must specify either `--unit-id` with `--text`, or `--input <FILE|->`",
        ));
    }

    if let Some(input_spec) = &args.input {
        let raw = if input_spec == "-" {
            let mut buf = String::new();
            std::io::stdin().read_to_string(&mut buf)?;
            buf
        } else {
            std::fs::read_to_string(Path::new(input_spec))?
        };
        return parse_batch_payload(&raw);
    }

    let unit_id = args.unit_id.ok_or_else(|| {
        AttError::validation(
            "invalid_arguments",
            "`--unit-id` is required when `--text` or `--expected-source-hash` is provided",
        )
    })?;
    let translated_text = args.text.clone().ok_or_else(|| {
        AttError::validation(
            "invalid_arguments",
            "`--text` is required when `--unit-id` is provided",
        )
    })?;

    Ok(vec![PatchEntry {
        unit_id,
        translated_text,
        expected_source_hash: args.expected_source_hash.clone(),
        clear_review_flags: false,
    }])
}

pub fn parse_batch_payload(raw: &str) -> AttResult<Vec<PatchEntry>> {
    let trimmed = raw.trim_start();
    if trimmed.is_empty() {
        return Err(AttError::validation(
            "invalid_patch_input",
            "patch input is empty",
        ));
    }

    let entries: Vec<PatchEntry> = if trimmed.starts_with('[') {
        serde_json::from_str(trimmed).map_err(|err| {
            AttError::validation(
                "invalid_patch_input",
                format!("failed to parse patch JSON array: {err}"),
            )
        })?
    } else {
        let mut parsed = Vec::new();
        for (idx, line) in trimmed.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let entry: PatchEntry = serde_json::from_str(line).map_err(|err| {
                AttError::validation(
                    "invalid_patch_input",
                    format!("failed to parse patch JSONL line {}: {err}", idx + 1),
                )
            })?;
            parsed.push(entry);
        }
        parsed
    };

    if entries.is_empty() {
        return Err(AttError::validation(
            "invalid_patch_input",
            "patch batch contains zero entries",
        ));
    }

    Ok(entries)
}

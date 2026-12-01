use std::io::Read;
use std::path::Path;

use clap::Args;
use serde::Deserialize;

use crate::cli::{Cli, CommandOutput};
use crate::db::repo::{PatchActionKind, PatchEntry, PatchOperation, ResetToPendingFilter};
use crate::db::{Database, ProjectLock};
use crate::error::{AttError, AttResult};
use crate::ir::UnitStatus;
use crate::kernel::placeholders::validate_restored_patch_text_for_unit;

#[derive(Debug, Args)]
pub struct PatchArgs {
    /// 目标 unit_id（单条修补传 1 个；--reset-to-pending 模式下可重复指定）
    #[arg(long, num_args = 1..)]
    pub unit_id: Vec<i64>,

    /// 单单元修补模式的替换译文（translated_text）
    #[arg(long)]
    pub text: Option<String>,

    /// 单单元模式的预期 SHA-256 source_hash 乐观锁
    #[arg(long)]
    pub expected_source_hash: Option<String>,

    /// 单单元修补后清空 review_flags_json（否则自动重算审校标记）
    #[arg(long)]
    pub clear_review_flags: bool,

    /// 批量修补文件路径，或使用 `-` 从 stdin 读取（JSON 数组或 JSONL，支持 action="reset"）
    #[arg(long)]
    pub input: Option<String>,

    /// 按筛选条件将单元重置为 pending 以供局部重翻（至少需提供 1 个筛选条件）
    #[arg(long)]
    pub reset_to_pending: bool,

    /// 配合 --reset-to-pending 按精确 scope_key 筛选
    #[arg(long)]
    pub scope: Option<String>,

    /// 配合 --reset-to-pending 按 review_flags_json 中的审校标记筛选
    #[arg(long)]
    pub flag: Option<String>,

    /// 配合 --reset-to-pending 按单元状态筛选（仅允许 translated | patched | rejected，可重复）
    #[arg(long, value_enum, num_args = 1..)]
    pub status: Vec<UnitStatus>,

    /// 在回滚事务中校验修补/预演重置，不提交写入
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPatchBatchItem {
    unit_id: i64,
    #[serde(default)]
    action: PatchActionKind,
    #[serde(default)]
    translated_text: Option<String>,
    #[serde(default)]
    expected_source_hash: Option<String>,
    #[serde(default)]
    clear_review_flags: bool,
}

impl RawPatchBatchItem {
    fn into_operation(self) -> AttResult<PatchOperation> {
        match self.action {
            PatchActionKind::Patch => {
                let translated_text = self.translated_text.ok_or_else(|| {
                    AttError::validation(
                        "invalid_patch_input",
                        format!(
                            "patch entry for unit_id {} requires `translated_text`",
                            self.unit_id
                        ),
                    )
                })?;
                Ok(PatchOperation::Patch(PatchEntry {
                    unit_id: self.unit_id,
                    translated_text,
                    expected_source_hash: self.expected_source_hash,
                    clear_review_flags: self.clear_review_flags,
                }))
            }
            PatchActionKind::Reset => {
                if self.translated_text.is_some() {
                    return Err(AttError::validation(
                        "invalid_patch_input",
                        format!(
                            "reset entry for unit_id {} must not specify `translated_text`",
                            self.unit_id
                        ),
                    ));
                }
                Ok(PatchOperation::Reset {
                    unit_id: self.unit_id,
                    expected_source_hash: self.expected_source_hash,
                })
            }
        }
    }
}

pub fn run(cli: &Cli, args: &PatchArgs) -> AttResult<CommandOutput> {
    if cli.config.is_some() {
        let _ = crate::config::AppConfig::load(cli.config.as_deref(), false)?;
    }

    if args.reset_to_pending {
        return run_reset_to_pending(cli, args);
    }

    if args.scope.is_some() || args.flag.is_some() || !args.status.is_empty() {
        return Err(AttError::validation(
            "invalid_arguments",
            "`--scope`, `--flag`, and `--status` can only be used with `--reset-to-pending`",
        ));
    }

    let operations = parse_patch_operations(args)?;

    if !cli.db.is_file() {
        return Err(AttError::fatal(
            "db_not_found",
            format!("database not found: {}", cli.db.display()),
        ));
    }
    let _lock = ProjectLock::try_acquire(&cli.db)?;
    let mut db = Database::open_existing(&cli.db)?;
    let project = db.get_project()?;
    let report = db.apply_patch_operations(
        project.project_id,
        &operations,
        args.dry_run,
        &|unit, restored_text| {
            validate_restored_patch_text_for_unit(
                project.adapter,
                project.engine_flavor,
                Some(unit.kind),
                unit.role,
                Some(&unit.locator_json),
                &unit.source_text,
                &unit.protected_spans,
                restored_text,
            )
        },
    )?;

    let data = serde_json::to_value(&report)?;
    let human = if report.dry_run {
        format!(
            "Dry-run validated {} patch(es); transaction rolled back (0 applied)",
            report.validated
        )
    } else if report.reset > 0 {
        format!(
            "Applied {} patch operation(s) (patched={}, reset={})",
            report.applied, report.patched, report.reset
        )
    } else {
        format!("Applied {} patch(es)", report.applied)
    };

    Ok(CommandOutput::new(data, human))
}

fn run_reset_to_pending(cli: &Cli, args: &PatchArgs) -> AttResult<CommandOutput> {
    if args.input.is_some()
        || args.text.is_some()
        || args.expected_source_hash.is_some()
        || args.clear_review_flags
    {
        return Err(AttError::validation(
            "invalid_arguments",
            "`--reset-to-pending` cannot be combined with `--input`, `--text`, `--expected-source-hash`, or `--clear-review-flags`",
        ));
    }

    let filter = ResetToPendingFilter {
        unit_ids: args.unit_id.clone(),
        scope: args.scope.clone(),
        flag: args.flag.clone(),
        statuses: args.status.clone(),
    };

    let has_filter = !filter.unit_ids.is_empty()
        || filter.scope.is_some()
        || filter.flag.is_some()
        || !filter.statuses.is_empty();
    if !has_filter {
        return Err(AttError::validation(
            "missing_reset_filter",
            "at least one filter (`--unit-id`, `--scope`, `--flag`, or `--status`) is required for `--reset-to-pending`",
        ));
    }
    for &st in &filter.statuses {
        if !matches!(
            st,
            UnitStatus::Translated | UnitStatus::Patched | UnitStatus::Rejected
        ) {
            return Err(AttError::validation(
                "invalid_reset_status",
                format!(
                    "`--status {st}` is not allowed for `--reset-to-pending`; expected `translated`, `patched`, or `rejected`"
                ),
            ));
        }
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
    let report = db.reset_units_to_pending(project.project_id, &filter, args.dry_run)?;

    let data = serde_json::to_value(&report)?;
    let mut lines = if report.dry_run {
        vec![format!(
            "Dry-run matched {} unit(s) to reset to pending; transaction rolled back (0 reset)",
            report.matched
        )]
    } else {
        vec![format!("Reset {} unit(s) to pending", report.reset)]
    };

    for sample in &report.samples {
        let preview = sample
            .translated_text
            .as_deref()
            .unwrap_or(&sample.source_text)
            .replace('\n', "\\n");
        lines.push(format!(
            "  [{}] {} ({}:{}) {}",
            sample.unit_id, sample.status, sample.scope_key, sample.group_key, preview
        ));
    }
    if report.matched > report.samples.len() {
        lines.push(format!(
            "  ... showing {} of {} matched unit(s)",
            report.samples.len(),
            report.matched
        ));
    }

    Ok(CommandOutput::new(data, lines.join("\n")))
}

fn parse_patch_operations(args: &PatchArgs) -> AttResult<Vec<PatchOperation>> {
    let has_single_fields = !args.unit_id.is_empty()
        || args.text.is_some()
        || args.expected_source_hash.is_some()
        || args.clear_review_flags;

    if has_single_fields && args.input.is_some() {
        return Err(AttError::validation(
            "invalid_arguments",
            "cannot combine `--unit-id`/`--text`/`--clear-review-flags` with `--input`",
        ));
    }
    if !has_single_fields && args.input.is_none() {
        return Err(AttError::validation(
            "invalid_arguments",
            "must specify `--unit-id` with `--text`, `--input <FILE|->`, or `--reset-to-pending` with at least one filter",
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
        return parse_batch_operations(&raw);
    }

    if args.unit_id.is_empty() {
        return Err(AttError::validation(
            "invalid_arguments",
            "`--unit-id` is required when `--text`, `--expected-source-hash`, or `--clear-review-flags` is provided",
        ));
    }
    if args.unit_id.len() > 1 {
        return Err(AttError::validation(
            "invalid_arguments",
            "multiple `--unit-id` values are only supported with `--reset-to-pending`",
        ));
    }
    let unit_id = args.unit_id[0];
    let translated_text = args.text.clone().ok_or_else(|| {
        AttError::validation(
            "invalid_arguments",
            "`--text` is required when `--unit-id` is provided",
        )
    })?;

    Ok(vec![PatchOperation::Patch(PatchEntry {
        unit_id,
        translated_text,
        expected_source_hash: args.expected_source_hash.clone(),
        clear_review_flags: args.clear_review_flags,
    })])
}

pub fn parse_batch_operations(raw: &str) -> AttResult<Vec<PatchOperation>> {
    let trimmed = raw.trim_start();
    if trimmed.is_empty() {
        return Err(AttError::validation(
            "invalid_patch_input",
            "patch input is empty",
        ));
    }

    let raw_items: Vec<RawPatchBatchItem> = if trimmed.starts_with('[') {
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
            let item: RawPatchBatchItem = serde_json::from_str(line).map_err(|err| {
                AttError::validation(
                    "invalid_patch_input",
                    format!("failed to parse patch JSONL line {}: {err}", idx + 1),
                )
            })?;
            parsed.push(item);
        }
        parsed
    };

    if raw_items.is_empty() {
        return Err(AttError::validation(
            "invalid_patch_input",
            "patch batch contains zero entries",
        ));
    }

    raw_items
        .into_iter()
        .map(RawPatchBatchItem::into_operation)
        .collect()
}

pub fn parse_batch_payload(raw: &str) -> AttResult<Vec<PatchEntry>> {
    let ops = parse_batch_operations(raw)?;
    let mut entries = Vec::with_capacity(ops.len());
    for op in ops {
        match op {
            PatchOperation::Patch(entry) => entries.push(entry),
            PatchOperation::Reset { unit_id, .. } => {
                return Err(AttError::validation(
                    "invalid_patch_input",
                    format!(
                        "reset entry for unit_id {unit_id} is not supported by legacy parse_batch_payload"
                    ),
                ));
            }
        }
    }
    Ok(entries)
}

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::db::repo::UnitTranslationOutcome;
use crate::error::{AttError, AttResult};
use crate::ir::StoredProject;
use crate::kernel::batch::{
    ContextGroup, TaskBlock, TaskGroup, TaskUnit, compute_sliding_tail_with_overrides,
};
use crate::kernel::placeholders::{
    PlaceholderMismatch, validate_and_restore_llm_text_for_unit, validate_translation_invariants,
};
use crate::language::review_unit_translation;
use crate::llm::client::{LlmBatchResponse, LlmClient, LlmSemanticFailure, truncate_excerpt};
use crate::llm::prompt::StaticPromptPrefix;

const MAX_EXCERPT_CHARS: usize = 512;

#[derive(Debug, Clone)]
pub enum BlockValidationFailure {
    LlmSemantic(LlmSemanticFailure),
    UnitIdMismatch {
        missing_ids: Vec<i64>,
        extra_ids: Vec<i64>,
        duplicate_ids: Vec<i64>,
        raw_excerpt: String,
    },
    PlaceholderFailure {
        failures: Vec<(i64, PlaceholderMismatch)>,
        raw_excerpt: String,
    },
    InvariantFailure {
        failures: Vec<(i64, String)>,
        raw_excerpt: String,
    },
    TruncatedOutput {
        finish_reason: String,
        raw_excerpt: String,
    },
}

impl BlockValidationFailure {
    pub fn format_diagnostic(&self) -> String {
        match self {
            Self::LlmSemantic(f) => format!(
                "上次输出解析失败（`{}`: {}）。请严格输出合法 JSON：{{\"think\": \"<str>\", \"items\": [{{\"unit_id\": <int>, \"translation\": \"<str>\"}}]}}。",
                f.error_code, f.message
            ),
            Self::UnitIdMismatch {
                missing_ids,
                extra_ids,
                duplicate_ids,
                ..
            } => {
                let mut parts = Vec::new();
                if !missing_ids.is_empty() {
                    parts.push(format!("缺少目标 unit_id: {missing_ids:?}"));
                }
                if !extra_ids.is_empty() {
                    parts.push(format!(
                        "包含非目标 unit_id（只读上下文不可输出译文）: {extra_ids:?}"
                    ));
                }
                if !duplicate_ids.is_empty() {
                    parts.push(format!("重复出现 unit_id: {duplicate_ids:?}"));
                }
                format!(
                    "上次输出的 items 条目覆盖有误：{}。请对每个目标 unit_id 各输出一次译文。",
                    parts.join("；")
                )
            }
            Self::PlaceholderFailure { failures, .. } => {
                let mut lines = vec!["上次译文的占位符或包装标签校验未通过：".to_string()];
                for (uid, mm) in failures {
                    lines.push(format!("- unit_id {uid}: {}", mm.message));
                }
                lines.push(
                    "请等量保留所有不透明 ⟪...⟫ 占位符、保持内置控制符相对顺序（仅 %N 允许重排）、不要凭空新增控制符，并确保 ⟪wN⟫...⟪/wN⟫ 成对闭合、正确嵌套且内容不移出标签。"
                        .to_string(),
                );
                lines.join("\n")
            }
            Self::InvariantFailure { failures, .. } => {
                let mut lines = vec!["上次译文违反了格式硬不变量：".to_string()];
                for (uid, reason) in failures {
                    lines.push(format!("- unit_id {uid}: {reason}"));
                }
                lines.push(
                    "请确保非空原文输出非空有效译文、不含 \\r/\\0/BOM，且单行结构角色（speaker/choice/name/title/label）在原文无换行时不引入 \\n。"
                        .to_string(),
                );
                lines.join("\n")
            }
            Self::TruncatedOutput { finish_reason, .. } => format!(
                "上次模型输出因 `{finish_reason}` 提前截断，即便 JSON 被自动补全也可能导致译文缺失或截断。请精简 think 思考内容，确保在输出长度限制内完整返回每个目标 unit_id 的全部译文。"
            ),
        }
    }

    pub fn to_tier3_error_json(&self, target_unit_id: i64) -> Value {
        match self {
            Self::LlmSemantic(f) => json!({
                "tier": 3,
                "error_code": f.error_code,
                "message": f.message,
                "missing_tokens": [],
                "extra_tokens": [],
                "raw_response_excerpt": f.raw_excerpt,
            }),
            Self::UnitIdMismatch {
                missing_ids,
                extra_ids,
                duplicate_ids,
                raw_excerpt,
            } => json!({
                "tier": 3,
                "error_code": "unit_id_mismatch",
                "message": format!(
                    "unit_id {target_unit_id} batch coverage mismatch (missing={missing_ids:?}, extra={extra_ids:?}, duplicate={duplicate_ids:?})"
                ),
                "missing_tokens": [],
                "extra_tokens": [],
                "raw_response_excerpt": raw_excerpt,
            }),
            Self::PlaceholderFailure {
                failures,
                raw_excerpt,
            } => {
                let matched = failures
                    .iter()
                    .find(|(uid, _)| *uid == target_unit_id)
                    .or_else(|| failures.first());
                if let Some((uid, mm)) = matched {
                    json!({
                        "tier": 3,
                        "error_code": mm.error_code,
                        "message": format!("Unit {uid}: {}", mm.message),
                        "missing_tokens": mm.missing_tokens,
                        "extra_tokens": mm.extra_tokens,
                        "raw_response_excerpt": raw_excerpt,
                    })
                } else {
                    json!({
                        "tier": 3,
                        "error_code": "placeholder_mismatch",
                        "message": format!("Unit {target_unit_id} failed placeholder validation"),
                        "missing_tokens": [],
                        "extra_tokens": [],
                        "raw_response_excerpt": raw_excerpt,
                    })
                }
            }
            Self::InvariantFailure {
                failures,
                raw_excerpt,
            } => {
                let matched = failures
                    .iter()
                    .find(|(uid, _)| *uid == target_unit_id)
                    .or_else(|| failures.first());
                let message = if let Some((uid, reason)) = matched {
                    format!("Unit {uid}: {reason}")
                } else {
                    format!("Unit {target_unit_id} failed translation invariant validation")
                };
                json!({
                    "tier": 3,
                    "error_code": "translation_invariant_failed",
                    "message": message,
                    "missing_tokens": [],
                    "extra_tokens": [],
                    "raw_response_excerpt": raw_excerpt,
                })
            }
            Self::TruncatedOutput {
                finish_reason,
                raw_excerpt,
            } => json!({
                "tier": 3,
                "error_code": "truncated_output",
                "finish_reason": finish_reason,
                "message": format!(
                    "Unit {target_unit_id} response truncated abnormally (finish_reason={finish_reason})"
                ),
                "missing_tokens": [],
                "extra_tokens": [],
                "raw_response_excerpt": raw_excerpt,
            }),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FinishReasonOutcome {
    Normal,
    Truncated,
    ContentFiltered,
    OtherAbnormal,
}

fn classify_finish_reason(finish_reason: Option<&str>) -> FinishReasonOutcome {
    let Some(raw) = finish_reason.map(str::trim).filter(|s| !s.is_empty()) else {
        return FinishReasonOutcome::Normal;
    };
    let lower = raw.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "stop"
            | "completed"
            | "end_turn"
            | "stop_sequence"
            | "tool_calls"
            | "tool_use"
            | "function_call"
    ) {
        return FinishReasonOutcome::Normal;
    }
    if lower.contains("content_filter")
        || lower.contains("safety")
        || lower.contains("recitation")
        || lower.contains("prohibited")
        || lower.contains("blocklist")
    {
        return FinishReasonOutcome::ContentFiltered;
    }
    if lower == "length"
        || lower == "max_tokens"
        || lower == "max_output_tokens"
        || lower == "incomplete"
        || lower.starts_with("incomplete:")
        || lower.contains("length")
        || lower.contains("max_tokens")
        || lower.contains("max_output_tokens")
        || lower.contains("truncat")
    {
        return FinishReasonOutcome::Truncated;
    }
    FinishReasonOutcome::OtherAbnormal
}

/// 规范化工具调用参数中偶发的模型换行双转义（如 `\\n` / `\\r\\n`）。
///
/// 仅在保守前提全部成立时生效，避免误改原文自身含字面 `\n` 的条目或掩盖模型编造的未掩码控制符（如 `\n[2]`）：
/// 1. 掩码后原文 `masked_source` 含真实换行 `\n` 且不含字面 `\n`；
/// 2. 模型译文 `llm_output` 包含字面 `\n`；
/// 3. 逐字节扫描：仅当连续反斜杠数量为奇数，且紧随其后的 `n`（或 `r\n`）不紧跟 `[`（规避 `\n[id]`）时，
///    将末尾那一段 `\n` 或 `\r\n` 还原为真实换行 `\n`（保留前面成对的字面反斜杠）。
fn normalize_double_escaped_newlines<'a>(
    masked_source: &str,
    llm_output: &'a str,
) -> Cow<'a, str> {
    if !masked_source.contains('\n')
        || masked_source.contains("\\n")
        || !llm_output.contains("\\n")
    {
        return Cow::Borrowed(llm_output);
    }

    let bytes = llm_output.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0usize;
    let mut changed = false;

    while i < len {
        if bytes[i] == b'\\' {
            let bs_start = i;
            while i < len && bytes[i] == b'\\' {
                i += 1;
            }
            let bs_count = i - bs_start;
            if bs_count % 2 == 1 {
                if i + 3 <= len
                    && bytes[i] == b'r'
                    && bytes[i + 1] == b'\\'
                    && bytes[i + 2] == b'n'
                    && bytes.get(i + 3) != Some(&b'[')
                {
                    out.push_str(&llm_output[bs_start..bs_start + bs_count - 1]);
                    out.push('\n');
                    i += 3;
                    changed = true;
                    continue;
                }
                if i < len && bytes[i] == b'n' && bytes.get(i + 1) != Some(&b'[') {
                    out.push_str(&llm_output[bs_start..bs_start + bs_count - 1]);
                    out.push('\n');
                    i += 1;
                    changed = true;
                    continue;
                }
            }
            out.push_str(&llm_output[bs_start..i]);
        } else {
            let next_bs = llm_output[i..].find('\\').map(|rel| i + rel).unwrap_or(len);
            out.push_str(&llm_output[i..next_bs]);
            i = next_bs;
        }
    }

    if changed {
        Cow::Owned(out)
    } else {
        Cow::Borrowed(llm_output)
    }
}

pub fn validate_batch_response(
    project: &StoredProject,
    allowed_terms: &[String],
    target_units: &[&TaskUnit],
    response: &LlmBatchResponse,
    raw_text: &str,
) -> Result<Vec<UnitTranslationOutcome>, BlockValidationFailure> {
    validate_batch_response_with_finish_reason(
        project,
        allowed_terms,
        target_units,
        response,
        raw_text,
        None,
    )
}

pub fn validate_batch_response_with_finish_reason(
    project: &StoredProject,
    allowed_terms: &[String],
    target_units: &[&TaskUnit],
    response: &LlmBatchResponse,
    raw_text: &str,
    finish_reason: Option<&str>,
) -> Result<Vec<UnitTranslationOutcome>, BlockValidationFailure> {
    let raw_excerpt = truncate_excerpt(raw_text, MAX_EXCERPT_CHARS);

    let finish_outcome = classify_finish_reason(finish_reason);
    if finish_outcome == FinishReasonOutcome::Truncated {
        return Err(BlockValidationFailure::TruncatedOutput {
            finish_reason: finish_reason
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("length")
                .to_string(),
            raw_excerpt,
        });
    }

    let mut expected_by_id: HashMap<i64, &TaskUnit> = HashMap::with_capacity(target_units.len());
    for u in target_units {
        expected_by_id.insert(u.unit_id, *u);
    }

    let mut seen_ids: HashSet<i64> = HashSet::with_capacity(response.items.len());
    let mut duplicate_ids: Vec<i64> = Vec::new();
    let mut extra_ids: Vec<i64> = Vec::new();

    for item in &response.items {
        if !expected_by_id.contains_key(&item.unit_id) {
            extra_ids.push(item.unit_id);
        } else if !seen_ids.insert(item.unit_id) {
            duplicate_ids.push(item.unit_id);
        }
    }

    let mut missing_ids: Vec<i64> = Vec::new();
    for u in target_units {
        if !seen_ids.contains(&u.unit_id) {
            missing_ids.push(u.unit_id);
        }
    }

    if !missing_ids.is_empty() || !extra_ids.is_empty() || !duplicate_ids.is_empty() {
        return Err(BlockValidationFailure::UnitIdMismatch {
            missing_ids,
            extra_ids,
            duplicate_ids,
            raw_excerpt,
        });
    }

    let mut placeholder_failures: Vec<(i64, PlaceholderMismatch)> = Vec::new();
    let mut restored_items: Vec<(&TaskUnit, String)> = Vec::with_capacity(response.items.len());

    for item in &response.items {
        let unit = expected_by_id[&item.unit_id];
        let normalized_translation =
            normalize_double_escaped_newlines(&unit.masked_source, &item.translation);
        match validate_and_restore_llm_text_for_unit(
            project.adapter,
            project.engine_flavor,
            None,
            unit.role,
            None,
            &unit.masked_source,
            &unit.protected_spans,
            normalized_translation.as_ref(),
        ) {
            Ok(restored) => restored_items.push((unit, restored)),
            Err(mismatch) => placeholder_failures.push((item.unit_id, mismatch)),
        }
    }

    if !placeholder_failures.is_empty() {
        return Err(BlockValidationFailure::PlaceholderFailure {
            failures: placeholder_failures,
            raw_excerpt,
        });
    }

    let mut invariant_failures: Vec<(i64, String)> = Vec::new();
    for (unit, restored) in &restored_items {
        if let Err(reason) = validate_translation_invariants(&unit.source_text, restored, unit.role)
        {
            invariant_failures.push((unit.unit_id, reason));
        }
    }

    if !invariant_failures.is_empty() {
        return Err(BlockValidationFailure::InvariantFailure {
            failures: invariant_failures,
            raw_excerpt,
        });
    }

    let mut outcomes = Vec::with_capacity(restored_items.len());
    let extra_finish_flag = match finish_outcome {
        FinishReasonOutcome::ContentFiltered => Some("content_filtered"),
        FinishReasonOutcome::OtherAbnormal => Some("abnormal_finish_reason"),
        FinishReasonOutcome::Normal | FinishReasonOutcome::Truncated => None,
    };
    for (unit, restored) in restored_items {
        let mut review_flags = review_unit_translation(
            &project.source_lang,
            &project.target_lang,
            &unit.source_text,
            &restored,
            &unit.protected_spans,
            allowed_terms,
        );
        if let Some(flag) = extra_finish_flag
            && !review_flags.iter().any(|f| f == flag)
        {
            review_flags.push(flag.to_string());
        }
        outcomes.push(UnitTranslationOutcome::Translated {
            unit_id: unit.unit_id,
            translated_text: restored,
            review_flags,
        });
    }

    Ok(outcomes)
}

pub struct HealingContext<'a> {
    pub project: &'a StoredProject,
    pub allowed_terms: &'a [String],
    pub client: &'a LlmClient,
    pub static_prefix: &'a StaticPromptPrefix,
    pub tier1_max_retries: usize,
    pub sliding_window_groups: usize,
    pub cancel: &'a CancellationToken,
    pub outcome_tx: &'a mpsc::Sender<Vec<UnitTranslationOutcome>>,
}

impl<'a> HealingContext<'a> {
    async fn call_and_validate(
        &self,
        block: &TaskBlock,
        diagnostic: Option<&str>,
    ) -> AttResult<Result<Vec<UnitTranslationOutcome>, BlockValidationFailure>> {
        match self
            .client
            .translate_block(self.static_prefix, block, diagnostic, self.cancel)
            .await?
        {
            Ok(out) => {
                let target_units = block.target_units();
                Ok(validate_batch_response_with_finish_reason(
                    self.project,
                    self.allowed_terms,
                    &target_units,
                    &out.response,
                    &out.raw_text,
                    out.finish_reason.as_deref(),
                ))
            }
            Err(sem_err) => Ok(Err(BlockValidationFailure::LlmSemantic(sem_err))),
        }
    }

    async fn emit_outcomes(&self, outcomes: Vec<UnitTranslationOutcome>) -> AttResult<()> {
        if outcomes.is_empty() {
            return Ok(());
        }
        self.outcome_tx.send(outcomes).await.map_err(|_| {
            if self.cancel.is_cancelled() {
                AttError::Cancelled
            } else {
                AttError::fatal("channel_closed", "translation outcome receiver closed")
            }
        })
    }

    async fn heal_single_unit_after_first_failure(
        &self,
        single_unit_block: &TaskBlock,
        target_uid: i64,
        first_failure: BlockValidationFailure,
        local_translations: &mut HashMap<i64, String>,
    ) -> AttResult<()> {
        let final_failure = if self.tier1_max_retries > 0 {
            if self.cancel.is_cancelled() {
                return Err(AttError::Cancelled);
            }
            let diag = first_failure.format_diagnostic();
            match self
                .call_and_validate(single_unit_block, Some(&diag))
                .await?
            {
                Ok(outcomes) => {
                    record_local_translations(&outcomes, local_translations);
                    self.emit_outcomes(outcomes).await?;
                    return Ok(());
                }
                Err(retry_failure) => retry_failure,
            }
        } else {
            first_failure
        };

        // Tier 3：持久化结构化拒收记录
        let err_json = final_failure.to_tier3_error_json(target_uid);
        self.emit_outcomes(vec![UnitTranslationOutcome::Rejected {
            unit_id: target_uid,
            error_json: err_json,
        }])
        .await
    }
}

pub async fn execute_block_with_healing(
    ctx: &HealingContext<'_>,
    block: &TaskBlock,
) -> AttResult<()> {
    if ctx.cancel.is_cancelled() {
        return Err(AttError::Cancelled);
    }

    // 首次尝试
    let mut latest_failure = match ctx.call_and_validate(block, None).await? {
        Ok(outcomes) => {
            ctx.emit_outcomes(outcomes).await?;
            return Ok(());
        }
        Err(failure) => failure,
    };

    // Tier 1：块级诊断重试
    for _ in 0..ctx.tier1_max_retries {
        if ctx.cancel.is_cancelled() {
            return Err(AttError::Cancelled);
        }
        let diag = latest_failure.format_diagnostic();
        match ctx.call_and_validate(block, Some(&diag)).await? {
            Ok(outcomes) => {
                ctx.emit_outcomes(outcomes).await?;
                return Ok(());
            }
            Err(failure) => {
                latest_failure = failure;
            }
        }
    }

    // Tier 2 -> Tier 3：二分隔离与降级处理
    let mut local_translations: HashMap<i64, String> = HashMap::new();
    let initial_single_unit = block.target_groups.len() == 1 && block.target_units().len() == 1;

    split_and_heal_groups(
        ctx,
        block,
        &block.target_groups,
        &block.previous_context,
        initial_single_unit,
        Some(latest_failure),
        &mut local_translations,
    )
    .await
}

fn build_sub_block(
    template: &TaskBlock,
    previous_context: Vec<ContextGroup>,
    target_groups: Vec<TaskGroup>,
) -> TaskBlock {
    TaskBlock {
        block_index: template.block_index,
        scope_id: template.scope_id,
        scope_key: template.scope_key.clone(),
        scope_title: template.scope_title.clone(),
        scope_ordinal: template.scope_ordinal,
        previous_context,
        target_groups,
    }
}

fn record_local_translations(
    outcomes: &[UnitTranslationOutcome],
    local_translations: &mut HashMap<i64, String>,
) {
    for outcome in outcomes {
        if let UnitTranslationOutcome::Translated {
            unit_id,
            translated_text,
            ..
        } = outcome
        {
            local_translations.insert(*unit_id, translated_text.clone());
        }
    }
}

async fn split_and_heal_groups(
    ctx: &HealingContext<'_>,
    template: &TaskBlock,
    groups: &[TaskGroup],
    prev_context: &[ContextGroup],
    already_retried_single_unit: bool,
    initial_failure: Option<BlockValidationFailure>,
    local_translations: &mut HashMap<i64, String>,
) -> AttResult<()> {
    if ctx.cancel.is_cancelled() {
        return Err(AttError::Cancelled);
    }

    if groups.len() > 1 {
        let mid = groups.len() / 2;
        let left = &groups[..mid];
        let right = &groups[mid..];

        let left_block = build_sub_block(template, prev_context.to_vec(), left.to_vec());
        match ctx.call_and_validate(&left_block, None).await? {
            Ok(outcomes) => {
                record_local_translations(&outcomes, local_translations);
                ctx.emit_outcomes(outcomes).await?;
            }
            Err(left_failure) => {
                let left_target_ids = left_block.target_unit_ids();
                if left.len() == 1 && left_target_ids.len() == 1 {
                    ctx.heal_single_unit_after_first_failure(
                        &left_block,
                        left_target_ids[0],
                        left_failure,
                        local_translations,
                    )
                    .await?;
                } else {
                    Box::pin(split_and_heal_groups(
                        ctx,
                        template,
                        left,
                        prev_context,
                        false,
                        Some(left_failure),
                        local_translations,
                    ))
                    .await?;
                }
            }
        }

        let right_prev = compute_sliding_tail_with_overrides(
            prev_context,
            left,
            ctx.sliding_window_groups,
            local_translations,
        );
        let right_block = build_sub_block(template, right_prev.clone(), right.to_vec());
        match ctx.call_and_validate(&right_block, None).await? {
            Ok(outcomes) => {
                record_local_translations(&outcomes, local_translations);
                ctx.emit_outcomes(outcomes).await?;
            }
            Err(right_failure) => {
                let right_target_ids = right_block.target_unit_ids();
                if right.len() == 1 && right_target_ids.len() == 1 {
                    ctx.heal_single_unit_after_first_failure(
                        &right_block,
                        right_target_ids[0],
                        right_failure,
                        local_translations,
                    )
                    .await?;
                } else {
                    Box::pin(split_and_heal_groups(
                        ctx,
                        template,
                        right,
                        &right_prev,
                        false,
                        Some(right_failure),
                        local_translations,
                    ))
                    .await?;
                }
            }
        }

        return Ok(());
    }

    // 仅剩单个 Group -> 逐一隔离每个目标 Unit（若已单独重试过则直接进入 Tier 3）
    let Some(group) = groups.first() else {
        return Ok(());
    };
    let target_ids: Vec<i64> = group
        .units
        .iter()
        .filter(|u| u.is_target)
        .map(|u| u.unit_id)
        .collect();

    if already_retried_single_unit && target_ids.len() == 1 {
        let uid = target_ids[0];
        let failure = initial_failure.unwrap_or_else(|| {
            BlockValidationFailure::LlmSemantic(LlmSemanticFailure {
                error_code: "semantic_validation_failed",
                message: format!("Unit {uid} failed validation"),
                raw_excerpt: String::new(),
            })
        });
        let err_json = failure.to_tier3_error_json(uid);
        ctx.emit_outcomes(vec![UnitTranslationOutcome::Rejected {
            unit_id: uid,
            error_json: err_json,
        }])
        .await?;
        return Ok(());
    }

    for target_uid in target_ids {
        if ctx.cancel.is_cancelled() {
            return Err(AttError::Cancelled);
        }

        let isolated_units: Vec<TaskUnit> = group
            .units
            .iter()
            .map(|u| {
                let is_target = u.unit_id == target_uid;
                let translated_text = if is_target {
                    None
                } else {
                    local_translations
                        .get(&u.unit_id)
                        .cloned()
                        .or_else(|| u.translated_text.clone())
                };
                TaskUnit {
                    unit_id: u.unit_id,
                    unit_key: u.unit_key.clone(),
                    unit_ordinal: u.unit_ordinal,
                    role: u.role,
                    status: u.status,
                    source_text: u.source_text.clone(),
                    masked_source: u.masked_source.clone(),
                    protected_spans: u.protected_spans.clone(),
                    translated_text,
                    is_target,
                }
            })
            .collect();

        let isolated_group = TaskGroup {
            group_id: group.group_id,
            group_key: group.group_key.clone(),
            group_ordinal: group.group_ordinal,
            kind: group.kind,
            context_note: group.context_note.clone(),
            units: isolated_units,
        };
        let isolated_block = build_sub_block(template, prev_context.to_vec(), vec![isolated_group]);

        match ctx.call_and_validate(&isolated_block, None).await? {
            Ok(outcomes) => {
                record_local_translations(&outcomes, local_translations);
                ctx.emit_outcomes(outcomes).await?;
            }
            Err(unit_failure) => {
                ctx.heal_single_unit_after_first_failure(
                    &isolated_block,
                    target_uid,
                    unit_failure,
                    local_translations,
                )
                .await?;
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use crate::config::AppConfig;
    use crate::ir::{AdapterKind, EngineFlavor, GroupKind, UnitRole, UnitStatus};
    use crate::llm::client::LlmBatchItem;
    use crate::llm::prompt::{CharacterCardsFile, TermsFile};

    fn sample_project(adapter: AdapterKind, engine_flavor: Option<EngineFlavor>) -> StoredProject {
        StoredProject {
            project_id: 1,
            name: "healing-unit-test".to_string(),
            adapter,
            engine_flavor,
            source_lang: "ja".to_string(),
            target_lang: "zh-Hans".to_string(),
            source_root: "D:/dummy".to_string(),
            adapter_config_json: "{}".to_string(),
            created_at: "2026-01-01T00:00:00Z".to_string(),
            updated_at: "2026-01-01T00:00:00Z".to_string(),
            last_write_back_at: None,
        }
    }

    fn sample_unit(unit_id: i64, role: UnitRole, source_text: &str) -> TaskUnit {
        TaskUnit {
            unit_id,
            unit_key: format!("u{unit_id}"),
            unit_ordinal: unit_id as u32,
            role,
            status: UnitStatus::Pending,
            source_text: source_text.to_string(),
            masked_source: source_text.to_string(),
            protected_spans: Vec::new(),
            translated_text: None,
            is_target: true,
        }
    }

    async fn spawn_mock_chat_server<F>(handler: F) -> (String, tokio::task::JoinHandle<()>)
    where
        F: Fn(String) -> String + Send + Sync + 'static,
    {
        spawn_mock_chat_server_with_finish_reason(move |user_msg| {
            (handler(user_msg), "stop".to_string())
        })
        .await
    }

    async fn spawn_mock_chat_server_with_finish_reason<F>(
        handler: F,
    ) -> (String, tokio::task::JoinHandle<()>)
    where
        F: Fn(String) -> (String, String) + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handler = Arc::new(handler);
        let handle = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let handler = Arc::clone(&handler);
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 4096];
                    let header_end;
                    loop {
                        let n = match stream.read(&mut tmp).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => n,
                        };
                        buf.extend_from_slice(&tmp[..n]);
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            header_end = pos + 4;
                            break;
                        }
                    }
                    let headers = String::from_utf8_lossy(&buf[..header_end]);
                    let content_len: usize = headers
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    while buf.len() < header_end + content_len {
                        let n = match stream.read(&mut tmp).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => n,
                        };
                        buf.extend_from_slice(&tmp[..n]);
                    }
                    let req_body =
                        String::from_utf8_lossy(&buf[header_end..header_end + content_len]);
                    let req_json: Value = serde_json::from_str(&req_body).unwrap();
                    let user_content = req_json["messages"]
                        .as_array()
                        .and_then(|arr| arr.last())
                        .and_then(|m| m["content"].as_str())
                        .unwrap_or("")
                        .to_string();

                    let (content_str, finish_reason) = handler(user_content);
                    let resp_body = serde_json::to_string(&json!({
                        "id": "mock-healing",
                        "choices": [{
                            "index": 0,
                            "message": { "role": "assistant", "content": content_str },
                            "finish_reason": finish_reason
                        }]
                    }))
                    .unwrap();
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        resp_body.len(),
                        resp_body
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                });
            }
        });
        (format!("http://{addr}/v1/chat/completions"), handle)
    }

    fn build_mock_client(url: &str) -> LlmClient {
        let toml_cfg = format!(
            r#"
[llm.profiles.primary]
protocol = "chat_completions"
url = "{url}"
api_key = "mock-key"
model = "mock-model"
structured_outputs = "strict"
stream = false
max_transport_retries = 0
"#
        );
        let cfg: AppConfig = toml::from_str(&toml_cfg).unwrap();
        let (_, prof) = cfg.profile(Some("primary")).unwrap();
        LlmClient::new("primary", prof).unwrap()
    }

    #[test]
    fn validate_batch_response_catches_invariants_and_fabricated_controls() {
        let project = sample_project(AdapterKind::RpgMaker, Some(EngineFlavor::Mz));
        let u_speaker = sample_unit(1, UnitRole::Speaker, "アリス");
        let u_body = sample_unit(2, UnitRole::Body, "こんにちは");

        // 1. 单行角色含 \n 且非空原文输出空白 -> InvariantFailure
        let bad_inv = LlmBatchResponse {
            think: "ok".to_string(),
            items: vec![
                LlmBatchItem {
                    unit_id: 1,
                    translation: "爱丽\n丝".to_string(),
                },
                LlmBatchItem {
                    unit_id: 2,
                    translation: "   ".to_string(),
                },
            ],
        };
        let err = validate_batch_response(&project, &[], &[&u_speaker, &u_body], &bad_inv, "raw")
            .expect_err("must fail invariants");
        assert!(matches!(
            err,
            BlockValidationFailure::InvariantFailure { .. }
        ));
        let diag = err.format_diagnostic();
        assert!(diag.contains("硬不变量"));
        assert!(diag.contains("unit_id 1"));
        assert!(diag.contains("unit_id 2"));
        let t3 = err.to_tier3_error_json(1);
        assert_eq!(t3["error_code"], "translation_invariant_failed");

        // 2. 凭空编造 RPG Maker 内置控制符 -> PlaceholderFailure
        let bad_ctrl = LlmBatchResponse {
            think: "ok".to_string(),
            items: vec![
                LlmBatchItem {
                    unit_id: 1,
                    translation: "爱丽丝".to_string(),
                },
                LlmBatchItem {
                    unit_id: 2,
                    translation: "\\C[1]你好".to_string(),
                },
            ],
        };
        let err_ctrl =
            validate_batch_response(&project, &[], &[&u_speaker, &u_body], &bad_ctrl, "raw")
                .expect_err("must reject fabricated \\C[1] in RPG Maker");
        assert!(matches!(
            err_ctrl,
            BlockValidationFailure::PlaceholderFailure { .. }
        ));

        // 3. JSONL 项目允许普通文本出现 \C[1]
        let jsonl_project = sample_project(AdapterKind::Jsonl, None);
        assert!(
            validate_batch_response(
                &jsonl_project,
                &[],
                &[&u_speaker, &u_body],
                &bad_ctrl,
                "raw",
            )
            .is_ok()
        );
    }

    #[tokio::test]
    async fn tier2_single_unit_gets_one_diagnostic_retry_and_recovers_in_bisect_and_single_group() {
        // 场景 A：多 Group 二分到单条 Unit 首次失败（空译文 InvariantFailure），
        // 携带精准诊断重试 1 次后成功恢复！
        let u1_diag_seen = Arc::new(AtomicUsize::new(0));
        let u1_diag_cl = Arc::clone(&u1_diag_seen);

        let (url, handle) = spawn_mock_chat_server(move |user_msg| {
            let has_diag = user_msg.contains("## 诊断反馈");
            let json_part = user_msg.split("\n\n## 诊断反馈").next().unwrap();
            let payload: Value = serde_json::from_str(json_part).unwrap();
            let mut ids = Vec::new();
            for g in payload["target_groups"].as_array().unwrap() {
                for u in g["units"].as_array().unwrap() {
                    if let Some(uid) = u.get("unit_id").and_then(Value::as_i64) {
                        ids.push(uid);
                    }
                }
            }
            match (ids.as_slice(), has_diag) {
                // 整块 [1, 2]（初次与 Tier 1）均失败
                ([1, 2], _) => {
                    r#"{"think":"bad","items":[{"unit_id":1,"translation":""},{"unit_id":2,"translation":"第二句"}]}"#.to_string()
                }
                // Tier 2 左拆分 [1] 首次失败（空译文），触发单 Unit 诊断重试
                ([1], false) => {
                    r#"{"think":"empty","items":[{"unit_id":1,"translation":"   "}]}"#.to_string()
                }
                // Tier 2 左拆分 [1] 携带诊断重试 -> 恢复成功
                ([1], true) => {
                    assert!(user_msg.contains("硬不变量"));
                    u1_diag_cl.fetch_add(1, Ordering::SeqCst);
                    r#"{"think":"fixed","items":[{"unit_id":1,"translation":"第一句"}]}"#.to_string()
                }
                // Tier 2 右拆分 [2]：应收到来自 u1 诊断重试恢复的 previous_context
                ([2], false) => {
                    assert_eq!(
                        payload["previous_context"][0]["units"][0]["translated_text"],
                        "第一句"
                    );
                    r#"{"think":"ok","items":[{"unit_id":2,"translation":"第二句"}]}"#.to_string()
                }
                other => panic!("unexpected call: {other:?}"),
            }
        })
        .await;

        let project = sample_project(AdapterKind::RpgMaker, Some(EngineFlavor::Mz));
        let client = build_mock_client(&url);
        let static_prefix = StaticPromptPrefix::build(
            1,
            "ja",
            "zh-Hans",
            &CharacterCardsFile::default(),
            &TermsFile::default(),
        )
        .unwrap();
        let cancel = CancellationToken::new();
        let (tx, mut rx) = mpsc::channel(16);
        let ctx = HealingContext {
            project: &project,
            allowed_terms: &[],
            client: &client,
            static_prefix: &static_prefix,
            tier1_max_retries: 1,
            sliding_window_groups: 2,
            cancel: &cancel,
            outcome_tx: &tx,
        };
        let block = TaskBlock {
            block_index: 0,
            scope_id: 1,
            scope_key: "rpgm:data/Map001.json".to_string(),
            scope_title: "Map001".to_string(),
            scope_ordinal: 0,
            previous_context: Vec::new(),
            target_groups: vec![
                TaskGroup {
                    group_id: 1,
                    group_key: "g0".to_string(),
                    group_ordinal: 0,
                    kind: GroupKind::Dialogue,
                    context_note: String::new(),
                    units: vec![sample_unit(1, UnitRole::Body, "一番目")],
                },
                TaskGroup {
                    group_id: 2,
                    group_key: "g1".to_string(),
                    group_ordinal: 1,
                    kind: GroupKind::Dialogue,
                    context_note: String::new(),
                    units: vec![sample_unit(2, UnitRole::Body, "二番目")],
                },
            ],
        };

        execute_block_with_healing(&ctx, &block).await.unwrap();
        drop(tx);
        handle.abort();

        assert_eq!(u1_diag_seen.load(Ordering::SeqCst), 1);
        let mut translated = Vec::new();
        while let Some(batch) = rx.recv().await {
            for outcome in batch {
                if let UnitTranslationOutcome::Translated {
                    unit_id,
                    translated_text,
                    ..
                } = outcome
                {
                    translated.push((unit_id, translated_text));
                }
            }
        }
        assert_eq!(
            translated,
            vec![(1, "第一句".to_string()), (2, "第二句".to_string())]
        );

        // 场景 B：单 Group 逐 Unit 隔离时，单条 Speaker 首次输出含 \n，
        // 经 1 次精准诊断重试后成功恢复，并作为同组上下文传给后续 Body！
        let spk_diag_seen = Arc::new(AtomicUsize::new(0));
        let spk_diag_cl = Arc::clone(&spk_diag_seen);
        let (url2, handle2) = spawn_mock_chat_server(move |user_msg| {
            let has_diag = user_msg.contains("## 诊断反馈");
            let json_part = user_msg.split("\n\n## 诊断反馈").next().unwrap();
            let payload: Value = serde_json::from_str(json_part).unwrap();
            let units = payload["target_groups"][0]["units"].as_array().unwrap();
            let ids: Vec<i64> = units
                .iter()
                .filter_map(|u| u.get("unit_id").and_then(Value::as_i64))
                .collect();
            match (ids.as_slice(), has_diag) {
                ([10, 11], _) => {
                    r#"{"think":"bad","items":[{"unit_id":10,"translation":"爱丽\n丝"},{"unit_id":11,"translation":"早安"}]}"#.to_string()
                }
                ([10], false) => {
                    r#"{"think":"still_nl","items":[{"unit_id":10,"translation":"爱丽\n丝"}]}"#.to_string()
                }
                ([10], true) => {
                    assert!(user_msg.contains("speaker"));
                    spk_diag_cl.fetch_add(1, Ordering::SeqCst);
                    r#"{"think":"fixed","items":[{"unit_id":10,"translation":"爱丽丝"}]}"#.to_string()
                }
                ([11], false) => {
                    assert_eq!(units[0]["translated_text"], "爱丽丝");
                    r#"{"think":"ok","items":[{"unit_id":11,"translation":"早上好"}]}"#.to_string()
                }
                other => panic!("unexpected call in scenario B: {other:?}"),
            }
        })
        .await;

        let client2 = build_mock_client(&url2);
        let (tx2, mut rx2) = mpsc::channel(16);
        let ctx2 = HealingContext {
            project: &project,
            allowed_terms: &[],
            client: &client2,
            static_prefix: &static_prefix,
            tier1_max_retries: 1,
            sliding_window_groups: 2,
            cancel: &cancel,
            outcome_tx: &tx2,
        };
        let single_group_block = TaskBlock {
            block_index: 0,
            scope_id: 1,
            scope_key: "rpgm:data/Map001.json".to_string(),
            scope_title: "Map001".to_string(),
            scope_ordinal: 0,
            previous_context: Vec::new(),
            target_groups: vec![TaskGroup {
                group_id: 10,
                group_key: "g10".to_string(),
                group_ordinal: 0,
                kind: GroupKind::Dialogue,
                context_note: String::new(),
                units: vec![
                    sample_unit(10, UnitRole::Speaker, "アリス"),
                    sample_unit(11, UnitRole::Body, "おはよう"),
                ],
            }],
        };

        execute_block_with_healing(&ctx2, &single_group_block)
            .await
            .unwrap();
        drop(tx2);
        handle2.abort();

        assert_eq!(spk_diag_seen.load(Ordering::SeqCst), 1);
        let mut translated2 = Vec::new();
        while let Some(batch) = rx2.recv().await {
            for outcome in batch {
                if let UnitTranslationOutcome::Translated {
                    unit_id,
                    translated_text,
                    ..
                } = outcome
                {
                    translated2.push((unit_id, translated_text));
                }
            }
        }
        assert_eq!(
            translated2,
            vec![(10, "爱丽丝".to_string()), (11, "早上好".to_string())]
        );
    }

    #[test]
    fn validate_batch_response_handles_abnormal_finish_reasons() {
        let project = sample_project(AdapterKind::RpgMaker, Some(EngineFlavor::Mz));
        let u1 = sample_unit(1, UnitRole::Body, "こんにちは");
        let resp = LlmBatchResponse {
            think: "ok".to_string(),
            items: vec![LlmBatchItem {
                unit_id: 1,
                translation: "你好".to_string(),
            }],
        };

        // 正常结束原因（None / stop / completed / tool_calls 等）无额外告警
        for normal in [
            None,
            Some("stop"),
            Some("completed"),
            Some("end_turn"),
            Some("tool_calls"),
            Some("tool_use"),
        ] {
            let outcomes = validate_batch_response_with_finish_reason(
                &project,
                &[],
                &[&u1],
                &resp,
                "raw",
                normal,
            )
            .expect("normal finish_reason must pass");
            match &outcomes[0] {
                UnitTranslationOutcome::Translated { review_flags, .. } => {
                    assert!(review_flags.is_empty(), "normal={normal:?}");
                }
                other => panic!("unexpected outcome: {other:?}"),
            }
        }

        // 截断类结束原因（length / incomplete / incomplete:max_output_tokens）即使 JSON 合法也必须判失败进入自愈
        for trunc in ["length", "incomplete", "incomplete:max_output_tokens"] {
            let err = validate_batch_response_with_finish_reason(
                &project,
                &[],
                &[&u1],
                &resp,
                "raw",
                Some(trunc),
            )
            .expect_err("truncated finish_reason must trigger retryable failure");
            assert!(matches!(
                err,
                BlockValidationFailure::TruncatedOutput { .. }
            ));
            assert!(err.format_diagnostic().contains(trunc));
            let t3 = err.to_tier3_error_json(1);
            assert_eq!(t3["error_code"], "truncated_output");
            assert_eq!(t3["finish_reason"], trunc);
        }

        // 内容审查类结束原因（content_filter / incomplete:content_filter）不静默放行，附加 content_filtered 标记
        for cf in ["content_filter", "incomplete:content_filter"] {
            let outcomes = validate_batch_response_with_finish_reason(
                &project,
                &[],
                &[&u1],
                &resp,
                "raw",
                Some(cf),
            )
            .expect("content_filter with valid JSON passes with review flag");
            match &outcomes[0] {
                UnitTranslationOutcome::Translated { review_flags, .. } => {
                    assert!(
                        review_flags.contains(&"content_filtered".to_string()),
                        "cf={cf:?}, flags={review_flags:?}"
                    );
                }
                other => panic!("unexpected outcome: {other:?}"),
            }
        }

        // 其他异常结束原因附加 abnormal_finish_reason 标记
        let other_outcomes = validate_batch_response_with_finish_reason(
            &project,
            &[],
            &[&u1],
            &resp,
            "raw",
            Some("failed"),
        )
        .expect("other abnormal finish_reason must attach review flag");
        match &other_outcomes[0] {
            UnitTranslationOutcome::Translated { review_flags, .. } => {
                assert!(review_flags.contains(&"abnormal_finish_reason".to_string()));
            }
            other => panic!("unexpected outcome: {other:?}"),
        }
    }

    #[tokio::test]
    async fn healing_retries_and_bisects_on_length_truncation_and_flags_content_filter() {
        let diag_seen = Arc::new(AtomicUsize::new(0));
        let diag_cl = Arc::clone(&diag_seen);

        let (url, handle) = spawn_mock_chat_server_with_finish_reason(move |user_msg| {
            let has_diag = user_msg.contains("## 诊断反馈");
            let json_part = user_msg.split("\n\n## 诊断反馈").next().unwrap();
            let payload: Value = serde_json::from_str(json_part).unwrap();
            let mut ids = Vec::new();
            for g in payload["target_groups"].as_array().unwrap() {
                for u in g["units"].as_array().unwrap() {
                    if let Some(uid) = u.get("unit_id").and_then(Value::as_i64) {
                        ids.push(uid);
                    }
                }
            }
            match (ids.as_slice(), has_diag) {
                // 整块 [1, 2] 虽然 JSON 语法完整，但 finish_reason="length" -> 必须触发 Tier 1 重试与 Tier 2 二分
                ([1, 2], false) => (
                    r#"{"think":"long","items":[{"unit_id":1,"translation":"第一句"},{"unit_id":2,"translation":"第二"}]}"#
                        .to_string(),
                    "length".to_string(),
                ),
                ([1, 2], true) => {
                    assert!(user_msg.contains("length"));
                    diag_cl.fetch_add(1, Ordering::SeqCst);
                    (
                        r#"{"think":"still_long","items":[{"unit_id":1,"translation":"第一句"},{"unit_id":2,"translation":"第二"}]}"#
                            .to_string(),
                        "length".to_string(),
                    )
                }
                // 二分左半 [1]：正常 stop
                ([1], false) => (
                    r#"{"think":"ok","items":[{"unit_id":1,"translation":"第一句"}]}"#.to_string(),
                    "stop".to_string(),
                ),
                // 二分右半 [2]：content_filter -> 附加 content_filtered 审校标旗
                ([2], false) => (
                    r#"{"think":"ok","items":[{"unit_id":2,"translation":"第二句完整译文"}]}"#
                        .to_string(),
                    "content_filter".to_string(),
                ),
                other => panic!("unexpected call: {other:?}"),
            }
        })
        .await;

        let project = sample_project(AdapterKind::RpgMaker, Some(EngineFlavor::Mz));
        let client = build_mock_client(&url);
        let static_prefix = StaticPromptPrefix::build(
            1,
            "ja",
            "zh-Hans",
            &CharacterCardsFile::default(),
            &TermsFile::default(),
        )
        .unwrap();
        let cancel = CancellationToken::new();
        let (tx, mut rx) = mpsc::channel(16);
        let ctx = HealingContext {
            project: &project,
            allowed_terms: &[],
            client: &client,
            static_prefix: &static_prefix,
            tier1_max_retries: 1,
            sliding_window_groups: 2,
            cancel: &cancel,
            outcome_tx: &tx,
        };
        let block = TaskBlock {
            block_index: 0,
            scope_id: 1,
            scope_key: "rpgm:data/Map001.json".to_string(),
            scope_title: "Map001".to_string(),
            scope_ordinal: 0,
            previous_context: Vec::new(),
            target_groups: vec![
                TaskGroup {
                    group_id: 1,
                    group_key: "g0".to_string(),
                    group_ordinal: 0,
                    kind: GroupKind::Dialogue,
                    context_note: String::new(),
                    units: vec![sample_unit(1, UnitRole::Body, "一番目")],
                },
                TaskGroup {
                    group_id: 2,
                    group_key: "g1".to_string(),
                    group_ordinal: 1,
                    kind: GroupKind::Dialogue,
                    context_note: String::new(),
                    units: vec![sample_unit(2, UnitRole::Body, "二番目")],
                },
            ],
        };

        execute_block_with_healing(&ctx, &block).await.unwrap();
        drop(tx);
        handle.abort();

        assert_eq!(diag_seen.load(Ordering::SeqCst), 1);
        let mut results = Vec::new();
        while let Some(batch) = rx.recv().await {
            for outcome in batch {
                if let UnitTranslationOutcome::Translated {
                    unit_id,
                    translated_text,
                    review_flags,
                } = outcome
                {
                    results.push((unit_id, translated_text, review_flags));
                }
            }
        }
        assert_eq!(results.len(), 2);
        assert_eq!(results[0], (1, "第一句".to_string(), Vec::new()));
        assert_eq!(
            results[1],
            (
                2,
                "第二句完整译文".to_string(),
                vec!["content_filtered".to_string()]
            )
        );

        // 单条 Unit 持续 incomplete 截断 -> 落入 Tier 3 Rejected（error_code = truncated_output）
        let (url_rej, handle_rej) = spawn_mock_chat_server_with_finish_reason(|_| {
            (
                r#"{"think":"cut","items":[{"unit_id":9,"translation":"截断一半"}]}"#.to_string(),
                "incomplete:max_output_tokens".to_string(),
            )
        })
        .await;
        let client_rej = build_mock_client(&url_rej);
        let (tx_rej, mut rx_rej) = mpsc::channel(8);
        let ctx_rej = HealingContext {
            project: &project,
            allowed_terms: &[],
            client: &client_rej,
            static_prefix: &static_prefix,
            tier1_max_retries: 1,
            sliding_window_groups: 0,
            cancel: &cancel,
            outcome_tx: &tx_rej,
        };
        let single_block = TaskBlock {
            block_index: 0,
            scope_id: 1,
            scope_key: "rpgm:data/Map001.json".to_string(),
            scope_title: "Map001".to_string(),
            scope_ordinal: 0,
            previous_context: Vec::new(),
            target_groups: vec![TaskGroup {
                group_id: 9,
                group_key: "g9".to_string(),
                group_ordinal: 0,
                kind: GroupKind::Dialogue,
                context_note: String::new(),
                units: vec![sample_unit(9, UnitRole::Body, "とても長い文章")],
            }],
        };

        execute_block_with_healing(&ctx_rej, &single_block)
            .await
            .unwrap();
        drop(tx_rej);
        handle_rej.abort();

        let batch = rx_rej.recv().await.expect("expected rejected outcome");
        match &batch[0] {
            UnitTranslationOutcome::Rejected {
                unit_id,
                error_json,
            } => {
                assert_eq!(*unit_id, 9);
                assert_eq!(error_json["error_code"], "truncated_output");
                assert_eq!(error_json["finish_reason"], "incomplete:max_output_tokens");
            }
            other => panic!("expected Rejected, got {other:?}"),
        }
    }

    #[test]
    fn validate_batch_response_normalizes_double_escaped_newlines_conservatively() {
        use crate::ir::ProtectedSpan;

        let project = sample_project(AdapterKind::RpgMaker, Some(EngineFlavor::Mz));

        // 1. 多行 RPG Maker 条目含受保护控制符 \n[1]（掩码为 ⟪n1⟫），模型把换行双转义为字面 \n 或 \r\n：
        //    应还原为真实换行，同时完整还原 \n[1]，且不触发 unexpected_script。
        let mut u_multiline = sample_unit(1, UnitRole::Body, "「\\n[1]さん\n\u{3000}おはよう\n\u{3000}元気？」");
        u_multiline.masked_source = "「⟪n1⟫さん\n\u{3000}おはよう\n\u{3000}元気？」".to_string();
        u_multiline.protected_spans = vec![ProtectedSpan::Opaque {
            token: "⟪n1⟫".to_string(),
            original: "\\n[1]".to_string(),
            start_byte: "「".len(),
            end_byte: "「".len() + "\\n[1]".len(),
        }];

        let resp_ok = LlmBatchResponse {
            think: "ok".to_string(),
            items: vec![LlmBatchItem {
                unit_id: 1,
                translation: "「⟪n1⟫先生\\n\u{3000}早上好\\r\\n\u{3000}精神吗？」".to_string(),
            }],
        };
        let outcomes = validate_batch_response(&project, &[], &[&u_multiline], &resp_ok, "raw")
            .expect("double-escaped newlines should be normalized");
        match &outcomes[0] {
            UnitTranslationOutcome::Translated {
                translated_text,
                review_flags,
                ..
            } => {
                assert_eq!(translated_text, "「\\n[1]先生\n\u{3000}早上好\n\u{3000}精神吗？」");
                assert!(
                    review_flags.is_empty(),
                    "normalized newline must not trigger unexpected_script: {review_flags:?}"
                );
            }
            other => panic!("unexpected outcome: {other:?}"),
        }

        // 2. 偶数个反斜杠（\\n）不误替换；单行原文不误替换；原文含字面 \n 不误替换。
        assert_eq!(
            normalize_double_escaped_newlines("行1\n行2", "甲\\\\n乙\\n丙").as_ref(),
            "甲\\\\n乙\n丙"
        );
        assert_eq!(
            normalize_double_escaped_newlines("単一行", "单行\\n测试").as_ref(),
            "单行\\n测试"
        );
        assert_eq!(
            normalize_double_escaped_newlines("説明\\n付き\n二行目", "说明\\n附带\\n第二行")
                .as_ref(),
            "说明\\n附带\\n第二行"
        );

        // 3. 模型在多行条目中凭空编造未掩码的 \n[2]：不应被误转成换行，仍须被内置控制符重扫拦截。
        let u_plain_multi = sample_unit(2, UnitRole::Body, "こんにちは\n世界");
        let resp_hallucinated = LlmBatchResponse {
            think: "bad".to_string(),
            items: vec![LlmBatchItem {
                unit_id: 2,
                translation: "你好\\n[2]\\n世界".to_string(),
            }],
        };
        let err = validate_batch_response(
            &project,
            &[],
            &[&u_plain_multi],
            &resp_hallucinated,
            "raw",
        )
        .expect_err("hallucinated \\n[2] must still be rejected");
        assert!(matches!(err, BlockValidationFailure::PlaceholderFailure { .. }));
    }
}

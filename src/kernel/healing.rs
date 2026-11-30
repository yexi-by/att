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
use crate::kernel::placeholders::{PlaceholderMismatch, validate_and_restore_llm_text};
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
}

impl BlockValidationFailure {
    pub fn format_diagnostic(&self) -> String {
        match self {
            Self::LlmSemantic(f) => format!(
                "Previous output failed with `{}`: {}. Output strictly valid JSON matching {{\"think\": str, \"items\": [{{\"unit_id\": int, \"translation\": str}}]}}.",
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
                    parts.push(format!("missing required unit_id(s): {missing_ids:?}"));
                }
                if !extra_ids.is_empty() {
                    parts.push(format!(
                        "unexpected unit_id(s) not in target_groups (do not translate context units): {extra_ids:?}"
                    ));
                }
                if !duplicate_ids.is_empty() {
                    parts.push(format!("duplicate unit_id(s) in items: {duplicate_ids:?}"));
                }
                format!(
                    "Previous items coverage error: {}. Return each target unit_id exactly once.",
                    parts.join("; ")
                )
            }
            Self::PlaceholderFailure { failures, .. } => {
                let mut lines = vec![
                    "Previous translation violated protected placeholder constraints:".to_string(),
                ];
                for (uid, mm) in failures {
                    lines.push(format!("- unit_id {uid}: {}", mm.message));
                }
                lines.push(
                    "Preserve all opaque ⟪...⟫ tokens with exact counts and keep ⟪wN⟫...⟪/wN⟫ pairs strictly well-nested."
                        .to_string(),
                );
                lines.join("\n")
            }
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
        }
    }
}

pub fn validate_batch_response(
    project: &StoredProject,
    allowed_terms: &[String],
    target_units: &[&TaskUnit],
    response: &LlmBatchResponse,
    raw_text: &str,
) -> Result<Vec<UnitTranslationOutcome>, BlockValidationFailure> {
    let raw_excerpt = truncate_excerpt(raw_text, MAX_EXCERPT_CHARS);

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
        match validate_and_restore_llm_text(
            &unit.masked_source,
            &unit.protected_spans,
            &item.translation,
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

    let mut outcomes = Vec::with_capacity(restored_items.len());
    for (unit, restored) in restored_items {
        let review_flags = review_unit_translation(
            &project.source_lang,
            &project.target_lang,
            &unit.source_text,
            &restored,
            &unit.protected_spans,
            allowed_terms,
        );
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
                Ok(validate_batch_response(
                    self.project,
                    self.allowed_terms,
                    &target_units,
                    &out.response,
                    &out.raw_text,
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
}

pub async fn execute_block_with_healing(
    ctx: &HealingContext<'_>,
    block: &TaskBlock,
) -> AttResult<()> {
    if ctx.cancel.is_cancelled() {
        return Err(AttError::Cancelled);
    }

    // Initial attempt
    let mut latest_failure = match ctx.call_and_validate(block, None).await? {
        Ok(outcomes) => {
            ctx.emit_outcomes(outcomes).await?;
            return Ok(());
        }
        Err(failure) => failure,
    };

    // Tier 1: Block-level diagnostic retry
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

    // Tier 2 -> Tier 3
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
                let left_single_unit =
                    left.len() == 1 && left[0].units.iter().filter(|u| u.is_target).count() == 1;
                Box::pin(split_and_heal_groups(
                    ctx,
                    template,
                    left,
                    prev_context,
                    left_single_unit,
                    Some(left_failure),
                    local_translations,
                ))
                .await?;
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
                let right_single_unit =
                    right.len() == 1 && right[0].units.iter().filter(|u| u.is_target).count() == 1;
                Box::pin(split_and_heal_groups(
                    ctx,
                    template,
                    right,
                    &right_prev,
                    right_single_unit,
                    Some(right_failure),
                    local_translations,
                ))
                .await?;
            }
        }

        return Ok(());
    }

    // Single Group remaining -> isolate each target Unit (or go straight to Tier 3 if already retried alone)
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
                // Tier 3: persist structured rejection
                let err_json = unit_failure.to_tier3_error_json(target_uid);
                ctx.emit_outcomes(vec![UnitTranslationOutcome::Rejected {
                    unit_id: target_uid,
                    error_json: err_json,
                }])
                .await?;
            }
        }
    }

    Ok(())
}

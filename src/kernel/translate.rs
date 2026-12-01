use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;

use futures_util::stream::{FuturesUnordered, StreamExt};
use serde::Serialize;
use serde_json::json;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::config::{AppConfig, ReasoningEffort};
use crate::db::Database;
use crate::db::repo::UnitTranslationOutcome;
use crate::error::{AttError, AttResult};
use crate::ir::{RunCommand, RunStatus};
use crate::kernel::batch::{BatchPlanOptions, TaskBlock, build_task_blocks};
use crate::kernel::healing::{HealingContext, execute_block_with_healing};
use crate::llm::client::LlmClient;
use crate::llm::prompt::{
    StaticPromptPrefix, build_allowed_terms, load_or_update_translation_resources,
};

#[derive(Debug, Clone, Default)]
pub struct TranslateOptions {
    pub profile_name: Option<String>,
    pub model: Option<String>,
    pub reasoning_effort: Option<ReasoningEffort>,
    pub terms_path: Option<PathBuf>,
    pub cards_path: Option<PathBuf>,
    pub retry_rejected: bool,
    pub overwrite_patched: bool,
    pub limit: Option<usize>,
    pub fail_on_rejected: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct TranslateReport {
    pub run_id: i64,
    pub profile: String,
    pub model: String,
    pub status: RunStatus,
    pub blocks_total: usize,
    pub blocks_completed: usize,
    pub units_targeted: usize,
    pub units_translated: usize,
    pub units_rejected: usize,
    pub review_flagged: usize,
}

pub async fn run_translate(
    db: &mut Database,
    cfg: &AppConfig,
    options: &TranslateOptions,
    cancel: CancellationToken,
) -> AttResult<TranslateReport> {
    let (profile_name, profile) = cfg.resolve_translation_profile(
        options.profile_name.as_deref(),
        options.model.as_deref(),
        options.reasoning_effort,
    )?;
    let client = LlmClient::new(&profile_name, &profile)?;
    run_translate_with_client(db, cfg, options, client, cancel).await
}

pub async fn run_translate_with_client(
    db: &mut Database,
    cfg: &AppConfig,
    options: &TranslateOptions,
    client: LlmClient,
    cancel: CancellationToken,
) -> AttResult<TranslateReport> {
    let project = Arc::new(db.get_project()?);
    let (profile_name, profile) = cfg.profile(options.profile_name.as_deref())?;
    let active_model = client.model().to_string();

    let (terms, cards) = load_or_update_translation_resources(
        db,
        project.project_id,
        options.terms_path.as_deref(),
        options.cards_path.as_deref(),
    )?;

    let static_prefix = Arc::new(StaticPromptPrefix::build(
        project.project_id,
        &project.source_lang,
        &project.target_lang,
        &cards,
        &terms,
    )?);
    let allowed_terms = Arc::new(build_allowed_terms(&project.target_lang, &terms, &cards));

    let scopes = db.load_stored_scopes(project.project_id)?;
    let batch_opts = BatchPlanOptions {
        retry_rejected: options.retry_rejected,
        overwrite_patched: options.overwrite_patched,
        limit: options.limit,
        target_task_user_message_characters: cfg.translation.target_task_user_message_characters,
        sliding_window_groups: cfg.translation.sliding_window_groups,
    };
    let blocks = build_task_blocks(&scopes, &batch_opts)?;
    let blocks_total = blocks.len();
    let units_targeted: usize = blocks.iter().map(|b| b.target_unit_ids().len()).sum();

    let run_id = db.start_run(
        project.project_id,
        RunCommand::Translate,
        Some(&profile_name),
        Some(&active_model),
    )?;

    if blocks.is_empty() {
        let stats_json = json!({
            "blocks_total": 0,
            "blocks_completed": 0,
            "units_targeted": 0,
            "units_translated": 0,
            "units_rejected": 0,
            "review_flagged": 0,
        });
        db.finish_run(run_id, RunStatus::Completed, &stats_json, None)?;

        let report = TranslateReport {
            run_id,
            profile: profile_name,
            model: active_model,
            status: RunStatus::Completed,
            blocks_total: 0,
            blocks_completed: 0,
            units_targeted: 0,
            units_translated: 0,
            units_rejected: 0,
            review_flagged: 0,
        };

        if options.fail_on_rejected {
            let final_stats = db.status_stats(project.project_id)?;
            if final_stats.counts_by_status.rejected > 0 {
                return Err(AttError::fatal_with_details(
                    "rejected_units_remain",
                    format!(
                        "{} unit(s) remain in rejected status",
                        final_stats.counts_by_status.rejected
                    ),
                    serde_json::to_value(&report)?,
                ));
            }
        }
        return Ok(report);
    }

    let client = Arc::new(client);
    let max_concurrent = profile.max_concurrent_requests.max(1);
    let (tx, mut rx) = mpsc::channel::<Vec<UnitTranslationOutcome>>(max_concurrent * 4);

    let serialize_per_scope = cfg.translation.sliding_window_groups > 0;
    let mut pending_blocks: VecDeque<TaskBlock> = blocks.into();
    let mut in_flight_scopes: HashSet<i64> = HashSet::new();
    let mut workers = FuturesUnordered::new();
    let mut translated_cache: HashMap<i64, String> = HashMap::new();

    let mut blocks_completed: usize = 0;
    let mut units_translated: usize = 0;
    let mut units_rejected: usize = 0;
    let mut review_flagged: usize = 0;

    let spawn_block = |mut block: TaskBlock,
                       cache: &HashMap<i64, String>,
                       project: Arc<crate::ir::StoredProject>,
                       allowed_terms: Arc<Vec<String>>,
                       client: Arc<LlmClient>,
                       static_prefix: Arc<StaticPromptPrefix>,
                       tier1_max_retries: usize,
                       sliding_window_groups: usize,
                       cancel: CancellationToken,
                       tx: mpsc::Sender<Vec<UnitTranslationOutcome>>| {
        let scope_id = block.scope_id;
        if !cache.is_empty() {
            for cg in &mut block.previous_context {
                for cu in &mut cg.units {
                    if let Some(tr) = cache.get(&cu.unit_id) {
                        cu.translation = Some(tr.clone());
                    }
                }
            }
        }
        async move {
            let ctx = HealingContext {
                project: &project,
                allowed_terms: &allowed_terms,
                client: &client,
                static_prefix: &static_prefix,
                tier1_max_retries,
                sliding_window_groups,
                cancel: &cancel,
                outcome_tx: &tx,
            };
            let res = execute_block_with_healing(&ctx, &block).await;
            (scope_id, res)
        }
    };

    while workers.len() < max_concurrent
        && !cancel.is_cancelled()
        && let Some(block) =
            pop_next_eligible_block(&mut pending_blocks, &in_flight_scopes, serialize_per_scope)
    {
        if serialize_per_scope {
            in_flight_scopes.insert(block.scope_id);
        }
        workers.push(spawn_block(
            block,
            &translated_cache,
            Arc::clone(&project),
            Arc::clone(&allowed_terms),
            Arc::clone(&client),
            Arc::clone(&static_prefix),
            cfg.translation.tier1_max_retries,
            cfg.translation.sliding_window_groups,
            cancel.clone(),
            tx.clone(),
        ));
    }

    let mut fatal_error: Option<AttError> = None;
    let mut was_cancelled = cancel.is_cancelled();

    while !workers.is_empty() && !was_cancelled && fatal_error.is_none() {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                was_cancelled = true;
            }
            maybe_outcomes = rx.recv() => {
                if let Some(outcomes) = maybe_outcomes {
                    apply_and_tally(
                        db,
                        project.project_id,
                        &outcomes,
                        &mut translated_cache,
                        &mut units_translated,
                        &mut units_rejected,
                        &mut review_flagged,
                    )?;
                }
            }
            worker_res = workers.next() => {
                while let Ok(outcomes) = rx.try_recv() {
                    apply_and_tally(
                        db,
                        project.project_id,
                        &outcomes,
                        &mut translated_cache,
                        &mut units_translated,
                        &mut units_rejected,
                        &mut review_flagged,
                    )?;
                }
                if let Some((finished_scope_id, res)) = worker_res {
                    if serialize_per_scope {
                        in_flight_scopes.remove(&finished_scope_id);
                    }
                    match res {
                        Ok(()) => {
                            blocks_completed += 1;
                            while workers.len() < max_concurrent
                                && !cancel.is_cancelled()
                                && let Some(next_block) = pop_next_eligible_block(
                                    &mut pending_blocks,
                                    &in_flight_scopes,
                                    serialize_per_scope,
                                )
                            {
                                if serialize_per_scope {
                                    in_flight_scopes.insert(next_block.scope_id);
                                }
                                workers.push(spawn_block(
                                    next_block,
                                    &translated_cache,
                                    Arc::clone(&project),
                                    Arc::clone(&allowed_terms),
                                    Arc::clone(&client),
                                    Arc::clone(&static_prefix),
                                    cfg.translation.tier1_max_retries,
                                    cfg.translation.sliding_window_groups,
                                    cancel.clone(),
                                    tx.clone(),
                                ));
                            }
                        }
                        Err(AttError::Cancelled) => {
                            was_cancelled = true;
                        }
                        Err(err) => {
                            fatal_error = Some(err);
                        }
                    }
                }
            }
        }
    }

    // 先释放活跃中的异步任务与发送端句柄，再排空缓冲的结果队列。
    drop(workers);
    drop(tx);

    while let Ok(outcomes) = rx.try_recv() {
        apply_and_tally(
            db,
            project.project_id,
            &outcomes,
            &mut translated_cache,
            &mut units_translated,
            &mut units_rejected,
            &mut review_flagged,
        )?;
    }

    let stats_json = json!({
        "blocks_total": blocks_total,
        "blocks_completed": blocks_completed,
        "units_targeted": units_targeted,
        "units_translated": units_translated,
        "units_rejected": units_rejected,
        "review_flagged": review_flagged,
    });

    if was_cancelled || cancel.is_cancelled() {
        db.finish_run(
            run_id,
            RunStatus::Cancelled,
            &stats_json,
            Some("cancelled by SIGINT"),
        )?;
        return Err(AttError::Cancelled);
    }

    if let Some(err) = fatal_error {
        db.finish_run(
            run_id,
            RunStatus::Failed,
            &stats_json,
            Some(&err.to_string()),
        )?;
        return Err(err);
    }

    let final_run_status = if units_rejected > 0 {
        RunStatus::Partial
    } else {
        RunStatus::Completed
    };
    let error_summary = if units_rejected > 0 {
        Some(format!("{units_rejected} unit(s) rejected in Tier 3"))
    } else {
        None
    };

    db.finish_run(
        run_id,
        final_run_status,
        &stats_json,
        error_summary.as_deref(),
    )?;

    let report = TranslateReport {
        run_id,
        profile: profile_name,
        model: active_model,
        status: final_run_status,
        blocks_total,
        blocks_completed,
        units_targeted,
        units_translated,
        units_rejected,
        review_flagged,
    };

    if options.fail_on_rejected {
        let final_stats = db.status_stats(project.project_id)?;
        if final_stats.counts_by_status.rejected > 0 {
            return Err(AttError::fatal_with_details(
                "rejected_units_remain",
                format!(
                    "{} unit(s) remain in rejected status",
                    final_stats.counts_by_status.rejected
                ),
                serde_json::to_value(&report)?,
            ));
        }
    }

    Ok(report)
}

fn pop_next_eligible_block(
    pending_blocks: &mut VecDeque<TaskBlock>,
    in_flight_scopes: &HashSet<i64>,
    serialize_per_scope: bool,
) -> Option<TaskBlock> {
    if !serialize_per_scope {
        return pending_blocks.pop_front();
    }
    let idx = pending_blocks
        .iter()
        .position(|b| !in_flight_scopes.contains(&b.scope_id))?;
    pending_blocks.remove(idx)
}

fn apply_and_tally(
    db: &mut Database,
    project_id: i64,
    outcomes: &[UnitTranslationOutcome],
    translated_cache: &mut HashMap<i64, String>,
    units_translated: &mut usize,
    units_rejected: &mut usize,
    review_flagged: &mut usize,
) -> AttResult<()> {
    db.apply_translation_outcomes(project_id, outcomes)?;
    for outcome in outcomes {
        match outcome {
            UnitTranslationOutcome::Translated {
                unit_id,
                translated_text,
                review_flags,
            } => {
                *units_translated += 1;
                if !review_flags.is_empty() {
                    *review_flagged += 1;
                }
                translated_cache.insert(*unit_id, translated_text.clone());
            }
            UnitTranslationOutcome::Rejected { .. } => {
                *units_rejected += 1;
            }
        }
    }
    Ok(())
}

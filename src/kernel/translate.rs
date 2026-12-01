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
use crate::ir::{
    GroupKind, ProtectedSpan, RunCommand, RunStatus, StoredGroup, StoredProject, StoredScope,
    StoredUnit, UnitRole, UnitStatus,
};
use crate::kernel::batch::{
    BatchPlanOptions, TaskBlock, build_task_blocks_for_targets, is_unit_actionable,
    remask_context_translation, select_scopes_for_plan,
};
use crate::kernel::healing::{HealingContext, execute_block_with_healing};
use crate::kernel::placeholders::validate_restored_patch_text;
use crate::language::{
    check_adjacent_overlap, check_terminology_mismatch, extract_natural_text_from_spans,
    review_unit_translation,
};
use crate::llm::client::LlmClient;
use crate::llm::prompt::{
    StaticPromptPrefix, build_allowed_terms, load_or_update_translation_resources,
};

const MAX_SAFE_DEDUP_CHARS: usize = 64;

#[derive(Debug, Clone, Default)]
pub struct TranslateOptions {
    pub profile_name: Option<String>,
    pub model: Option<String>,
    pub reasoning_effort: Option<ReasoningEffort>,
    pub terms_path: Option<PathBuf>,
    pub cards_path: Option<PathBuf>,
    pub scope: Option<String>,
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
    pub units_reused: usize,
    pub units_rejected: usize,
    pub review_flagged: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct SafeDedupKey {
    role: UnitRole,
    source_text: String,
    spans_key: String,
}

#[derive(Debug, Clone)]
struct DedupFollower {
    unit_id: i64,
    source_text: String,
    protected_spans: Vec<ProtectedSpan>,
}

#[derive(Debug, Clone)]
struct UnitReviewMeta {
    scope_id: i64,
    scope_ordinal: u32,
    pos_in_scope: usize,
    role: UnitRole,
    source_text: String,
    protected_spans: Vec<ProtectedSpan>,
}

fn is_safe_dedup_eligible(kind: GroupKind, role: UnitRole, source_text: &str) -> bool {
    let trimmed = source_text.trim();
    if trimmed.is_empty() || source_text.chars().count() > MAX_SAFE_DEDUP_CHARS {
        return false;
    }
    if role == UnitRole::Speaker {
        return true;
    }
    matches!(kind, GroupKind::Ui | GroupKind::Database)
        && !source_text.contains('\n')
        && matches!(
            role,
            UnitRole::Name
                | UnitRole::Nickname
                | UnitRole::Title
                | UnitRole::Label
                | UnitRole::Term
                | UnitRole::Text
                | UnitRole::Description
                | UnitRole::Message
        )
}

fn build_dedup_key(unit: &StoredUnit) -> SafeDedupKey {
    SafeDedupKey {
        role: unit.role,
        source_text: unit.source_text.clone(),
        spans_key: serde_json::to_string(&unit.protected_spans).unwrap_or_default(),
    }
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
    let term_pairs: Vec<(String, String)> = terms
        .terms
        .iter()
        .map(|t| (t.source.clone(), t.target.clone()))
        .collect();

    let mut scopes = db.load_stored_scopes(project.project_id)?;
    let batch_opts = BatchPlanOptions {
        scope: options.scope.clone(),
        retry_rejected: options.retry_rejected,
        overwrite_patched: options.overwrite_patched,
        limit: options.limit,
        target_task_user_message_characters: cfg.translation.target_task_user_message_characters,
        sliding_window_groups: cfg.translation.sliding_window_groups,
    };

    // 在创建 translation_runs 记录之前先校验 --scope 是否有效
    let _ = select_scopes_for_plan(&scopes, batch_opts.scope.as_deref())?;

    // 按同 Scope 稳定顺序建立单元审校元数据索引（供占位符重掩码、术语一致性与相邻串句检测复用）
    let mut unit_meta_map: HashMap<i64, UnitReviewMeta> = HashMap::new();
    let mut scope_unit_order: HashMap<i64, Vec<i64>> = HashMap::new();
    for scope in &scopes {
        let mut ordered_groups: Vec<&StoredGroup> = scope.groups.iter().collect();
        ordered_groups.sort_by_key(|g| g.group_ordinal);
        let mut ordered_ids = Vec::new();
        for group in ordered_groups {
            let mut ordered_units: Vec<&StoredUnit> = group.units.iter().collect();
            ordered_units.sort_by_key(|u| u.unit_ordinal);
            for unit in ordered_units {
                let pos_in_scope = ordered_ids.len();
                ordered_ids.push(unit.unit_id);
                unit_meta_map.insert(
                    unit.unit_id,
                    UnitReviewMeta {
                        scope_id: scope.scope_id,
                        scope_ordinal: scope.scope_ordinal,
                        pos_in_scope,
                        role: unit.role,
                        source_text: unit.source_text.clone(),
                        protected_spans: unit.protected_spans.clone(),
                    },
                );
            }
        }
        scope_unit_order.insert(scope.scope_id, ordered_ids);
    }

    let actionable_ids = collect_actionable_unit_ids(&scopes, &batch_opts)?;
    let actionable_set: HashSet<i64> = actionable_ids.iter().copied().collect();
    let units_targeted = actionable_ids.len();

    // 预填充本轮开始前已存在的非待译已翻/已修补译文，用于同 Scope 相邻串句核对
    let mut raw_translations: HashMap<i64, String> = HashMap::new();
    for scope in &scopes {
        for group in &scope.groups {
            for unit in &group.units {
                if !actionable_set.contains(&unit.unit_id)
                    && matches!(unit.status, UnitStatus::Translated | UnitStatus::Patched)
                    && let Some(ref tr) = unit.translated_text
                {
                    raw_translations.insert(unit.unit_id, tr.clone());
                }
            }
        }
    }

    // 从非待译的已翻/已修补安全字段构建无冲突复用表（若同一键已有不同译文则拒绝自动复用）
    let reuse_table = build_conflict_free_reuse_table(&scopes, &actionable_set);

    // 拆分待译目标：直接命中复用表 vs 本轮首条送 LLM（同键后续条目作为 follower 自动复用）
    let mut immediate_reuse: Vec<(i64, String, String, Vec<ProtectedSpan>)> = Vec::new();
    let mut in_run_leaders: HashMap<SafeDedupKey, i64> = HashMap::new();
    let mut dedup_followers: HashMap<i64, Vec<DedupFollower>> = HashMap::new();
    let mut llm_target_ids: HashSet<i64> = HashSet::new();

    if !actionable_set.is_empty() {
        let mut scope_order: Vec<usize> = (0..scopes.len()).collect();
        scope_order.sort_by_key(|&i| scopes[i].scope_ordinal);
        for si in scope_order {
            let scope = &scopes[si];
            let mut group_order: Vec<usize> = (0..scope.groups.len()).collect();
            group_order.sort_by_key(|&i| scope.groups[i].group_ordinal);
            for gi in group_order {
                let group = &scope.groups[gi];
                let mut unit_order: Vec<usize> = (0..group.units.len()).collect();
                unit_order.sort_by_key(|&i| group.units[i].unit_ordinal);
                for ui in unit_order {
                    let unit = &group.units[ui];
                    if !actionable_set.contains(&unit.unit_id) {
                        continue;
                    }
                    if is_safe_dedup_eligible(group.kind, unit.role, &unit.source_text) {
                        let key = build_dedup_key(unit);
                        if let Some(reused) = reuse_table.get(&key) {
                            immediate_reuse.push((
                                unit.unit_id,
                                unit.source_text.clone(),
                                reused.clone(),
                                unit.protected_spans.clone(),
                            ));
                            continue;
                        }
                        if let Some(&leader_id) = in_run_leaders.get(&key) {
                            dedup_followers
                                .entry(leader_id)
                                .or_default()
                                .push(DedupFollower {
                                    unit_id: unit.unit_id,
                                    source_text: unit.source_text.clone(),
                                    protected_spans: unit.protected_spans.clone(),
                                });
                            continue;
                        }
                        in_run_leaders.insert(key, unit.unit_id);
                    }
                    llm_target_ids.insert(unit.unit_id);
                }
            }
        }
    }

    let run_id = db.start_run(
        project.project_id,
        RunCommand::Translate,
        Some(&profile_name),
        Some(&active_model),
    )?;

    let mut translated_cache: HashMap<i64, Option<String>> = HashMap::new();
    let mut blocks_completed: usize = 0;
    let mut units_translated: usize = 0;
    let mut units_reused: usize = 0;
    let mut units_rejected: usize = 0;
    let mut review_flagged: usize = 0;

    // 预先落库已命中的安全复用译文，并回填内存 scopes 以便后续块上下文立即可见
    if !immediate_reuse.is_empty() {
        let mut reused_by_id: HashMap<i64, String> = HashMap::with_capacity(immediate_reuse.len());
        let mut immediate_outcomes = Vec::with_capacity(immediate_reuse.len());
        for (unit_id, source_text, translated_text, spans) in immediate_reuse {
            let mut flags = review_unit_translation(
                &project.source_lang,
                &project.target_lang,
                &source_text,
                &translated_text,
                &spans,
                &allowed_terms,
            );
            enrich_and_record_translated_review(
                unit_id,
                &translated_text,
                &mut flags,
                &unit_meta_map,
                &scope_unit_order,
                &term_pairs,
                &mut raw_translations,
            );
            if !flags.is_empty() {
                review_flagged += 1;
            }
            let remasked = remask_context_translation(&translated_text, &spans);
            translated_cache.insert(unit_id, remasked);
            reused_by_id.insert(unit_id, translated_text.clone());
            immediate_outcomes.push(UnitTranslationOutcome::Translated {
                unit_id,
                translated_text,
                review_flags: flags,
            });
        }
        db.apply_translation_outcomes_with_options(
            project.project_id,
            &immediate_outcomes,
            options.overwrite_patched,
        )?;
        units_translated += immediate_outcomes.len();
        units_reused += immediate_outcomes.len();
        for scope in &mut scopes {
            for group in &mut scope.groups {
                for unit in &mut group.units {
                    if let Some(tr) = reused_by_id.get(&unit.unit_id) {
                        unit.status = UnitStatus::Translated;
                        unit.translated_text = Some(tr.clone());
                    }
                }
            }
        }
        tracing::info!(
            run_id,
            reused = units_reused,
            "pre-run safe exact-match reuse applied from existing translations"
        );
    }

    let blocks = build_task_blocks_for_targets(&scopes, &llm_target_ids, &batch_opts)?;
    let blocks_total = blocks.len();

    if blocks.is_empty() {
        let stats_json = json!({
            "blocks_total": 0,
            "blocks_completed": 0,
            "units_targeted": units_targeted,
            "units_translated": units_translated,
            "units_reused": units_reused,
            "units_rejected": 0,
            "review_flagged": review_flagged,
        });
        db.finish_run(run_id, RunStatus::Completed, &stats_json, None)?;

        let report = TranslateReport {
            run_id,
            profile: profile_name,
            model: active_model,
            status: RunStatus::Completed,
            blocks_total: 0,
            blocks_completed: 0,
            units_targeted,
            units_translated,
            units_reused,
            units_rejected: 0,
            review_flagged,
        };

        tracing::info!(
            run_id,
            units_targeted,
            units_translated,
            units_reused,
            "translation completed without LLM requests"
        );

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

    // 仅对含 Dialogue 且启用滑动窗口的 Scope 强制串行；纯 Database/Ui/System Scope 满并发执行
    let serialized_scopes: HashSet<i64> = if cfg.translation.sliding_window_groups > 0 {
        scopes
            .iter()
            .filter(|s| s.groups.iter().any(|g| g.kind == GroupKind::Dialogue))
            .map(|s| s.scope_id)
            .collect()
    } else {
        HashSet::new()
    };

    let client = Arc::new(client);
    let max_concurrent = profile.max_concurrent_requests.max(1);
    let (tx, mut rx) = mpsc::channel::<Vec<UnitTranslationOutcome>>(max_concurrent * 4);

    let pending_followers_count: usize = dedup_followers.values().map(Vec::len).sum();
    tracing::info!(
        run_id,
        profile = %profile_name,
        model = %active_model,
        blocks_total,
        units_targeted,
        llm_targets = llm_target_ids.len(),
        pre_reused = units_reused,
        in_run_dedup_followers = pending_followers_count,
        max_concurrent,
        serialized_scopes = serialized_scopes.len(),
        "starting translation run"
    );

    let mut pending_blocks: VecDeque<TaskBlock> = blocks.into();
    let mut in_flight_scopes: HashSet<i64> = HashSet::new();
    let mut workers = FuturesUnordered::new();

    let spawn_block = |mut block: TaskBlock,
                       cache: &HashMap<i64, Option<String>>,
                       project: Arc<StoredProject>,
                       allowed_terms: Arc<Vec<String>>,
                       client: Arc<LlmClient>,
                       static_prefix: Arc<StaticPromptPrefix>,
                       tier1_max_retries: usize,
                       sliding_window_groups: usize,
                       cancel: CancellationToken,
                       tx: mpsc::Sender<Vec<UnitTranslationOutcome>>| {
        let scope_id = block.scope_id;
        let scope_key = block.scope_key.clone();
        let block_index = block.block_index;
        let block_targets = block.target_unit_ids().len();
        if !cache.is_empty() {
            for cg in &mut block.previous_context {
                for cu in &mut cg.units {
                    if let Some(tr_opt) = cache.get(&cu.unit_id) {
                        cu.translation = tr_opt.clone();
                    }
                }
            }
            for tg in &mut block.target_groups {
                for tu in &mut tg.units {
                    if !tu.is_target
                        && let Some(tr_opt) = cache.get(&tu.unit_id)
                    {
                        tu.translated_text = tr_opt.clone();
                    }
                }
            }
        }
        tracing::debug!(
            block_index,
            scope = %scope_key,
            targets = block_targets,
            prev_context_groups = block.previous_context.len(),
            "spawning translation block"
        );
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
            (scope_id, scope_key, res)
        }
    };

    while workers.len() < max_concurrent
        && !cancel.is_cancelled()
        && let Some(block) =
            pop_next_eligible_block(&mut pending_blocks, &in_flight_scopes, &serialized_scopes)
    {
        if serialized_scopes.contains(&block.scope_id) {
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

    let mut tally_ctx = TallyContext {
        project: &project,
        allowed_terms: &allowed_terms,
        term_pairs: &term_pairs,
        overwrite_patched: options.overwrite_patched,
        unit_meta_map: &unit_meta_map,
        scope_unit_order: &scope_unit_order,
        raw_translations: &mut raw_translations,
        dedup_followers: &mut dedup_followers,
        translated_cache: &mut translated_cache,
        units_translated: &mut units_translated,
        units_reused: &mut units_reused,
        units_rejected: &mut units_rejected,
        review_flagged: &mut review_flagged,
    };

    while !workers.is_empty() && !was_cancelled && fatal_error.is_none() {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                was_cancelled = true;
            }
            maybe_outcomes = rx.recv() => {
                if let Some(outcomes) = maybe_outcomes {
                    apply_and_tally(db, &outcomes, &mut tally_ctx)?;
                }
            }
            worker_res = workers.next() => {
                while let Ok(outcomes) = rx.try_recv() {
                    apply_and_tally(db, &outcomes, &mut tally_ctx)?;
                }
                if let Some((finished_scope_id, finished_scope_key, res)) = worker_res {
                    if serialized_scopes.contains(&finished_scope_id) {
                        in_flight_scopes.remove(&finished_scope_id);
                    }
                    match res {
                        Ok(()) => {
                            blocks_completed += 1;
                            tracing::info!(
                                run_id,
                                blocks_completed,
                                blocks_total,
                                scope = %finished_scope_key,
                                units_translated = *tally_ctx.units_translated,
                                units_reused = *tally_ctx.units_reused,
                                units_rejected = *tally_ctx.units_rejected,
                                review_flagged = *tally_ctx.review_flagged,
                                "translation block completed"
                            );
                            while workers.len() < max_concurrent
                                && !cancel.is_cancelled()
                                && let Some(next_block) = pop_next_eligible_block(
                                    &mut pending_blocks,
                                    &in_flight_scopes,
                                    &serialized_scopes,
                                )
                            {
                                if serialized_scopes.contains(&next_block.scope_id) {
                                    in_flight_scopes.insert(next_block.scope_id);
                                }
                                workers.push(spawn_block(
                                    next_block,
                                    tally_ctx.translated_cache,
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
        apply_and_tally(db, &outcomes, &mut tally_ctx)?;
    }

    let stats_json = json!({
        "blocks_total": blocks_total,
        "blocks_completed": blocks_completed,
        "units_targeted": units_targeted,
        "units_translated": units_translated,
        "units_reused": units_reused,
        "units_rejected": units_rejected,
        "review_flagged": review_flagged,
    });

    if was_cancelled || cancel.is_cancelled() {
        tracing::warn!(
            run_id,
            blocks_completed,
            blocks_total,
            units_translated,
            units_reused,
            units_rejected,
            "translation run cancelled"
        );
        db.finish_run(
            run_id,
            RunStatus::Cancelled,
            &stats_json,
            Some("cancelled by SIGINT"),
        )?;
        return Err(AttError::Cancelled);
    }

    if let Some(err) = fatal_error {
        tracing::warn!(
            run_id,
            blocks_completed,
            blocks_total,
            units_translated,
            error = %err,
            "translation run failed with fatal error"
        );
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

    tracing::info!(
        run_id,
        status = %final_run_status,
        blocks_completed,
        blocks_total,
        units_targeted,
        units_translated,
        units_reused,
        units_rejected,
        review_flagged,
        "translation run finished"
    );

    let report = TranslateReport {
        run_id,
        profile: profile_name,
        model: active_model,
        status: final_run_status,
        blocks_total,
        blocks_completed,
        units_targeted,
        units_translated,
        units_reused,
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

fn collect_actionable_unit_ids(
    scopes: &[StoredScope],
    opts: &BatchPlanOptions,
) -> AttResult<Vec<i64>> {
    let ordered_scopes = select_scopes_for_plan(scopes, opts.scope.as_deref())?;
    if opts.limit == Some(0) {
        return Ok(Vec::new());
    }
    let max_targets = opts.limit.unwrap_or(usize::MAX);

    let mut ids = Vec::new();
    'collect: for scope in ordered_scopes {
        let mut ordered_groups: Vec<&StoredGroup> = scope.groups.iter().collect();
        ordered_groups.sort_by_key(|g| g.group_ordinal);
        for group in ordered_groups {
            let mut ordered_units: Vec<&StoredUnit> = group.units.iter().collect();
            ordered_units.sort_by_key(|u| u.unit_ordinal);
            for unit in ordered_units {
                if is_unit_actionable(unit.status, opts) {
                    ids.push(unit.unit_id);
                    if ids.len() >= max_targets {
                        break 'collect;
                    }
                }
            }
        }
    }
    Ok(ids)
}

fn build_conflict_free_reuse_table(
    scopes: &[StoredScope],
    actionable_set: &HashSet<i64>,
) -> HashMap<SafeDedupKey, String> {
    let mut candidates: HashMap<SafeDedupKey, Option<String>> = HashMap::new();
    for scope in scopes {
        for group in &scope.groups {
            for unit in &group.units {
                if actionable_set.contains(&unit.unit_id) {
                    continue;
                }
                if !matches!(unit.status, UnitStatus::Translated | UnitStatus::Patched) {
                    continue;
                }
                if !is_safe_dedup_eligible(group.kind, unit.role, &unit.source_text) {
                    continue;
                }
                let Some(ref tr) = unit.translated_text else {
                    continue;
                };
                if tr.trim().is_empty()
                    || validate_restored_patch_text(&unit.protected_spans, tr).is_err()
                {
                    continue;
                }
                let key = build_dedup_key(unit);
                match candidates.get_mut(&key) {
                    None => {
                        candidates.insert(key, Some(tr.clone()));
                    }
                    Some(Some(existing)) if existing == tr => {}
                    Some(slot) => {
                        *slot = None;
                    }
                }
            }
        }
    }
    candidates
        .into_iter()
        .filter_map(|(k, v)| v.map(|tr| (k, tr)))
        .collect()
}

fn pop_next_eligible_block(
    pending_blocks: &mut VecDeque<TaskBlock>,
    in_flight_scopes: &HashSet<i64>,
    serialized_scopes: &HashSet<i64>,
) -> Option<TaskBlock> {
    if serialized_scopes.is_empty() {
        return pending_blocks.pop_front();
    }
    let idx = pending_blocks.iter().position(|b| {
        !serialized_scopes.contains(&b.scope_id) || !in_flight_scopes.contains(&b.scope_id)
    })?;
    pending_blocks.remove(idx)
}

struct TallyContext<'a> {
    project: &'a StoredProject,
    allowed_terms: &'a [String],
    term_pairs: &'a [(String, String)],
    overwrite_patched: bool,
    unit_meta_map: &'a HashMap<i64, UnitReviewMeta>,
    scope_unit_order: &'a HashMap<i64, Vec<i64>>,
    raw_translations: &'a mut HashMap<i64, String>,
    dedup_followers: &'a mut HashMap<i64, Vec<DedupFollower>>,
    translated_cache: &'a mut HashMap<i64, Option<String>>,
    units_translated: &'a mut usize,
    units_reused: &'a mut usize,
    units_rejected: &'a mut usize,
    review_flagged: &'a mut usize,
}

fn push_unique_flag(flags: &mut Vec<String>, flag: &str) {
    if !flags.iter().any(|existing| existing == flag) {
        flags.push(flag.to_string());
    }
}

fn enrich_and_record_translated_review(
    unit_id: i64,
    translated_text: &str,
    review_flags: &mut Vec<String>,
    unit_meta_map: &HashMap<i64, UnitReviewMeta>,
    scope_unit_order: &HashMap<i64, Vec<i64>>,
    term_pairs: &[(String, String)],
    raw_translations: &mut HashMap<i64, String>,
) {
    if let Some(meta) = unit_meta_map.get(&unit_id) {
        if check_terminology_mismatch(
            &meta.source_text,
            translated_text,
            &meta.protected_spans,
            term_pairs,
        ) {
            push_unique_flag(review_flags, "terminology_mismatch");
        }

        if let Some(ordered_ids) = scope_unit_order.get(&meta.scope_id) {
            let curr_is_speaker = meta.role == UnitRole::Speaker;
            for &prev_uid in ordered_ids[..meta.pos_in_scope].iter().rev() {
                let Some(prev_meta) = unit_meta_map.get(&prev_uid) else {
                    continue;
                };
                if (prev_meta.role == UnitRole::Speaker) != curr_is_speaker {
                    continue;
                }
                let Some(prev_tr) = raw_translations.get(&prev_uid) else {
                    continue;
                };
                let prev_src = extract_natural_text_from_spans(
                    &prev_meta.source_text,
                    &prev_meta.protected_spans,
                );
                let prev_tgt = remask_context_translation(prev_tr, &prev_meta.protected_spans)
                    .unwrap_or_else(|| prev_tr.clone());
                let curr_src =
                    extract_natural_text_from_spans(&meta.source_text, &meta.protected_spans);
                let curr_tgt = remask_context_translation(translated_text, &meta.protected_spans)
                    .unwrap_or_else(|| translated_text.to_string());
                if check_adjacent_overlap(&prev_src, &prev_tgt, &curr_src, &curr_tgt) {
                    push_unique_flag(review_flags, "adjacent_overlap");
                }
                break;
            }
        }
    }

    // 保持 review_flags 去重与既有顺序
    let mut seen: HashSet<String> = HashSet::with_capacity(review_flags.len());
    review_flags.retain(|f| seen.insert(f.clone()));

    raw_translations.insert(unit_id, translated_text.to_string());
}

fn apply_and_tally(
    db: &mut Database,
    outcomes: &[UnitTranslationOutcome],
    ctx: &mut TallyContext<'_>,
) -> AttResult<()> {
    let mut expanded: Vec<UnitTranslationOutcome> = Vec::with_capacity(outcomes.len());
    let mut newly_reused = 0usize;

    for outcome in outcomes {
        expanded.push(outcome.clone());
        match outcome {
            UnitTranslationOutcome::Translated {
                unit_id,
                translated_text,
                ..
            } => {
                if let Some(followers) = ctx.dedup_followers.remove(unit_id) {
                    let mut leader_reused = 0usize;
                    for follower in followers {
                        if validate_restored_patch_text(&follower.protected_spans, translated_text)
                            .is_ok()
                        {
                            let flags = review_unit_translation(
                                &ctx.project.source_lang,
                                &ctx.project.target_lang,
                                &follower.source_text,
                                translated_text,
                                &follower.protected_spans,
                                ctx.allowed_terms,
                            );
                            expanded.push(UnitTranslationOutcome::Translated {
                                unit_id: follower.unit_id,
                                translated_text: translated_text.clone(),
                                review_flags: flags,
                            });
                            leader_reused += 1;
                        }
                    }
                    if leader_reused > 0 {
                        newly_reused += leader_reused;
                        tracing::debug!(
                            leader_unit_id = unit_id,
                            reused_followers = leader_reused,
                            "propagated leader translation to safe-dedup followers"
                        );
                    }
                }
            }
            UnitTranslationOutcome::Rejected { unit_id, .. } => {
                if let Some(followers) = ctx.dedup_followers.remove(unit_id)
                    && !followers.is_empty()
                {
                    tracing::warn!(
                        leader_unit_id = unit_id,
                        followers = followers.len(),
                        "safe-dedup leader rejected; leaving follower units pending"
                    );
                }
            }
        }
    }

    // 按同 Scope 内先后顺序执行术语一致性与相邻串句检查，确保同块内相邻单元能准确互相核对
    let mut translated_indices: Vec<usize> = expanded
        .iter()
        .enumerate()
        .filter_map(|(idx, o)| {
            matches!(o, UnitTranslationOutcome::Translated { .. }).then_some(idx)
        })
        .collect();
    translated_indices.sort_by_key(|&idx| match &expanded[idx] {
        UnitTranslationOutcome::Translated { unit_id, .. } => ctx
            .unit_meta_map
            .get(unit_id)
            .map_or((u32::MAX, usize::MAX), |m| {
                (m.scope_ordinal, m.pos_in_scope)
            }),
        UnitTranslationOutcome::Rejected { .. } => (u32::MAX, usize::MAX),
    });

    for idx in translated_indices {
        if let UnitTranslationOutcome::Translated {
            unit_id,
            translated_text,
            review_flags,
        } = &mut expanded[idx]
        {
            enrich_and_record_translated_review(
                *unit_id,
                translated_text,
                review_flags,
                ctx.unit_meta_map,
                ctx.scope_unit_order,
                ctx.term_pairs,
                ctx.raw_translations,
            );
        }
    }

    db.apply_translation_outcomes_with_options(
        ctx.project.project_id,
        &expanded,
        ctx.overwrite_patched,
    )?;

    *ctx.units_reused += newly_reused;
    for outcome in &expanded {
        match outcome {
            UnitTranslationOutcome::Translated {
                unit_id,
                translated_text,
                review_flags,
            } => {
                *ctx.units_translated += 1;
                if !review_flags.is_empty() {
                    *ctx.review_flagged += 1;
                }
                let remasked = ctx.unit_meta_map.get(unit_id).and_then(|meta| {
                    remask_context_translation(translated_text, &meta.protected_spans)
                });
                ctx.translated_cache.insert(*unit_id, remasked);
            }
            UnitTranslationOutcome::Rejected { .. } => {
                *ctx.units_rejected += 1;
            }
        }
    }
    Ok(())
}

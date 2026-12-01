use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use aho_corasick::{AhoCorasickBuilder, MatchKind};
use futures_util::stream::{FuturesUnordered, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::adapter::atomic_write_bytes;
use crate::config::{AppConfig, ReasoningEffort};
use crate::db::Database;
use crate::error::{AttError, AttResult};
use crate::ir::{
    ResourceKind, RunCommand, RunStatus, StoredGroup, StoredScope, StoredUnit, sha256_hex,
};
use crate::llm::client::{LlmClient, LlmSemanticFailure};
use crate::llm::prompt::{
    CharacterGender, CharacterRelationship, StaticPromptPrefix, compute_prompt_cache_key,
};

const PROMPT_MINE_MD: &str = include_str!("../../prompts/mine.md");
const MAX_SAMPLE_UNIT_IDS: usize = 5;

#[derive(Debug, Clone, Default)]
pub struct MineOptions {
    pub profile_name: Option<String>,
    pub model: Option<String>,
    pub reasoning_effort: Option<ReasoningEffort>,
    pub out_dir: Option<PathBuf>,
    pub scopes: Vec<String>,
    pub chunk_chars: Option<usize>,
    pub limit: Option<usize>,
    pub reset: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TermCategory {
    Person,
    Place,
    Org,
    Item,
    Skill,
    Title,
    World,
    Other,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawMinedTerm {
    pub source: String,
    pub category: TermCategory,
    pub suggested_target: String,
    pub note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawMinedCharacter {
    pub id: String,
    pub source_names: Vec<String>,
    pub zh_name: String,
    pub gender: CharacterGender,
    pub first_person: String,
    pub speech_style: String,
    pub personality: String,
    pub relationships: Vec<CharacterRelationship>,
    pub nsfw_register_notes: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LlmMineResponse {
    pub terms: Vec<RawMinedTerm>,
    pub characters: Vec<RawMinedCharacter>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct MineState {
    version: u32,
    completed_chunks: BTreeMap<String, LlmMineResponse>,
}

impl Default for MineState {
    fn default() -> Self {
        Self {
            version: 1,
            completed_chunks: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TermCandidate {
    pub source: String,
    pub categories: Vec<TermCategory>,
    pub occurrences: usize,
    pub scope_count: usize,
    pub suggested_targets: Vec<String>,
    pub notes: Vec<String>,
    pub sample_unit_ids: Vec<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TermsCandidatesFile {
    pub version: u32,
    pub total_candidates: usize,
    pub filtered_hallucinations: usize,
    pub candidates: Vec<TermCandidate>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CharacterCandidate {
    pub id: String,
    pub source_names: Vec<String>,
    pub occurrences: usize,
    pub scope_count: usize,
    pub zh_name_candidates: Vec<String>,
    pub genders: Vec<CharacterGender>,
    pub first_person_notes: Vec<String>,
    pub speech_style_notes: Vec<String>,
    pub personality_notes: Vec<String>,
    pub relationships: Vec<CharacterRelationship>,
    pub nsfw_register_notes: Vec<String>,
    pub sample_unit_ids: Vec<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CharactersCandidatesFile {
    pub version: u32,
    pub total_candidates: usize,
    pub filtered_hallucinations: usize,
    pub candidates: Vec<CharacterCandidate>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MineReport {
    pub run_id: i64,
    pub profile: String,
    pub model: String,
    pub status: RunStatus,
    pub chunks_total: usize,
    pub chunks_reused: usize,
    pub chunks_mined: usize,
    pub chunks_failed: usize,
    pub chunks_remaining: usize,
    pub term_candidates: usize,
    pub filtered_term_hallucinations: usize,
    pub character_candidates: usize,
    pub filtered_character_hallucinations: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub terms_file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub characters_file: Option<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone)]
struct MineChunk {
    chunk_index: usize,
    scope_key: String,
    scope_title: String,
    chunk_hash: String,
    groups: Vec<StoredGroup>,
}

pub fn att_mine_batch_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["terms", "characters"],
        "properties": {
            "terms": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["source", "category", "suggested_target", "note"],
                    "properties": {
                        "source": { "type": "string" },
                        "category": {
                            "type": "string",
                            "enum": ["person", "place", "org", "item", "skill", "title", "world", "other"]
                        },
                        "suggested_target": { "type": "string" },
                        "note": { "type": "string" }
                    }
                }
            },
            "characters": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": [
                        "id",
                        "source_names",
                        "zh_name",
                        "gender",
                        "first_person",
                        "speech_style",
                        "personality",
                        "relationships",
                        "nsfw_register_notes"
                    ],
                    "properties": {
                        "id": { "type": "string" },
                        "source_names": {
                            "type": "array",
                            "items": { "type": "string" }
                        },
                        "zh_name": { "type": "string" },
                        "gender": {
                            "type": "string",
                            "enum": ["female", "male", "nonbinary", "other", "unknown"]
                        },
                        "first_person": { "type": "string" },
                        "speech_style": { "type": "string" },
                        "personality": { "type": "string" },
                        "relationships": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "additionalProperties": false,
                                "required": ["target_id", "relation", "address_as"],
                                "properties": {
                                    "target_id": { "type": "string" },
                                    "relation": { "type": "string" },
                                    "address_as": { "type": "string" }
                                }
                            }
                        },
                        "nsfw_register_notes": { "type": "string" }
                    }
                }
            }
        }
    })
}

pub async fn run_mine(
    db: &mut Database,
    cfg: &AppConfig,
    options: &MineOptions,
    cancel: CancellationToken,
) -> AttResult<MineReport> {
    let (profile_name, profile) = cfg.resolve_mine_profile(
        options.profile_name.as_deref(),
        options.model.as_deref(),
        options.reasoning_effort,
    )?;
    let client = LlmClient::new(&profile_name, &profile)?;
    run_mine_with_client(db, cfg, options, client, cancel).await
}

pub async fn run_mine_with_client(
    db: &mut Database,
    cfg: &AppConfig,
    options: &MineOptions,
    client: LlmClient,
    cancel: CancellationToken,
) -> AttResult<MineReport> {
    if let Some(chunk_chars) = options.chunk_chars
        && chunk_chars == 0
    {
        return Err(AttError::validation(
            "invalid_argument",
            "`--chunk-chars` must be > 0",
        ));
    }

    let project = db.get_project()?;
    let (profile_name, profile) = cfg.mine_profile(options.profile_name.as_deref())?;
    let active_model = client.model().to_string();
    let target_chunk_chars = options
        .chunk_chars
        .unwrap_or(cfg.mine.target_chunk_characters);

    let all_scopes = db.load_stored_scopes(project.project_id)?;
    let selected_scopes = filter_scopes(&all_scopes, &options.scopes)?;
    let chunks = build_mine_chunks(&selected_scopes, target_chunk_chars);
    let chunks_total = chunks.len();

    let mut state = if options.reset {
        MineState::default()
    } else {
        load_mine_state(db, project.project_id)?
    };

    let run_id = db.start_run(
        project.project_id,
        RunCommand::Mine,
        Some(&profile_name),
        Some(&active_model),
    )?;

    let mut chunks_reused = 0usize;
    let mut to_mine = Vec::new();
    for chunk in &chunks {
        if state.completed_chunks.contains_key(&chunk.chunk_hash) {
            chunks_reused += 1;
        } else {
            to_mine.push(chunk.clone());
        }
    }

    let chunks_remaining_by_limit = if let Some(limit) = options.limit {
        if to_mine.len() > limit {
            let rem = to_mine.len() - limit;
            to_mine.truncate(limit);
            rem
        } else {
            0
        }
    } else {
        0
    };

    let prefix = Arc::new(build_mine_static_prefix(
        project.project_id,
        &project.source_lang,
        &project.target_lang,
    )?);
    let schema = Arc::new(att_mine_batch_schema());
    let client = Arc::new(client);
    let max_concurrent = profile.max_concurrent_requests.max(1);

    let mut chunks_mined = 0usize;
    let mut chunks_failed = 0usize;
    let mut warnings = Vec::new();
    let mut partial_results: Vec<LlmMineResponse> = Vec::new();
    let chunks_to_mine = to_mine.len();
    let mut pending_iter = to_mine.into_iter();
    let mut in_flight = FuturesUnordered::new();

    tracing::info!(
        run_id,
        profile = %profile_name,
        model = %active_model,
        chunks_total,
        chunks_reused,
        chunks_to_mine,
        max_concurrent,
        "starting mine run"
    );

    for _ in 0..max_concurrent {
        if let Some(chunk) = pending_iter.next() {
            in_flight.push(spawn_mine_chunk(
                Arc::clone(&client),
                Arc::clone(&prefix),
                Arc::clone(&schema),
                chunk,
                cancel.clone(),
            ));
        }
    }

    let mut fatal_err: Option<AttError> = None;

    while let Some(res) = in_flight.next().await {
        match res {
            Ok((chunk, MineChunkResult::Complete(mine_resp))) => {
                chunks_mined += 1;
                state
                    .completed_chunks
                    .insert(chunk.chunk_hash.clone(), mine_resp);
                persist_mine_state(db, project.project_id, &state)?;
                tracing::info!(
                    run_id,
                    chunk_index = chunk.chunk_index,
                    scope = %chunk.scope_key,
                    chunks_done = chunks_reused + chunks_mined,
                    chunks_total,
                    chunks_failed,
                    "mine chunk completed"
                );
            }
            Ok((chunk, MineChunkResult::Partial { response, failures })) => {
                chunks_failed += 1;
                partial_results.push(response);
                let detail = failures
                    .iter()
                    .map(|f| format!("{}: {}", f.error_code, f.message))
                    .collect::<Vec<_>>()
                    .join("; ");
                tracing::warn!(
                    run_id,
                    chunk_index = chunk.chunk_index,
                    scope = %chunk.scope_key,
                    failed_subchunks = failures.len(),
                    detail = %detail,
                    "mine_chunk_partial_failed"
                );
                warnings.push(format!(
                    "mine_chunk_partial_failed: 块 #{}（scope `{}`）二分拆块部分失败（已保留成功半块用于聚合，但未记入 completed_chunks 以便续跑重试，失败子块 {} 个）: {}",
                    chunk.chunk_index,
                    chunk.scope_key,
                    failures.len(),
                    detail
                ));
            }
            Ok((chunk, MineChunkResult::Failed(failure))) => {
                chunks_failed += 1;
                tracing::warn!(
                    run_id,
                    chunk_index = chunk.chunk_index,
                    scope = %chunk.scope_key,
                    error_code = failure.error_code,
                    message = %failure.message,
                    "mine chunk failed"
                );
                warnings.push(format!(
                    "块 #{}（scope `{}`）语义挖掘失败（{}）: {}",
                    chunk.chunk_index, chunk.scope_key, failure.error_code, failure.message
                ));
            }
            Err(err) => {
                fatal_err = Some(err);
                cancel.cancel();
                break;
            }
        }

        if !cancel.is_cancelled()
            && let Some(next_chunk) = pending_iter.next()
        {
            in_flight.push(spawn_mine_chunk(
                Arc::clone(&client),
                Arc::clone(&prefix),
                Arc::clone(&schema),
                next_chunk,
                cancel.clone(),
            ));
        }
    }

    // 排空已取消的并发任务，并保留此前已持久化的完整断点结果（部分失败块不记入 completed_chunks）
    while let Some(res) = in_flight.next().await {
        if let Ok((chunk, MineChunkResult::Complete(mine_resp))) = res {
            chunks_mined += 1;
            state
                .completed_chunks
                .insert(chunk.chunk_hash.clone(), mine_resp);
            let _ = persist_mine_state(db, project.project_id, &state);
        }
    }

    if let Some(err) = fatal_err {
        let run_status = if matches!(err, AttError::Cancelled) {
            RunStatus::Cancelled
        } else {
            RunStatus::Failed
        };
        tracing::warn!(
            run_id,
            status = %run_status,
            chunks_mined,
            chunks_failed,
            error = %err,
            "mine run terminated early"
        );
        let stats_json = json!({
            "chunks_total": chunks_total,
            "chunks_reused": chunks_reused,
            "chunks_mined": chunks_mined,
            "chunks_failed": chunks_failed,
        });
        let _ = db.finish_run(run_id, run_status, &stats_json, Some(&err.to_string()));
        return Err(err);
    }

    if cancel.is_cancelled() {
        tracing::warn!(run_id, chunks_mined, chunks_failed, "mine run cancelled");
        let stats_json = json!({
            "chunks_total": chunks_total,
            "chunks_reused": chunks_reused,
            "chunks_mined": chunks_mined,
            "chunks_failed": chunks_failed,
        });
        let _ = db.finish_run(
            run_id,
            RunStatus::Cancelled,
            &stats_json,
            Some("operation cancelled"),
        );
        return Err(AttError::Cancelled);
    }

    // 若 --reset 且无新块（例如空库），也持久化清空后的 mine_state
    if options.reset {
        persist_mine_state(db, project.project_id, &state)?;
    }

    // 汇总当前选中块集合中已完成的挖掘结果（以及二分部分成功半块的结果），并用全库原文执行 Aho-Corasick 反幻觉频次校验
    let mut active_results: Vec<&LlmMineResponse> = chunks
        .iter()
        .filter_map(|c| state.completed_chunks.get(&c.chunk_hash))
        .collect();
    active_results.extend(partial_results.iter());

    let (terms_file_obj, chars_file_obj) = aggregate_and_verify(&all_scopes, &active_results)?;

    let (terms_file_path, chars_file_path) = if let Some(out_dir) = &options.out_dir {
        std::fs::create_dir_all(out_dir)?;
        let terms_path = out_dir.join("terms.candidates.json");
        let chars_path = out_dir.join("characters.candidates.json");
        let mut terms_bytes = serde_json::to_vec_pretty(&terms_file_obj)?;
        terms_bytes.push(b'\n');
        let mut chars_bytes = serde_json::to_vec_pretty(&chars_file_obj)?;
        chars_bytes.push(b'\n');
        atomic_write_bytes(&terms_path, &terms_bytes)?;
        atomic_write_bytes(&chars_path, &chars_bytes)?;
        (
            Some(terms_path.display().to_string()),
            Some(chars_path.display().to_string()),
        )
    } else {
        (None, None)
    };

    let chunks_remaining = chunks_remaining_by_limit + chunks_failed;
    let status = if chunks_remaining > 0 {
        RunStatus::Partial
    } else {
        RunStatus::Completed
    };

    let stats_json = json!({
        "chunks_total": chunks_total,
        "chunks_reused": chunks_reused,
        "chunks_mined": chunks_mined,
        "chunks_failed": chunks_failed,
        "chunks_remaining": chunks_remaining,
        "term_candidates": terms_file_obj.total_candidates,
        "filtered_term_hallucinations": terms_file_obj.filtered_hallucinations,
        "character_candidates": chars_file_obj.total_candidates,
        "filtered_character_hallucinations": chars_file_obj.filtered_hallucinations,
    });
    let err_summary = if warnings.is_empty() {
        None
    } else {
        Some(warnings.join("; "))
    };
    db.finish_run(run_id, status, &stats_json, err_summary.as_deref())?;

    tracing::info!(
        run_id,
        status = %status,
        chunks_total,
        chunks_reused,
        chunks_mined,
        chunks_failed,
        chunks_remaining,
        term_candidates = terms_file_obj.total_candidates,
        character_candidates = chars_file_obj.total_candidates,
        "mine run finished"
    );

    Ok(MineReport {
        run_id,
        profile: profile_name,
        model: active_model,
        status,
        chunks_total,
        chunks_reused,
        chunks_mined,
        chunks_failed,
        chunks_remaining,
        term_candidates: terms_file_obj.total_candidates,
        filtered_term_hallucinations: terms_file_obj.filtered_hallucinations,
        character_candidates: chars_file_obj.total_candidates,
        filtered_character_hallucinations: chars_file_obj.filtered_hallucinations,
        terms_file: terms_file_path,
        characters_file: chars_file_path,
        warnings,
    })
}

fn filter_scopes<'a>(
    all_scopes: &'a [StoredScope],
    requested: &[String],
) -> AttResult<Vec<&'a StoredScope>> {
    if requested.is_empty() {
        return Ok(all_scopes.iter().collect());
    }
    let existing: HashSet<&str> = all_scopes.iter().map(|s| s.scope_key.as_str()).collect();
    for req in requested {
        if !existing.contains(req.as_str()) {
            return Err(AttError::validation(
                "unknown_scope",
                format!("scope `{req}` does not exist in project database"),
            ));
        }
    }
    let want: HashSet<&str> = requested.iter().map(String::as_str).collect();
    Ok(all_scopes
        .iter()
        .filter(|s| want.contains(s.scope_key.as_str()))
        .collect())
}

fn build_mine_chunks(scopes: &[&StoredScope], target_chars: usize) -> Vec<MineChunk> {
    let mut chunks = Vec::new();
    for scope in scopes {
        let non_empty_groups: Vec<StoredGroup> = scope
            .groups
            .iter()
            .filter(|g| g.units.iter().any(|u| !u.source_text.trim().is_empty()))
            .cloned()
            .collect();
        if non_empty_groups.is_empty() {
            continue;
        }

        let mut current: Vec<StoredGroup> = Vec::new();
        let mut current_chars = 0usize;

        for group in non_empty_groups {
            let group_chars = estimate_group_chars(&group);
            if !current.is_empty() && current_chars.saturating_add(group_chars) > target_chars {
                let chunk_hash = compute_chunk_hash(&scope.scope_key, &current);
                chunks.push(MineChunk {
                    chunk_index: chunks.len(),
                    scope_key: scope.scope_key.clone(),
                    scope_title: scope.title.clone(),
                    chunk_hash,
                    groups: std::mem::take(&mut current),
                });
                current_chars = 0;
            }
            current_chars = current_chars.saturating_add(group_chars);
            current.push(group);
        }

        if !current.is_empty() {
            let chunk_hash = compute_chunk_hash(&scope.scope_key, &current);
            chunks.push(MineChunk {
                chunk_index: chunks.len(),
                scope_key: scope.scope_key.clone(),
                scope_title: scope.title.clone(),
                chunk_hash,
                groups: current,
            });
        }
    }
    chunks
}

fn estimate_group_chars(group: &StoredGroup) -> usize {
    let mut chars = group.group_key.chars().count() + group.context_note.chars().count() + 32;
    for unit in &group.units {
        chars += unit.source_text.chars().count() + 24;
    }
    chars
}

fn compute_chunk_hash(scope_key: &str, groups: &[StoredGroup]) -> String {
    let mut buf = String::new();
    buf.push_str("att-mine-v1\0");
    buf.push_str(scope_key);
    buf.push('\0');
    for g in groups {
        buf.push_str(&g.group_key);
        buf.push('\0');
        for u in &g.units {
            if !u.source_text.trim().is_empty() {
                buf.push_str(&u.unit_key);
                buf.push(':');
                buf.push_str(&u.source_hash);
                buf.push('\n');
            }
        }
    }
    sha256_hex(buf.as_bytes())
}

fn build_mine_static_prefix(
    project_id: i64,
    source_lang: &str,
    target_lang: &str,
) -> AttResult<StaticPromptPrefix> {
    let standard_prefix = PROMPT_MINE_MD
        .replace("{{source_language}}", source_lang)
        .replace("{{target_language}}", target_lang);
    let schema_json = serde_json::to_string(&att_mine_batch_schema())?;
    let prompt_only_prefix = format!("{standard_prefix}\n\n## 输出 JSON Schema\n{schema_json}");
    Ok(StaticPromptPrefix {
        standard_cache_key: compute_prompt_cache_key(project_id, &standard_prefix),
        standard_prefix,
        prompt_only_cache_key: compute_prompt_cache_key(project_id, &prompt_only_prefix),
        prompt_only_prefix,
    })
}

fn build_mine_user_message(
    scope_key: &str,
    scope_title: &str,
    groups: &[StoredGroup],
    diagnostic: Option<&str>,
) -> AttResult<String> {
    let payload_groups: Vec<Value> = groups
        .iter()
        .map(|g| {
            let units: Vec<Value> = g
                .units
                .iter()
                .filter(|u| !u.source_text.trim().is_empty())
                .map(|u| {
                    json!({
                        "role": u.role.as_str(),
                        "text": u.source_text,
                    })
                })
                .collect();
            json!({
                "kind": g.kind.as_str(),
                "context_note": g.context_note,
                "units": units,
            })
        })
        .collect();

    let payload = json!({
        "scope_key": scope_key,
        "scope_title": scope_title,
        "groups": payload_groups,
    });
    let mut body = serde_json::to_string(&payload)?;
    if let Some(diag) = diagnostic
        && !diag.trim().is_empty()
    {
        body.push_str("\n\n## 诊断反馈（请修正）\n");
        body.push_str(&format!(
            "上次输出未通过结构化校验（{}）。请按 JSON Schema 重新输出完整结果。",
            diag.trim()
        ));
    }
    Ok(body)
}

enum MineChunkResult {
    Complete(LlmMineResponse),
    Partial {
        response: LlmMineResponse,
        failures: Vec<LlmSemanticFailure>,
    },
    Failed(LlmSemanticFailure),
}

async fn spawn_mine_chunk(
    client: Arc<LlmClient>,
    prefix: Arc<StaticPromptPrefix>,
    schema: Arc<Value>,
    chunk: MineChunk,
    cancel: CancellationToken,
) -> AttResult<(MineChunk, MineChunkResult)> {
    tracing::debug!(
        chunk_index = chunk.chunk_index,
        scope = %chunk.scope_key,
        groups = chunk.groups.len(),
        "spawning mine chunk"
    );
    let res = execute_groups_with_resilience(
        &client,
        &prefix,
        &schema,
        &chunk.scope_key,
        &chunk.scope_title,
        &chunk.groups,
        &cancel,
    )
    .await?;
    Ok((chunk, res))
}

type MineOutcome = AttResult<MineChunkResult>;
type BoxMineFuture<'a> =
    std::pin::Pin<Box<dyn std::future::Future<Output = MineOutcome> + Send + 'a>>;

fn execute_groups_with_resilience<'a>(
    client: &'a LlmClient,
    prefix: &'a StaticPromptPrefix,
    schema: &'a Value,
    scope_key: &'a str,
    scope_title: &'a str,
    groups: &'a [StoredGroup],
    cancel: &'a CancellationToken,
) -> BoxMineFuture<'a> {
    Box::pin(async move {
        let user_msg = build_mine_user_message(scope_key, scope_title, groups, None)?;
        let first = client
            .send_structured_json::<LlmMineResponse>(
                prefix,
                &user_msg,
                "att_mine_batch",
                schema,
                cancel,
            )
            .await?;

        let first_err = match first {
            Ok((resp, _)) => return Ok(MineChunkResult::Complete(resp)),
            Err(fail) => fail,
        };

        // Tier 1：附带精确解析错误反馈重试 1 次
        tracing::debug!(
            scope = %scope_key,
            groups = groups.len(),
            error_code = first_err.error_code,
            "mine Tier 1 diagnostic retry"
        );
        let diag_msg =
            build_mine_user_message(scope_key, scope_title, groups, Some(&first_err.message))?;
        let retry = client
            .send_structured_json::<LlmMineResponse>(
                prefix,
                &diag_msg,
                "att_mine_batch",
                schema,
                cancel,
            )
            .await?;
        let second_err = match retry {
            Ok((resp, _)) => return Ok(MineChunkResult::Complete(resp)),
            Err(fail) => fail,
        };

        // Tier 2：多 Group 块二分拆解独立挖掘并合并结果
        if groups.len() > 1 {
            let mid = groups.len() / 2;
            tracing::warn!(
                scope = %scope_key,
                groups = groups.len(),
                left_groups = mid,
                right_groups = groups.len() - mid,
                error_code = second_err.error_code,
                "mine Tier 2 binary split"
            );
            let left = execute_groups_with_resilience(
                client,
                prefix,
                schema,
                scope_key,
                scope_title,
                &groups[..mid],
                cancel,
            )
            .await?;
            let right = execute_groups_with_resilience(
                client,
                prefix,
                schema,
                scope_key,
                scope_title,
                &groups[mid..],
                cancel,
            )
            .await?;
            return Ok(merge_split_mine_results(left, right));
        }

        Ok(MineChunkResult::Failed(second_err))
    })
}

fn merge_split_mine_results(left: MineChunkResult, right: MineChunkResult) -> MineChunkResult {
    match (left, right) {
        (MineChunkResult::Complete(mut l), MineChunkResult::Complete(r)) => {
            l.terms.extend(r.terms);
            l.characters.extend(r.characters);
            MineChunkResult::Complete(l)
        }
        (
            MineChunkResult::Complete(mut l),
            MineChunkResult::Partial {
                response: r,
                failures,
            },
        ) => {
            l.terms.extend(r.terms);
            l.characters.extend(r.characters);
            MineChunkResult::Partial {
                response: l,
                failures,
            }
        }
        (
            MineChunkResult::Partial {
                response: mut l,
                failures,
            },
            MineChunkResult::Complete(r),
        ) => {
            l.terms.extend(r.terms);
            l.characters.extend(r.characters);
            MineChunkResult::Partial {
                response: l,
                failures,
            }
        }
        (
            MineChunkResult::Partial {
                response: mut l,
                mut failures,
            },
            MineChunkResult::Partial {
                response: r,
                failures: rf,
            },
        ) => {
            l.terms.extend(r.terms);
            l.characters.extend(r.characters);
            failures.extend(rf);
            MineChunkResult::Partial {
                response: l,
                failures,
            }
        }
        (MineChunkResult::Complete(l), MineChunkResult::Failed(err)) => MineChunkResult::Partial {
            response: l,
            failures: vec![err],
        },
        (MineChunkResult::Failed(err), MineChunkResult::Complete(r)) => MineChunkResult::Partial {
            response: r,
            failures: vec![err],
        },
        (
            MineChunkResult::Partial {
                response: l,
                mut failures,
            },
            MineChunkResult::Failed(err),
        ) => {
            failures.push(err);
            MineChunkResult::Partial {
                response: l,
                failures,
            }
        }
        (
            MineChunkResult::Failed(err),
            MineChunkResult::Partial {
                response: r,
                mut failures,
            },
        ) => {
            failures.insert(0, err);
            MineChunkResult::Partial {
                response: r,
                failures,
            }
        }
        (MineChunkResult::Failed(err), MineChunkResult::Failed(_)) => MineChunkResult::Failed(err),
    }
}

fn load_mine_state(db: &Database, project_id: i64) -> AttResult<MineState> {
    let Some(res) = db.get_resource(project_id, ResourceKind::MineState)? else {
        return Ok(MineState::default());
    };
    let parsed: MineState = serde_json::from_value(res.content_json).map_err(|err| {
        AttError::fatal(
            "invalid_mine_state",
            format!("failed to parse persisted `mine_state` resource: {err}"),
        )
    })?;
    Ok(parsed)
}

fn persist_mine_state(db: &mut Database, project_id: i64, state: &MineState) -> AttResult<()> {
    let val = serde_json::to_value(state)?;
    db.upsert_resource(project_id, ResourceKind::MineState, &val)?;
    Ok(())
}

#[derive(Default)]
struct SurfaceStats {
    occurrences: usize,
    scopes: BTreeSet<String>,
    sample_unit_ids: Vec<i64>,
}

fn scan_surface_occurrences(
    all_scopes: &[StoredScope],
    surfaces: &[String],
) -> AttResult<HashMap<String, SurfaceStats>> {
    let mut result: HashMap<String, SurfaceStats> = HashMap::new();
    if surfaces.is_empty() {
        return Ok(result);
    }

    let ac = AhoCorasickBuilder::new()
        .match_kind(MatchKind::Standard)
        .build(surfaces)
        .map_err(|err| AttError::fatal("aho_corasick_error", err.to_string()))?;

    let mut per_pat: Vec<SurfaceStats> = (0..surfaces.len())
        .map(|_| SurfaceStats::default())
        .collect();

    for scope in all_scopes {
        for group in &scope.groups {
            for unit in &group.units {
                if unit.source_text.is_empty() {
                    continue;
                }
                let mut seen_in_unit: HashSet<usize> = HashSet::new();
                for m in ac.find_overlapping_iter(&unit.source_text) {
                    let pid = m.pattern().as_usize();
                    let st = &mut per_pat[pid];
                    st.occurrences += 1;
                    if seen_in_unit.insert(pid) {
                        st.scopes.insert(scope.scope_key.clone());
                        if st.sample_unit_ids.len() < MAX_SAMPLE_UNIT_IDS {
                            st.sample_unit_ids.push(unit.unit_id);
                        }
                    }
                }
            }
        }
    }

    for (surface, stats) in surfaces.iter().zip(per_pat) {
        result.insert(surface.clone(), stats);
    }
    Ok(result)
}

fn aggregate_and_verify(
    all_scopes: &[StoredScope],
    chunk_results: &[&LlmMineResponse],
) -> AttResult<(TermsCandidatesFile, CharactersCandidatesFile)> {
    // 收集全部待校验词面（术语原文 + 角色名/别称），一次性跑 Aho-Corasick 全文真实计数
    let mut unique_surfaces: BTreeSet<String> = BTreeSet::new();
    for r in chunk_results {
        for t in &r.terms {
            let s = t.source.trim();
            if !s.is_empty() {
                unique_surfaces.insert(s.to_string());
            }
        }
        for c in &r.characters {
            for name in &c.source_names {
                let s = name.trim();
                if !s.is_empty() {
                    unique_surfaces.insert(s.to_string());
                }
            }
        }
    }
    let surface_list: Vec<String> = unique_surfaces.into_iter().collect();
    let surface_stats = scan_surface_occurrences(all_scopes, &surface_list)?;

    // 1. 聚合术语候选并过滤原文 0 次出现的幻觉词
    struct TermAcc {
        categories: Vec<TermCategory>,
        suggested_targets: Vec<String>,
        notes: Vec<String>,
    }
    let mut term_map: BTreeMap<String, TermAcc> = BTreeMap::new();
    for r in chunk_results {
        for t in &r.terms {
            let src = t.source.trim();
            if src.is_empty() {
                continue;
            }
            let entry = term_map.entry(src.to_string()).or_insert_with(|| TermAcc {
                categories: Vec::new(),
                suggested_targets: Vec::new(),
                notes: Vec::new(),
            });
            if !entry.categories.contains(&t.category) {
                entry.categories.push(t.category);
            }
            push_unique_trimmed(&mut entry.suggested_targets, &t.suggested_target);
            push_unique_trimmed(&mut entry.notes, &t.note);
        }
    }

    let mut filtered_term_hallucinations = 0usize;
    let mut term_candidates = Vec::new();
    for (source, acc) in term_map {
        let stats = surface_stats.get(&source);
        let occurrences = stats.map_or(0, |s| s.occurrences);
        if occurrences == 0 {
            filtered_term_hallucinations += 1;
            continue;
        }
        let st = stats.expect("present when occurrences > 0");
        term_candidates.push(TermCandidate {
            source,
            categories: acc.categories,
            occurrences,
            scope_count: st.scopes.len(),
            suggested_targets: acc.suggested_targets,
            notes: acc.notes,
            sample_unit_ids: st.sample_unit_ids.clone(),
        });
    }
    term_candidates.sort_by(|a, b| {
        b.occurrences
            .cmp(&a.occurrences)
            .then_with(|| b.scope_count.cmp(&a.scope_count))
            .then_with(|| a.source.cmp(&b.source))
    });

    // 2. 跨块聚合角色卡线索（按规范 id 或共享已验证 source_name 归并）
    struct CharCluster {
        id: String,
        source_names: Vec<String>,
        zh_name_candidates: Vec<String>,
        genders: Vec<CharacterGender>,
        first_person_notes: Vec<String>,
        speech_style_notes: Vec<String>,
        personality_notes: Vec<String>,
        relationships: Vec<CharacterRelationship>,
        nsfw_register_notes: Vec<String>,
    }

    let mut clusters: Vec<CharCluster> = Vec::new();
    let mut filtered_char_hallucinations = 0usize;

    for r in chunk_results {
        for raw in &r.characters {
            let norm_id = raw.id.trim().to_ascii_lowercase();
            let mut verified_names = Vec::new();
            for n in &raw.source_names {
                let s = n.trim();
                if !s.is_empty() && surface_stats.get(s).is_some_and(|st| st.occurrences > 0) {
                    push_unique_trimmed(&mut verified_names, s);
                }
            }
            if verified_names.is_empty() {
                filtered_char_hallucinations += 1;
                continue;
            }

            let target_idx = clusters.iter().position(|c| {
                (!norm_id.is_empty() && c.id == norm_id)
                    || verified_names
                        .iter()
                        .any(|vn| c.source_names.iter().any(|en| en == vn))
            });

            let cluster = match target_idx {
                Some(idx) => &mut clusters[idx],
                None => {
                    let assigned_id = if norm_id.is_empty() {
                        format!("char_{:02}", clusters.len() + 1)
                    } else {
                        norm_id
                    };
                    clusters.push(CharCluster {
                        id: assigned_id,
                        source_names: Vec::new(),
                        zh_name_candidates: Vec::new(),
                        genders: Vec::new(),
                        first_person_notes: Vec::new(),
                        speech_style_notes: Vec::new(),
                        personality_notes: Vec::new(),
                        relationships: Vec::new(),
                        nsfw_register_notes: Vec::new(),
                    });
                    clusters.last_mut().expect("just pushed")
                }
            };

            for vn in verified_names {
                push_unique_trimmed(&mut cluster.source_names, &vn);
            }
            push_unique_trimmed(&mut cluster.zh_name_candidates, &raw.zh_name);
            if !cluster.genders.contains(&raw.gender) {
                cluster.genders.push(raw.gender);
            }
            push_unique_trimmed(&mut cluster.first_person_notes, &raw.first_person);
            push_unique_trimmed(&mut cluster.speech_style_notes, &raw.speech_style);
            push_unique_trimmed(&mut cluster.personality_notes, &raw.personality);
            push_unique_trimmed(&mut cluster.nsfw_register_notes, &raw.nsfw_register_notes);
            for rel in &raw.relationships {
                let rel_clean = CharacterRelationship {
                    target_id: rel.target_id.trim().to_ascii_lowercase(),
                    relation: rel.relation.trim().to_string(),
                    address_as: rel.address_as.trim().to_string(),
                };
                if !rel_clean.target_id.is_empty() && !cluster.relationships.contains(&rel_clean) {
                    cluster.relationships.push(rel_clean);
                }
            }
        }
    }

    let mut char_candidates = Vec::with_capacity(clusters.len());
    for mut c in clusters {
        c.source_names.sort_by(|a, b| {
            let ca = surface_stats.get(a).map_or(0, |s| s.occurrences);
            let cb = surface_stats.get(b).map_or(0, |s| s.occurrences);
            cb.cmp(&ca).then_with(|| a.cmp(b))
        });

        // 若存在具体性别判断，剔除冗余的 unknown
        if c.genders.len() > 1 {
            c.genders.retain(|g| *g != CharacterGender::Unknown);
        }

        let mut total_occ = 0usize;
        let mut union_scopes: BTreeSet<String> = BTreeSet::new();
        let mut samples: Vec<i64> = Vec::new();
        for name in &c.source_names {
            if let Some(st) = surface_stats.get(name) {
                total_occ += st.occurrences;
                for sc in &st.scopes {
                    union_scopes.insert(sc.clone());
                }
                for &uid in &st.sample_unit_ids {
                    if samples.len() < MAX_SAMPLE_UNIT_IDS && !samples.contains(&uid) {
                        samples.push(uid);
                    }
                }
            }
        }

        char_candidates.push(CharacterCandidate {
            id: c.id,
            source_names: c.source_names,
            occurrences: total_occ,
            scope_count: union_scopes.len(),
            zh_name_candidates: c.zh_name_candidates,
            genders: c.genders,
            first_person_notes: c.first_person_notes,
            speech_style_notes: c.speech_style_notes,
            personality_notes: c.personality_notes,
            relationships: c.relationships,
            nsfw_register_notes: c.nsfw_register_notes,
            sample_unit_ids: samples,
        });
    }
    char_candidates.sort_by(|a, b| {
        b.occurrences
            .cmp(&a.occurrences)
            .then_with(|| a.id.cmp(&b.id))
    });

    let terms_file = TermsCandidatesFile {
        version: 1,
        total_candidates: term_candidates.len(),
        filtered_hallucinations: filtered_term_hallucinations,
        candidates: term_candidates,
    };
    let chars_file = CharactersCandidatesFile {
        version: 1,
        total_candidates: char_candidates.len(),
        filtered_hallucinations: filtered_char_hallucinations,
        candidates: char_candidates,
    };

    Ok((terms_file, chars_file))
}

fn push_unique_trimmed(list: &mut Vec<String>, raw: &str) {
    let s = raw.trim();
    if !s.is_empty() && !list.iter().any(|x| x == s) {
        list.push(s.to_string());
    }
}

#[allow(dead_code)]
fn _assert_stored_unit_ref(_: &StoredUnit) {}

use std::collections::{BTreeMap, HashMap, HashSet};

use rusqlite::{
    OptionalExtension, TransactionBehavior, params, params_from_iter, types::Value as SqlValue,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::db::{Database, clear_active_run, clear_all_active_runs_for, record_active_run};
use crate::error::{AttError, AttResult};
use crate::ir::{
    AdapterKind, EngineFlavor, GroupKind, IrScope, ProtectedSpan, ResolvedUnit, ResourceKind,
    RunCommand, RunStatus, StoredGroup, StoredProject, StoredResource, StoredScope,
    StoredTranslationRun, StoredUnit, UnitRole, UnitStatus, compute_source_hash, now_rfc3339,
    sha256_hex,
};
use crate::kernel::placeholders::{validate_restored_patch_text, validate_translation_invariants};
use crate::language::{check_terminology_mismatch, review_unit_translation};
use crate::llm::prompt::{CharacterCardsFile, TermsFile, build_allowed_terms};

const ORDINAL_PHASE1_OFFSET: i64 = 1_000_000_000;
const STALE_PATCH_FLAG: &str = "stale_patch_source_changed";
const MAX_RESET_SAMPLES: usize = 20;

#[derive(Debug, Clone)]
pub struct InitProjectParams {
    pub name: String,
    pub adapter: AdapterKind,
    pub engine_flavor: Option<EngineFlavor>,
    pub source_lang: String,
    pub target_lang: String,
    pub source_root: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ExtractStats {
    pub scopes_total: usize,
    pub groups_total: usize,
    pub units_total: usize,
    pub inserted: usize,
    pub unchanged: usize,
    pub changed_reset: usize,
    pub changed_patched_flagged: usize,
    pub spans_changed_rejected: usize,
    pub deleted_units: usize,
    pub pending: usize,
    pub skipped: usize,
    pub translated: usize,
    pub patched: usize,
    pub rejected: usize,
}

#[derive(Debug, Clone)]
pub struct QueryFilter {
    pub statuses: Vec<UnitStatus>,
    pub scope: Option<String>,
    pub kind: Option<GroupKind>,
    pub role: Option<UnitRole>,
    pub source_file: Option<String>,
    pub unit_ids: Vec<i64>,
    pub search: Option<String>,
    pub flag: Option<String>,
    pub before: usize,
    pub after: usize,
    pub limit: usize,
    pub offset: usize,
}

impl Default for QueryFilter {
    fn default() -> Self {
        Self {
            statuses: Vec::new(),
            scope: None,
            kind: None,
            role: None,
            source_file: None,
            unit_ids: Vec::new(),
            search: None,
            flag: None,
            before: 2,
            after: 2,
            limit: 50,
            offset: 0,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct QueryContextItem {
    pub unit_id: i64,
    pub role: UnitRole,
    pub status: UnitStatus,
    pub source_text: String,
    pub translated_text: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct QueryResultItem {
    pub unit_id: i64,
    pub scope_key: String,
    pub source_file: String,
    pub group_key: String,
    pub context_note: String,
    pub unit_key: String,
    pub ordinal: [u32; 3],
    pub kind: GroupKind,
    pub role: UnitRole,
    pub status: UnitStatus,
    pub source_text: String,
    pub source_hash: String,
    pub translated_text: Option<String>,
    pub review_flags: Vec<String>,
    pub error: Option<Value>,
    pub context_before: Vec<QueryContextItem>,
    pub context_after: Vec<QueryContextItem>,
}

#[derive(Debug, Clone, Serialize)]
pub struct QueryResult {
    pub total_matched: usize,
    pub results: Vec<QueryResultItem>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PatchEntry {
    pub unit_id: i64,
    pub translated_text: String,
    #[serde(default)]
    pub expected_source_hash: Option<String>,
    #[serde(default)]
    pub clear_review_flags: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PatchActionKind {
    #[default]
    Patch,
    Reset,
}

#[derive(Debug, Clone)]
pub enum PatchOperation {
    Patch(PatchEntry),
    Reset {
        unit_id: i64,
        expected_source_hash: Option<String>,
    },
}

#[derive(Debug, Clone, Default)]
pub struct ResetToPendingFilter {
    pub unit_ids: Vec<i64>,
    pub scope: Option<String>,
    pub flag: Option<String>,
    pub statuses: Vec<UnitStatus>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ResetSampleItem {
    pub unit_id: i64,
    pub scope_key: String,
    pub group_key: String,
    pub unit_key: String,
    pub status: UnitStatus,
    pub source_text: String,
    pub translated_text: Option<String>,
    pub review_flags: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ResetToPendingReport {
    pub matched: usize,
    pub reset: usize,
    pub dry_run: bool,
    pub rolled_back: bool,
    pub samples: Vec<ResetSampleItem>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PatchConflict {
    pub unit_id: i64,
    pub reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_source_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actual_source_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PatchReport {
    pub applied: usize,
    pub patched: usize,
    pub reset: usize,
    pub validated: usize,
    pub dry_run: bool,
    pub rolled_back: bool,
}

#[derive(Debug, Clone)]
pub enum UnitTranslationOutcome {
    Translated {
        unit_id: i64,
        translated_text: String,
        review_flags: Vec<String>,
    },
    Rejected {
        unit_id: i64,
        error_json: Value,
    },
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct StatusCounts {
    pub pending: usize,
    pub translated: usize,
    pub patched: usize,
    pub rejected: usize,
    pub skipped: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct ResourceSummary {
    pub resource_kind: ResourceKind,
    pub content_hash: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProjectStatusStats {
    pub project: StoredProject,
    pub scopes_total: usize,
    pub groups_total: usize,
    pub units_total: usize,
    pub counts_by_status: StatusCounts,
    pub review_flags: BTreeMap<String, usize>,
    pub resources: Vec<ResourceSummary>,
    pub recent_runs: Vec<StoredTranslationRun>,
}

impl Database {
    pub fn init_project(&mut self, params_in: &InitProjectParams) -> AttResult<StoredProject> {
        let name = params_in.name.trim();
        if name.is_empty() {
            return Err(AttError::validation(
                "invalid_project_name",
                "project `--name` cannot be empty",
            ));
        }

        let source_root = params_in.source_root.trim();
        if source_root.is_empty() {
            return Err(AttError::validation(
                "invalid_source_root",
                "`--source` cannot be empty",
            ));
        }

        if params_in.source_lang == params_in.target_lang {
            return Err(AttError::validation(
                "same_source_and_target_lang",
                format!(
                    "`--source-lang` and `--target-lang` must differ (both `{}`)",
                    params_in.source_lang
                ),
            ));
        }

        match (params_in.adapter, params_in.engine_flavor) {
            (AdapterKind::RpgMaker, None) => {
                return Err(AttError::validation(
                    "missing_flavor",
                    "`--flavor <mv|mz>` is required for `--adapter rpg_maker`",
                ));
            }
            (AdapterKind::Jsonl, Some(flavor)) => {
                return Err(AttError::validation(
                    "invalid_flavor",
                    format!("`--flavor {flavor}` is not valid for `--adapter jsonl`"),
                ));
            }
            _ => {}
        }

        let now = now_rfc3339()?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        let existing_count: i64 =
            tx.query_row("SELECT COUNT(*) FROM projects", [], |row| row.get(0))?;
        if existing_count > 0 {
            return Err(AttError::fatal(
                "project_already_exists",
                "database already contains an initialized ATT 2.0 project",
            ));
        }

        tx.execute(
            "INSERT INTO projects (
                schema_version, name, adapter, engine_flavor,
                source_lang, target_lang, source_root, adapter_config_json,
                created_at, updated_at, last_write_back_at
            ) VALUES (2, ?1, ?2, ?3, ?4, ?5, ?6, '{}', ?7, ?7, NULL)",
            params![
                name,
                params_in.adapter.as_str(),
                params_in.engine_flavor.map(|f| f.as_str()),
                params_in.source_lang,
                params_in.target_lang,
                source_root,
                now,
            ],
        )?;
        let project_id = tx.last_insert_rowid();

        tx.execute(
            "INSERT INTO translation_runs (
                project_id, command, profile_id, model_id, status, stats_json, error_summary, started_at, finished_at
            ) VALUES (?1, 'init', NULL, NULL, 'completed', '{\"initialized\":true}', NULL, ?2, ?2)",
            params![project_id, now],
        )?;

        tx.commit()?;

        Ok(StoredProject {
            project_id,
            name: name.to_string(),
            adapter: params_in.adapter,
            engine_flavor: params_in.engine_flavor,
            source_lang: params_in.source_lang.clone(),
            target_lang: params_in.target_lang.clone(),
            source_root: source_root.to_string(),
            adapter_config_json: "{}".to_string(),
            created_at: now.clone(),
            updated_at: now,
            last_write_back_at: None,
        })
    }

    pub fn get_project(&self) -> AttResult<StoredProject> {
        self.conn
            .query_row(
                "SELECT project_id, name, adapter, engine_flavor, source_lang, target_lang,
                        source_root, adapter_config_json, created_at, updated_at, last_write_back_at
                 FROM projects
                 ORDER BY project_id ASC
                 LIMIT 1",
                [],
                |row| {
                    let adapter_raw: String = row.get(2)?;
                    let flavor_raw: Option<String> = row.get(3)?;
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        adapter_raw,
                        flavor_raw,
                        row.get::<_, String>(4)?,
                        row.get::<_, String>(5)?,
                        row.get::<_, String>(6)?,
                        row.get::<_, String>(7)?,
                        row.get::<_, String>(8)?,
                        row.get::<_, String>(9)?,
                        row.get::<_, Option<String>>(10)?,
                    ))
                },
            )
            .optional()?
            .ok_or_else(|| {
                AttError::fatal(
                    "project_not_initialized",
                    "database does not contain an initialized ATT 2.0 project",
                )
            })
            .and_then(
                |(
                    project_id,
                    name,
                    adapter_raw,
                    flavor_raw,
                    source_lang,
                    target_lang,
                    source_root,
                    adapter_config_json,
                    created_at,
                    updated_at,
                    last_write_back_at,
                )| {
                    Ok(StoredProject {
                        project_id,
                        name,
                        adapter: adapter_raw.parse()?,
                        engine_flavor: flavor_raw.map(|s| s.parse()).transpose()?,
                        source_lang,
                        target_lang,
                        source_root,
                        adapter_config_json,
                        created_at,
                        updated_at,
                        last_write_back_at,
                    })
                },
            )
    }

    pub fn update_adapter_config(
        &mut self,
        project_id: i64,
        adapter_config_json: &str,
    ) -> AttResult<()> {
        let now = now_rfc3339()?;
        let affected = self.conn.execute(
            "UPDATE projects SET adapter_config_json = ?1, updated_at = ?2 WHERE project_id = ?3",
            params![adapter_config_json, now, project_id],
        )?;
        if affected == 0 {
            return Err(AttError::fatal(
                "project_not_found",
                format!("project_id {project_id} not found"),
            ));
        }
        Ok(())
    }

    /// 源游戏目录迁移路径后，安全更新已有项目的 `source_root`，返回 `(更新后的项目, 旧 source_root)`。
    pub fn update_source_root(
        &mut self,
        project_id: i64,
        new_source_root: &str,
    ) -> AttResult<(StoredProject, String)> {
        let trimmed = new_source_root.trim();
        if trimmed.is_empty() {
            return Err(AttError::validation(
                "invalid_source_root",
                "`--source` cannot be empty",
            ));
        }

        let now = now_rfc3339()?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        let old_source_root: Option<String> = tx
            .query_row(
                "SELECT source_root FROM projects WHERE project_id = ?1",
                params![project_id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(previous_source_root) = old_source_root else {
            return Err(AttError::fatal(
                "project_not_found",
                format!("project_id {project_id} not found"),
            ));
        };

        tx.execute(
            "UPDATE projects SET source_root = ?1, updated_at = ?2 WHERE project_id = ?3",
            params![trimmed, now, project_id],
        )?;

        let stats_raw = serde_json::to_string(&json!({
            "updated_source_root": true,
            "previous_source_root": previous_source_root,
            "source_root": trimmed,
        }))?;
        tx.execute(
            "INSERT INTO translation_runs (
                project_id, command, profile_id, model_id, status, stats_json, error_summary, started_at, finished_at
            ) VALUES (?1, 'init', NULL, NULL, 'completed', ?2, NULL, ?3, ?3)",
            params![project_id, stats_raw, now],
        )?;

        tx.commit()?;
        let updated = self.get_project()?;
        Ok((updated, previous_source_root))
    }

    pub fn upsert_resource(
        &mut self,
        project_id: i64,
        kind: ResourceKind,
        content_json: &Value,
    ) -> AttResult<StoredResource> {
        let serialized = serde_json::to_string(content_json)?;
        let content_hash = sha256_hex(serialized.as_bytes());
        let now = now_rfc3339()?;

        self.conn.execute(
            "INSERT INTO resources (project_id, resource_kind, content_json, content_hash, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(project_id, resource_kind) DO UPDATE SET
                content_json = excluded.content_json,
                content_hash = excluded.content_hash,
                updated_at = excluded.updated_at",
            params![project_id, kind.as_str(), serialized, content_hash, now],
        )?;

        self.get_resource(project_id, kind)?.ok_or_else(|| {
            AttError::fatal(
                "resource_upsert_failed",
                "failed to reload upserted resource",
            )
        })
    }

    pub fn get_resource(
        &self,
        project_id: i64,
        kind: ResourceKind,
    ) -> AttResult<Option<StoredResource>> {
        let row = self
            .conn
            .query_row(
                "SELECT resource_id, project_id, resource_kind, content_json, content_hash, updated_at
                 FROM resources
                 WHERE project_id = ?1 AND resource_kind = ?2",
                params![project_id, kind.as_str()],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, String>(5)?,
                    ))
                },
            )
            .optional()?;

        let Some((resource_id, pid, kind_raw, content_raw, content_hash, updated_at)) = row else {
            return Ok(None);
        };

        Ok(Some(StoredResource {
            resource_id,
            project_id: pid,
            resource_kind: kind_raw.parse()?,
            content_json: serde_json::from_str(&content_raw)?,
            content_hash,
            updated_at,
        }))
    }

    pub fn delete_resource(&mut self, project_id: i64, kind: ResourceKind) -> AttResult<bool> {
        let affected = self.conn.execute(
            "DELETE FROM resources WHERE project_id = ?1 AND resource_kind = ?2",
            params![project_id, kind.as_str()],
        )?;
        Ok(affected > 0)
    }

    pub fn start_run(
        &mut self,
        project_id: i64,
        command: RunCommand,
        profile_id: Option<&str>,
        model_id: Option<&str>,
    ) -> AttResult<i64> {
        let now = now_rfc3339()?;
        self.conn.execute(
            "INSERT INTO translation_runs (
                project_id, command, profile_id, model_id, status, stats_json, error_summary, started_at, finished_at
            ) VALUES (?1, ?2, ?3, ?4, 'running', '{}', NULL, ?5, NULL)",
            params![project_id, command.as_str(), profile_id, model_id, now],
        )?;
        let run_id = self.conn.last_insert_rowid();
        record_active_run(&self.path, run_id);
        Ok(run_id)
    }

    pub fn finish_run(
        &mut self,
        run_id: i64,
        status: RunStatus,
        stats_json: &Value,
        error_summary: Option<&str>,
    ) -> AttResult<()> {
        let now = now_rfc3339()?;
        let stats_raw = serde_json::to_string(stats_json)?;
        let affected = self.conn.execute(
            "UPDATE translation_runs
             SET status = ?1, stats_json = ?2, error_summary = ?3, finished_at = ?4
             WHERE run_id = ?5",
            params![status.as_str(), stats_raw, error_summary, now, run_id],
        )?;
        if affected == 0 {
            return Err(AttError::fatal(
                "run_not_found",
                format!("translation run {run_id} not found"),
            ));
        }
        clear_active_run(&self.path, run_id);
        Ok(())
    }

    pub fn cancel_run(&mut self, run_id: i64) -> AttResult<usize> {
        let now = now_rfc3339()?;
        let affected = self.conn.execute(
            "UPDATE translation_runs
             SET status = 'cancelled',
                 finished_at = ?1,
                 error_summary = COALESCE(error_summary, 'cancelled by SIGINT')
             WHERE run_id = ?2 AND status = 'running'",
            params![now, run_id],
        )?;
        clear_active_run(&self.path, run_id);
        Ok(affected)
    }

    pub fn cancel_open_runs(&mut self, project_id: Option<i64>) -> AttResult<usize> {
        let now = now_rfc3339()?;
        let affected = match project_id {
            Some(pid) => self.conn.execute(
                "UPDATE translation_runs
                 SET status = 'cancelled',
                     finished_at = ?1,
                     error_summary = COALESCE(error_summary, 'cancelled by SIGINT')
                 WHERE project_id = ?2 AND status = 'running'",
                params![now, pid],
            )?,
            None => self.conn.execute(
                "UPDATE translation_runs
                 SET status = 'cancelled',
                     finished_at = ?1,
                     error_summary = COALESCE(error_summary, 'cancelled by SIGINT')
                 WHERE status = 'running'",
                params![now],
            )?,
        };
        clear_all_active_runs_for(&self.path);
        Ok(affected)
    }

    pub fn recent_runs(
        &self,
        project_id: i64,
        limit: usize,
    ) -> AttResult<Vec<StoredTranslationRun>> {
        let mut stmt = self.conn.prepare(
            "SELECT run_id, project_id, command, profile_id, model_id, status, stats_json, error_summary, started_at, finished_at
             FROM translation_runs
             WHERE project_id = ?1
             ORDER BY started_at DESC, run_id DESC
             LIMIT ?2",
        )?;

        let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);
        let rows = stmt
            .query_map(params![project_id, limit_i64], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, Option<String>>(7)?,
                    row.get::<_, String>(8)?,
                    row.get::<_, Option<String>>(9)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut runs = Vec::with_capacity(rows.len());
        for (
            run_id,
            pid,
            cmd_raw,
            profile_id,
            model_id,
            status_raw,
            stats_raw,
            error_summary,
            started_at,
            finished_at,
        ) in rows
        {
            runs.push(StoredTranslationRun {
                run_id,
                project_id: pid,
                command: cmd_raw.parse()?,
                profile_id,
                model_id,
                status: status_raw.parse()?,
                stats_json: serde_json::from_str(&stats_raw)?,
                error_summary,
                started_at,
                finished_at,
            });
        }

        Ok(runs)
    }

    /// 在单个事务内通过两阶段 `+1_000_000_000` 正偏移序号更新，
    /// 将提取的 IR 幂等同步到 SQLite。
    pub fn reextract_ir(
        &mut self,
        project_id: i64,
        ir: &[IrScope],
        reset_changed_patched: bool,
    ) -> AttResult<ExtractStats> {
        validate_incoming_ir(ir)?;
        let now = now_rfc3339()?;

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        let project_exists: bool = tx
            .query_row(
                "SELECT 1 FROM projects WHERE project_id = ?1",
                params![project_id],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        if !project_exists {
            return Err(AttError::fatal(
                "project_not_found",
                format!("project_id {project_id} not found"),
            ));
        }

        let mut deleted_units: usize = 0;

        // 步骤 1：清理已移除的键（scopes -> groups -> units）。
        let incoming_scopes_by_key: HashMap<&str, &crate::ir::IrScope> = ir
            .iter()
            .map(|scope| (scope.scope_key.as_str(), scope))
            .collect();

        let existing_scopes: Vec<(i64, String)> = {
            let mut stmt =
                tx.prepare("SELECT scope_id, scope_key FROM scopes WHERE project_id = ?1")?;
            stmt.query_map(params![project_id], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?
        };

        let mut surviving_scopes: Vec<(i64, &IrScope)> = Vec::new();
        for (scope_id, scope_key) in existing_scopes {
            if let Some(ir_scope) = incoming_scopes_by_key.get(scope_key.as_str()) {
                surviving_scopes.push((scope_id, ir_scope));
            } else {
                let unit_cnt: i64 = tx.query_row(
                    "SELECT COUNT(*) FROM units u JOIN groups g ON u.group_id = g.group_id WHERE g.scope_id = ?1",
                    params![scope_id],
                    |row| row.get(0),
                )?;
                deleted_units += unit_cnt as usize;
                tx.execute("DELETE FROM scopes WHERE scope_id = ?1", params![scope_id])?;
            }
        }

        for (scope_id, ir_scope) in surviving_scopes {
            let incoming_groups_by_key: HashMap<&str, &crate::ir::IrGroup> = ir_scope
                .groups
                .iter()
                .map(|g| (g.group_key.as_str(), g))
                .collect();

            let existing_groups: Vec<(i64, String)> = {
                let mut stmt =
                    tx.prepare("SELECT group_id, group_key FROM groups WHERE scope_id = ?1")?;
                stmt.query_map(params![scope_id], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
                })?
                .collect::<Result<Vec<_>, _>>()?
            };

            let mut surviving_groups: Vec<(i64, &crate::ir::IrGroup)> = Vec::new();
            for (group_id, group_key) in existing_groups {
                if let Some(ir_group) = incoming_groups_by_key.get(group_key.as_str()) {
                    surviving_groups.push((group_id, ir_group));
                } else {
                    let unit_cnt: i64 = tx.query_row(
                        "SELECT COUNT(*) FROM units WHERE group_id = ?1",
                        params![group_id],
                        |row| row.get(0),
                    )?;
                    deleted_units += unit_cnt as usize;
                    tx.execute("DELETE FROM groups WHERE group_id = ?1", params![group_id])?;
                }
            }

            for (group_id, ir_group) in surviving_groups {
                let incoming_unit_keys: HashSet<&str> =
                    ir_group.units.iter().map(|u| u.unit_key.as_str()).collect();
                let existing_units: Vec<(i64, String)> = {
                    let mut stmt =
                        tx.prepare("SELECT unit_id, unit_key FROM units WHERE group_id = ?1")?;
                    stmt.query_map(params![group_id], |row| {
                        Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
                    })?
                    .collect::<Result<Vec<_>, _>>()?
                };
                for (unit_id, unit_key) in existing_units {
                    if !incoming_unit_keys.contains(unit_key.as_str()) {
                        deleted_units += 1;
                        tx.execute("DELETE FROM units WHERE unit_id = ?1", params![unit_id])?;
                    }
                }
            }
        }

        // 步骤 2：第 1 阶段对所有保留行施加正偏移（+1_000_000_000）。
        tx.execute(
            "UPDATE scopes SET scope_ordinal = scope_ordinal + ?1 WHERE project_id = ?2",
            params![ORDINAL_PHASE1_OFFSET, project_id],
        )?;
        tx.execute(
            "UPDATE groups
             SET group_ordinal = group_ordinal + ?1
             WHERE EXISTS (
                 SELECT 1
                 FROM scopes s
                 WHERE s.scope_id = groups.scope_id
                   AND s.project_id = ?2
             )",
            params![ORDINAL_PHASE1_OFFSET, project_id],
        )?;
        tx.execute(
            "UPDATE units
             SET unit_ordinal = unit_ordinal + ?1
             WHERE EXISTS (
                 SELECT 1
                 FROM groups g
                 JOIN scopes s ON g.scope_id = s.scope_id
                 WHERE g.group_id = units.group_id
                   AND s.project_id = ?2
             )",
            params![ORDINAL_PHASE1_OFFSET, project_id],
        )?;

        // 步骤 3：第 2 阶段以最终非负序号 upsert scopes、groups 与 units。
        let mut stats = ExtractStats {
            deleted_units,
            ..ExtractStats::default()
        };

        let mut scope_ord_list: Vec<&IrScope> = ir.iter().collect();
        scope_ord_list.sort_by_key(|s| s.scope_ordinal);

        for ir_scope in scope_ord_list {
            stats.scopes_total += 1;
            let scope_meta = serde_json::to_string(&ir_scope.metadata_json)?;
            let existing_scope_id: Option<i64> = tx
                .query_row(
                    "SELECT scope_id FROM scopes WHERE project_id = ?1 AND scope_key = ?2",
                    params![project_id, ir_scope.scope_key],
                    |row| row.get(0),
                )
                .optional()?;

            let scope_id = if let Some(sid) = existing_scope_id {
                tx.execute(
                    "UPDATE scopes
                     SET scope_ordinal = ?1, title = ?2, source_file = ?3, metadata_json = ?4
                     WHERE scope_id = ?5",
                    params![
                        i64::from(ir_scope.scope_ordinal),
                        ir_scope.title,
                        ir_scope.source_file,
                        scope_meta,
                        sid
                    ],
                )?;
                sid
            } else {
                tx.execute(
                    "INSERT INTO scopes (project_id, scope_key, scope_ordinal, title, source_file, metadata_json)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![
                        project_id,
                        ir_scope.scope_key,
                        i64::from(ir_scope.scope_ordinal),
                        ir_scope.title,
                        ir_scope.source_file,
                        scope_meta
                    ],
                )?;
                tx.last_insert_rowid()
            };

            let mut group_ord_list: Vec<&crate::ir::IrGroup> = ir_scope.groups.iter().collect();
            group_ord_list.sort_by_key(|g| g.group_ordinal);

            for ir_group in group_ord_list {
                stats.groups_total += 1;
                let group_meta = serde_json::to_string(&ir_group.metadata_json)?;
                let existing_group_id: Option<i64> = tx
                    .query_row(
                        "SELECT group_id FROM groups WHERE scope_id = ?1 AND group_key = ?2",
                        params![scope_id, ir_group.group_key],
                        |row| row.get(0),
                    )
                    .optional()?;

                let group_id = if let Some(gid) = existing_group_id {
                    tx.execute(
                        "UPDATE groups
                         SET group_ordinal = ?1, kind = ?2, context_note = ?3, metadata_json = ?4
                         WHERE group_id = ?5",
                        params![
                            i64::from(ir_group.group_ordinal),
                            ir_group.kind.as_str(),
                            ir_group.context_note,
                            group_meta,
                            gid
                        ],
                    )?;
                    gid
                } else {
                    tx.execute(
                        "INSERT INTO groups (scope_id, group_key, group_ordinal, kind, context_note, metadata_json)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                        params![
                            scope_id,
                            ir_group.group_key,
                            i64::from(ir_group.group_ordinal),
                            ir_group.kind.as_str(),
                            ir_group.context_note,
                            group_meta
                        ],
                    )?;
                    tx.last_insert_rowid()
                };

                let mut unit_ord_list: Vec<&crate::ir::IrUnit> = ir_group.units.iter().collect();
                unit_ord_list.sort_by_key(|u| u.unit_ordinal);

                for ir_unit in unit_ord_list {
                    stats.units_total += 1;
                    let canonical_hash =
                        compute_source_hash(&ir_unit.unit_key, ir_unit.role, &ir_unit.source_text);
                    let source_hash = if ir_unit.source_hash.is_empty() {
                        canonical_hash
                    } else if ir_unit.source_hash == canonical_hash {
                        ir_unit.source_hash.clone()
                    } else {
                        return Err(AttError::validation(
                            "invalid_source_hash",
                            format!(
                                "unit `{}` provided source_hash `{}` does not match canonical hash `{canonical_hash}`",
                                ir_unit.unit_key, ir_unit.source_hash
                            ),
                        ));
                    };

                    let locator_raw = serde_json::to_string(&ir_unit.locator_json)?;
                    let spans_raw = serde_json::to_string(&ir_unit.protected_spans)?;

                    let existing_unit = tx
                        .query_row(
                            "SELECT unit_id, source_hash, status, review_flags_json,
                                    protected_spans_json, translated_text
                             FROM units
                             WHERE group_id = ?1 AND unit_key = ?2",
                            params![group_id, ir_unit.unit_key],
                            |row| {
                                Ok((
                                    row.get::<_, i64>(0)?,
                                    row.get::<_, String>(1)?,
                                    row.get::<_, String>(2)?,
                                    row.get::<_, String>(3)?,
                                    row.get::<_, String>(4)?,
                                    row.get::<_, Option<String>>(5)?,
                                ))
                            },
                        )
                        .optional()?;

                    match existing_unit {
                        None => {
                            stats.inserted += 1;
                            tx.execute(
                                "INSERT INTO units (
                                    group_id, unit_key, unit_ordinal, role, source_text, source_hash,
                                    locator_json, protected_spans_json, translated_text, status,
                                    review_flags_json, error_json, retry_count, updated_at
                                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL, ?9, '[]', NULL, 0, ?10)",
                                params![
                                    group_id,
                                    ir_unit.unit_key,
                                    i64::from(ir_unit.unit_ordinal),
                                    ir_unit.role.as_str(),
                                    ir_unit.source_text,
                                    source_hash,
                                    locator_raw,
                                    spans_raw,
                                    ir_unit.initial_status.as_str(),
                                    now
                                ],
                            )?;
                        }
                        Some((
                            unit_id,
                            old_hash,
                            old_status_raw,
                            old_flags_raw,
                            old_spans_raw,
                            old_translated,
                        )) => {
                            let old_status: UnitStatus = old_status_raw.parse()?;
                            if old_hash == source_hash {
                                let spans_changed = if old_spans_raw == spans_raw {
                                    false
                                } else {
                                    match serde_json::from_str::<Vec<ProtectedSpan>>(&old_spans_raw)
                                    {
                                        Ok(old_spans) => old_spans != ir_unit.protected_spans,
                                        Err(_) => true,
                                    }
                                };

                                if !spans_changed {
                                    stats.unchanged += 1;
                                    tx.execute(
                                        "UPDATE units
                                         SET unit_ordinal = ?1, role = ?2, locator_json = ?3,
                                             protected_spans_json = ?4, updated_at = ?5
                                         WHERE unit_id = ?6",
                                        params![
                                            i64::from(ir_unit.unit_ordinal),
                                            ir_unit.role.as_str(),
                                            locator_raw,
                                            spans_raw,
                                            now,
                                            unit_id
                                        ],
                                    )?;
                                } else {
                                    match old_status {
                                        UnitStatus::Pending | UnitStatus::Skipped => {
                                            if old_status != ir_unit.initial_status {
                                                stats.changed_reset += 1;
                                            } else {
                                                stats.unchanged += 1;
                                            }
                                            tx.execute(
                                                "UPDATE units
                                                 SET unit_ordinal = ?1, role = ?2, locator_json = ?3,
                                                     protected_spans_json = ?4, status = ?5,
                                                     updated_at = ?6
                                                 WHERE unit_id = ?7",
                                                params![
                                                    i64::from(ir_unit.unit_ordinal),
                                                    ir_unit.role.as_str(),
                                                    locator_raw,
                                                    spans_raw,
                                                    ir_unit.initial_status.as_str(),
                                                    now,
                                                    unit_id
                                                ],
                                            )?;
                                        }
                                        UnitStatus::Translated | UnitStatus::Patched => {
                                            let incompat_reason = match old_translated.as_deref() {
                                                Some(tr) => validate_restored_patch_text(
                                                    &ir_unit.protected_spans,
                                                    tr,
                                                )
                                                .err(),
                                                None => Some(
                                                    "existing translated/patched unit has NULL translated_text"
                                                        .to_string(),
                                                ),
                                            };
                                            if let Some(reason) = incompat_reason {
                                                stats.spans_changed_rejected += 1;
                                                let err_raw = serde_json::to_string(&json!({
                                                    "code": "placeholder_rules_changed_incompatible",
                                                    "previous_status": old_status.as_str(),
                                                    "message": format!(
                                                        "existing translation is incompatible with updated protected_spans: {reason}"
                                                    ),
                                                }))?;
                                                tx.execute(
                                                    "UPDATE units
                                                     SET unit_ordinal = ?1, role = ?2, locator_json = ?3,
                                                         protected_spans_json = ?4, status = 'rejected',
                                                         error_json = ?5, updated_at = ?6
                                                     WHERE unit_id = ?7",
                                                    params![
                                                        i64::from(ir_unit.unit_ordinal),
                                                        ir_unit.role.as_str(),
                                                        locator_raw,
                                                        spans_raw,
                                                        err_raw,
                                                        now,
                                                        unit_id
                                                    ],
                                                )?;
                                            } else {
                                                stats.unchanged += 1;
                                                tx.execute(
                                                    "UPDATE units
                                                     SET unit_ordinal = ?1, role = ?2, locator_json = ?3,
                                                         protected_spans_json = ?4, updated_at = ?5
                                                     WHERE unit_id = ?6",
                                                    params![
                                                        i64::from(ir_unit.unit_ordinal),
                                                        ir_unit.role.as_str(),
                                                        locator_raw,
                                                        spans_raw,
                                                        now,
                                                        unit_id
                                                    ],
                                                )?;
                                            }
                                        }
                                        UnitStatus::Rejected => {
                                            stats.unchanged += 1;
                                            tx.execute(
                                                "UPDATE units
                                                 SET unit_ordinal = ?1, role = ?2, locator_json = ?3,
                                                     protected_spans_json = ?4, updated_at = ?5
                                                 WHERE unit_id = ?6",
                                                params![
                                                    i64::from(ir_unit.unit_ordinal),
                                                    ir_unit.role.as_str(),
                                                    locator_raw,
                                                    spans_raw,
                                                    now,
                                                    unit_id
                                                ],
                                            )?;
                                        }
                                    }
                                }
                            } else if old_status == UnitStatus::Patched && !reset_changed_patched {
                                stats.changed_patched_flagged += 1;
                                let mut flags: Vec<String> = serde_json::from_str(&old_flags_raw)?;
                                if !flags.iter().any(|f| f == STALE_PATCH_FLAG) {
                                    flags.push(STALE_PATCH_FLAG.to_string());
                                }
                                let flags_raw = serde_json::to_string(&flags)?;
                                tx.execute(
                                    "UPDATE units
                                     SET unit_ordinal = ?1, role = ?2, source_text = ?3, source_hash = ?4,
                                         locator_json = ?5, protected_spans_json = ?6,
                                         review_flags_json = ?7, updated_at = ?8
                                     WHERE unit_id = ?9",
                                    params![
                                        i64::from(ir_unit.unit_ordinal),
                                        ir_unit.role.as_str(),
                                        ir_unit.source_text,
                                        source_hash,
                                        locator_raw,
                                        spans_raw,
                                        flags_raw,
                                        now,
                                        unit_id
                                    ],
                                )?;
                            } else {
                                stats.changed_reset += 1;
                                tx.execute(
                                    "UPDATE units
                                     SET unit_ordinal = ?1, role = ?2, source_text = ?3, source_hash = ?4,
                                         locator_json = ?5, protected_spans_json = ?6,
                                         translated_text = NULL, status = ?7,
                                         review_flags_json = '[]', error_json = NULL,
                                         retry_count = 0, updated_at = ?8
                                     WHERE unit_id = ?9",
                                    params![
                                        i64::from(ir_unit.unit_ordinal),
                                        ir_unit.role.as_str(),
                                        ir_unit.source_text,
                                        source_hash,
                                        locator_raw,
                                        spans_raw,
                                        ir_unit.initial_status.as_str(),
                                        now,
                                        unit_id
                                    ],
                                )?;
                            }
                        }
                    }
                }
            }
        }

        tx.execute(
            "UPDATE projects SET updated_at = ?1 WHERE project_id = ?2",
            params![now, project_id],
        )?;

        {
            let mut stmt = tx.prepare(
                "SELECT u.status, COUNT(*)
                 FROM units u
                 JOIN groups g ON u.group_id = g.group_id
                 JOIN scopes s ON g.scope_id = s.scope_id
                 WHERE s.project_id = ?1
                 GROUP BY u.status",
            )?;
            let rows = stmt
                .query_map(params![project_id], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            for (st_raw, cnt) in rows {
                let st: UnitStatus = st_raw.parse()?;
                let cnt = cnt as usize;
                match st {
                    UnitStatus::Pending => stats.pending = cnt,
                    UnitStatus::Skipped => stats.skipped = cnt,
                    UnitStatus::Translated => stats.translated = cnt,
                    UnitStatus::Patched => stats.patched = cnt,
                    UnitStatus::Rejected => stats.rejected = cnt,
                }
            }
        }

        tx.commit()?;
        Ok(stats)
    }

    pub fn query_units(&self, project_id: i64, filter: &QueryFilter) -> AttResult<QueryResult> {
        let mut conditions = vec!["s.project_id = ?".to_string()];
        let mut bind_values: Vec<SqlValue> = vec![SqlValue::Integer(project_id)];

        if !filter.statuses.is_empty() {
            let placeholders = vec!["?"; filter.statuses.len()].join(", ");
            conditions.push(format!("u.status IN ({placeholders})"));
            for st in &filter.statuses {
                bind_values.push(SqlValue::Text(st.as_str().to_string()));
            }
        }

        if let Some(scope) = &filter.scope {
            conditions.push("s.scope_key = ?".to_string());
            bind_values.push(SqlValue::Text(scope.clone()));
        }

        if let Some(kind) = &filter.kind {
            conditions.push("g.kind = ?".to_string());
            bind_values.push(SqlValue::Text(kind.as_str().to_string()));
        }

        if let Some(role) = &filter.role {
            conditions.push("u.role = ?".to_string());
            bind_values.push(SqlValue::Text(role.as_str().to_string()));
        }

        if let Some(source_file) = &filter.source_file {
            conditions.push("s.source_file = ?".to_string());
            bind_values.push(SqlValue::Text(source_file.replace('\\', "/")));
        }

        if !filter.unit_ids.is_empty() {
            let placeholders = vec!["?"; filter.unit_ids.len()].join(", ");
            conditions.push(format!("u.unit_id IN ({placeholders})"));
            for &uid in &filter.unit_ids {
                bind_values.push(SqlValue::Integer(uid));
            }
        }

        if let Some(search) = &filter.search {
            conditions.push(
                "(instr(u.source_text, ?) > 0 OR instr(COALESCE(u.translated_text, ''), ?) > 0)"
                    .to_string(),
            );
            bind_values.push(SqlValue::Text(search.clone()));
            bind_values.push(SqlValue::Text(search.clone()));
        }

        if let Some(flag) = &filter.flag {
            conditions.push(
                "EXISTS (SELECT 1 FROM json_each(u.review_flags_json) WHERE value = ?)".to_string(),
            );
            bind_values.push(SqlValue::Text(flag.clone()));
        }

        let where_clause = conditions.join(" AND ");
        let count_sql = format!(
            "SELECT COUNT(*)
             FROM units u
             JOIN groups g ON u.group_id = g.group_id
             JOIN scopes s ON g.scope_id = s.scope_id
             WHERE {where_clause}"
        );

        let total_matched: i64 =
            self.conn
                .query_row(&count_sql, params_from_iter(bind_values.iter()), |row| {
                    row.get(0)
                })?;

        let select_sql = format!(
            "SELECT u.unit_id, s.scope_id, s.scope_key, s.source_file, g.group_key, g.context_note,
                    u.unit_key, s.scope_ordinal, g.group_ordinal, u.unit_ordinal,
                    g.kind, u.role, u.status, u.source_text, u.source_hash,
                    u.translated_text, u.review_flags_json, u.error_json
             FROM units u
             JOIN groups g ON u.group_id = g.group_id
             JOIN scopes s ON g.scope_id = s.scope_id
             WHERE {where_clause}
             ORDER BY s.scope_ordinal ASC, g.group_ordinal ASC, u.unit_ordinal ASC
             LIMIT ? OFFSET ?"
        );

        let mut select_params = bind_values;
        select_params.push(SqlValue::Integer(
            i64::try_from(filter.limit).unwrap_or(i64::MAX),
        ));
        select_params.push(SqlValue::Integer(
            i64::try_from(filter.offset).unwrap_or(i64::MAX),
        ));

        let mut stmt = self.conn.prepare(&select_sql)?;
        let raw_rows = stmt
            .query_map(params_from_iter(select_params.iter()), |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, u32>(7)?,
                    row.get::<_, u32>(8)?,
                    row.get::<_, u32>(9)?,
                    row.get::<_, String>(10)?,
                    row.get::<_, String>(11)?,
                    row.get::<_, String>(12)?,
                    row.get::<_, String>(13)?,
                    row.get::<_, String>(14)?,
                    row.get::<_, Option<String>>(15)?,
                    row.get::<_, String>(16)?,
                    row.get::<_, Option<String>>(17)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut before_stmt = self.conn.prepare(
            "SELECT u2.unit_id, u2.role, u2.status, u2.source_text, u2.translated_text
             FROM units u2
             JOIN groups g2 ON u2.group_id = g2.group_id
             WHERE g2.scope_id = ?1
               AND (g2.group_ordinal < ?2 OR (g2.group_ordinal = ?2 AND u2.unit_ordinal < ?3))
             ORDER BY g2.group_ordinal DESC, u2.unit_ordinal DESC
             LIMIT ?4",
        )?;

        let mut after_stmt = self.conn.prepare(
            "SELECT u2.unit_id, u2.role, u2.status, u2.source_text, u2.translated_text
             FROM units u2
             JOIN groups g2 ON u2.group_id = g2.group_id
             WHERE g2.scope_id = ?1
               AND (g2.group_ordinal > ?2 OR (g2.group_ordinal = ?2 AND u2.unit_ordinal > ?3))
             ORDER BY g2.group_ordinal ASC, u2.unit_ordinal ASC
             LIMIT ?4",
        )?;

        let before_limit = i64::try_from(filter.before).unwrap_or(i64::MAX);
        let after_limit = i64::try_from(filter.after).unwrap_or(i64::MAX);

        let mut results = Vec::with_capacity(raw_rows.len());
        for (
            unit_id,
            scope_id,
            scope_key,
            source_file,
            group_key,
            context_note,
            unit_key,
            scope_ord,
            group_ord,
            unit_ord,
            kind_raw,
            role_raw,
            status_raw,
            source_text,
            source_hash,
            translated_text,
            flags_raw,
            error_raw,
        ) in raw_rows
        {
            let context_before = if filter.before > 0 {
                let rows = before_stmt
                    .query_map(
                        params![
                            scope_id,
                            i64::from(group_ord),
                            i64::from(unit_ord),
                            before_limit
                        ],
                        |row| {
                            Ok((
                                row.get::<_, i64>(0)?,
                                row.get::<_, String>(1)?,
                                row.get::<_, String>(2)?,
                                row.get::<_, String>(3)?,
                                row.get::<_, Option<String>>(4)?,
                            ))
                        },
                    )?
                    .collect::<Result<Vec<_>, _>>()?;
                let mut items = Vec::with_capacity(rows.len());
                for (cid, r_raw, s_raw, src, tr) in rows {
                    items.push(QueryContextItem {
                        unit_id: cid,
                        role: r_raw.parse()?,
                        status: s_raw.parse()?,
                        source_text: src,
                        translated_text: tr,
                    });
                }
                items.reverse();
                items
            } else {
                Vec::new()
            };

            let context_after = if filter.after > 0 {
                let rows = after_stmt
                    .query_map(
                        params![
                            scope_id,
                            i64::from(group_ord),
                            i64::from(unit_ord),
                            after_limit
                        ],
                        |row| {
                            Ok((
                                row.get::<_, i64>(0)?,
                                row.get::<_, String>(1)?,
                                row.get::<_, String>(2)?,
                                row.get::<_, String>(3)?,
                                row.get::<_, Option<String>>(4)?,
                            ))
                        },
                    )?
                    .collect::<Result<Vec<_>, _>>()?;
                let mut items = Vec::with_capacity(rows.len());
                for (cid, r_raw, s_raw, src, tr) in rows {
                    items.push(QueryContextItem {
                        unit_id: cid,
                        role: r_raw.parse()?,
                        status: s_raw.parse()?,
                        source_text: src,
                        translated_text: tr,
                    });
                }
                items
            } else {
                Vec::new()
            };

            let review_flags: Vec<String> = serde_json::from_str(&flags_raw)?;
            let error: Option<Value> =
                error_raw.as_deref().map(serde_json::from_str).transpose()?;

            results.push(QueryResultItem {
                unit_id,
                scope_key,
                source_file,
                group_key,
                context_note,
                unit_key,
                ordinal: [scope_ord, group_ord, unit_ord],
                kind: kind_raw.parse()?,
                role: role_raw.parse()?,
                status: status_raw.parse()?,
                source_text,
                source_hash,
                translated_text,
                review_flags,
                error,
                context_before,
                context_after,
            });
        }

        Ok(QueryResult {
            total_matched: total_matched as usize,
            results,
        })
    }

    pub fn apply_patches(
        &mut self,
        project_id: i64,
        patches: &[PatchEntry],
        dry_run: bool,
        span_validator: &dyn Fn(&StoredUnit, &str) -> Result<(), String>,
    ) -> AttResult<PatchReport> {
        let ops: Vec<PatchOperation> = patches.iter().cloned().map(PatchOperation::Patch).collect();
        self.apply_patch_operations(project_id, &ops, dry_run, span_validator)
    }

    pub fn apply_patch_operations(
        &mut self,
        project_id: i64,
        operations: &[PatchOperation],
        dry_run: bool,
        span_validator: &dyn Fn(&StoredUnit, &str) -> Result<(), String>,
    ) -> AttResult<PatchReport> {
        if operations.is_empty() {
            return Err(AttError::validation(
                "empty_patch_batch",
                "at least one patch entry is required",
            ));
        }

        let now = now_rfc3339()?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        let review_ctx = load_review_context_in_tx(&tx, project_id)?;

        let mut conflicts: Vec<PatchConflict> = Vec::new();
        let mut seen_unit_ids: HashSet<i64> = HashSet::with_capacity(operations.len());
        let mut loaded_units: HashMap<i64, StoredUnit> = HashMap::with_capacity(operations.len());

        for op in operations {
            let (unit_id, expected_source_hash) = match op {
                PatchOperation::Patch(entry) => {
                    (entry.unit_id, entry.expected_source_hash.as_ref())
                }
                PatchOperation::Reset {
                    unit_id,
                    expected_source_hash,
                } => (*unit_id, expected_source_hash.as_ref()),
            };

            if !seen_unit_ids.insert(unit_id) {
                conflicts.push(PatchConflict {
                    unit_id,
                    reason: "duplicate_unit_id".to_string(),
                    expected_source_hash: None,
                    actual_source_hash: None,
                    message: Some(format!(
                        "unit_id {unit_id} appears multiple times in the same patch batch"
                    )),
                });
                continue;
            }

            let Some(unit) = load_stored_unit_in_tx(&tx, project_id, unit_id)? else {
                conflicts.push(PatchConflict {
                    unit_id,
                    reason: "unit_not_found".to_string(),
                    expected_source_hash: expected_source_hash.cloned(),
                    actual_source_hash: None,
                    message: Some(format!(
                        "unit_id {unit_id} does not exist in project {project_id}"
                    )),
                });
                continue;
            };

            if let Some(expected) = expected_source_hash
                && expected != &unit.source_hash
            {
                conflicts.push(PatchConflict {
                    unit_id,
                    reason: "source_hash_mismatch".to_string(),
                    expected_source_hash: Some(expected.clone()),
                    actual_source_hash: Some(unit.source_hash.clone()),
                    message: None,
                });
                continue;
            }

            if let PatchOperation::Patch(entry) = op {
                if let Err(msg) = validate_translation_invariants(
                    &unit.source_text,
                    &entry.translated_text,
                    unit.role,
                ) {
                    conflicts.push(PatchConflict {
                        unit_id,
                        reason: "translation_invariant_violation".to_string(),
                        expected_source_hash: None,
                        actual_source_hash: None,
                        message: Some(msg),
                    });
                }

                if let Err(msg) = span_validator(&unit, &entry.translated_text) {
                    conflicts.push(PatchConflict {
                        unit_id,
                        reason: "protected_span_mismatch".to_string(),
                        expected_source_hash: None,
                        actual_source_hash: None,
                        message: Some(msg),
                    });
                }
            }

            loaded_units.insert(unit_id, unit);
        }

        if !conflicts.is_empty() {
            let conflict_count = conflicts.len();
            tx.rollback()?;
            return Err(AttError::validation_with_details(
                "patch_validation_or_conflict",
                format!(
                    "{conflict_count} patch entry(ies) failed validation or optimistic lock; batch rolled back"
                ),
                json!({ "conflicts": conflicts }),
            ));
        }

        if dry_run {
            tx.rollback()?;
            return Ok(PatchReport {
                applied: 0,
                patched: 0,
                reset: 0,
                validated: operations.len(),
                dry_run: true,
                rolled_back: true,
            });
        }

        let mut patched_count: usize = 0;
        let mut reset_count: usize = 0;

        for op in operations {
            match op {
                PatchOperation::Patch(entry) => {
                    patched_count += 1;
                    let flags_raw = if entry.clear_review_flags {
                        "[]".to_string()
                    } else if let (Some(unit), Some(ctx)) =
                        (loaded_units.get(&entry.unit_id), review_ctx.as_ref())
                    {
                        let mut flags = review_unit_translation(
                            &ctx.source_lang,
                            &ctx.target_lang,
                            &unit.source_text,
                            &entry.translated_text,
                            &unit.protected_spans,
                            &ctx.allowed_terms,
                        );
                        if check_terminology_mismatch(
                            &unit.source_text,
                            &entry.translated_text,
                            &unit.protected_spans,
                            &ctx.term_pairs,
                        ) && !flags.iter().any(|f| f == "terminology_mismatch")
                        {
                            flags.push("terminology_mismatch".to_string());
                        }
                        serde_json::to_string(&flags)?
                    } else {
                        "[]".to_string()
                    };
                    tx.execute(
                        "UPDATE units
                         SET status = 'patched',
                             translated_text = ?1,
                             error_json = NULL,
                             review_flags_json = ?2,
                             updated_at = ?3
                         WHERE unit_id = ?4",
                        params![entry.translated_text, flags_raw, now, entry.unit_id],
                    )?;
                }
                PatchOperation::Reset { unit_id, .. } => {
                    reset_count += 1;
                    tx.execute(
                        "UPDATE units
                         SET status = 'pending',
                             translated_text = NULL,
                             review_flags_json = '[]',
                             error_json = NULL,
                             retry_count = 0,
                             updated_at = ?1
                         WHERE unit_id = ?2",
                        params![now, unit_id],
                    )?;
                }
            }
        }

        let applied = patched_count + reset_count;
        let stats_raw = serde_json::to_string(&json!({
            "applied": applied,
            "patched": patched_count,
            "reset": reset_count,
        }))?;
        tx.execute(
            "INSERT INTO translation_runs (
                project_id, command, profile_id, model_id, status, stats_json, error_summary, started_at, finished_at
            ) VALUES (?1, 'patch', NULL, NULL, 'completed', ?2, NULL, ?3, ?3)",
            params![project_id, stats_raw, now],
        )?;

        tx.execute(
            "UPDATE projects SET updated_at = ?1 WHERE project_id = ?2",
            params![now, project_id],
        )?;

        tx.commit()?;

        Ok(PatchReport {
            applied,
            patched: patched_count,
            reset: reset_count,
            validated: operations.len(),
            dry_run: false,
            rolled_back: false,
        })
    }

    /// 按筛选条件将已翻译/已修补/已拒绝单元批量重置为 `pending` 以支持局部重翻。
    /// 至少须提供一项筛选条件以防误清全库。
    pub fn reset_units_to_pending(
        &mut self,
        project_id: i64,
        filter: &ResetToPendingFilter,
        dry_run: bool,
    ) -> AttResult<ResetToPendingReport> {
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

        let effective_statuses: Vec<UnitStatus> = if filter.statuses.is_empty() {
            vec![
                UnitStatus::Translated,
                UnitStatus::Patched,
                UnitStatus::Rejected,
            ]
        } else {
            filter.statuses.clone()
        };

        let mut conditions = vec!["s.project_id = ?".to_string()];
        let mut bind_values: Vec<SqlValue> = vec![SqlValue::Integer(project_id)];

        let status_placeholders = vec!["?"; effective_statuses.len()].join(", ");
        conditions.push(format!("u.status IN ({status_placeholders})"));
        for st in &effective_statuses {
            bind_values.push(SqlValue::Text(st.as_str().to_string()));
        }

        if !filter.unit_ids.is_empty() {
            let placeholders = vec!["?"; filter.unit_ids.len()].join(", ");
            conditions.push(format!("u.unit_id IN ({placeholders})"));
            for &uid in &filter.unit_ids {
                bind_values.push(SqlValue::Integer(uid));
            }
        }

        if let Some(scope) = &filter.scope {
            conditions.push("s.scope_key = ?".to_string());
            bind_values.push(SqlValue::Text(scope.clone()));
        }

        if let Some(flag) = &filter.flag {
            conditions.push(
                "EXISTS (SELECT 1 FROM json_each(u.review_flags_json) WHERE value = ?)".to_string(),
            );
            bind_values.push(SqlValue::Text(flag.clone()));
        }

        let where_clause = conditions.join(" AND ");
        let now = now_rfc3339()?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        let select_sql = format!(
            "SELECT u.unit_id, s.scope_key, g.group_key, u.unit_key, u.status,
                    u.source_text, u.translated_text, u.review_flags_json
             FROM units u
             JOIN groups g ON u.group_id = g.group_id
             JOIN scopes s ON g.scope_id = s.scope_id
             WHERE {where_clause}
             ORDER BY s.scope_ordinal ASC, g.group_ordinal ASC, u.unit_ordinal ASC"
        );

        let matched_rows = {
            let mut stmt = tx.prepare(&select_sql)?;
            stmt.query_map(params_from_iter(bind_values.iter()), |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, Option<String>>(6)?,
                    row.get::<_, String>(7)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?
        };

        let matched = matched_rows.len();
        let mut samples = Vec::with_capacity(matched.min(MAX_RESET_SAMPLES));
        for (
            unit_id,
            scope_key,
            group_key,
            unit_key,
            status_raw,
            source_text,
            translated_text,
            flags_raw,
        ) in matched_rows.iter().take(MAX_RESET_SAMPLES)
        {
            samples.push(ResetSampleItem {
                unit_id: *unit_id,
                scope_key: scope_key.clone(),
                group_key: group_key.clone(),
                unit_key: unit_key.clone(),
                status: status_raw.parse()?,
                source_text: source_text.clone(),
                translated_text: translated_text.clone(),
                review_flags: serde_json::from_str(flags_raw)?,
            });
        }

        if dry_run {
            tx.rollback()?;
            return Ok(ResetToPendingReport {
                matched,
                reset: 0,
                dry_run: true,
                rolled_back: true,
                samples,
            });
        }

        {
            let mut update_stmt = tx.prepare(
                "UPDATE units
                 SET status = 'pending',
                     translated_text = NULL,
                     review_flags_json = '[]',
                     error_json = NULL,
                     retry_count = 0,
                     updated_at = ?1
                 WHERE unit_id = ?2",
            )?;
            for (unit_id, ..) in &matched_rows {
                update_stmt.execute(params![now, unit_id])?;
            }
        }

        if matched > 0 {
            let stats_raw = serde_json::to_string(&json!({ "reset_to_pending": matched }))?;
            tx.execute(
                "INSERT INTO translation_runs (
                    project_id, command, profile_id, model_id, status, stats_json, error_summary, started_at, finished_at
                ) VALUES (?1, 'patch', NULL, NULL, 'completed', ?2, NULL, ?3, ?3)",
                params![project_id, stats_raw, now],
            )?;
            tx.execute(
                "UPDATE projects SET updated_at = ?1 WHERE project_id = ?2",
                params![now, project_id],
            )?;
        }

        tx.commit()?;

        Ok(ResetToPendingReport {
            matched,
            reset: matched,
            dry_run: false,
            rolled_back: false,
            samples,
        })
    }

    pub fn load_resolved_units(&self, project_id: i64) -> AttResult<Vec<ResolvedUnit>> {
        let mut stmt = self.conn.prepare(
            "SELECT u.unit_id, s.scope_key, s.source_file, g.group_key, u.unit_key,
                    g.kind, u.role, u.status, u.source_text, u.translated_text,
                    u.review_flags_json, u.locator_json
             FROM units u
             JOIN groups g ON u.group_id = g.group_id
             JOIN scopes s ON g.scope_id = s.scope_id
             WHERE s.project_id = ?1
             ORDER BY s.scope_ordinal ASC, g.group_ordinal ASC, u.unit_ordinal ASC",
        )?;

        let rows = stmt
            .query_map(params![project_id], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, String>(7)?,
                    row.get::<_, String>(8)?,
                    row.get::<_, Option<String>>(9)?,
                    row.get::<_, String>(10)?,
                    row.get::<_, String>(11)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut out = Vec::with_capacity(rows.len());
        for (
            unit_id,
            scope_key,
            source_file,
            group_key,
            unit_key,
            kind_raw,
            role_raw,
            status_raw,
            source_text,
            translated_text,
            flags_raw,
            locator_raw,
        ) in rows
        {
            let status: UnitStatus = status_raw.parse()?;
            let final_text = match status {
                UnitStatus::Translated | UnitStatus::Patched => {
                    translated_text.ok_or_else(|| {
                        AttError::fatal(
                            "invalid_unit_state",
                            format!(
                                "unit {unit_id} has status `{status}` but NULL translated_text"
                            ),
                        )
                    })?
                }
                UnitStatus::Pending | UnitStatus::Rejected | UnitStatus::Skipped => {
                    source_text.clone()
                }
            };
            out.push(ResolvedUnit {
                unit_id,
                scope_key,
                source_file,
                group_key,
                unit_key,
                kind: kind_raw.parse()?,
                role: role_raw.parse()?,
                status,
                source_text,
                final_text,
                review_flags: serde_json::from_str(&flags_raw)?,
                locator_json: serde_json::from_str(&locator_raw)?,
            });
        }

        Ok(out)
    }

    pub fn load_existing_unit_ids(
        &self,
        project_id: i64,
    ) -> AttResult<HashMap<(String, String, String), i64>> {
        let mut stmt = self.conn.prepare(
            "SELECT s.scope_key, g.group_key, u.unit_key, u.unit_id
             FROM units u
             JOIN groups g ON u.group_id = g.group_id
             JOIN scopes s ON g.scope_id = s.scope_id
             WHERE s.project_id = ?1",
        )?;
        let rows = stmt
            .query_map(params![project_id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut map = HashMap::with_capacity(rows.len());
        for (scope_key, group_key, unit_key, unit_id) in rows {
            map.insert((scope_key, group_key, unit_key), unit_id);
        }
        Ok(map)
    }

    pub fn load_unit_protected_spans(
        &self,
        project_id: i64,
    ) -> AttResult<HashMap<i64, Vec<ProtectedSpan>>> {
        let mut stmt = self.conn.prepare(
            "SELECT u.unit_id, u.protected_spans_json
             FROM units u
             JOIN groups g ON u.group_id = g.group_id
             JOIN scopes s ON g.scope_id = s.scope_id
             WHERE s.project_id = ?1",
        )?;
        let rows = stmt
            .query_map(params![project_id], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut map = HashMap::with_capacity(rows.len());
        for (unit_id, spans_raw) in rows {
            let spans: Vec<ProtectedSpan> = serde_json::from_str(&spans_raw)?;
            map.insert(unit_id, spans);
        }
        Ok(map)
    }

    pub fn mark_write_back_at(&mut self, project_id: i64) -> AttResult<String> {
        let now = now_rfc3339()?;
        let affected = self.conn.execute(
            "UPDATE projects
             SET last_write_back_at = ?1, updated_at = ?1
             WHERE project_id = ?2",
            params![now, project_id],
        )?;
        if affected == 0 {
            return Err(AttError::fatal(
                "project_not_found",
                format!("project_id {project_id} not found"),
            ));
        }
        Ok(now)
    }

    pub fn status_stats(&self, project_id: i64) -> AttResult<ProjectStatusStats> {
        let project = self.get_project()?;
        if project.project_id != project_id {
            return Err(AttError::fatal(
                "project_not_found",
                format!("project_id {project_id} not found"),
            ));
        }

        let scopes_total: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM scopes WHERE project_id = ?1",
            params![project_id],
            |row| row.get(0),
        )?;
        let groups_total: i64 = self.conn.query_row(
            "SELECT COUNT(*)
             FROM groups g
             JOIN scopes s ON g.scope_id = s.scope_id
             WHERE s.project_id = ?1",
            params![project_id],
            |row| row.get(0),
        )?;

        let mut counts = StatusCounts::default();
        let mut units_total: usize = 0;
        {
            let mut stmt = self.conn.prepare(
                "SELECT u.status, COUNT(*)
                 FROM units u
                 JOIN groups g ON u.group_id = g.group_id
                 JOIN scopes s ON g.scope_id = s.scope_id
                 WHERE s.project_id = ?1
                 GROUP BY u.status",
            )?;
            let rows = stmt
                .query_map(params![project_id], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;

            for (status_raw, count_raw) in rows {
                let cnt = count_raw as usize;
                units_total += cnt;
                match status_raw.parse::<UnitStatus>()? {
                    UnitStatus::Pending => counts.pending = cnt,
                    UnitStatus::Translated => counts.translated = cnt,
                    UnitStatus::Patched => counts.patched = cnt,
                    UnitStatus::Rejected => counts.rejected = cnt,
                    UnitStatus::Skipped => counts.skipped = cnt,
                }
            }
        }

        let mut review_flags: BTreeMap<String, usize> = BTreeMap::new();
        {
            let mut stmt = self.conn.prepare(
                "SELECT j.value, COUNT(*)
                 FROM units u
                 JOIN groups g ON u.group_id = g.group_id
                 JOIN scopes s ON g.scope_id = s.scope_id
                 JOIN json_each(u.review_flags_json) j
                 WHERE s.project_id = ?1
                 GROUP BY j.value",
            )?;
            let rows = stmt
                .query_map(params![project_id], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            for (flag, cnt) in rows {
                review_flags.insert(flag, cnt as usize);
            }
        }

        let resources = {
            let mut stmt = self.conn.prepare(
                "SELECT resource_kind, content_hash, updated_at
                 FROM resources
                 WHERE project_id = ?1
                 ORDER BY resource_kind ASC",
            )?;
            let rows = stmt
                .query_map(params![project_id], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            let mut res = Vec::with_capacity(rows.len());
            for (kind_raw, content_hash, updated_at) in rows {
                res.push(ResourceSummary {
                    resource_kind: kind_raw.parse()?,
                    content_hash,
                    updated_at,
                });
            }
            res
        };

        let recent_runs = self.recent_runs(project_id, 10)?;

        Ok(ProjectStatusStats {
            project,
            scopes_total: scopes_total as usize,
            groups_total: groups_total as usize,
            units_total,
            counts_by_status: counts,
            review_flags,
            resources,
            recent_runs,
        })
    }

    pub fn load_stored_scopes(&self, project_id: i64) -> AttResult<Vec<StoredScope>> {
        let mut scope_stmt = self.conn.prepare(
            "SELECT scope_id, scope_key, scope_ordinal, title, source_file, metadata_json
             FROM scopes
             WHERE project_id = ?1
             ORDER BY scope_ordinal ASC",
        )?;
        let scope_rows = scope_stmt
            .query_map(params![project_id], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, u32>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut scopes = Vec::with_capacity(scope_rows.len());
        let mut scope_idx_by_id: HashMap<i64, usize> = HashMap::with_capacity(scope_rows.len());
        for (scope_id, scope_key, scope_ordinal, title, source_file, metadata_raw) in scope_rows {
            let idx = scopes.len();
            scope_idx_by_id.insert(scope_id, idx);
            scopes.push(StoredScope {
                scope_id,
                scope_key,
                scope_ordinal,
                title,
                source_file,
                metadata_json: serde_json::from_str(&metadata_raw)?,
                groups: Vec::new(),
            });
        }

        let mut group_stmt = self.conn.prepare(
            "SELECT g.group_id, g.scope_id, g.group_key, g.group_ordinal, g.kind, g.context_note, g.metadata_json
             FROM groups g
             JOIN scopes s ON g.scope_id = s.scope_id
             WHERE s.project_id = ?1
             ORDER BY s.scope_ordinal ASC, g.group_ordinal ASC",
        )?;
        let group_rows = group_stmt
            .query_map(params![project_id], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, u32>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut group_loc_by_id: HashMap<i64, (usize, usize)> =
            HashMap::with_capacity(group_rows.len());
        for (group_id, scope_id, group_key, group_ordinal, kind_raw, context_note, metadata_raw) in
            group_rows
        {
            if let Some(&scope_idx) = scope_idx_by_id.get(&scope_id) {
                let group_idx = scopes[scope_idx].groups.len();
                group_loc_by_id.insert(group_id, (scope_idx, group_idx));
                scopes[scope_idx].groups.push(StoredGroup {
                    group_id,
                    group_key,
                    group_ordinal,
                    kind: kind_raw.parse()?,
                    context_note,
                    metadata_json: serde_json::from_str(&metadata_raw)?,
                    units: Vec::new(),
                });
            }
        }

        let mut unit_stmt = self.conn.prepare(
            "SELECT u.unit_id, u.group_id, s.scope_key, s.source_file, s.scope_ordinal,
                    g.group_key, g.group_ordinal, g.kind, u.unit_key, u.unit_ordinal,
                    u.role, u.source_text, u.source_hash, u.locator_json,
                    u.protected_spans_json, u.translated_text, u.status,
                    u.review_flags_json, u.error_json, u.retry_count
             FROM units u
             JOIN groups g ON u.group_id = g.group_id
             JOIN scopes s ON g.scope_id = s.scope_id
             WHERE s.project_id = ?1
             ORDER BY s.scope_ordinal ASC, g.group_ordinal ASC, u.unit_ordinal ASC",
        )?;
        let unit_rows = unit_stmt
            .query_map(params![project_id], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, u32>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, u32>(6)?,
                    row.get::<_, String>(7)?,
                    row.get::<_, String>(8)?,
                    row.get::<_, u32>(9)?,
                    row.get::<_, String>(10)?,
                    row.get::<_, String>(11)?,
                    row.get::<_, String>(12)?,
                    row.get::<_, String>(13)?,
                    row.get::<_, String>(14)?,
                    row.get::<_, Option<String>>(15)?,
                    row.get::<_, String>(16)?,
                    row.get::<_, String>(17)?,
                    row.get::<_, Option<String>>(18)?,
                    row.get::<_, i64>(19)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        for (
            unit_id,
            group_id,
            scope_key,
            source_file,
            scope_ordinal,
            group_key,
            group_ordinal,
            kind_raw,
            unit_key,
            unit_ordinal,
            role_raw,
            source_text,
            source_hash,
            locator_raw,
            spans_raw,
            translated_text,
            status_raw,
            flags_raw,
            error_raw,
            retry_count,
        ) in unit_rows
        {
            if let Some(&(scope_idx, group_idx)) = group_loc_by_id.get(&group_id) {
                let protected_spans: Vec<ProtectedSpan> = serde_json::from_str(&spans_raw)?;
                let review_flags: Vec<String> = serde_json::from_str(&flags_raw)?;
                let error_json: Option<Value> =
                    error_raw.as_deref().map(serde_json::from_str).transpose()?;
                scopes[scope_idx].groups[group_idx].units.push(StoredUnit {
                    unit_id,
                    group_id,
                    scope_key,
                    source_file,
                    scope_ordinal,
                    group_key,
                    group_ordinal,
                    kind: kind_raw.parse()?,
                    unit_key,
                    unit_ordinal,
                    role: role_raw.parse()?,
                    source_text,
                    source_hash,
                    locator_json: serde_json::from_str(&locator_raw)?,
                    protected_spans,
                    translated_text,
                    status: status_raw.parse()?,
                    review_flags,
                    error_json,
                    retry_count,
                });
            }
        }

        Ok(scopes)
    }

    pub fn apply_translation_outcomes(
        &mut self,
        project_id: i64,
        outcomes: &[UnitTranslationOutcome],
    ) -> AttResult<()> {
        self.apply_translation_outcomes_with_options(project_id, outcomes, false)
    }

    pub fn apply_translation_outcomes_with_options(
        &mut self,
        project_id: i64,
        outcomes: &[UnitTranslationOutcome],
        allow_overwrite_patched: bool,
    ) -> AttResult<()> {
        if outcomes.is_empty() {
            return Ok(());
        }

        let now = now_rfc3339()?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        {
            let update_translated_sql = if allow_overwrite_patched {
                "UPDATE units
                 SET status = 'translated',
                     translated_text = ?1,
                     review_flags_json = ?2,
                     error_json = NULL,
                     updated_at = ?3
                 WHERE unit_id = ?4
                   AND EXISTS (
                       SELECT 1
                       FROM groups g
                       JOIN scopes s ON g.scope_id = s.scope_id
                       WHERE g.group_id = units.group_id
                         AND s.project_id = ?5
                   )"
            } else {
                "UPDATE units
                 SET status = 'translated',
                     translated_text = ?1,
                     review_flags_json = ?2,
                     error_json = NULL,
                     updated_at = ?3
                 WHERE unit_id = ?4
                   AND status != 'patched'
                   AND EXISTS (
                       SELECT 1
                       FROM groups g
                       JOIN scopes s ON g.scope_id = s.scope_id
                       WHERE g.group_id = units.group_id
                         AND s.project_id = ?5
                   )"
            };
            let update_rejected_sql = if allow_overwrite_patched {
                "UPDATE units
                 SET status = 'rejected',
                     translated_text = NULL,
                     review_flags_json = '[]',
                     error_json = ?1,
                     retry_count = retry_count + 1,
                     updated_at = ?2
                 WHERE unit_id = ?3
                   AND EXISTS (
                       SELECT 1
                       FROM groups g
                       JOIN scopes s ON g.scope_id = s.scope_id
                       WHERE g.group_id = units.group_id
                         AND s.project_id = ?4
                   )"
            } else {
                "UPDATE units
                 SET status = 'rejected',
                     translated_text = NULL,
                     review_flags_json = '[]',
                     error_json = ?1,
                     retry_count = retry_count + 1,
                     updated_at = ?2
                 WHERE unit_id = ?3
                   AND status != 'patched'
                   AND EXISTS (
                       SELECT 1
                       FROM groups g
                       JOIN scopes s ON g.scope_id = s.scope_id
                       WHERE g.group_id = units.group_id
                         AND s.project_id = ?4
                   )"
            };

            let mut update_translated = tx.prepare(update_translated_sql)?;
            let mut update_rejected = tx.prepare(update_rejected_sql)?;
            let mut check_status = tx.prepare(
                "SELECT u.status
                 FROM units u
                 JOIN groups g ON u.group_id = g.group_id
                 JOIN scopes s ON g.scope_id = s.scope_id
                 WHERE u.unit_id = ?1
                   AND s.project_id = ?2",
            )?;

            for outcome in outcomes {
                let affected = match outcome {
                    UnitTranslationOutcome::Translated {
                        unit_id,
                        translated_text,
                        review_flags,
                    } => {
                        let flags_raw = serde_json::to_string(review_flags)?;
                        update_translated.execute(params![
                            translated_text,
                            flags_raw,
                            now,
                            unit_id,
                            project_id
                        ])?
                    }
                    UnitTranslationOutcome::Rejected {
                        unit_id,
                        error_json,
                    } => {
                        let err_raw = serde_json::to_string(error_json)?;
                        update_rejected.execute(params![err_raw, now, unit_id, project_id])?
                    }
                };
                if affected == 0 {
                    let uid = match outcome {
                        UnitTranslationOutcome::Translated { unit_id, .. }
                        | UnitTranslationOutcome::Rejected { unit_id, .. } => *unit_id,
                    };
                    if !allow_overwrite_patched {
                        let existing_status: Option<String> = check_status
                            .query_row(params![uid, project_id], |row| row.get(0))
                            .optional()?;
                        if existing_status.as_deref() == Some("patched") {
                            tracing::warn!(
                                unit_id = uid,
                                project_id,
                                "skipped translation outcome to protect manually patched unit"
                            );
                            continue;
                        }
                    }
                    return Err(AttError::fatal(
                        "unit_not_found",
                        format!("unit_id {uid} not found in project {project_id}"),
                    ));
                }
            }
        }

        tx.execute(
            "UPDATE projects SET updated_at = ?1 WHERE project_id = ?2",
            params![now, project_id],
        )?;

        tx.commit()?;
        Ok(())
    }
}

fn validate_incoming_ir(ir: &[IrScope]) -> AttResult<()> {
    let mut scope_keys = HashSet::with_capacity(ir.len());
    let mut scope_ordinals = HashSet::with_capacity(ir.len());

    for scope in ir {
        if scope.scope_key.trim().is_empty() {
            return Err(AttError::validation(
                "invalid_ir",
                "scope_key cannot be empty",
            ));
        }
        if scope.source_file.trim().is_empty() {
            return Err(AttError::validation(
                "invalid_ir",
                format!("scope `{}` has empty source_file", scope.scope_key),
            ));
        }
        if i64::from(scope.scope_ordinal) >= ORDINAL_PHASE1_OFFSET {
            return Err(AttError::validation(
                "invalid_ir",
                format!(
                    "scope `{}` ordinal {} exceeds maximum allowed range",
                    scope.scope_key, scope.scope_ordinal
                ),
            ));
        }
        if !scope_keys.insert(scope.scope_key.as_str()) {
            return Err(AttError::validation(
                "invalid_ir",
                format!("duplicate scope_key `{}`", scope.scope_key),
            ));
        }
        if !scope_ordinals.insert(scope.scope_ordinal) {
            return Err(AttError::validation(
                "invalid_ir",
                format!("duplicate scope_ordinal `{}`", scope.scope_ordinal),
            ));
        }

        let mut group_keys = HashSet::with_capacity(scope.groups.len());
        let mut group_ordinals = HashSet::with_capacity(scope.groups.len());
        for group in &scope.groups {
            if group.group_key.trim().is_empty() {
                return Err(AttError::validation(
                    "invalid_ir",
                    format!("scope `{}` contains empty group_key", scope.scope_key),
                ));
            }
            if i64::from(group.group_ordinal) >= ORDINAL_PHASE1_OFFSET {
                return Err(AttError::validation(
                    "invalid_ir",
                    format!(
                        "group `{}` ordinal {} exceeds maximum allowed range",
                        group.group_key, group.group_ordinal
                    ),
                ));
            }
            if !group_keys.insert(group.group_key.as_str()) {
                return Err(AttError::validation(
                    "invalid_ir",
                    format!(
                        "duplicate group_key `{}` in scope `{}`",
                        group.group_key, scope.scope_key
                    ),
                ));
            }
            if !group_ordinals.insert(group.group_ordinal) {
                return Err(AttError::validation(
                    "invalid_ir",
                    format!(
                        "duplicate group_ordinal `{}` in scope `{}`",
                        group.group_ordinal, scope.scope_key
                    ),
                ));
            }

            let mut unit_keys = HashSet::with_capacity(group.units.len());
            let mut unit_ordinals = HashSet::with_capacity(group.units.len());
            for unit in &group.units {
                if unit.unit_key.trim().is_empty() {
                    return Err(AttError::validation(
                        "invalid_ir",
                        format!("group `{}` contains empty unit_key", group.group_key),
                    ));
                }
                if i64::from(unit.unit_ordinal) >= ORDINAL_PHASE1_OFFSET {
                    return Err(AttError::validation(
                        "invalid_ir",
                        format!(
                            "unit `{}` ordinal {} exceeds maximum allowed range",
                            unit.unit_key, unit.unit_ordinal
                        ),
                    ));
                }
                if !unit_keys.insert(unit.unit_key.as_str()) {
                    return Err(AttError::validation(
                        "invalid_ir",
                        format!(
                            "duplicate unit_key `{}` in group `{}`",
                            unit.unit_key, group.group_key
                        ),
                    ));
                }
                if !unit_ordinals.insert(unit.unit_ordinal) {
                    return Err(AttError::validation(
                        "invalid_ir",
                        format!(
                            "duplicate unit_ordinal `{}` in group `{}`",
                            unit.unit_ordinal, group.group_key
                        ),
                    ));
                }
                if !matches!(
                    unit.initial_status,
                    UnitStatus::Pending | UnitStatus::Skipped
                ) {
                    return Err(AttError::validation(
                        "invalid_ir",
                        format!(
                            "unit `{}` initial_status `{}` must be `pending` or `skipped`",
                            unit.unit_key, unit.initial_status
                        ),
                    ));
                }
                if !unit.locator_json.is_object() {
                    return Err(AttError::validation(
                        "invalid_ir",
                        format!(
                            "unit `{}` locator_json must be a JSON object",
                            unit.unit_key
                        ),
                    ));
                }
            }
        }
    }

    Ok(())
}

fn load_stored_unit_in_tx(
    tx: &rusqlite::Transaction<'_>,
    project_id: i64,
    unit_id: i64,
) -> AttResult<Option<StoredUnit>> {
    let row = tx
        .query_row(
            "SELECT u.unit_id, u.group_id, s.scope_key, s.source_file, s.scope_ordinal,
                    g.group_key, g.group_ordinal, g.kind, u.unit_key, u.unit_ordinal,
                    u.role, u.source_text, u.source_hash, u.locator_json,
                    u.protected_spans_json, u.translated_text, u.status,
                    u.review_flags_json, u.error_json, u.retry_count
             FROM units u
             JOIN groups g ON u.group_id = g.group_id
             JOIN scopes s ON g.scope_id = s.scope_id
             WHERE u.unit_id = ?1 AND s.project_id = ?2",
            params![unit_id, project_id],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, u32>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, u32>(6)?,
                    row.get::<_, String>(7)?,
                    row.get::<_, String>(8)?,
                    row.get::<_, u32>(9)?,
                    row.get::<_, String>(10)?,
                    row.get::<_, String>(11)?,
                    row.get::<_, String>(12)?,
                    row.get::<_, String>(13)?,
                    row.get::<_, String>(14)?,
                    row.get::<_, Option<String>>(15)?,
                    row.get::<_, String>(16)?,
                    row.get::<_, String>(17)?,
                    row.get::<_, Option<String>>(18)?,
                    row.get::<_, i64>(19)?,
                ))
            },
        )
        .optional()?;

    let Some((
        uid,
        group_id,
        scope_key,
        source_file,
        scope_ordinal,
        group_key,
        group_ordinal,
        kind_raw,
        unit_key,
        unit_ordinal,
        role_raw,
        source_text,
        source_hash,
        locator_raw,
        spans_raw,
        translated_text,
        status_raw,
        flags_raw,
        error_raw,
        retry_count,
    )) = row
    else {
        return Ok(None);
    };

    let protected_spans: Vec<ProtectedSpan> = serde_json::from_str(&spans_raw)?;
    let review_flags: Vec<String> = serde_json::from_str(&flags_raw)?;
    let error_json: Option<Value> = error_raw.as_deref().map(serde_json::from_str).transpose()?;

    Ok(Some(StoredUnit {
        unit_id: uid,
        group_id,
        scope_key,
        source_file,
        scope_ordinal,
        group_key,
        group_ordinal,
        kind: kind_raw.parse()?,
        unit_key,
        unit_ordinal,
        role: role_raw.parse()?,
        source_text,
        source_hash,
        locator_json: serde_json::from_str(&locator_raw)?,
        protected_spans,
        translated_text,
        status: status_raw.parse()?,
        review_flags,
        error_json,
        retry_count,
    }))
}

struct PatchReviewContext {
    source_lang: String,
    target_lang: String,
    allowed_terms: Vec<String>,
    term_pairs: Vec<(String, String)>,
}

fn load_review_context_in_tx(
    tx: &rusqlite::Transaction<'_>,
    project_id: i64,
) -> AttResult<Option<PatchReviewContext>> {
    let langs: Option<(String, String)> = tx
        .query_row(
            "SELECT source_lang, target_lang FROM projects WHERE project_id = ?1",
            params![project_id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()?;

    let Some((source_lang, target_lang)) = langs else {
        return Ok(None);
    };

    let terms_raw: Option<String> = tx
        .query_row(
            "SELECT content_json FROM resources WHERE project_id = ?1 AND resource_kind = 'terms'",
            params![project_id],
            |row| row.get(0),
        )
        .optional()?;
    let terms = match terms_raw {
        Some(raw) => match serde_json::from_str::<Value>(&raw)
            .ok()
            .and_then(|v| TermsFile::from_json_value(&v).ok())
        {
            Some(parsed) => parsed,
            None => {
                tracing::warn!(
                    project_id,
                    "ignoring malformed `terms` resource while recomputing patch review flags"
                );
                TermsFile::default()
            }
        },
        None => TermsFile::default(),
    };

    let cards_raw: Option<String> = tx
        .query_row(
            "SELECT content_json FROM resources WHERE project_id = ?1 AND resource_kind = 'character_cards'",
            params![project_id],
            |row| row.get(0),
        )
        .optional()?;
    let cards = match cards_raw {
        Some(raw) => match serde_json::from_str::<Value>(&raw)
            .ok()
            .and_then(|v| CharacterCardsFile::from_json_value(&v).ok())
        {
            Some(parsed) => parsed,
            None => {
                tracing::warn!(
                    project_id,
                    "ignoring malformed `character_cards` resource while recomputing patch review flags"
                );
                CharacterCardsFile::default()
            }
        },
        None => CharacterCardsFile::default(),
    };

    let allowed_terms = build_allowed_terms(&target_lang, &terms, &cards);
    let term_pairs: Vec<(String, String)> = terms
        .terms
        .iter()
        .map(|t| (t.source.clone(), t.target.clone()))
        .collect();
    Ok(Some(PatchReviewContext {
        source_lang,
        target_lang,
        allowed_terms,
        term_pairs,
    }))
}

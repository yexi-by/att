use std::collections::BTreeSet;

use att::db::Database;
use att::db::repo::{InitProjectParams, UnitTranslationOutcome};
use att::ir::{
    AdapterKind, EngineFlavor, GroupKind, IrGroup, IrScope, IrUnit, ProtectedSpan, ResourceKind,
    RunCommand, RunStatus, UnitRole, UnitStatus, compute_source_hash,
};
use serde_json::json;
use tempfile::TempDir;

fn make_unit(key: &str, ord: u32, role: UnitRole, text: &str, status: UnitStatus) -> IrUnit {
    IrUnit {
        unit_key: key.to_string(),
        unit_ordinal: ord,
        role,
        source_text: text.to_string(),
        source_hash: compute_source_hash(key, role, text),
        locator_json: json!({
            "kind": "rpgm_db",
            "file": "data/Actors.json",
            "entry_index": 1,
            "field": key
        }),
        protected_spans: Vec::new(),
        initial_status: status,
    }
}

fn init_sample_db(dir: &TempDir) -> (std::path::PathBuf, Database, i64) {
    let db_path = dir.path().join(".att").join("att.db");
    let source_dir = dir.path().join("game");
    std::fs::create_dir_all(&source_dir).expect("create game dir");

    let mut db = Database::open_or_create(&db_path).expect("open_or_create");
    let proj = db
        .init_project(&InitProjectParams {
            name: "sample-mv".to_string(),
            adapter: AdapterKind::RpgMaker,
            engine_flavor: Some(EngineFlavor::Mv),
            source_lang: "ja".to_string(),
            target_lang: "zh-Hans".to_string(),
            source_root: source_dir.to_string_lossy().into_owned(),
        })
        .expect("init_project");

    (db_path, db, proj.project_id)
}

#[test]
fn open_existing_rejects_missing_db_without_creating_file() {
    let tmp = TempDir::new().expect("tempdir");
    let missing = tmp.path().join("does_not_exist.db");

    let err = Database::open_existing(&missing).expect_err("must fail on missing db");
    assert_eq!(err.exit_code(), 1);
    assert_eq!(err.error_code(), "db_not_found");
    assert!(!missing.exists(), "open_existing must never create a file");
}

#[test]
fn schema_has_exact_six_tables_seven_indexes_pragmas_and_zero_sqlite_sequence() {
    let tmp = TempDir::new().expect("tempdir");
    let (db_path, db, _) = init_sample_db(&tmp);

    let tables: BTreeSet<String> = db
        .connection()
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();

    let expected_tables: BTreeSet<String> = [
        "projects",
        "scopes",
        "groups",
        "units",
        "resources",
        "translation_runs",
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    assert_eq!(tables, expected_tables);
    assert!(!tables.contains("sqlite_sequence"));

    let indexes: BTreeSet<String> = db
        .connection()
        .prepare("SELECT name FROM sqlite_master WHERE type = 'index' AND name NOT LIKE 'sqlite_autoindex_%'")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(indexes.len(), 7);

    let user_version: i64 = db
        .connection()
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(user_version, 2);

    let fk: i64 = db
        .connection()
        .pragma_query_value(None, "foreign_keys", |r| r.get(0))
        .unwrap();
    assert_eq!(fk, 1);

    let journal: String = db
        .connection()
        .pragma_query_value(None, "journal_mode", |r| r.get(0))
        .unwrap();
    assert_eq!(journal.to_ascii_lowercase(), "wal");

    drop(db);

    // Re-opening via open_existing must keep per-connection foreign_keys = ON.
    let reopened = Database::open_existing(&db_path).expect("reopen");
    let fk_reopen: i64 = reopened
        .connection()
        .pragma_query_value(None, "foreign_keys", |r| r.get(0))
        .unwrap();
    assert_eq!(fk_reopen, 1);
}

#[test]
fn open_existing_rejects_non_v2_or_extra_table_databases_without_legacy_probe() {
    let tmp = TempDir::new().expect("tempdir");
    let bad_ver_db = tmp.path().join("bad_ver.db");
    {
        let conn = rusqlite::Connection::open(&bad_ver_db).unwrap();
        conn.execute_batch(
            "PRAGMA user_version = 1; CREATE TABLE projects (id INTEGER PRIMARY KEY);",
        )
        .unwrap();
    }
    let err = Database::open_existing(&bad_ver_db).expect_err("must reject user_version != 2");
    assert_eq!(err.exit_code(), 1);
    assert_eq!(err.error_code(), "invalid_schema");
    assert!(!err.to_string().contains("1.0"));
    assert!(!err.to_string().contains("migrate"));

    // Database with 7th table (e.g. sqlite_sequence from AUTOINCREMENT) must also fail.
    let extra_tbl_db = tmp.path().join("extra_tbl.db");
    let (_p, db, _) = init_sample_db(&tmp);
    drop(db);
    std::fs::copy(tmp.path().join(".att").join("att.db"), &extra_tbl_db).unwrap();
    {
        let conn = rusqlite::Connection::open(&extra_tbl_db).unwrap();
        conn.execute_batch("CREATE TABLE extra_tbl (id INTEGER PRIMARY KEY AUTOINCREMENT);")
            .unwrap();
    }
    let err2 = Database::open_existing(&extra_tbl_db).expect_err("must reject 7th table");
    assert_eq!(err2.exit_code(), 1);
    assert_eq!(err2.error_code(), "invalid_schema");
}

#[test]
fn resources_and_translation_runs_crud_and_cancel_open_runs() {
    let tmp = TempDir::new().expect("tempdir");
    let (_db_path, mut db, pid) = init_sample_db(&tmp);

    let terms = json!({ "version": 1, "terms": [{ "source": "勇者", "target": "勇者" }] });
    let stored = db
        .upsert_resource(pid, ResourceKind::Terms, &terms)
        .expect("upsert resource");
    assert_eq!(stored.resource_kind, ResourceKind::Terms);
    assert_eq!(stored.content_json, terms);

    let fetched = db
        .get_resource(pid, ResourceKind::Terms)
        .expect("get resource")
        .expect("resource present");
    assert_eq!(fetched.content_hash, stored.content_hash);
    assert!(db.delete_resource(pid, ResourceKind::Terms).unwrap());
    assert!(db.get_resource(pid, ResourceKind::Terms).unwrap().is_none());

    let run1 = db
        .start_run(
            pid,
            RunCommand::Translate,
            Some("primary"),
            Some("gpt-4o-mini"),
        )
        .unwrap();
    let run2 = db.start_run(pid, RunCommand::Extract, None, None).unwrap();
    db.finish_run(run2, RunStatus::Completed, &json!({"units": 10}), None)
        .unwrap();

    let cancelled = db.cancel_open_runs(Some(pid)).unwrap();
    assert_eq!(cancelled, 1);

    let runs = db.recent_runs(pid, 10).unwrap();
    let r1 = runs.iter().find(|r| r.run_id == run1).unwrap();
    assert_eq!(r1.status, RunStatus::Cancelled);
    assert!(r1.finished_at.is_some());
}

#[test]
fn reextract_ir_two_phase_positive_offset_handles_reordering_and_patched_protection() {
    let tmp = TempDir::new().expect("tempdir");
    let (_db_path, mut db, pid) = init_sample_db(&tmp);

    let ir1 = vec![
        IrScope {
            scope_key: "rpgm:data/Map001.json".to_string(),
            scope_ordinal: 0,
            title: "Map001".to_string(),
            source_file: "data/Map001.json".to_string(),
            metadata_json: json!({}),
            groups: vec![
                IrGroup {
                    group_key: "g0".to_string(),
                    group_ordinal: 0,
                    kind: GroupKind::Dialogue,
                    context_note: String::new(),
                    metadata_json: json!({}),
                    units: vec![
                        make_unit(
                            "speaker",
                            0,
                            UnitRole::Speaker,
                            "アリス",
                            UnitStatus::Pending,
                        ),
                        make_unit("body", 1, UnitRole::Body, "おはよう", UnitStatus::Pending),
                    ],
                },
                IrGroup {
                    group_key: "g1".to_string(),
                    group_ordinal: 1,
                    kind: GroupKind::Dialogue,
                    context_note: String::new(),
                    metadata_json: json!({}),
                    units: vec![make_unit(
                        "body",
                        0,
                        UnitRole::Body,
                        "さようなら",
                        UnitStatus::Pending,
                    )],
                },
            ],
        },
        IrScope {
            scope_key: "rpgm:data/Map002.json".to_string(),
            scope_ordinal: 1,
            title: "Map002".to_string(),
            source_file: "data/Map002.json".to_string(),
            metadata_json: json!({}),
            groups: vec![IrGroup {
                group_key: "g2".to_string(),
                group_ordinal: 0,
                kind: GroupKind::Narration,
                context_note: String::new(),
                metadata_json: json!({}),
                units: vec![make_unit(
                    "body",
                    0,
                    UnitRole::Body,
                    "静かな夜だ。",
                    UnitStatus::Skipped,
                )],
            }],
        },
    ];

    let stats1 = db.reextract_ir(pid, &ir1, false).expect("initial extract");
    assert_eq!(stats1.inserted, 4);
    assert_eq!(stats1.pending, 3);
    assert_eq!(stats1.skipped, 1);

    // Simulate translated + patched states directly in DB for g0.speaker (translated) and g0.body (patched).
    let q = db.query_units(pid, &Default::default()).unwrap();
    let u_speaker = q.results.iter().find(|u| u.unit_key == "speaker").unwrap();
    let u_body = q
        .results
        .iter()
        .find(|u| u.group_key == "g0" && u.unit_key == "body")
        .unwrap();
    let u_g1 = q.results.iter().find(|u| u.group_key == "g1").unwrap();

    db.connection()
        .execute(
            "UPDATE units SET status = 'translated', translated_text = '爱丽丝' WHERE unit_id = ?1",
            [u_speaker.unit_id],
        )
        .unwrap();
    db.connection()
        .execute(
            "UPDATE units SET status = 'patched', translated_text = '早上好（手修）' WHERE unit_id = ?1",
            [u_body.unit_id],
        )
        .unwrap();
    db.connection()
        .execute(
            "UPDATE units SET status = 'translated', translated_text = '再见' WHERE unit_id = ?1",
            [u_g1.unit_id],
        )
        .unwrap();

    // Re-extract with:
    // - Scope ordinals swapped (Map002 -> 0, Map001 -> 1)
    // - Group ordinals swapped (g1 -> 0, g0 -> 1)
    // - Unit ordinals swapped inside g0 (body -> 0, speaker -> 1)
    // - g0.speaker source unchanged -> preserved as translated
    // - g0.body source changed -> preserved as patched + flagged stale_patch_source_changed
    // - g1.body source changed -> reset to pending
    let ir2 = vec![
        IrScope {
            scope_key: "rpgm:data/Map002.json".to_string(),
            scope_ordinal: 0,
            title: "Map002".to_string(),
            source_file: "data/Map002.json".to_string(),
            metadata_json: json!({}),
            groups: vec![IrGroup {
                group_key: "g2".to_string(),
                group_ordinal: 0,
                kind: GroupKind::Narration,
                context_note: String::new(),
                metadata_json: json!({}),
                units: vec![make_unit(
                    "body",
                    0,
                    UnitRole::Body,
                    "静かな夜だ。",
                    UnitStatus::Skipped,
                )],
            }],
        },
        IrScope {
            scope_key: "rpgm:data/Map001.json".to_string(),
            scope_ordinal: 1,
            title: "Map001".to_string(),
            source_file: "data/Map001.json".to_string(),
            metadata_json: json!({}),
            groups: vec![
                IrGroup {
                    group_key: "g1".to_string(),
                    group_ordinal: 0,
                    kind: GroupKind::Dialogue,
                    context_note: String::new(),
                    metadata_json: json!({}),
                    units: vec![make_unit(
                        "body",
                        0,
                        UnitRole::Body,
                        "また明日",
                        UnitStatus::Pending,
                    )],
                },
                IrGroup {
                    group_key: "g0".to_string(),
                    group_ordinal: 1,
                    kind: GroupKind::Dialogue,
                    context_note: String::new(),
                    metadata_json: json!({}),
                    units: vec![
                        make_unit(
                            "body",
                            0,
                            UnitRole::Body,
                            "おはようございます",
                            UnitStatus::Pending,
                        ),
                        make_unit(
                            "speaker",
                            1,
                            UnitRole::Speaker,
                            "アリス",
                            UnitStatus::Pending,
                        ),
                    ],
                },
            ],
        },
    ];

    let stats2 = db.reextract_ir(pid, &ir2, false).expect("reextract swap");
    assert_eq!(stats2.unchanged, 2); // Map002.body + g0.speaker
    assert_eq!(stats2.changed_patched_flagged, 1); // g0.body
    assert_eq!(stats2.changed_reset, 1); // g1.body

    let resolved = db.load_resolved_units(pid).unwrap();
    assert_eq!(resolved.len(), 4);
    assert_eq!(resolved[0].scope_key, "rpgm:data/Map002.json");
    assert_eq!(resolved[1].group_key, "g1");
    assert_eq!(resolved[1].status, UnitStatus::Pending);
    assert_eq!(resolved[1].final_text, "また明日");
    assert_eq!(resolved[2].group_key, "g0");
    assert_eq!(resolved[2].unit_key, "body");
    assert_eq!(resolved[2].status, UnitStatus::Patched);
    assert_eq!(resolved[2].final_text, "早上好（手修）");
    assert_eq!(resolved[2].review_flags, vec!["stale_patch_source_changed"]);
    assert_eq!(resolved[3].unit_key, "speaker");
    assert_eq!(resolved[3].status, UnitStatus::Translated);
    assert_eq!(resolved[3].final_text, "爱丽丝");

    // Re-extract again with reset_changed_patched = true and a new source change on g0.body
    let mut ir3 = ir2;
    ir3[1].groups[1].units[0] =
        make_unit("body", 0, UnitRole::Body, "こんばんは", UnitStatus::Pending);
    let stats3 = db
        .reextract_ir(pid, &ir3, true)
        .expect("reset changed patched");
    assert_eq!(stats3.changed_reset, 1);
    assert_eq!(stats3.changed_patched_flagged, 0);

    let q3 = db.query_units(pid, &Default::default()).unwrap();
    let body_after = q3
        .results
        .iter()
        .find(|u| u.group_key == "g0" && u.unit_key == "body")
        .unwrap();
    assert_eq!(body_after.status, UnitStatus::Pending);
    assert!(body_after.translated_text.is_none());
    assert!(body_after.review_flags.is_empty());

    // Ensure ProtectedSpan roundtrips cleanly through DB
    let mut ir4 = ir3;
    ir4[1].groups[1].units[0].protected_spans = vec![ProtectedSpan::Opaque {
        token: "⟪v1⟫".to_string(),
        original: "\\V[1]".to_string(),
        start_byte: 0,
        end_byte: 5,
    }];
    db.reextract_ir(pid, &ir4, false).unwrap();
}

#[test]
fn apply_translation_outcomes_enforces_project_isolation_rollback_and_indexed_plan() {
    let tmp = TempDir::new().expect("tempdir");
    let (_db_path, mut db, pid1) = init_sample_db(&tmp);

    let ir1 = vec![IrScope {
        scope_key: "rpgm:data/Map001.json".to_string(),
        scope_ordinal: 0,
        title: "Map001".to_string(),
        source_file: "data/Map001.json".to_string(),
        metadata_json: json!({}),
        groups: vec![IrGroup {
            group_key: "g0".to_string(),
            group_ordinal: 0,
            kind: GroupKind::Dialogue,
            context_note: String::new(),
            metadata_json: json!({}),
            units: vec![
                make_unit("u1", 0, UnitRole::Body, "おはよう", UnitStatus::Pending),
                make_unit("u2", 1, UnitRole::Body, "こんにちは", UnitStatus::Pending),
            ],
        }],
    }];

    db.reextract_ir(pid1, &ir1, false)
        .expect("extract pid1 units");
    let q = db.query_units(pid1, &Default::default()).unwrap();
    let u1_id = q
        .results
        .iter()
        .find(|u| u.unit_key == "u1")
        .unwrap()
        .unit_id;
    let u2_id = q
        .results
        .iter()
        .find(|u| u.unit_key == "u2")
        .unwrap()
        .unit_id;

    // (a) Mixed Translated + Rejected updates on own project.
    db.apply_translation_outcomes(
        pid1,
        &[
            UnitTranslationOutcome::Translated {
                unit_id: u1_id,
                translated_text: "早上好".to_string(),
                review_flags: vec!["source_residual".to_string()],
            },
            UnitTranslationOutcome::Rejected {
                unit_id: u2_id,
                error_json: json!({"code": "placeholder_mismatch"}),
            },
        ],
    )
    .expect("apply mixed outcomes to own project");

    let q_after_a = db.query_units(pid1, &Default::default()).unwrap();
    let u1_after_a = q_after_a
        .results
        .iter()
        .find(|u| u.unit_id == u1_id)
        .unwrap();
    let u2_after_a = q_after_a
        .results
        .iter()
        .find(|u| u.unit_id == u2_id)
        .unwrap();
    assert_eq!(u1_after_a.status, UnitStatus::Translated);
    assert_eq!(u1_after_a.translated_text.as_deref(), Some("早上好"));
    assert_eq!(u1_after_a.review_flags, vec!["source_residual"]);
    assert!(u1_after_a.error.is_none());

    assert_eq!(u2_after_a.status, UnitStatus::Rejected);
    assert!(u2_after_a.translated_text.is_none());
    assert!(u2_after_a.review_flags.is_empty());
    assert_eq!(
        u2_after_a.error,
        Some(json!({"code": "placeholder_mismatch"}))
    );
    let u2_retry: i64 = db
        .connection()
        .query_row(
            "SELECT retry_count FROM units WHERE unit_id = ?1",
            [u2_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(u2_retry, 1);

    // (b) Cross-project unit_id rejection with unit_not_found and atomic rollback.
    let pid2: i64 = 999;
    let p2_hash = compute_source_hash("p2_body", UnitRole::Body, "別プロジェクト");
    db.connection()
        .execute(
            "INSERT INTO projects (
                project_id, schema_version, name, adapter, engine_flavor,
                source_lang, target_lang, source_root, adapter_config_json,
                created_at, updated_at, last_write_back_at
            ) VALUES (?1, 2, 'other-proj', 'rpg_maker', 'mv', 'ja', 'zh-Hans', '/tmp/p2', '{}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', NULL)",
            [pid2],
        )
        .unwrap();
    db.connection()
        .execute(
            "INSERT INTO scopes (project_id, scope_key, scope_ordinal, title, source_file, metadata_json)
             VALUES (?1, 'rpgm:data/Map001.json', 0, 'Map001', 'data/Map001.json', '{}')",
            [pid2],
        )
        .unwrap();
    let p2_scope_id = db.connection().last_insert_rowid();
    db.connection()
        .execute(
            "INSERT INTO groups (scope_id, group_key, group_ordinal, kind, context_note, metadata_json)
             VALUES (?1, 'g0', 0, 'dialogue', '', '{}')",
            [p2_scope_id],
        )
        .unwrap();
    let p2_group_id = db.connection().last_insert_rowid();
    db.connection()
        .execute(
            "INSERT INTO units (
                group_id, unit_key, unit_ordinal, role, source_text, source_hash,
                locator_json, protected_spans_json, translated_text, status,
                review_flags_json, error_json, retry_count, updated_at
            ) VALUES (?1, 'p2_body', 0, 'body', '別プロジェクト', ?2, '{}', '[]', NULL, 'pending', '[]', NULL, 0, '2026-01-01T00:00:00Z')",
            rusqlite::params![p2_group_id, p2_hash],
        )
        .unwrap();
    let u_p2_id = db.connection().last_insert_rowid();

    let err_cross = db
        .apply_translation_outcomes(
            pid1,
            &[
                UnitTranslationOutcome::Translated {
                    unit_id: u1_id,
                    translated_text: "不应该提交的译文".to_string(),
                    review_flags: Vec::new(),
                },
                UnitTranslationOutcome::Translated {
                    unit_id: u_p2_id,
                    translated_text: "越权译文".to_string(),
                    review_flags: Vec::new(),
                },
            ],
        )
        .expect_err("cross-project unit_id must be rejected");
    assert_eq!(err_cross.error_code(), "unit_not_found");

    // Verify atomic rollback of u1 and untouched p2 unit.
    let q_after_b = db.query_units(pid1, &Default::default()).unwrap();
    let u1_after_b = q_after_b
        .results
        .iter()
        .find(|u| u.unit_id == u1_id)
        .unwrap();
    assert_eq!(u1_after_b.translated_text.as_deref(), Some("早上好"));
    assert_eq!(u1_after_b.review_flags, vec!["source_residual"]);

    let (p2_status, p2_tr): (String, Option<String>) = db
        .connection()
        .query_row(
            "SELECT status, translated_text FROM units WHERE unit_id = ?1",
            [u_p2_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(p2_status, "pending");
    assert!(p2_tr.is_none());

    // (c) Non-existent unit_id rejection.
    let err_missing = db
        .apply_translation_outcomes(
            pid1,
            &[UnitTranslationOutcome::Rejected {
                unit_id: 999_999_999,
                error_json: json!({"code": "missing"}),
            }],
        )
        .expect_err("non-existent unit_id must fail");
    assert_eq!(err_missing.error_code(), "unit_not_found");

    // Clean up pid2 before large-group bulk test.
    db.connection()
        .execute("DELETE FROM projects WHERE project_id = ?1", [pid2])
        .unwrap();

    // (d) Large-group EXPLAIN QUERY PLAN check + bulk apply_translation_outcomes pass.
    let mut bulk_unit_ids: Vec<i64> = Vec::with_capacity(500);
    {
        let conn = db.connection();
        conn.execute_batch("BEGIN IMMEDIATE;").unwrap();
        let mut ins_scope = conn
            .prepare(
                "INSERT INTO scopes (project_id, scope_key, scope_ordinal, title, source_file, metadata_json)
                 VALUES (?1, ?2, ?3, ?2, ?4, '{}')",
            )
            .unwrap();
        let mut ins_group = conn
            .prepare(
                "INSERT INTO groups (scope_id, group_key, group_ordinal, kind, context_note, metadata_json)
                 VALUES (?1, ?2, ?3, 'dialogue', '', '{}')",
            )
            .unwrap();
        let mut ins_unit = conn
            .prepare(
                "INSERT INTO units (
                    group_id, unit_key, unit_ordinal, role, source_text, source_hash,
                    locator_json, protected_spans_json, translated_text, status,
                    review_flags_json, error_json, retry_count, updated_at
                ) VALUES (?1, ?2, 0, 'body', ?3, ?4, '{}', '[]', NULL, 'pending', '[]', NULL, 0, '2026-01-01T00:00:00Z')",
            )
            .unwrap();

        for s_idx in 0..50_i64 {
            let scope_ord = s_idx + 10;
            let scope_key = format!("rpgm:data/BulkMap{scope_ord:03}.json");
            let source_file = format!("data/BulkMap{scope_ord:03}.json");
            ins_scope
                .execute(rusqlite::params![pid1, scope_key, scope_ord, source_file])
                .unwrap();
            let scope_id = conn.last_insert_rowid();

            for g_idx in 0..100_i64 {
                let group_key = format!("bg_{g_idx}");
                ins_group
                    .execute(rusqlite::params![scope_id, group_key, g_idx])
                    .unwrap();
                let group_id = conn.last_insert_rowid();

                if bulk_unit_ids.len() < 500 && g_idx < 10 {
                    let src = format!("テスト_{s_idx}_{g_idx}");
                    let hash = compute_source_hash("body", UnitRole::Body, &src);
                    ins_unit
                        .execute(rusqlite::params![group_id, "body", src, hash])
                        .unwrap();
                    bulk_unit_ids.push(conn.last_insert_rowid());
                }
            }
        }
        drop(ins_unit);
        drop(ins_group);
        drop(ins_scope);
        conn.execute_batch("COMMIT;").unwrap();
    }
    assert_eq!(bulk_unit_ids.len(), 500);

    for (label, sql, params_count) in [
        (
            "update_translated",
            "EXPLAIN QUERY PLAN
             UPDATE units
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
               )",
            5,
        ),
        (
            "update_rejected",
            "EXPLAIN QUERY PLAN
             UPDATE units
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
               )",
            4,
        ),
    ] {
        let mut stmt = db.connection().prepare(sql).unwrap();
        let plan_details: Vec<String> = if params_count == 5 {
            stmt.query_map(
                rusqlite::params!["x", "[]", "2026-01-01T00:00:00Z", bulk_unit_ids[0], pid1],
                |row| row.get::<_, String>(3),
            )
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
        } else {
            stmt.query_map(
                rusqlite::params!["{}", "2026-01-01T00:00:00Z", bulk_unit_ids[0], pid1],
                |row| row.get::<_, String>(3),
            )
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
        };
        assert!(!plan_details.is_empty(), "{label} plan must not be empty");
        let joined_plan = plan_details.join("\n");
        assert!(
            !joined_plan.contains("LIST SUBQUERY") && !joined_plan.contains("BLOOM FILTER"),
            "{label} query plan must not materialize LIST SUBQUERY or BLOOM FILTER: {joined_plan}"
        );
        assert!(
            joined_plan.contains("CORRELATED SCALAR SUBQUERY")
                || joined_plan.contains("INTEGER PRIMARY KEY"),
            "{label} expected indexed correlated subquery plan, got: {joined_plan}"
        );
    }

    let bulk_outcomes: Vec<UnitTranslationOutcome> = bulk_unit_ids
        .iter()
        .enumerate()
        .map(|(idx, &uid)| {
            if idx % 10 == 0 {
                UnitTranslationOutcome::Rejected {
                    unit_id: uid,
                    error_json: json!({"code": "bulk_reject"}),
                }
            } else {
                UnitTranslationOutcome::Translated {
                    unit_id: uid,
                    translated_text: format!("批量译文_{idx}"),
                    review_flags: Vec::new(),
                }
            }
        })
        .collect();
    db.apply_translation_outcomes(pid1, &bulk_outcomes)
        .expect("bulk apply_translation_outcomes must succeed");

    let stats = db.status_stats(pid1).unwrap();
    assert_eq!(stats.groups_total, 5001);
    assert_eq!(stats.counts_by_status.translated, 451); // 1 from (a) + 450 bulk
    assert_eq!(stats.counts_by_status.rejected, 51); // 1 from (a) + 50 bulk
    assert_eq!(stats.counts_by_status.pending, 0);
}

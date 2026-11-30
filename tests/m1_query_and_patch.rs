use att::db::Database;
use att::db::repo::{InitProjectParams, PatchEntry, QueryFilter};
use att::ir::{
    AdapterKind, EngineFlavor, GroupKind, IrGroup, IrScope, IrUnit, ProtectedSpan, UnitRole,
    UnitStatus, compute_source_hash,
};
use att::kernel::placeholders::validate_restored_patch_text;
use serde_json::json;
use tempfile::TempDir;

fn unit_with_spans(
    key: &str,
    ord: u32,
    role: UnitRole,
    text: &str,
    spans: Vec<ProtectedSpan>,
) -> IrUnit {
    IrUnit {
        unit_key: key.to_string(),
        unit_ordinal: ord,
        role,
        source_text: text.to_string(),
        source_hash: compute_source_hash(key, role, text),
        locator_json: json!({
            "kind": "rpgm_event_lines",
            "file": "data/Map001.json",
            "event_id": 1,
            "page_index": 0,
            "head_cmd_index": 0,
            "head_code": 101,
            "line_cmd_code": 401,
            "line_count": 1,
            "speaker_mode": "none"
        }),
        protected_spans: spans,
        initial_status: UnitStatus::Pending,
    }
}

fn setup_two_scope_db() -> (TempDir, Database, i64) {
    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join(".att").join("att.db");
    let src_dir = tmp.path().join("src");
    std::fs::create_dir_all(&src_dir).unwrap();

    let mut db = Database::open_or_create(&db_path).unwrap();
    let proj = db
        .init_project(&InitProjectParams {
            name: "query-patch-test".to_string(),
            adapter: AdapterKind::RpgMaker,
            engine_flavor: Some(EngineFlavor::Mz),
            source_lang: "ja".to_string(),
            target_lang: "zh-Hans".to_string(),
            source_root: src_dir.to_string_lossy().into_owned(),
        })
        .unwrap();

    let ir = vec![
        IrScope {
            scope_key: "rpgm:data/Map001.json".to_string(),
            scope_ordinal: 0,
            title: "Map001".to_string(),
            source_file: "data/Map001.json".to_string(),
            metadata_json: json!({}),
            groups: vec![IrGroup {
                group_key: "ev1:p0:c0".to_string(),
                group_ordinal: 0,
                kind: GroupKind::Dialogue,
                context_note: String::new(),
                metadata_json: json!({}),
                units: vec![
                    unit_with_spans("speaker", 0, UnitRole::Speaker, "アリス", vec![]),
                    unit_with_spans(
                        "body",
                        1,
                        UnitRole::Body,
                        "HPが\\V[12]に回復した！",
                        vec![ProtectedSpan::Opaque {
                            token: "⟪v1⟫".to_string(),
                            original: "\\V[12]".to_string(),
                            start_byte: 4,
                            end_byte: 10,
                        }],
                    ),
                ],
            }],
        },
        IrScope {
            scope_key: "rpgm:data/Map002.json".to_string(),
            scope_ordinal: 1,
            title: "Map002".to_string(),
            source_file: "data/Map002.json".to_string(),
            metadata_json: json!({}),
            groups: vec![IrGroup {
                group_key: "ev2:p0:c0".to_string(),
                group_ordinal: 0,
                kind: GroupKind::Choice,
                context_note: String::new(),
                metadata_json: json!({}),
                units: vec![
                    unit_with_spans(
                        "choice_0",
                        0,
                        UnitRole::Choice,
                        "<msg>はい</msg>",
                        vec![ProtectedSpan::Wrapper {
                            open_token: "⟪w1⟫".to_string(),
                            close_token: "⟪/w1⟫".to_string(),
                            open_original: "<msg>".to_string(),
                            close_original: "</msg>".to_string(),
                            start_byte: 0,
                            end_byte: 13,
                        }],
                    ),
                    unit_with_spans("choice_1", 1, UnitRole::Choice, "いいえ", vec![]),
                ],
            }],
        },
    ];

    db.reextract_ir(proj.project_id, &ir, false).unwrap();
    (tmp, db, proj.project_id)
}

#[test]
fn query_truncates_context_window_strictly_at_scope_boundary_and_supports_all_filters() {
    let (_tmp, db, pid) = setup_two_scope_db();

    // Mark Map001.body as rejected with error_json and Map002.choice_0 with review flag.
    let all = db.query_units(pid, &QueryFilter::default()).unwrap();
    assert_eq!(all.total_matched, 4);
    let body_id = all.results[1].unit_id;
    let choice0_id = all.results[2].unit_id;

    db.connection()
        .execute(
            "UPDATE units SET status = 'rejected', error_json = '{\"tier\":3,\"error_code\":\"placeholder_mismatch\"}' WHERE unit_id = ?1",
            [body_id],
        )
        .unwrap();
    db.connection()
        .execute(
            "UPDATE units SET status = 'translated', translated_text = '<msg>是</msg>', review_flags_json = '[\"source_residual\"]' WHERE unit_id = ?1",
            [choice0_id],
        )
        .unwrap();

    // Query choice_0 (first unit in Scope 1) with before=2, after=2:
    // context_before MUST be empty (never leaks Map001 units across Scope boundary!).
    let q_choice = db
        .query_units(
            pid,
            &QueryFilter {
                unit_ids: vec![choice0_id],
                before: 2,
                after: 2,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(q_choice.total_matched, 1);
    assert!(
        q_choice.results[0].context_before.is_empty(),
        "context_before leaked across scope boundary"
    );
    assert_eq!(q_choice.results[0].context_after.len(), 1);
    assert_eq!(q_choice.results[0].context_after[0].source_text, "いいえ");

    // Filter by flag + kind + scope + search
    let q_flag = db
        .query_units(
            pid,
            &QueryFilter {
                flag: Some("source_residual".to_string()),
                kind: Some(GroupKind::Choice),
                scope: Some("rpgm:data/Map002.json".to_string()),
                search: Some("是".to_string()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(q_flag.total_matched, 1);
    assert_eq!(q_flag.results[0].unit_id, choice0_id);

    // Filter by status rejected
    let q_rej = db
        .query_units(
            pid,
            &QueryFilter {
                statuses: vec![UnitStatus::Rejected],
                before: 1,
                after: 1,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(q_rej.total_matched, 1);
    assert_eq!(q_rej.results[0].unit_id, body_id);
    assert_eq!(q_rej.results[0].context_before.len(), 1);
    assert_eq!(q_rej.results[0].context_before[0].source_text, "アリス");
    assert!(
        q_rej.results[0].context_after.is_empty(),
        "context_after must not leak into Map002"
    );
}

#[test]
fn apply_patches_rolls_back_whole_batch_on_optimistic_lock_or_span_violation() {
    let (_tmp, mut db, pid) = setup_two_scope_db();
    let all = db.query_units(pid, &QueryFilter::default()).unwrap();
    let speaker = &all.results[0];
    let body = &all.results[1];
    let choice0 = &all.results[2];

    // Batch with 1 valid patch + 1 hash mismatch + 1 missing opaque span -> ALL rolled back.
    let bad_batch = vec![
        PatchEntry {
            unit_id: speaker.unit_id,
            translated_text: "爱丽丝".to_string(),
            expected_source_hash: Some(speaker.source_hash.clone()),
            clear_review_flags: false,
        },
        PatchEntry {
            unit_id: body.unit_id,
            translated_text: "HP恢复了！".to_string(), // missing \V[12] AND bad hash
            expected_source_hash: Some("0".repeat(64)),
            clear_review_flags: false,
        },
        PatchEntry {
            unit_id: choice0.unit_id,
            translated_text: "</msg>是<msg>".to_string(), // reversed wrapper
            expected_source_hash: Some(choice0.source_hash.clone()),
            clear_review_flags: false,
        },
    ];

    let err = db
        .apply_patches(pid, &bad_batch, false, &|unit, text| {
            validate_restored_patch_text(&unit.protected_spans, text)
        })
        .expect_err("batch must fail and roll back");
    assert_eq!(err.exit_code(), 2);
    assert_eq!(err.error_code(), "patch_validation_or_conflict");
    let details = err.details().expect("conflict details");
    let conflicts = details["conflicts"].as_array().unwrap();
    assert_eq!(conflicts.len(), 2);

    // Verify speaker was NOT updated either (whole batch zero writes).
    let after_fail = db.query_units(pid, &QueryFilter::default()).unwrap();
    assert_eq!(after_fail.results[0].status, UnitStatus::Pending);
    assert!(after_fail.results[0].translated_text.is_none());

    // Dry-run valid batch -> returns Ok(dry_run=true, rolled_back=true, applied=0), DB untouched.
    let good_batch = vec![
        PatchEntry {
            unit_id: speaker.unit_id,
            translated_text: "爱丽丝".to_string(),
            expected_source_hash: Some(speaker.source_hash.clone()),
            clear_review_flags: false,
        },
        PatchEntry {
            unit_id: body.unit_id,
            translated_text: "HP恢复到\\V[12]了！".to_string(),
            expected_source_hash: Some(body.source_hash.clone()),
            clear_review_flags: true,
        },
        PatchEntry {
            unit_id: choice0.unit_id,
            translated_text: "<msg>是</msg>".to_string(),
            expected_source_hash: Some(choice0.source_hash.clone()),
            clear_review_flags: true,
        },
    ];

    let dry = db
        .apply_patches(pid, &good_batch, true, &|unit, text| {
            validate_restored_patch_text(&unit.protected_spans, text)
        })
        .expect("dry-run succeeds");
    assert!(dry.dry_run);
    assert!(dry.rolled_back);
    assert_eq!(dry.applied, 0);
    assert_eq!(dry.validated, 3);

    // Real commit
    let committed = db
        .apply_patches(pid, &good_batch, false, &|unit, text| {
            validate_restored_patch_text(&unit.protected_spans, text)
        })
        .expect("commit succeeds");
    assert!(!committed.dry_run);
    assert!(!committed.rolled_back);
    assert_eq!(committed.applied, 3);

    let after_commit = db.query_units(pid, &QueryFilter::default()).unwrap();
    assert_eq!(after_commit.results[0].status, UnitStatus::Patched);
    assert_eq!(
        after_commit.results[1].translated_text.as_deref(),
        Some("HP恢复到\\V[12]了！")
    );
    assert_eq!(
        after_commit.results[2].translated_text.as_deref(),
        Some("<msg>是</msg>")
    );

    let stats = db.status_stats(pid).unwrap();
    assert_eq!(stats.counts_by_status.patched, 3);
    assert_eq!(stats.recent_runs[0].command.as_str(), "patch");

    // Duplicate unit_id and missing unit_id conflicts must both be reported and rolled back.
    let dup_and_missing = vec![
        PatchEntry {
            unit_id: speaker.unit_id,
            translated_text: "A".to_string(),
            expected_source_hash: None,
            clear_review_flags: false,
        },
        PatchEntry {
            unit_id: speaker.unit_id,
            translated_text: "B".to_string(),
            expected_source_hash: None,
            clear_review_flags: false,
        },
        PatchEntry {
            unit_id: 999_999,
            translated_text: "C".to_string(),
            expected_source_hash: None,
            clear_review_flags: false,
        },
    ];
    let err2 = db
        .apply_patches(pid, &dup_and_missing, false, &|unit, text| {
            validate_restored_patch_text(&unit.protected_spans, text)
        })
        .unwrap_err();
    assert_eq!(err2.exit_code(), 2);
    let conflicts2 = err2.details().unwrap()["conflicts"].as_array().unwrap();
    assert_eq!(conflicts2[0]["reason"], "duplicate_unit_id");
    assert_eq!(conflicts2[1]["reason"], "unit_not_found");
}

#[test]
fn query_pagination_and_literal_percent_search_work_accurately() {
    let (_tmp, mut db, pid) = setup_two_scope_db();
    let all = db.query_units(pid, &QueryFilter::default()).unwrap();
    let speaker_id = all.results[0].unit_id;

    db.apply_patches(
        pid,
        &[PatchEntry {
            unit_id: speaker_id,
            translated_text: "100%_完成".to_string(),
            expected_source_hash: None,
            clear_review_flags: false,
        }],
        false,
        &|_, _| Ok(()),
    )
    .unwrap();

    // Searching "%" must NOT match every row as a SQL LIKE wildcard.
    let q_pct = db
        .query_units(
            pid,
            &QueryFilter {
                search: Some("%".to_string()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(q_pct.total_matched, 1);
    assert_eq!(q_pct.results[0].unit_id, speaker_id);

    // Pagination limit=2, offset=1 out of 4 total units
    let q_page = db
        .query_units(
            pid,
            &QueryFilter {
                limit: 2,
                offset: 1,
                before: 0,
                after: 0,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(q_page.total_matched, 4);
    assert_eq!(q_page.results.len(), 2);
    assert!(q_page.results[0].context_before.is_empty());
    assert!(q_page.results[0].context_after.is_empty());

    // Huge usize::MAX limits/offsets must clamp safely without wrapping to SQLite LIMIT -1
    let q_huge = db
        .query_units(
            pid,
            &QueryFilter {
                limit: usize::MAX,
                offset: 0,
                before: usize::MAX,
                after: usize::MAX,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(q_huge.total_matched, 4);
    assert_eq!(q_huge.results.len(), 4);
    let runs_huge = db.recent_runs(pid, usize::MAX).unwrap();
    assert!(!runs_huge.is_empty());
}

#[test]
fn validate_restored_patch_text_handles_overlapping_opaque_and_symmetric_wrappers() {
    // (a) Substring-overlapping opaque spans: ⟪foo⟫ + ⟪, \N[10] + \N[1], and repeated \V[1] x2
    let overlapping_spans = vec![
        ProtectedSpan::Opaque {
            token: "⟪p1⟫".to_string(),
            original: "⟪foo⟫".to_string(),
            start_byte: 0,
            end_byte: 9,
        },
        ProtectedSpan::Opaque {
            token: "⟪lbr⟫".to_string(),
            original: "⟪".to_string(),
            start_byte: 14,
            end_byte: 17,
        },
    ];
    assert!(validate_restored_patch_text(&overlapping_spans, "⟪foo⟫ 与 ⟪").is_ok());
    assert!(validate_restored_patch_text(&overlapping_spans, "⟪foo⟫ 与 ").is_err());
    assert!(validate_restored_patch_text(&overlapping_spans, "⟪foo⟫ 与 ⟪ ⟪").is_err());

    let prefix_and_dup_spans = vec![
        ProtectedSpan::Opaque {
            token: "⟪n1⟫".to_string(),
            original: "\\N[10]".to_string(),
            start_byte: 0,
            end_byte: 6,
        },
        ProtectedSpan::Opaque {
            token: "⟪n2⟫".to_string(),
            original: "\\N[1]".to_string(),
            start_byte: 7,
            end_byte: 12,
        },
        ProtectedSpan::Opaque {
            token: "⟪v1⟫".to_string(),
            original: "\\V[1]".to_string(),
            start_byte: 13,
            end_byte: 18,
        },
        ProtectedSpan::Opaque {
            token: "⟪v2⟫".to_string(),
            original: "\\V[1]".to_string(),
            start_byte: 19,
            end_byte: 24,
        },
    ];
    assert!(
        validate_restored_patch_text(&prefix_and_dup_spans, "\\N[1] 对 \\N[10]：\\V[1] + \\V[1]")
            .is_ok()
    );
    assert!(
        validate_restored_patch_text(&prefix_and_dup_spans, "\\N[1] 对 \\N[10]：\\V[1]").is_err()
    );

    // Opaque span whose text is a substring of a wrapper delimiter
    let wrapper_plus_opaque = vec![
        ProtectedSpan::Wrapper {
            open_token: "⟪w1⟫".to_string(),
            close_token: "⟪/w1⟫".to_string(),
            open_original: "<msg>".to_string(),
            close_original: "</msg>".to_string(),
            start_byte: 0,
            end_byte: 13,
        },
        ProtectedSpan::Opaque {
            token: "⟪p1⟫".to_string(),
            original: "<".to_string(),
            start_byte: 14,
            end_byte: 15,
        },
    ];
    assert!(validate_restored_patch_text(&wrapper_plus_opaque, "<msg>好</msg> <").is_ok());
    assert!(validate_restored_patch_text(&wrapper_plus_opaque, "<msg>好</msg>").is_err());

    // (b) Symmetric open == close wrappers must enforce nesting alongside asymmetric wrappers
    let nested_wrappers = vec![
        ProtectedSpan::Wrapper {
            open_token: "⟪w1⟫".to_string(),
            close_token: "⟪/w1⟫".to_string(),
            open_original: "<msg>".to_string(),
            close_original: "</msg>".to_string(),
            start_byte: 0,
            end_byte: 15,
        },
        ProtectedSpan::Wrapper {
            open_token: "⟪w2⟫".to_string(),
            close_token: "⟪/w2⟫".to_string(),
            open_original: "*".to_string(),
            close_original: "*".to_string(),
            start_byte: 5,
            end_byte: 9,
        },
    ];
    assert!(validate_restored_patch_text(&nested_wrappers, "<msg>*hi*</msg>").is_ok());
    assert!(validate_restored_patch_text(&nested_wrappers, "*<msg>hi</msg>*").is_ok());
    assert!(validate_restored_patch_text(&nested_wrappers, "<msg>*hi</msg>*").is_err());
    assert!(validate_restored_patch_text(&nested_wrappers, "*<msg>hi*</msg>").is_err());

    // (c) Nested symmetric wrapper around asymmetric wrapper containing another symmetric wrapper
    let nested_sym_around_asym = vec![
        ProtectedSpan::Wrapper {
            open_token: "⟪w1⟫".to_string(),
            close_token: "⟪/w1⟫".to_string(),
            open_original: "*".to_string(),
            close_original: "*".to_string(),
            start_byte: 0,
            end_byte: 18,
        },
        ProtectedSpan::Wrapper {
            open_token: "⟪w2⟫".to_string(),
            close_token: "⟪/w2⟫".to_string(),
            open_original: "<msg>".to_string(),
            close_original: "</msg>".to_string(),
            start_byte: 2,
            end_byte: 16,
        },
        ProtectedSpan::Wrapper {
            open_token: "⟪w3⟫".to_string(),
            close_token: "⟪/w3⟫".to_string(),
            open_original: "*".to_string(),
            close_original: "*".to_string(),
            start_byte: 7,
            end_byte: 10,
        },
    ];
    assert!(validate_restored_patch_text(&nested_sym_around_asym, "*a<msg>*b*</msg>*").is_ok());
    assert!(validate_restored_patch_text(&nested_sym_around_asym, "*a*<msg>*b*</msg>").is_ok());
    assert!(validate_restored_patch_text(&nested_sym_around_asym, "*a<msg>*b</msg>*c*").is_err());

    // (d) Substring-overlapping wrapper delimiters (`<<...>>` + `<...>`)
    let substring_wrappers = vec![
        ProtectedSpan::Wrapper {
            open_token: "⟪w1⟫".to_string(),
            close_token: "⟪/w1⟫".to_string(),
            open_original: "<<".to_string(),
            close_original: ">>".to_string(),
            start_byte: 0,
            end_byte: 6,
        },
        ProtectedSpan::Wrapper {
            open_token: "⟪w2⟫".to_string(),
            close_token: "⟪/w2⟫".to_string(),
            open_original: "<".to_string(),
            close_original: ">".to_string(),
            start_byte: 7,
            end_byte: 14,
        },
    ];
    assert!(validate_restored_patch_text(&substring_wrappers, "<<hi>> <there>").is_ok());
    assert!(validate_restored_patch_text(&substring_wrappers, "<< <there> >>").is_ok());
    let err_nested =
        validate_restored_patch_text(&substring_wrappers, "<<hi> <there>>").unwrap_err();
    assert!(
        err_nested.contains("mismatched wrapper nesting"),
        "unexpected error: {err_nested}"
    );
}

#[test]
fn att_patch_accepts_reordered_shared_wrapper_and_opaque_literals_and_rejects_invalid() {
    use std::process::Command;

    let tmp = TempDir::new().unwrap();
    let game_dir = tmp.path().join("mz_game");
    let data_dir = game_dir.join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(game_dir.join("js")).unwrap();
    std::fs::write(game_dir.join("js").join("rmmz_core.js"), "// core\n").unwrap();
    std::fs::write(
        game_dir.join("package.json"),
        r#"{"name":"mz","main":"index.html"}"#,
    )
    .unwrap();
    std::fs::write(
        data_dir.join("System.json"),
        r#"{"gameTitle":"Test","terms":{"basic":[],"commands":[],"params":[],"messages":{}}}"#,
    )
    .unwrap();
    std::fs::write(
        data_dir.join("MapInfos.json"),
        r#"[null,{"id":1,"name":"Map001","parentId":0,"order":1}]"#,
    )
    .unwrap();
    std::fs::write(
        data_dir.join("Map001.json"),
        json!({
            "displayName": "",
            "events": [
                null,
                {
                    "id": 1,
                    "name": "EV001",
                    "pages": [{
                        "list": [
                            {"code": 101, "indent": 0, "parameters": ["", 0, 0, 2, ""]},
                            {"code": 401, "indent": 0, "parameters": ["*hello* *b"]},
                            {"code": 101, "indent": 0, "parameters": ["", 0, 0, 2, ""]},
                            {"code": 401, "indent": 0, "parameters": ["<tag>hello</tag> <tag>b"]},
                            {"code": 0, "indent": 0, "parameters": []}
                        ]
                    }]
                }
            ]
        })
        .to_string(),
    )
    .unwrap();

    let placeholders_path = tmp.path().join("placeholders.toml");
    std::fs::write(
        &placeholders_path,
        r#"version = 2

[[rule]]
pattern = '\*(?<text>[^*\n]+)\*'

[[rule]]
pattern = '\*(?=b)'

[[rule]]
pattern = '<tag>(?<text>.*?)</tag>'

[[rule]]
pattern = '<tag>(?=b)'
"#,
    )
    .unwrap();

    let db_path = tmp.path().join(".att").join("att.db");
    let att_bin = env!("CARGO_BIN_EXE_att");

    let init_out = Command::new(att_bin)
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "init",
            "--name",
            "shared-span-test",
            "--adapter",
            "rpg_maker",
            "--flavor",
            "mz",
            "--source",
            game_dir.to_str().unwrap(),
            "--source-lang",
            "en",
            "--target-lang",
            "zh-Hans",
        ])
        .output()
        .unwrap();
    assert_eq!(init_out.status.code(), Some(0));

    let extract_out = Command::new(att_bin)
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "extract",
            "--placeholders",
            placeholders_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(
        extract_out.status.code(),
        Some(0),
        "extract stderr: {}",
        String::from_utf8_lossy(&extract_out.stderr)
    );

    let query_out = Command::new(att_bin)
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "query",
            "--scope",
            "rpgm:data/Map001.json",
        ])
        .output()
        .unwrap();
    assert_eq!(query_out.status.code(), Some(0));
    let query_json: serde_json::Value =
        serde_json::from_slice(&query_out.stdout).expect("parse query json");
    let units = query_json["data"]["results"].as_array().unwrap();
    let sym_unit = units
        .iter()
        .find(|u| u["source_text"] == "*hello* *b")
        .expect("find symmetric unit");
    let asym_unit = units
        .iter()
        .find(|u| u["source_text"] == "<tag>hello</tag> <tag>b")
        .expect("find asymmetric unit");
    let sym_id = sym_unit["unit_id"].as_i64().unwrap();
    let asym_id = asym_unit["unit_id"].as_i64().unwrap();

    let run_patch = |uid: i64, text: &str| {
        Command::new(att_bin)
            .args([
                "--db",
                db_path.to_str().unwrap(),
                "--json",
                "patch",
                "--dry-run",
                "--unit-id",
                &uid.to_string(),
                "--text",
                text,
            ])
            .output()
            .unwrap()
    };

    // Symmetric `*...*` + `*`: valid original and reordered pass with exit 0
    for ok_text in ["*你好* *乙", "*乙 *你好*"] {
        let out = run_patch(sym_id, ok_text);
        assert_eq!(
            out.status.code(),
            Some(0),
            "text={ok_text} stdout={}",
            String::from_utf8_lossy(&out.stdout)
        );
    }

    // Missing or extra `*` fail with exit 2 and protected_span_mismatch
    for bad_text in ["*你好*", "*你好* *乙*"] {
        let out = run_patch(sym_id, bad_text);
        assert_eq!(out.status.code(), Some(2), "text={bad_text}");
        let env: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(
            env["error"]["details"]["conflicts"][0]["reason"],
            "protected_span_mismatch"
        );
    }

    // Asymmetric `<tag>...</tag>` + `<tag>`: valid original and reordered pass with exit 0
    for ok_text in ["<tag>你好</tag> <tag>", "<tag> <tag>你好</tag>"] {
        let out = run_patch(asym_id, ok_text);
        assert_eq!(
            out.status.code(),
            Some(0),
            "text={ok_text} stdout={}",
            String::from_utf8_lossy(&out.stdout)
        );
    }

    // Missing count or invalid order fail with exit 2 and protected_span_mismatch
    for bad_text in ["<tag>你好</tag>", "</tag> <tag>你好<tag>"] {
        let out = run_patch(asym_id, bad_text);
        assert_eq!(out.status.code(), Some(2), "text={bad_text}");
        let env: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(
            env["error"]["details"]["conflicts"][0]["reason"],
            "protected_span_mismatch"
        );
    }
}

#[test]
fn validate_restored_patch_text_handles_shared_delimiters_and_opaque_containing_wrapper_delimiters()
{
    // (a) Shared closing delimiter across distinct wrapper pairs
    let shared_close = vec![
        ProtectedSpan::Wrapper {
            open_token: "⟪w1⟫".to_string(),
            close_token: "⟪/w1⟫".to_string(),
            open_original: "[color=1]".to_string(),
            close_original: "[/color]".to_string(),
            start_byte: 0,
            end_byte: 18,
        },
        ProtectedSpan::Wrapper {
            open_token: "⟪w2⟫".to_string(),
            close_token: "⟪/w2⟫".to_string(),
            open_original: "[color=2]".to_string(),
            close_original: "[/color]".to_string(),
            start_byte: 19,
            end_byte: 37,
        },
    ];
    assert!(
        validate_restored_patch_text(&shared_close, "[color=1]a[/color] [color=2]b[/color]")
            .is_ok()
    );
    assert!(
        validate_restored_patch_text(&shared_close, "[color=1]a[color=2]b[/color][/color]").is_ok()
    );
    assert!(
        validate_restored_patch_text(&shared_close, "[/color][color=1]a[color=2]b[/color]")
            .is_err()
    );

    let shared_close_cross_nested = vec![
        ProtectedSpan::Wrapper {
            open_token: "⟪w1⟫".to_string(),
            close_token: "⟪/w1⟫".to_string(),
            open_original: "[color=1]".to_string(),
            close_original: "[/color]".to_string(),
            start_byte: 0,
            end_byte: 18,
        },
        ProtectedSpan::Wrapper {
            open_token: "⟪w2⟫".to_string(),
            close_token: "⟪/w2⟫".to_string(),
            open_original: "<msg>".to_string(),
            close_original: "</msg>".to_string(),
            start_byte: 19,
            end_byte: 31,
        },
    ];
    let err_cross =
        validate_restored_patch_text(&shared_close_cross_nested, "[color=1]a<msg>b[/color]</msg>")
            .unwrap_err();
    assert!(
        err_cross.contains("mismatched wrapper nesting"),
        "unexpected error: {err_cross}"
    );

    // Shared opening delimiter across distinct wrapper pairs (backtracking solver)
    let shared_open = vec![
        ProtectedSpan::Wrapper {
            open_token: "⟪w1⟫".to_string(),
            close_token: "⟪/w1⟫".to_string(),
            open_original: "<a>".to_string(),
            close_original: "</b>".to_string(),
            start_byte: 0,
            end_byte: 8,
        },
        ProtectedSpan::Wrapper {
            open_token: "⟪w2⟫".to_string(),
            close_token: "⟪/w2⟫".to_string(),
            open_original: "<a>".to_string(),
            close_original: "</c>".to_string(),
            start_byte: 9,
            end_byte: 17,
        },
    ];
    assert!(validate_restored_patch_text(&shared_open, "<a>x</c> <a>y</b>").is_ok());
    assert!(validate_restored_patch_text(&shared_open, "<a><a>x</c>y</b>").is_ok());
    assert!(validate_restored_patch_text(&shared_open, "</b><a><a></c>").is_err());

    // (b) Opaque spans containing wrapper delimiters (`\V[12]` with `[`/`]`, `<br>` with `<`/`>`)
    let bracket_with_var = vec![
        ProtectedSpan::Wrapper {
            open_token: "⟪w1⟫".to_string(),
            close_token: "⟪/w1⟫".to_string(),
            open_original: "[".to_string(),
            close_original: "]".to_string(),
            start_byte: 0,
            end_byte: 4,
        },
        ProtectedSpan::Opaque {
            token: "⟪v1⟫".to_string(),
            original: "\\V[12]".to_string(),
            start_byte: 5,
            end_byte: 11,
        },
    ];
    assert!(validate_restored_patch_text(&bracket_with_var, "\\V[12] [hp]").is_ok());
    assert!(validate_restored_patch_text(&bracket_with_var, "[\\V[12]]").is_ok());
    assert!(validate_restored_patch_text(&bracket_with_var, "[\\V[12]").is_err());

    let angle_with_br = vec![
        ProtectedSpan::Wrapper {
            open_token: "⟪w1⟫".to_string(),
            close_token: "⟪/w1⟫".to_string(),
            open_original: "<".to_string(),
            close_original: ">".to_string(),
            start_byte: 0,
            end_byte: 4,
        },
        ProtectedSpan::Opaque {
            token: "⟪nl⟫".to_string(),
            original: "<br>".to_string(),
            start_byte: 5,
            end_byte: 9,
        },
    ];
    assert!(validate_restored_patch_text(&angle_with_br, "<br> <hi>").is_ok());
    assert!(validate_restored_patch_text(&angle_with_br, "<br> <hi").is_err());
}

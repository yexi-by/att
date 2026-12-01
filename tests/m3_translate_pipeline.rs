#[path = "m3_mock_common/mod.rs"]
mod mock_llm;

use std::collections::BTreeMap;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use att::cli::{Cli, execute_cli, parse_from_args};
use att::config::{AppConfig, LlmProfileConfig, LlmProtocol, StructuredOutputsMode};
use att::db::Database;
use att::db::repo::{InitProjectParams, PatchEntry};
use att::error::{EXIT_CANCELLED, EXIT_FATAL, EXIT_SUCCESS};
use att::ir::{
    AdapterKind, EngineFlavor, GroupKind, IrGroup, IrScope, IrUnit, RunStatus, UnitRole,
    UnitStatus, compute_source_hash,
};
use att::kernel::batch::{BatchPlanOptions, build_task_blocks};
use att::kernel::placeholders::{compile_protected_spans, validate_restored_patch_text};
use att::kernel::{TranslateOptions, run_translate_with_client};
use att::llm::client::LlmClient;
use mock_llm::{MockAction, MockLlmServer};
use rusqlite::Connection;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

fn att_bin() -> &'static str {
    env!("CARGO_BIN_EXE_att")
}

fn make_profile(url: &str, max_conc: usize) -> LlmProfileConfig {
    LlmProfileConfig {
        protocol: LlmProtocol::ChatCompletions,
        url: url.to_string(),
        api_key_env: None,
        api_key: Some("mock-key".into()),
        model: Some("mock-gpt".to_string()),
        structured_outputs: StructuredOutputsMode::Strict,
        reasoning_effort: None,
        max_concurrent_requests: max_conc,
        rpm_limit: 5000,
        max_transport_retries: 2,
        request_timeout_ms: 5000,
        proxy: None,
        extra_headers: BTreeMap::new(),
        parameters: BTreeMap::new(),
    }
}

fn make_ir_unit(
    key: &str,
    ord: u32,
    role: UnitRole,
    src: &str,
    scope_key: &str,
    kind: GroupKind,
    initial_status: UnitStatus,
) -> IrUnit {
    let mut unit = IrUnit {
        unit_key: key.to_string(),
        unit_ordinal: ord,
        role,
        source_text: src.to_string(),
        source_hash: compute_source_hash(key, role, src),
        locator_json: json!({"kind": "rpgm_event_lines"}),
        protected_spans: Vec::new(),
        initial_status,
    };
    let compiled =
        compile_protected_spans(AdapterKind::RpgMaker, &unit, scope_key, kind, None).unwrap();
    unit.protected_spans = compiled.spans;
    unit
}

#[test]
fn taskblock_bin_packing_whole_group_oversized_and_scope_reset() {
    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("att.db");
    let mut db = Database::open_or_create(&db_path).unwrap();
    let project = db
        .init_project(&InitProjectParams {
            name: "batch_test".to_string(),
            adapter: AdapterKind::RpgMaker,
            engine_flavor: Some(EngineFlavor::Mz),
            source_lang: "ja".to_string(),
            target_lang: "zh-Hans".to_string(),
            source_root: "D:/dummy".to_string(),
        })
        .unwrap();

    // Scope 0：3 个 Group（g0：25 字符 + 1 条 skipped 同组单元；g1：45 字符超预算 > 30；g2：15 字符）
    // Scope 1：1 个 Group（g3：10 字符）
    let ir = vec![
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
                        make_ir_unit(
                            "speaker",
                            0,
                            UnitRole::Speaker,
                            "...",
                            "rpgm:data/Map001.json",
                            GroupKind::Dialogue,
                            UnitStatus::Skipped,
                        ),
                        make_ir_unit(
                            "body",
                            1,
                            UnitRole::Body,
                            "あいうえおかきくけこさしすせそたちつてとなにぬねの",
                            "rpgm:data/Map001.json",
                            GroupKind::Dialogue,
                            UnitStatus::Pending,
                        ),
                    ],
                },
                IrGroup {
                    group_key: "g1".to_string(),
                    group_ordinal: 1,
                    kind: GroupKind::Dialogue,
                    context_note: String::new(),
                    metadata_json: json!({}),
                    units: vec![make_ir_unit(
                        "body",
                        0,
                        UnitRole::Body,
                        "123456789012345678901234567890123456789012345",
                        "rpgm:data/Map001.json",
                        GroupKind::Dialogue,
                        UnitStatus::Pending,
                    )],
                },
                IrGroup {
                    group_key: "g2".to_string(),
                    group_ordinal: 2,
                    kind: GroupKind::Dialogue,
                    context_note: String::new(),
                    metadata_json: json!({}),
                    units: vec![make_ir_unit(
                        "body",
                        0,
                        UnitRole::Body,
                        "ABCDEFGHIJ",
                        "rpgm:data/Map001.json",
                        GroupKind::Dialogue,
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
                group_key: "g3".to_string(),
                group_ordinal: 0,
                kind: GroupKind::Dialogue,
                context_note: String::new(),
                metadata_json: json!({}),
                units: vec![make_ir_unit(
                    "body",
                    0,
                    UnitRole::Body,
                    "次のマップ",
                    "rpgm:data/Map002.json",
                    GroupKind::Dialogue,
                    UnitStatus::Pending,
                )],
            }],
        },
    ];
    db.reextract_ir(project.project_id, &ir, false).unwrap();
    let scopes = db.load_stored_scopes(project.project_id).unwrap();

    let blocks = build_task_blocks(
        &scopes,
        &BatchPlanOptions {
            retry_rejected: false,
            overwrite_patched: false,
            limit: None,
            target_task_user_message_characters: 30,
            sliding_window_groups: 2,
        },
    )
    .unwrap();

    // Block 0：[g0]（prev=[]）
    // Block 1：[g1]（超长单个 Group 保持整体不拆；prev=[g0]）
    // Block 2：[g2]（prev=[g1]）
    // Block 3：[g3]（切换至 Scope 1 时重置 prev=[]）
    assert_eq!(blocks.len(), 4);
    assert!(blocks[0].previous_context.is_empty());
    assert_eq!(blocks[0].target_groups[0].group_key, "g0");
    assert_eq!(blocks[0].target_groups[0].units.len(), 2);
    assert!(!blocks[0].target_groups[0].units[0].is_target); // skipped 同组单元
    assert!(blocks[0].target_groups[0].units[1].is_target);

    assert_eq!(blocks[1].target_groups[0].group_key, "g1");
    assert_eq!(blocks[1].previous_context.len(), 1);
    assert_eq!(blocks[1].previous_context[0].group_key, "g0");

    assert_eq!(blocks[2].target_groups[0].group_key, "g2");
    assert_eq!(blocks[2].previous_context.len(), 1);
    assert_eq!(blocks[2].previous_context[0].group_key, "g1");

    assert_eq!(blocks[3].scope_key, "rpgm:data/Map002.json");
    assert!(blocks[3].previous_context.is_empty());

    // 测试 --limit=2：在 g0.body 与 g1.body 之后截断
    let limited = build_task_blocks(
        &scopes,
        &BatchPlanOptions {
            limit: Some(2),
            target_task_user_message_characters: 16_000,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(limited.len(), 1);
    assert_eq!(limited[0].target_unit_ids().len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn translate_pipeline_sliding_window_cli_flags_and_review_flags() {
    let server = MockLlmServer::start_with_handler(Arc::new(|req| {
        let user_raw = req.body_json["messages"][1]["content"].as_str().unwrap();
        let payload: Value = serde_json::from_str(user_raw).unwrap();
        let mut items = Vec::new();
        for tg in payload["target_groups"].as_array().unwrap() {
            for u in tg["units"].as_array().unwrap() {
                if let Some(uid) = u.get("unit_id").and_then(Value::as_i64) {
                    let src = u["source_text"].as_str().unwrap();
                    let tr = if src.contains("テスト") {
                        "测试テスト".to_string()
                    } else if src == "アリス" {
                        "爱丽丝".to_string()
                    } else if src == "二番目の文" {
                        "第二句".to_string()
                    } else {
                        "下一张地图".to_string()
                    };
                    items.push(json!({"unit_id": uid, "translation": tr}));
                } else {
                    // 同组上下文单元不得携带 unit_id
                    assert!(u.get("unit_id").is_none());
                }
            }
        }
        MockAction::chat_ok(&json!({"think": "ok", "items": items}).to_string())
    }))
    .await;

    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("att.db");
    let mut db = Database::open_or_create(&db_path).unwrap();
    let project = db
        .init_project(&InitProjectParams {
            name: "flags_test".to_string(),
            adapter: AdapterKind::RpgMaker,
            engine_flavor: Some(EngineFlavor::Mz),
            source_lang: "ja".to_string(),
            target_lang: "zh-Hans".to_string(),
            source_root: "D:/dummy".to_string(),
        })
        .unwrap();

    let ir = vec![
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
                        make_ir_unit(
                            "speaker",
                            0,
                            UnitRole::Speaker,
                            "アリス",
                            "rpgm:data/Map001.json",
                            GroupKind::Dialogue,
                            UnitStatus::Pending,
                        ),
                        make_ir_unit(
                            "body",
                            1,
                            UnitRole::Body,
                            "テスト開始です",
                            "rpgm:data/Map001.json",
                            GroupKind::Dialogue,
                            UnitStatus::Pending,
                        ),
                    ],
                },
                IrGroup {
                    group_key: "g1".to_string(),
                    group_ordinal: 1,
                    kind: GroupKind::Dialogue,
                    context_note: String::new(),
                    metadata_json: json!({}),
                    units: vec![make_ir_unit(
                        "body",
                        0,
                        UnitRole::Body,
                        "二番目の文",
                        "rpgm:data/Map001.json",
                        GroupKind::Dialogue,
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
                kind: GroupKind::Dialogue,
                context_note: String::new(),
                metadata_json: json!({}),
                units: vec![make_ir_unit(
                    "body",
                    0,
                    UnitRole::Body,
                    "次のマップ",
                    "rpgm:data/Map002.json",
                    GroupKind::Dialogue,
                    UnitStatus::Pending,
                )],
            }],
        },
    ];
    db.reextract_ir(project.project_id, &ir, false).unwrap();

    // 预先 patch unit 1（`g0.speaker`）使其处于 `patched` 状态（首次翻译时作为同组上下文）
    db.apply_patches(
        project.project_id,
        &[PatchEntry {
            unit_id: 1,
            translated_text: "爱丽丝".to_string(),
            expected_source_hash: None,
            clear_review_flags: true,
        }],
        false,
        &|u, txt| validate_restored_patch_text(&u.protected_spans, txt),
    )
    .unwrap();
    drop(db);

    let cfg_path = tmp.path().join("att.toml");
    std::fs::write(
        &cfg_path,
        format!(
            r#"
[translation]
default_profile = "primary"
target_task_user_message_characters = 8
sliding_window_groups = 1

[llm.profiles.primary]
protocol = "chat_completions"
url = "{}"
api_key = "test-key"
model = "mock-gpt"
structured_outputs = "strict"
max_concurrent_requests = 1
"#,
            server.base_url
        ),
    )
    .unwrap();

    // 使用 --limit 2 运行：翻译 g0.body（unit 2）与 g1.body（unit 3），跳过已 patched 的 unit 1 及超出限额的 unit 4
    let out1 = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--config",
            cfg_path.to_str().unwrap(),
            "--json",
            "translate",
            "--limit",
            "2",
        ])
        .output()
        .unwrap();
    assert_eq!(out1.status.code(), Some(EXIT_SUCCESS));
    let env1: Value = serde_json::from_str(String::from_utf8(out1.stdout).unwrap().trim()).unwrap();
    assert_eq!(env1["data"]["units_translated"], 2);
    assert_eq!(env1["data"]["review_flagged"], 1);

    let reqs = server.recorded_requests();
    assert_eq!(reqs.len(), 2);
    let p0: Value = serde_json::from_str(
        reqs[0].body_json["messages"][1]["content"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    // g0.speaker 是已 patched 的同组单元 -> 不带 unit_id，且携带 translated_text = "爱丽丝"
    assert!(p0["target_groups"][0]["units"][0].get("unit_id").is_none());
    assert_eq!(
        p0["target_groups"][0]["units"][0]["translated_text"],
        "爱丽丝"
    );
    assert_eq!(p0["target_groups"][0]["units"][1]["unit_id"], 2);

    // Block 1（`g1`）的 `previous_context` 应包含 Block 0（`g0`）及 unit 2 刚译出的译文
    let p1: Value = serde_json::from_str(
        reqs[1].body_json["messages"][1]["content"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(p1["previous_context"].as_array().unwrap().len(), 1);
    assert_eq!(p1["previous_context"][0]["group_key"], "g0");
    assert!(
        p1["previous_context"][0]["units"][1]
            .get("unit_id")
            .is_none()
    );
    assert_eq!(
        p1["previous_context"][0]["units"][1]["translated_text"],
        "测试テスト"
    );

    // 校验 unit 2 的 review_flags 已写入数据库
    let db = Database::open_existing(&db_path).unwrap();
    let scopes = db.load_stored_scopes(1).unwrap();
    assert_eq!(scopes[0].groups[0].units[0].status, UnitStatus::Patched);
    assert_eq!(scopes[0].groups[0].units[1].status, UnitStatus::Translated);
    assert!(
        scopes[0].groups[0].units[1]
            .review_flags
            .contains(&"source_residual".to_string())
    );
    assert_eq!(scopes[1].groups[0].units[0].status, UnitStatus::Pending);
    drop(db);

    // 接着使用 --overwrite-patched 运行（翻译剩余的 Map002 pending unit 4 以及 patched unit 1）
    let out2 = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--config",
            cfg_path.to_str().unwrap(),
            "--json",
            "translate",
            "--overwrite-patched",
        ])
        .output()
        .unwrap();
    assert_eq!(out2.status.code(), Some(EXIT_SUCCESS));
    let env2: Value = serde_json::from_str(String::from_utf8(out2.stdout).unwrap().trim()).unwrap();
    assert_eq!(env2["data"]["units_translated"], 2);

    // 校验 Map002 请求的 previous_context 为空（切换 Scope 时重置）
    let reqs_all = server.recorded_requests();
    let last_p: Value = serde_json::from_str(
        reqs_all.last().unwrap().body_json["messages"][1]["content"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(last_p["scope_key"], "rpgm:data/Map002.json");
    assert!(last_p["previous_context"].as_array().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tier1_to_tier2_to_tier3_rejected_and_fail_on_rejected_and_retry_rejected() {
    // 1 个 TaskBlock 中包含 2 个 Group：
    //   g0：unit 1（"良い天気"）
    //   g1：unit 2（"HPが\V[12]回復" -> 掩码为 "HPが⟪v1⟫回復"）、unit 3（"ありがとう"）
    let phase = Arc::new(AtomicUsize::new(0));
    let phase_cl = Arc::clone(&phase);

    let server = MockLlmServer::start_with_handler(Arc::new(move |req| {
        let user_msg = req.body_json["messages"][1]["content"].as_str().unwrap();
        let mode = phase_cl.load(Ordering::SeqCst);

        if mode == 1 {
            // retry-rejected 阶段：为 unit 2 返回保留 ⟪v1⟫ 的合法译文
            return MockAction::chat_ok(
                r#"{"think":"fixed","items":[{"unit_id":2,"translation":"HP恢复了⟪v1⟫"}]}"#,
            );
        }

        // 解析负载 JSON（剥离可选的 Diagnostic Feedback 段落）
        let json_part = user_msg
            .split("\n\n## Diagnostic Feedback")
            .next()
            .unwrap();
        let payload: Value = serde_json::from_str(json_part).unwrap();
        let tgroups = payload["target_groups"].as_array().unwrap();
        let mut target_ids = Vec::new();
        for g in tgroups {
            for u in g["units"].as_array().unwrap() {
                if let Some(uid) = u.get("unit_id").and_then(Value::as_i64) {
                    target_ids.push(uid);
                }
            }
        }

        if user_msg.contains("## Diagnostic Feedback") {
            // Tier 1 诊断重试：仍破坏 unit 2 的占位符以触发 Tier 2
            return MockAction::chat_ok(
                r#"{"think":"tier1","items":[{"unit_id":1,"translation":"好天气"},{"unit_id":2,"translation":"HP恢复"},{"unit_id":3,"translation":"谢谢"}]}"#,
            );
        }

        match target_ids.as_slice() {
            // 初始批次 [1, 2, 3]：漏掉 unit 3 以触发 Tier 1 诊断重试
            [1, 2, 3] => MockAction::chat_ok(
                r#"{"think":"init","items":[{"unit_id":1,"translation":"好天气"},{"unit_id":2,"translation":"HP恢复⟪v1⟫"}]}"#,
            ),
            // Tier 2 左半拆分 [1]：直接成功
            [1] => MockAction::chat_ok(
                r#"{"think":"left","items":[{"unit_id":1,"translation":"好天气"}]}"#,
            ),
            // Tier 2 右半拆分 [2, 3]：破坏 unit 2 占位符以触发单单元隔离
            [2, 3] => MockAction::chat_ok(
                r#"{"think":"right","items":[{"unit_id":2,"translation":"HP恢复了⟪v9⟫"},{"unit_id":3,"translation":"谢谢"}]}"#,
            ),
            // Tier 2 单单元隔离 unit 2：仍丢失 ⟪v1⟫ 并凭空编造 ⟪v9⟫ -> 落入 Tier 3 rejected
            [2] => MockAction::chat_ok(
                r#"{"think":"u2","items":[{"unit_id":2,"translation":"HP恢复了⟪v9⟫"}]}"#,
            ),
            // Tier 2 单单元隔离 unit 3：成功
            [3] => MockAction::chat_ok(
                r#"{"think":"u3","items":[{"unit_id":3,"translation":"谢谢"}]}"#,
            ),
            other => panic!("unexpected target_ids: {other:?}"),
        }
    }))
    .await;

    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("att.db");
    let mut db = Database::open_or_create(&db_path).unwrap();
    let project = db
        .init_project(&InitProjectParams {
            name: "healing_test".to_string(),
            adapter: AdapterKind::RpgMaker,
            engine_flavor: Some(EngineFlavor::Mz),
            source_lang: "ja".to_string(),
            target_lang: "zh-Hans".to_string(),
            source_root: "D:/dummy".to_string(),
        })
        .unwrap();

    let ir = vec![IrScope {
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
                units: vec![make_ir_unit(
                    "body",
                    0,
                    UnitRole::Body,
                    "良い天気",
                    "rpgm:data/Map001.json",
                    GroupKind::Dialogue,
                    UnitStatus::Pending,
                )],
            },
            IrGroup {
                group_key: "g1".to_string(),
                group_ordinal: 1,
                kind: GroupKind::Dialogue,
                context_note: String::new(),
                metadata_json: json!({}),
                units: vec![
                    make_ir_unit(
                        "b1",
                        0,
                        UnitRole::Body,
                        "HPが\\V[12]回復",
                        "rpgm:data/Map001.json",
                        GroupKind::Dialogue,
                        UnitStatus::Pending,
                    ),
                    make_ir_unit(
                        "b2",
                        1,
                        UnitRole::Body,
                        "ありがとう",
                        "rpgm:data/Map001.json",
                        GroupKind::Dialogue,
                        UnitStatus::Pending,
                    ),
                ],
            },
        ],
    }];
    db.reextract_ir(project.project_id, &ir, false).unwrap();
    drop(db);

    let cfg_path = tmp.path().join("att.toml");
    std::fs::write(
        &cfg_path,
        format!(
            r#"
[translation]
tier1_max_retries = 1

[llm.profiles.primary]
protocol = "chat_completions"
url = "{}"
api_key = "test-key"
model = "mock-gpt"
structured_outputs = "strict"
"#,
            server.base_url
        ),
    )
    .unwrap();

    // 1. 即使存在 1 条 rejected 单元，默认 `att translate` 仍返回退出码 0
    let out = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--config",
            cfg_path.to_str().unwrap(),
            "--json",
            "translate",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(EXIT_SUCCESS));
    let env: Value = serde_json::from_str(String::from_utf8(out.stdout).unwrap().trim()).unwrap();
    assert_eq!(env["ok"], true);
    assert_eq!(env["data"]["status"], "partial");
    assert_eq!(env["data"]["units_translated"], 2);
    assert_eq!(env["data"]["units_rejected"], 1);

    // 校验静态前缀在初次请求与 Tier 1 诊断重试之间保持字节一致
    let reqs = server.recorded_requests();
    assert_eq!(reqs.len(), 6); // 初次请求 + tier1 + 左拆分 + 右拆分 + u2 + u3
    assert_eq!(
        reqs[0].body_json["messages"][0],
        reqs[1].body_json["messages"][0]
    );
    assert_eq!(reqs[1].body_json["messages"].as_array().unwrap().len(), 2);

    // 检查数据库中 unit 2 的状态（`rejected`、`retry_count=1`、结构化 `error_json`）
    let db = Database::open_existing(&db_path).unwrap();
    let scopes = db.load_stored_scopes(1).unwrap();
    assert_eq!(scopes[0].groups[0].units[0].status, UnitStatus::Translated);
    let u2 = &scopes[0].groups[1].units[0];
    assert_eq!(u2.status, UnitStatus::Rejected);
    assert_eq!(u2.translated_text, None);
    assert_eq!(u2.retry_count, 1);
    let err_json = u2.error_json.as_ref().expect("error_json populated");
    assert_eq!(err_json["tier"], 3);
    assert_eq!(err_json["error_code"], "placeholder_mismatch");
    assert_eq!(err_json["missing_tokens"], json!(["⟪v1⟫"]));
    assert_eq!(err_json["extra_tokens"], json!(["⟪v9⟫"]));
    assert_eq!(scopes[0].groups[1].units[1].status, UnitStatus::Translated);
    drop(db);

    // 2. 存在 rejected 单元时，`--fail-on-rejected` 返回退出码 1
    let fail_out = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--config",
            cfg_path.to_str().unwrap(),
            "--json",
            "translate",
            "--fail-on-rejected",
        ])
        .output()
        .unwrap();
    assert_eq!(fail_out.status.code(), Some(EXIT_FATAL));
    let fail_env: Value =
        serde_json::from_str(String::from_utf8(fail_out.stdout).unwrap().trim()).unwrap();
    assert_eq!(fail_env["ok"], false);
    assert_eq!(fail_env["exit_code"], 1);
    assert_eq!(fail_env["error"]["code"], "rejected_units_remain");

    // 3. `--retry-rejected` 修复 unit 2 并清空 `error_json`
    phase.store(1, Ordering::SeqCst);
    let retry_out = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--config",
            cfg_path.to_str().unwrap(),
            "--json",
            "translate",
            "--retry-rejected",
            "--fail-on-rejected",
        ])
        .output()
        .unwrap();
    assert_eq!(retry_out.status.code(), Some(EXIT_SUCCESS));

    let db = Database::open_existing(&db_path).unwrap();
    let scopes_after = db.load_stored_scopes(1).unwrap();
    let u2_after = &scopes_after[0].groups[1].units[0];
    assert_eq!(u2_after.status, UnitStatus::Translated);
    assert_eq!(u2_after.translated_text.as_deref(), Some("HP恢复了\\V[12]"));
    assert_eq!(u2_after.error_json, None);
    drop(db);

    // 4. 校验 translate 执行后仍严格满足 SQLite 6 表不变式
    let raw_conn = Connection::open(&db_path).unwrap();
    let mut stmt = raw_conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name ASC")
        .unwrap();
    let tables: Vec<String> = stmt
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(
        tables,
        vec![
            "groups",
            "projects",
            "resources",
            "scopes",
            "translation_runs",
            "units",
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sigint_cancellation_commits_completed_blocks_and_marks_run_cancelled() {
    let call_idx = Arc::new(AtomicUsize::new(0));
    let call_idx_cl = Arc::clone(&call_idx);

    let server = MockLlmServer::start_with_handler(Arc::new(move |_| {
        let idx = call_idx_cl.fetch_add(1, Ordering::SeqCst);
        if idx == 0 {
            MockAction::chat_ok(
                r#"{"think":"b0","items":[{"unit_id":1,"translation":"第一句"}]}"#,
            )
        } else {
            MockAction::Json {
                status: 200,
                headers: Vec::new(),
                body: json!({
                    "choices": [{"message": {"role": "assistant", "content": r#"{"think":"b1","items":[{"unit_id":2,"translation":"第二句"}]}"#}}]
                }),
                delay: Duration::from_secs(4),
            }
        }
    }))
    .await;

    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("att.db");
    let mut db = Database::open_or_create(&db_path).unwrap();
    let project = db
        .init_project(&InitProjectParams {
            name: "cancel_test".to_string(),
            adapter: AdapterKind::RpgMaker,
            engine_flavor: Some(EngineFlavor::Mz),
            source_lang: "ja".to_string(),
            target_lang: "zh-Hans".to_string(),
            source_root: "D:/dummy".to_string(),
        })
        .unwrap();

    let ir = vec![IrScope {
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
                units: vec![make_ir_unit(
                    "body",
                    0,
                    UnitRole::Body,
                    "一番目",
                    "rpgm:data/Map001.json",
                    GroupKind::Dialogue,
                    UnitStatus::Pending,
                )],
            },
            IrGroup {
                group_key: "g1".to_string(),
                group_ordinal: 1,
                kind: GroupKind::Dialogue,
                context_note: String::new(),
                metadata_json: json!({}),
                units: vec![make_ir_unit(
                    "body",
                    0,
                    UnitRole::Body,
                    "二番目",
                    "rpgm:data/Map001.json",
                    GroupKind::Dialogue,
                    UnitStatus::Pending,
                )],
            },
        ],
    }];
    db.reextract_ir(project.project_id, &ir, false).unwrap();

    // 同时通过 execute_cli 与 run_translate_with_client 测试协作式取消
    let mut prof = make_profile(&server.base_url, 1);
    prof.request_timeout_ms = 10_000;
    let mut cfg = AppConfig::default();
    cfg.translation.target_task_user_message_characters = 2; // 强制拆分为 2 个独立 TaskBlock
    cfg.llm.profiles.insert("primary".to_string(), prof.clone());

    let cancel = CancellationToken::new();
    let cancel_trigger = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(250)).await;
        cancel_trigger.cancel();
    });

    let client = LlmClient::new("primary", &prof).unwrap();
    let err =
        run_translate_with_client(&mut db, &cfg, &TranslateOptions::default(), client, cancel)
            .await
            .expect_err("must return Cancelled");
    assert_eq!(err.exit_code(), EXIT_CANCELLED);

    // Block 0（unit 1）已提交；Block 1（unit 2）保持 pending；运行状态为 cancelled
    let scopes = db.load_stored_scopes(project.project_id).unwrap();
    assert_eq!(scopes[0].groups[0].units[0].status, UnitStatus::Translated);
    assert_eq!(
        scopes[0].groups[0].units[0].translated_text.as_deref(),
        Some("第一句")
    );
    assert_eq!(scopes[0].groups[1].units[0].status, UnitStatus::Pending);

    let runs = db.recent_runs(project.project_id, 5).unwrap();
    assert_eq!(runs[0].status, RunStatus::Cancelled);
    assert_eq!(runs[0].stats_json["units_translated"], 1);
    drop(db);

    // 同时测试向 execute_cli 的 `translate` 路径传入已取消令牌
    let cfg_path = tmp.path().join("att.toml");
    std::fs::write(
        &cfg_path,
        format!(
            r#"
[llm.profiles.primary]
protocol = "chat_completions"
url = "{}"
api_key = "mock-key"
model = "mock-gpt"
"#,
            server.base_url
        ),
    )
    .unwrap();
    let cli: Cli = parse_from_args([
        "att",
        "--db",
        db_path.to_str().unwrap(),
        "--config",
        cfg_path.to_str().unwrap(),
        "translate",
    ])
    .unwrap();
    let pre_cancel = CancellationToken::new();
    pre_cancel.cancel();
    let cli_err = execute_cli(&cli, pre_cancel).await.expect_err("cancelled");
    assert_eq!(cli_err.exit_code(), EXIT_CANCELLED);
}

fn extract_target_ids_from_chat_req(req: &mock_llm::RecordedRequest) -> Vec<i64> {
    let user_msg = req.body_json["messages"][1]["content"].as_str().unwrap();
    let json_part = user_msg.split("\n\n## Diagnostic Feedback").next().unwrap();
    let payload: Value = serde_json::from_str(json_part).unwrap();
    let mut ids = Vec::new();
    for g in payload["target_groups"].as_array().unwrap() {
        for u in g["units"].as_array().unwrap() {
            if let Some(uid) = u.get("unit_id").and_then(Value::as_i64) {
                ids.push(uid);
            }
        }
    }
    ids
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tier2_binary_split_single_unit_groups_no_redundant_retry() {
    let server = MockLlmServer::start_with_handler(Arc::new(|_| {
        MockAction::chat_ok(r#"{"think":"bad","items":[]}"#)
    }))
    .await;

    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("att.db");
    let mut db = Database::open_or_create(&db_path).unwrap();
    let project = db
        .init_project(&InitProjectParams {
            name: "tier2_no_dup_test".to_string(),
            adapter: AdapterKind::RpgMaker,
            engine_flavor: Some(EngineFlavor::Mz),
            source_lang: "ja".to_string(),
            target_lang: "zh-Hans".to_string(),
            source_root: "D:/dummy".to_string(),
        })
        .unwrap();

    let ir = vec![IrScope {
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
                units: vec![make_ir_unit(
                    "body",
                    0,
                    UnitRole::Body,
                    "一番目",
                    "rpgm:data/Map001.json",
                    GroupKind::Dialogue,
                    UnitStatus::Pending,
                )],
            },
            IrGroup {
                group_key: "g1".to_string(),
                group_ordinal: 1,
                kind: GroupKind::Dialogue,
                context_note: String::new(),
                metadata_json: json!({}),
                units: vec![make_ir_unit(
                    "body",
                    0,
                    UnitRole::Body,
                    "二番目",
                    "rpgm:data/Map001.json",
                    GroupKind::Dialogue,
                    UnitStatus::Pending,
                )],
            },
        ],
    }];
    db.reextract_ir(project.project_id, &ir, false).unwrap();
    drop(db);

    let cfg_path = tmp.path().join("att.toml");
    std::fs::write(
        &cfg_path,
        format!(
            r#"
[translation]
tier1_max_retries = 0
target_task_user_message_characters = 16000

[llm.profiles.primary]
protocol = "chat_completions"
url = "{}"
api_key = "test-key"
model = "mock-gpt"
structured_outputs = "strict"
"#,
            server.base_url
        ),
    )
    .unwrap();

    let out = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--config",
            cfg_path.to_str().unwrap(),
            "--json",
            "translate",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(EXIT_SUCCESS));
    let env: Value = serde_json::from_str(String::from_utf8(out.stdout).unwrap().trim()).unwrap();
    assert_eq!(env["ok"], true);
    assert_eq!(env["data"]["status"], "partial");
    assert_eq!(env["data"]["units_translated"], 0);
    assert_eq!(env["data"]["units_rejected"], 2);

    let reqs = server.recorded_requests();
    assert_eq!(
        reqs.len(),
        3,
        "expected exact 3 requests ([1,2] -> [1] -> [2]), got {}",
        reqs.len()
    );
    assert_eq!(extract_target_ids_from_chat_req(&reqs[0]), vec![1, 2]);
    assert_eq!(extract_target_ids_from_chat_req(&reqs[1]), vec![1]);
    assert_eq!(extract_target_ids_from_chat_req(&reqs[2]), vec![2]);

    let db = Database::open_existing(&db_path).unwrap();
    let scopes = db.load_stored_scopes(project.project_id).unwrap();
    for g in &scopes[0].groups {
        let u = &g.units[0];
        assert_eq!(u.status, UnitStatus::Rejected);
        assert_eq!(u.retry_count, 1);
        let err = u.error_json.as_ref().unwrap();
        assert_eq!(err["tier"], 3);
        assert_eq!(err["error_code"], "unit_id_mismatch");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tier2_binary_split_combines_prev_context_and_left_for_right_window() {
    let server = MockLlmServer::start_with_handler(Arc::new(|req| {
        let ids = extract_target_ids_from_chat_req(req);
        match ids.as_slice() {
            [1] => {
                MockAction::chat_ok(r#"{"think":"b0","items":[{"unit_id":1,"translation":"零"}]}"#)
            }
            [2, 3] => MockAction::chat_ok(
                r#"{"think":"omit3","items":[{"unit_id":2,"translation":"一"}]}"#,
            ),
            [2] => MockAction::chat_ok(
                r#"{"think":"left","items":[{"unit_id":2,"translation":"一"}]}"#,
            ),
            [3] => MockAction::chat_ok(
                r#"{"think":"right","items":[{"unit_id":3,"translation":"二"}]}"#,
            ),
            other => panic!("unexpected target_ids: {other:?}"),
        }
    }))
    .await;

    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("att.db");
    let mut db = Database::open_or_create(&db_path).unwrap();
    let project = db
        .init_project(&InitProjectParams {
            name: "tier2_prev_ctx_test".to_string(),
            adapter: AdapterKind::RpgMaker,
            engine_flavor: Some(EngineFlavor::Mz),
            source_lang: "ja".to_string(),
            target_lang: "zh-Hans".to_string(),
            source_root: "D:/dummy".to_string(),
        })
        .unwrap();

    let ir = vec![IrScope {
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
                units: vec![make_ir_unit(
                    "body",
                    0,
                    UnitRole::Body,
                    "ゼロ",
                    "rpgm:data/Map001.json",
                    GroupKind::Dialogue,
                    UnitStatus::Pending,
                )],
            },
            IrGroup {
                group_key: "g1".to_string(),
                group_ordinal: 1,
                kind: GroupKind::Dialogue,
                context_note: String::new(),
                metadata_json: json!({}),
                units: vec![make_ir_unit(
                    "body",
                    0,
                    UnitRole::Body,
                    "イチ",
                    "rpgm:data/Map001.json",
                    GroupKind::Dialogue,
                    UnitStatus::Pending,
                )],
            },
            IrGroup {
                group_key: "g2".to_string(),
                group_ordinal: 2,
                kind: GroupKind::Dialogue,
                context_note: String::new(),
                metadata_json: json!({}),
                units: vec![make_ir_unit(
                    "body",
                    0,
                    UnitRole::Body,
                    "ニ",
                    "rpgm:data/Map001.json",
                    GroupKind::Dialogue,
                    UnitStatus::Pending,
                )],
            },
        ],
    }];
    db.reextract_ir(project.project_id, &ir, false).unwrap();

    // 预算为 3 时，[g0]（2 字符）进入 Block 0，[g1, g2]（2 + 1 = 3 字符）进入 Block 1
    let prof = make_profile(&server.base_url, 1);
    let mut cfg = AppConfig::default();
    cfg.translation.tier1_max_retries = 0;
    cfg.translation.target_task_user_message_characters = 3;
    cfg.translation.sliding_window_groups = 2;
    cfg.llm.profiles.insert("primary".to_string(), prof.clone());

    let client = LlmClient::new("primary", &prof).unwrap();
    let rep = run_translate_with_client(
        &mut db,
        &cfg,
        &TranslateOptions::default(),
        client,
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(rep.units_translated, 3);

    let reqs = server.recorded_requests();
    assert_eq!(reqs.len(), 4);
    let right_payload: Value = serde_json::from_str(
        reqs[3].body_json["messages"][1]["content"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    let right_prev = right_payload["previous_context"].as_array().unwrap();
    assert_eq!(right_prev.len(), 2);
    assert_eq!(right_prev[0]["group_key"], "g0");
    assert_eq!(right_prev[0]["units"][0]["translated_text"], "零");
    assert_eq!(right_prev[1]["group_key"], "g1");
    assert_eq!(right_prev[1]["units"][0]["translated_text"], "一");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_sliding_window_serializes_per_scope_while_running_cross_scope_concurrently() {
    let server = MockLlmServer::start_with_handler(Arc::new(|req| {
        let user_raw = req.body_json["messages"][1]["content"].as_str().unwrap();
        let payload: Value = serde_json::from_str(user_raw).unwrap();
        let mut items = Vec::new();
        for tg in payload["target_groups"].as_array().unwrap() {
            for u in tg["units"].as_array().unwrap() {
                if let Some(uid) = u.get("unit_id").and_then(Value::as_i64) {
                    let src = u["source_text"].as_str().unwrap();
                    items.push(json!({"unit_id": uid, "translation": format!("译:{src}")}));
                }
            }
        }
        MockAction::chat_ok(&json!({"think": "ok", "items": items}).to_string())
    }))
    .await;

    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("att.db");
    let mut db = Database::open_or_create(&db_path).unwrap();
    let project = db
        .init_project(&InitProjectParams {
            name: "concurrent_sw_test".to_string(),
            adapter: AdapterKind::RpgMaker,
            engine_flavor: Some(EngineFlavor::Mz),
            source_lang: "ja".to_string(),
            target_lang: "zh-Hans".to_string(),
            source_root: "D:/dummy".to_string(),
        })
        .unwrap();

    let ir = vec![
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
                    units: vec![make_ir_unit(
                        "body",
                        0,
                        UnitRole::Body,
                        "スコープ一の一番目",
                        "rpgm:data/Map001.json",
                        GroupKind::Dialogue,
                        UnitStatus::Pending,
                    )],
                },
                IrGroup {
                    group_key: "g1".to_string(),
                    group_ordinal: 1,
                    kind: GroupKind::Dialogue,
                    context_note: String::new(),
                    metadata_json: json!({}),
                    units: vec![make_ir_unit(
                        "body",
                        0,
                        UnitRole::Body,
                        "スコープ一の二番目",
                        "rpgm:data/Map001.json",
                        GroupKind::Dialogue,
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
                kind: GroupKind::Dialogue,
                context_note: String::new(),
                metadata_json: json!({}),
                units: vec![make_ir_unit(
                    "body",
                    0,
                    UnitRole::Body,
                    "スコープ二の一番目",
                    "rpgm:data/Map002.json",
                    GroupKind::Dialogue,
                    UnitStatus::Pending,
                )],
            }],
        },
    ];
    db.reextract_ir(project.project_id, &ir, false).unwrap();

    let prof = make_profile(&server.base_url, 4);
    let mut cfg = AppConfig::default();
    cfg.translation.target_task_user_message_characters = 8;
    cfg.translation.sliding_window_groups = 1;
    cfg.llm.profiles.insert("primary".to_string(), prof.clone());

    let client = LlmClient::new("primary", &prof).unwrap();
    let rep = run_translate_with_client(
        &mut db,
        &cfg,
        &TranslateOptions::default(),
        client,
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(rep.blocks_completed, 3);
    assert_eq!(rep.units_translated, 3);

    let reqs = server.recorded_requests();
    assert_eq!(reqs.len(), 3);
    let mut by_group: BTreeMap<String, Value> = BTreeMap::new();
    for req in reqs {
        let payload: Value =
            serde_json::from_str(req.body_json["messages"][1]["content"].as_str().unwrap())
                .unwrap();
        let gkey = payload["target_groups"][0]["group_key"]
            .as_str()
            .unwrap()
            .to_string();
        by_group.insert(gkey, payload);
    }

    assert!(
        by_group["g0"]["previous_context"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let g1_prev = by_group["g1"]["previous_context"].as_array().unwrap();
    assert_eq!(g1_prev.len(), 1);
    assert_eq!(g1_prev[0]["group_key"], "g0");
    assert_eq!(
        g1_prev[0]["units"][0]["translated_text"],
        "译:スコープ一の一番目"
    );
    assert!(
        by_group["g2"]["previous_context"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn single_group_multi_unit_tier2_isolation_propagates_sibling_context() {
    let seen_second_unit_sibling_context = Arc::new(AtomicUsize::new(0));
    let seen_cl = Arc::clone(&seen_second_unit_sibling_context);

    let server = MockLlmServer::start_with_handler(Arc::new(move |req| {
        let user_msg = req.body_json["messages"][1]["content"].as_str().unwrap();
        let json_part = user_msg
            .split("\n\n## Diagnostic Feedback")
            .next()
            .unwrap();
        let payload: Value = serde_json::from_str(json_part).unwrap();
        let units = payload["target_groups"][0]["units"].as_array().unwrap();
        assert_eq!(units.len(), 2);

        let target_ids: Vec<i64> = units
            .iter()
            .filter_map(|u| u.get("unit_id").and_then(Value::as_i64))
            .collect();

        match target_ids.as_slice() {
            // 初始批次与 Tier 1 诊断重试：均因重复 unit_id 失败
            [1, 2] => MockAction::chat_ok(
                r#"{"think":"dup","items":[{"unit_id":1,"translation":"爱丽丝"},{"unit_id":1,"translation":"重复"}]}"#,
            ),
            // Tier 2 单单元隔离 unit 1（`speaker`）：unit 2 为无译文的非目标上下文
            [1] => {
                assert!(units[1].get("unit_id").is_none());
                assert!(units[1].get("translated_text").is_none());
                MockAction::chat_ok(
                    r#"{"think":"u1","items":[{"unit_id":1,"translation":"爱丽丝"}]}"#,
                )
            }
            // Tier 2 单单元隔离 unit 2（`body`）：unit 1 必须携带刚恢复成功的译文
            [2] => {
                assert!(units[0].get("unit_id").is_none());
                assert_eq!(units[0]["role"], "speaker");
                assert_eq!(units[0]["translated_text"], "爱丽丝");
                seen_cl.fetch_add(1, Ordering::SeqCst);
                MockAction::chat_ok(
                    r#"{"think":"u2","items":[{"unit_id":2,"translation":"早上好"}]}"#,
                )
            }
            other => panic!("unexpected target_ids: {other:?}"),
        }
    }))
    .await;

    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("att.db");
    let mut db = Database::open_or_create(&db_path).unwrap();
    let project = db
        .init_project(&InitProjectParams {
            name: "single_group_tier2".to_string(),
            adapter: AdapterKind::RpgMaker,
            engine_flavor: Some(EngineFlavor::Mz),
            source_lang: "ja".to_string(),
            target_lang: "zh-Hans".to_string(),
            source_root: "D:/dummy".to_string(),
        })
        .unwrap();

    let ir = vec![IrScope {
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
                make_ir_unit(
                    "speaker",
                    0,
                    UnitRole::Speaker,
                    "アリス",
                    "rpgm:data/Map001.json",
                    GroupKind::Dialogue,
                    UnitStatus::Pending,
                ),
                make_ir_unit(
                    "body",
                    1,
                    UnitRole::Body,
                    "おはよう",
                    "rpgm:data/Map001.json",
                    GroupKind::Dialogue,
                    UnitStatus::Pending,
                ),
            ],
        }],
    }];
    db.reextract_ir(project.project_id, &ir, false).unwrap();

    let mut cfg = AppConfig::default();
    cfg.translation.tier1_max_retries = 1;
    let prof = make_profile(&server.base_url, 1);
    cfg.llm.profiles.insert("primary".to_string(), prof.clone());

    let client = LlmClient::new("primary", &prof).unwrap();
    let rep = run_translate_with_client(
        &mut db,
        &cfg,
        &TranslateOptions::default(),
        client,
        CancellationToken::new(),
    )
    .await
    .unwrap();

    assert_eq!(rep.units_translated, 2);
    assert_eq!(rep.units_rejected, 0);
    assert_eq!(seen_second_unit_sibling_context.load(Ordering::SeqCst), 1);
    assert_eq!(server.recorded_requests().len(), 4);

    let scopes = db.load_stored_scopes(project.project_id).unwrap();
    assert_eq!(
        scopes[0].groups[0].units[0].translated_text.as_deref(),
        Some("爱丽丝")
    );
    assert_eq!(
        scopes[0].groups[0].units[1].translated_text.as_deref(),
        Some("早上好")
    );
}

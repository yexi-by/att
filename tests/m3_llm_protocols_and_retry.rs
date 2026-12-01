#[path = "m3_mock_common/mod.rs"]
mod mock_llm;

use std::collections::BTreeMap;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use att::config::{AppConfig, LlmConfig, LlmProfileConfig, LlmProtocol, StructuredOutputsMode};
use att::db::Database;
use att::db::repo::InitProjectParams;
use att::ir::{
    AdapterKind, EngineFlavor, GroupKind, IrGroup, IrScope, IrUnit, UnitRole, UnitStatus,
    compute_source_hash,
};
use att::kernel::{TranslateOptions, run_translate_with_client};
use att::llm::client::LlmClient;
use att::llm::prompt::{CharacterCardsFile, StaticPromptPrefix, TermsFile};
use mock_llm::{MockAction, MockLlmServer};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

fn att_bin() -> &'static str {
    env!("CARGO_BIN_EXE_att")
}

fn make_profile(url: &str, protocol: LlmProtocol, mode: StructuredOutputsMode) -> LlmProfileConfig {
    let mut extra_headers = BTreeMap::new();
    extra_headers.insert("X-Test-Header".to_string(), "att-v2".to_string());
    let mut parameters = BTreeMap::new();
    parameters.insert("temperature".to_string(), json!(0.2));

    LlmProfileConfig {
        protocol,
        url: url.to_string(),
        api_key_env: None,
        api_key: Some("mock-secret-key".into()),
        model: Some("mock-gpt".to_string()),
        structured_outputs: mode,
        reasoning_effort: None,
        max_concurrent_requests: 4,
        rpm_limit: 5000,
        max_transport_retries: 3,
        request_timeout_ms: 5000,
        proxy: None,
        extra_headers,
        parameters,
    }
}

fn seed_two_units_db(dir: &TempDir) -> (std::path::PathBuf, Vec<i64>) {
    let db_path = dir.path().join("att.db");
    let mut db = Database::open_or_create(&db_path).unwrap();
    let project = db
        .init_project(&InitProjectParams {
            name: "proto_test".to_string(),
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
            group_key: "g1".to_string(),
            group_ordinal: 0,
            kind: GroupKind::Dialogue,
            context_note: String::new(),
            metadata_json: json!({}),
            units: vec![
                IrUnit {
                    unit_key: "u1".to_string(),
                    unit_ordinal: 0,
                    role: UnitRole::Body,
                    source_text: "おはよう".to_string(),
                    source_hash: compute_source_hash("u1", UnitRole::Body, "おはよう"),
                    locator_json: json!({"kind": "rpgm_event_lines"}),
                    protected_spans: Vec::new(),
                    initial_status: UnitStatus::Pending,
                },
                IrUnit {
                    unit_key: "u2".to_string(),
                    unit_ordinal: 1,
                    role: UnitRole::Body,
                    source_text: "さようなら".to_string(),
                    source_hash: compute_source_hash("u2", UnitRole::Body, "さようなら"),
                    locator_json: json!({"kind": "rpgm_event_lines"}),
                    protected_spans: Vec::new(),
                    initial_status: UnitStatus::Pending,
                },
            ],
        }],
    }];
    db.reextract_ir(project.project_id, &ir, false).unwrap();
    let scopes = db.load_stored_scopes(project.project_id).unwrap();
    let ids = scopes[0].groups[0]
        .units
        .iter()
        .map(|u| u.unit_id)
        .collect();
    (db_path, ids)
}

#[tokio::test]
async fn chat_completions_and_responses_strict_contracts() {
    // 1. Chat Completions strict 模式
    let chat_server = MockLlmServer::start_scripted(vec![MockAction::chat_ok(
        r#"{"think":"ok","items":[{"unit_id":1,"translation":"早上好"},{"unit_id":2,"translation":"再见"}]}"#,
    )])
    .await;

    let tmp1 = TempDir::new().unwrap();
    let (db1, _) = seed_two_units_db(&tmp1);
    let mut cfg1 = AppConfig::default();
    let prof1 = make_profile(
        &chat_server.base_url,
        LlmProtocol::ChatCompletions,
        StructuredOutputsMode::Strict,
    );
    cfg1.llm
        .profiles
        .insert("primary".to_string(), prof1.clone());

    let mut db = Database::open_existing(&db1).unwrap();
    let client1 = LlmClient::new("primary", &prof1)
        .unwrap()
        .with_base_retry_delay_ms(5);
    let rep1 = run_translate_with_client(
        &mut db,
        &cfg1,
        &TranslateOptions::default(),
        client1,
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(rep1.units_translated, 2);

    let chat_reqs = chat_server.recorded_requests();
    assert_eq!(chat_reqs.len(), 1);
    assert_eq!(chat_reqs[0].path, "/v1/chat/completions");
    assert!(
        chat_reqs[0]
            .headers
            .iter()
            .any(|(k, v)| k.eq_ignore_ascii_case("x-test-header") && v == "att-v2")
    );
    assert!(
        chat_reqs[0]
            .headers
            .iter()
            .any(|(k, v)| k.eq_ignore_ascii_case("authorization") && v == "Bearer mock-secret-key")
    );
    let body = &chat_reqs[0].body_json;
    assert_eq!(body["model"], "mock-gpt");
    assert_eq!(body["temperature"], 0.2);
    assert!(body["prompt_cache_key"].as_str().unwrap().len() == 64);
    assert_eq!(body["messages"][0]["role"], "system");
    assert_eq!(body["messages"][1]["role"], "user");
    assert_eq!(body["response_format"]["type"], "json_schema");
    assert_eq!(
        body["response_format"]["json_schema"]["name"],
        "att_translation_batch"
    );
    assert_eq!(body["response_format"]["json_schema"]["strict"], true);
    assert_eq!(
        body["response_format"]["json_schema"]["schema"]["additionalProperties"],
        false
    );

    // 2. Responses API strict 模式
    let resp_server = MockLlmServer::start_scripted(vec![MockAction::responses_ok(
        r#"{"think":"ok","items":[{"unit_id":1,"translation":"早上好"},{"unit_id":2,"translation":"再见"}]}"#,
    )])
    .await;

    let tmp2 = TempDir::new().unwrap();
    let (db2, _) = seed_two_units_db(&tmp2);
    let mut cfg2 = AppConfig::default();
    let prof2 = make_profile(
        &resp_server.base_url,
        LlmProtocol::Responses,
        StructuredOutputsMode::Strict,
    );
    cfg2.llm
        .profiles
        .insert("primary".to_string(), prof2.clone());

    let mut db = Database::open_existing(&db2).unwrap();
    let client2 = LlmClient::new("primary", &prof2)
        .unwrap()
        .with_base_retry_delay_ms(5);
    let rep2 = run_translate_with_client(
        &mut db,
        &cfg2,
        &TranslateOptions::default(),
        client2,
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(rep2.units_translated, 2);

    let resp_reqs = resp_server.recorded_requests();
    assert_eq!(resp_reqs.len(), 1);
    assert_eq!(resp_reqs[0].path, "/v1/responses");
    let rbody = &resp_reqs[0].body_json;
    assert_eq!(rbody["input"][0]["role"], "developer");
    assert_eq!(rbody["input"][1]["role"], "user");
    assert_eq!(rbody["text"]["format"]["type"], "json_schema");
    assert_eq!(rbody["text"]["format"]["name"], "att_translation_batch");
    assert_eq!(rbody["text"]["format"]["strict"], true);
}

#[tokio::test]
async fn repair_fallback_repairs_fenced_malformed_json_and_downgrades_400_json_object() {
    let counter = Arc::new(AtomicUsize::new(0));
    let counter_cl = Arc::clone(&counter);

    let server = MockLlmServer::start_with_handler(Arc::new(move |req| {
        let idx = counter_cl.fetch_add(1, Ordering::SeqCst);
        if idx == 0 {
            // 首次请求使用 json_object，服务端返回 400 拒绝
            assert_eq!(req.body_json["response_format"]["type"], "json_object");
            MockAction::Json {
                status: 400,
                headers: Vec::new(),
                body: json!({"error": {"message": "response_format type json_object is unsupported"}}),
                delay: Duration::ZERO,
            }
        } else {
            // 降级后的请求省略 response_format，并在 system prompt 中追加 Output JSON Schema
            assert!(req.body_json.get("response_format").is_none());
            let sys = req.body_json["messages"][0]["content"].as_str().unwrap();
            assert!(sys.contains("## Output JSON Schema"));
            // 返回带 Markdown 代码块围栏、尾逗号与单引号的畸形 JSON
            MockAction::chat_ok(
                "```json\n{'think': 'repaired', 'items': [{'unit_id': 1, 'translation': '早安'}, {'unit_id': 2, 'translation': '晚安'},],}\n```",
            )
        }
    }))
    .await;

    let tmp = TempDir::new().unwrap();
    let (db_path, _) = seed_two_units_db(&tmp);
    let mut cfg = AppConfig::default();
    let prof = make_profile(
        &server.base_url,
        LlmProtocol::ChatCompletions,
        StructuredOutputsMode::RepairFallback,
    );
    cfg.llm.profiles.insert("primary".to_string(), prof.clone());

    let mut db = Database::open_existing(&db_path).unwrap();
    let client = LlmClient::new("primary", &prof)
        .unwrap()
        .with_base_retry_delay_ms(5);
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
    assert_eq!(server.recorded_requests().len(), 2);
}

#[tokio::test]
async fn http_retry_429_5xx_eof_shared_retry_after_and_exhaustion() {
    // 第一部分：429（整数 Retry-After: 0）-> 503 -> DropConnection -> 200 OK
    let server = MockLlmServer::start_scripted(vec![
        MockAction::Json {
            status: 429,
            headers: vec![("Retry-After".to_string(), "0".to_string())],
            body: json!({"error": "rate limit"}),
            delay: Duration::ZERO,
        },
        MockAction::Json {
            status: 503,
            headers: Vec::new(),
            body: json!({"error": "unavailable"}),
            delay: Duration::ZERO,
        },
        MockAction::DropConnection,
        MockAction::chat_ok(
            r#"{"think":"ok","items":[{"unit_id":1,"translation":"早上好"},{"unit_id":2,"translation":"再见"}]}"#,
        ),
    ])
    .await;

    let tmp = TempDir::new().unwrap();
    let (db_path, _) = seed_two_units_db(&tmp);
    let mut cfg = AppConfig::default();
    let prof = make_profile(
        &server.base_url,
        LlmProtocol::ChatCompletions,
        StructuredOutputsMode::Strict,
    );
    cfg.llm.profiles.insert("primary".to_string(), prof.clone());

    let mut db = Database::open_existing(&db_path).unwrap();
    let client = LlmClient::new("primary", &prof)
        .unwrap()
        .with_base_retry_delay_ms(5);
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
    let reqs = server.recorded_requests();
    assert_eq!(reqs.len(), 4);
    // 传输层重试期间 TaskBlock 负载必须保持一致
    assert_eq!(reqs[0].body_json, reqs[3].body_json);

    // 第二部分：共享的 Retry-After 门控应阻塞第二个并发调用方
    let gate_counter = Arc::new(AtomicUsize::new(0));
    let gate_counter_cl = Arc::clone(&gate_counter);
    let shared_server = MockLlmServer::start_with_handler(Arc::new(move |_| {
        let idx = gate_counter_cl.fetch_add(1, Ordering::SeqCst);
        if idx == 0 {
            MockAction::Json {
                status: 429,
                headers: vec![("Retry-After".to_string(), "1".to_string())],
                body: json!({"error": "slow down"}),
                delay: Duration::ZERO,
            }
        } else {
            MockAction::chat_ok(r#"{"think":"ok","items":[]}"#)
        }
    }))
    .await;
    let shared_prof = make_profile(
        &shared_server.base_url,
        LlmProtocol::ChatCompletions,
        StructuredOutputsMode::Strict,
    );
    let shared_client = Arc::new(
        LlmClient::new("primary", &shared_prof)
            .unwrap()
            .with_base_retry_delay_ms(5),
    );
    let prefix = StaticPromptPrefix::build(
        1,
        "ja",
        "zh-Hans",
        &CharacterCardsFile::default(),
        &TermsFile::default(),
    )
    .unwrap();
    let dummy_block = att::kernel::batch::TaskBlock {
        block_index: 0,
        scope_id: 1,
        scope_key: "s".to_string(),
        scope_title: "s".to_string(),
        scope_ordinal: 0,
        previous_context: Vec::new(),
        target_groups: Vec::new(),
    };
    let c1 = Arc::clone(&shared_client);
    let p1 = prefix.clone();
    let b1 = dummy_block.clone();
    let h1 = tokio::spawn(async move {
        c1.translate_block(&p1, &b1, None, &CancellationToken::new())
            .await
    });
    tokio::time::sleep(Duration::from_millis(60)).await;
    let second_start = std::time::Instant::now();
    let res2 = shared_client
        .translate_block(&prefix, &dummy_block, None, &CancellationToken::new())
        .await
        .unwrap();
    assert!(res2.is_ok());
    assert!(
        second_start.elapsed() >= Duration::from_millis(600),
        "second concurrent request did not obey shared Retry-After cooldown: {:?}",
        second_start.elapsed()
    );
    let _ = h1.await.unwrap().unwrap();

    // 第三部分：重试耗尽 -> 致命错误退出码 1 且运行状态为 failed；401 -> 不重试直接报错
    let fail_server = MockLlmServer::start_scripted(vec![
        MockAction::Json {
            status: 500,
            headers: Vec::new(),
            body: json!({"error": "down"}),
            delay: Duration::ZERO,
        },
        MockAction::Json {
            status: 500,
            headers: Vec::new(),
            body: json!({"error": "down"}),
            delay: Duration::ZERO,
        },
    ])
    .await;
    let tmp3 = TempDir::new().unwrap();
    let (db3, _) = seed_two_units_db(&tmp3);
    let mut prof3 = make_profile(
        &fail_server.base_url,
        LlmProtocol::ChatCompletions,
        StructuredOutputsMode::Strict,
    );
    prof3.max_transport_retries = 1;
    let cfg3 = AppConfig {
        llm: LlmConfig {
            profiles: BTreeMap::from([("primary".to_string(), prof3.clone())]),
        },
        ..AppConfig::default()
    };
    let mut db = Database::open_existing(&db3).unwrap();
    let client3 = LlmClient::new("primary", &prof3)
        .unwrap()
        .with_base_retry_delay_ms(5);
    let err3 = run_translate_with_client(
        &mut db,
        &cfg3,
        &TranslateOptions::default(),
        client3,
        CancellationToken::new(),
    )
    .await
    .expect_err("must fail on retry exhaustion");
    assert_eq!(err3.exit_code(), 1);
    assert_eq!(err3.error_code(), "llm_transport_exhausted");
    let runs = db.recent_runs(1, 5).unwrap();
    assert_eq!(runs[0].status, att::ir::RunStatus::Failed);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn status_check_llm_probe_pass_and_fail_via_cli() {
    let server = MockLlmServer::start_scripted(vec![
        MockAction::chat_ok(r#"{"think":"ok","items":[]}"#),
        MockAction::Json {
            status: 401,
            headers: Vec::new(),
            body: json!({"error": "invalid api key"}),
            delay: Duration::ZERO,
        },
    ])
    .await;

    let tmp = TempDir::new().unwrap();
    let (db_path, _) = seed_two_units_db(&tmp);
    let cfg_path = tmp.path().join("att.toml");
    std::fs::write(
        &cfg_path,
        format!(
            r#"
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

    let ok_out = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--config",
            cfg_path.to_str().unwrap(),
            "--json",
            "status",
            "--check-llm",
        ])
        .output()
        .unwrap();
    assert_eq!(ok_out.status.code(), Some(0));
    let env: Value =
        serde_json::from_str(String::from_utf8(ok_out.stdout).unwrap().trim()).unwrap();
    assert_eq!(env["ok"], true);
    assert_eq!(env["data"]["llm_check"]["ok"], true);
    assert_eq!(env["data"]["llm_check"]["protocol"], "chat_completions");

    // 第二次探测收到 401 -> 不重试直接以退出码 1 结束
    let fail_out = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--config",
            cfg_path.to_str().unwrap(),
            "--json",
            "status",
            "--check-llm",
        ])
        .output()
        .unwrap();
    assert_eq!(fail_out.status.code(), Some(1));
    assert_eq!(server.recorded_requests().len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_repair_fallback_400_json_object_downgrades_cleanly() {
    let json_object_400_count = Arc::new(AtomicUsize::new(0));
    let json_object_400_cl = Arc::clone(&json_object_400_count);
    let prompt_only_ok_count = Arc::new(AtomicUsize::new(0));
    let prompt_only_ok_cl = Arc::clone(&prompt_only_ok_count);

    let server = MockLlmServer::start_with_handler(Arc::new(move |req| {
        let rf_type = req
            .body_json
            .get("response_format")
            .and_then(|rf| rf.get("type"))
            .and_then(Value::as_str);

        if rf_type == Some("json_object") {
            json_object_400_cl.fetch_add(1, Ordering::SeqCst);
            return MockAction::Json {
                status: 400,
                headers: Vec::new(),
                body: json!({
                    "error": {
                        "message": "response_format json_object unsupported"
                    }
                }),
                delay: Duration::from_millis(80),
            };
        }

        assert!(
            req.body_json.get("response_format").is_none(),
            "downgraded request must omit response_format"
        );
        let sys = req.body_json["messages"][0]["content"].as_str().unwrap();
        assert!(
            sys.contains("## Output JSON Schema"),
            "downgraded PromptOnly request must include schema hint"
        );

        let user_raw = req.body_json["messages"][1]["content"].as_str().unwrap();
        let payload: Value = serde_json::from_str(user_raw).unwrap();
        let mut items = Vec::new();
        for tg in payload["target_groups"].as_array().unwrap() {
            for u in tg["units"].as_array().unwrap() {
                if let Some(uid) = u.get("unit_id").and_then(Value::as_i64) {
                    items.push(json!({
                        "unit_id": uid,
                        "translation": format!("译文{uid}")
                    }));
                }
            }
        }
        prompt_only_ok_cl.fetch_add(1, Ordering::SeqCst);
        MockAction::chat_ok(&json!({"think": "ok", "items": items}).to_string())
    }))
    .await;

    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("att.db");
    let mut db = Database::open_or_create(&db_path).unwrap();
    let project = db
        .init_project(&InitProjectParams {
            name: "concurrent_fallback_test".to_string(),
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
                units: vec![IrUnit {
                    unit_key: "u1".to_string(),
                    unit_ordinal: 0,
                    role: UnitRole::Body,
                    source_text: "おはよう".to_string(),
                    source_hash: compute_source_hash("u1", UnitRole::Body, "おはよう"),
                    locator_json: json!({"kind": "rpgm_event_lines"}),
                    protected_spans: Vec::new(),
                    initial_status: UnitStatus::Pending,
                }],
            },
            IrGroup {
                group_key: "g1".to_string(),
                group_ordinal: 1,
                kind: GroupKind::Dialogue,
                context_note: String::new(),
                metadata_json: json!({}),
                units: vec![IrUnit {
                    unit_key: "u2".to_string(),
                    unit_ordinal: 0,
                    role: UnitRole::Body,
                    source_text: "こんにちは".to_string(),
                    source_hash: compute_source_hash("u2", UnitRole::Body, "こんにちは"),
                    locator_json: json!({"kind": "rpgm_event_lines"}),
                    protected_spans: Vec::new(),
                    initial_status: UnitStatus::Pending,
                }],
            },
            IrGroup {
                group_key: "g2".to_string(),
                group_ordinal: 2,
                kind: GroupKind::Dialogue,
                context_note: String::new(),
                metadata_json: json!({}),
                units: vec![IrUnit {
                    unit_key: "u3".to_string(),
                    unit_ordinal: 0,
                    role: UnitRole::Body,
                    source_text: "さようなら".to_string(),
                    source_hash: compute_source_hash("u3", UnitRole::Body, "さようなら"),
                    locator_json: json!({"kind": "rpgm_event_lines"}),
                    protected_spans: Vec::new(),
                    initial_status: UnitStatus::Pending,
                }],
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
target_task_user_message_characters = 2
sliding_window_groups = 0

[llm.profiles.primary]
protocol = "chat_completions"
url = "{}"
api_key = "test-key"
model = "mock-gpt"
structured_outputs = "repair_fallback"
max_concurrent_requests = 3
rpm_limit = 5000
max_transport_retries = 2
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
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout={}, stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let env: Value = serde_json::from_str(String::from_utf8(out.stdout).unwrap().trim()).unwrap();
    assert_eq!(env["ok"], true);
    assert_eq!(env["data"]["units_translated"], 3);
    assert_eq!(env["data"]["units_rejected"], 0);

    assert!(
        json_object_400_count.load(Ordering::SeqCst) >= 2,
        "expected >= 2 concurrent json_object 400s, got {}",
        json_object_400_count.load(Ordering::SeqCst)
    );
    assert_eq!(prompt_only_ok_count.load(Ordering::SeqCst), 3);

    let db = Database::open_existing(&db_path).unwrap();
    let scopes = db.load_stored_scopes(project.project_id).unwrap();
    for g in &scopes[0].groups {
        assert_eq!(g.units[0].status, UnitStatus::Translated);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn repair_fallback_heals_literal_newline_and_rejects_empty_assistant_content() {
    // 第一部分：JSON 字符串值内未转义的字面换行 `\n` 可被正确修复
    let literal_nl_payload = "{\"think\":\"ok\",\"items\":[{\"unit_id\":1,\"translation\":\"第一行\n第二行\"},{\"unit_id\":2,\"translation\":\"再见\"}]}";
    let nl_server =
        MockLlmServer::start_scripted(vec![MockAction::chat_ok(literal_nl_payload)]).await;

    let tmp1 = TempDir::new().unwrap();
    let (db1, _) = seed_two_units_db(&tmp1);
    let mut cfg1 = AppConfig::default();
    let prof1 = make_profile(
        &nl_server.base_url,
        LlmProtocol::ChatCompletions,
        StructuredOutputsMode::RepairFallback,
    );
    cfg1.llm
        .profiles
        .insert("primary".to_string(), prof1.clone());

    let mut db = Database::open_existing(&db1).unwrap();
    let client1 = LlmClient::new("primary", &prof1)
        .unwrap()
        .with_base_retry_delay_ms(5);
    let rep1 = run_translate_with_client(
        &mut db,
        &cfg1,
        &TranslateOptions::default(),
        client1,
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(rep1.units_translated, 2);
    assert_eq!(rep1.units_rejected, 0);
    let scopes1 = db.load_stored_scopes(1).unwrap();
    assert_eq!(
        scopes1[0].groups[0].units[0].translated_text.as_deref(),
        Some("第一行\n第二行")
    );
    assert_eq!(
        scopes1[0].groups[0].units[1].translated_text.as_deref(),
        Some("再见")
    );

    // 第二部分：空的 assistant `content: ""` 隔离为 Tier 3 `rejected`，且 CLI 退出码为 `0`
    let empty_server = MockLlmServer::start_with_handler(Arc::new(|req| {
        let user_msg = req.body_json["messages"][1]["content"].as_str().unwrap();
        let json_part = user_msg.split("\n\n## Diagnostic Feedback").next().unwrap();
        let payload: Value = serde_json::from_str(json_part).unwrap();
        let target_ids: Vec<i64> = payload["target_groups"][0]["units"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|u| u.get("unit_id").and_then(Value::as_i64))
            .collect();

        match target_ids.as_slice() {
            [1, 2] | [1] => MockAction::chat_ok(""),
            [2] => MockAction::chat_ok(
                r#"{"think":"u2","items":[{"unit_id":2,"translation":"再见"}]}"#,
            ),
            other => panic!("unexpected target_ids: {other:?}"),
        }
    }))
    .await;

    let tmp2 = TempDir::new().unwrap();
    let (db2, _) = seed_two_units_db(&tmp2);
    let cfg_path = tmp2.path().join("att.toml");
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
structured_outputs = "repair_fallback"
"#,
            empty_server.base_url
        ),
    )
    .unwrap();

    let out = Command::new(att_bin())
        .args([
            "--db",
            db2.to_str().unwrap(),
            "--config",
            cfg_path.to_str().unwrap(),
            "--json",
            "translate",
        ])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout={}, stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let env: Value = serde_json::from_str(String::from_utf8(out.stdout).unwrap().trim()).unwrap();
    assert_eq!(env["ok"], true);
    assert_eq!(env["data"]["status"], "partial");
    assert_eq!(env["data"]["units_translated"], 1);
    assert_eq!(env["data"]["units_rejected"], 1);

    let db2_conn = Database::open_existing(&db2).unwrap();
    let scopes2 = db2_conn.load_stored_scopes(1).unwrap();
    let u1 = &scopes2[0].groups[0].units[0];
    let u2 = &scopes2[0].groups[0].units[1];
    assert_eq!(u1.status, UnitStatus::Rejected);
    assert_eq!(
        u1.error_json
            .as_ref()
            .and_then(|e| e.get("error_code"))
            .and_then(Value::as_str),
        Some("empty_assistant_content")
    );
    assert_eq!(u2.status, UnitStatus::Translated);
    assert_eq!(u2.translated_text.as_deref(), Some("再见"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_reasoning_effort_overrides_bare_url_v1_and_status_check_llm_without_db() {
    let server = MockLlmServer::start_with_handler(Arc::new(|req| {
        if req.path == "/v1/responses" {
            let effort = req.body_json["reasoning"]["effort"]
                .as_str()
                .unwrap_or_default();
            return MockAction::responses_ok(&format!(r#"{{"think":"resp:{effort}","items":[]}}"#));
        }
        let user = req.body_json["messages"][1]["content"]
            .as_str()
            .unwrap_or_default();
        if user.contains("scope_key") {
            MockAction::chat_ok(r#"{"terms":[],"characters":[]}"#)
        } else {
            let effort = req.body_json["reasoning_effort"].as_str().unwrap_or("none");
            MockAction::chat_ok(&format!(r#"{{"think":"chat:{effort}","items":[]}}"#))
        }
    }))
    .await;

    // 刻意去掉尾部 /v1，验证纯 host:port 自动补全 /v1/chat/completions 与 /v1/responses
    let bare_host_url = server
        .base_url
        .strip_suffix("/v1")
        .expect("mock base_url ends with /v1")
        .to_string();

    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("att.toml");
    std::fs::write(
        &cfg_path,
        format!(
            r#"
[translation]
default_profile = "cpa"
model = "gemini-4-neon-xhigh"
reasoning_effort = "low"

[mine]
default_profile = "cpa"
model = "gemini-4-flash"
reasoning_effort = "medium"

[llm.profiles.cpa]
protocol = "chat_completions"
url = "{bare_host_url}"
api_key = "test-key"
structured_outputs = "strict"

[llm.profiles.opencode]
protocol = "chat_completions"
url = "{bare_host_url}"
api_key = "test-key"
model = "deepseek-v4.1-flash"
structured_outputs = "strict"

[llm.profiles.resp_prof]
protocol = "responses"
url = "{bare_host_url}"
api_key = "test-key"
model = "mock-responses"
structured_outputs = "strict"
reasoning_effort = "high"

[llm.profiles.bare_no_model]
protocol = "chat_completions"
url = "{bare_host_url}"
api_key = "test-key"
"#
        ),
    )
    .unwrap();

    let nonexistent_db = tmp.path().join("never_init.db");

    // 1. 未初始化 DB 时，`status --check-llm` 免库探测默认翻译档（共享 cpa 无 model，取 [translation].model + low）
    let probe_default = Command::new(att_bin())
        .args([
            "--db",
            nonexistent_db.to_str().unwrap(),
            "--config",
            cfg_path.to_str().unwrap(),
            "--json",
            "status",
            "--check-llm",
        ])
        .output()
        .unwrap();
    assert_eq!(
        probe_default.status.code(),
        Some(0),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&probe_default.stdout),
        String::from_utf8_lossy(&probe_default.stderr)
    );
    let env1: Value =
        serde_json::from_str(String::from_utf8(probe_default.stdout).unwrap().trim()).unwrap();
    assert_eq!(env1["ok"], true);
    assert_eq!(env1["data"]["db_initialized"], false);
    assert_eq!(env1["data"]["llm_check"]["profile"], "cpa");
    assert_eq!(env1["data"]["llm_check"]["model"], "gemini-4-neon-xhigh");
    assert_eq!(env1["data"]["llm_check"]["reasoning_effort"], "low");

    // 2. 切往备用服务商 --profile opencode：防串台，走 opencode 自带 model 且不带 cpa 的 reasoning_effort
    let probe_opencode = Command::new(att_bin())
        .args([
            "--db",
            nonexistent_db.to_str().unwrap(),
            "--config",
            cfg_path.to_str().unwrap(),
            "--json",
            "status",
            "--check-llm",
            "--profile",
            "opencode",
        ])
        .output()
        .unwrap();
    assert_eq!(probe_opencode.status.code(), Some(0));
    let env_op: Value =
        serde_json::from_str(String::from_utf8(probe_opencode.stdout).unwrap().trim()).unwrap();
    assert_eq!(env_op["data"]["llm_check"]["profile"], "opencode");
    assert_eq!(env_op["data"]["llm_check"]["model"], "deepseek-v4.1-flash");
    assert!(
        env_op["data"]["llm_check"]
            .get("reasoning_effort")
            .is_none()
    );

    // 3. 免库探测指定 --profile resp_prof 并用 CLI --reasoning-effort medium 覆盖 Profile 默认 high
    let probe_resp = Command::new(att_bin())
        .args([
            "--db",
            nonexistent_db.to_str().unwrap(),
            "--config",
            cfg_path.to_str().unwrap(),
            "--json",
            "status",
            "--check-llm",
            "--profile",
            "resp_prof",
            "--reasoning-effort",
            "medium",
        ])
        .output()
        .unwrap();
    assert_eq!(probe_resp.status.code(), Some(0));
    let env2: Value =
        serde_json::from_str(String::from_utf8(probe_resp.stdout).unwrap().trim()).unwrap();
    assert_eq!(env2["data"]["llm_check"]["profile"], "resp_prof");
    assert_eq!(env2["data"]["llm_check"]["model"], "mock-responses");
    assert_eq!(env2["data"]["llm_check"]["reasoning_effort"], "medium");

    // 4. 切往无模型的非默认档且不传 --model -> 明确报 missing_model（退出码 1）
    let probe_missing_model = Command::new(att_bin())
        .args([
            "--db",
            nonexistent_db.to_str().unwrap(),
            "--config",
            cfg_path.to_str().unwrap(),
            "--json",
            "status",
            "--check-llm",
            "--profile",
            "bare_no_model",
        ])
        .output()
        .unwrap();
    assert_eq!(probe_missing_model.status.code(), Some(1));
    let env_missing: Value = serde_json::from_str(
        String::from_utf8(probe_missing_model.stdout)
            .unwrap()
            .trim(),
    )
    .unwrap();
    assert_eq!(env_missing["error"]["code"], "missing_model");

    // 5. 同一 cpa 配置档运行 att mine 时自动生效 [mine].model = "gemini-4-flash" 与 medium，
    //    传 --model custom-miner --reasoning-effort xhigh 时由 CLI 覆盖
    let (db_path, _) = seed_two_units_db(&tmp);
    let mine_default = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--config",
            cfg_path.to_str().unwrap(),
            "--json",
            "mine",
        ])
        .output()
        .unwrap();
    assert_eq!(mine_default.status.code(), Some(0));
    let mine_env1: Value =
        serde_json::from_str(String::from_utf8(mine_default.stdout).unwrap().trim()).unwrap();
    assert_eq!(mine_env1["data"]["model"], "gemini-4-flash");

    let mine_override = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--config",
            cfg_path.to_str().unwrap(),
            "--json",
            "mine",
            "--reset",
            "--model",
            "custom-miner",
            "--reasoning-effort",
            "xhigh",
        ])
        .output()
        .unwrap();
    assert_eq!(mine_override.status.code(), Some(0));
    let mine_env2: Value =
        serde_json::from_str(String::from_utf8(mine_override.stdout).unwrap().trim()).unwrap();
    assert_eq!(mine_env2["data"]["model"], "custom-miner");

    let recorded = server.recorded_requests();
    assert_eq!(recorded.len(), 5);
    assert_eq!(recorded[0].path, "/v1/chat/completions");
    assert_eq!(recorded[0].body_json["model"], "gemini-4-neon-xhigh");
    assert_eq!(recorded[0].body_json["reasoning_effort"], "low");
    assert_eq!(recorded[1].path, "/v1/chat/completions");
    assert_eq!(recorded[1].body_json["model"], "deepseek-v4.1-flash");
    assert!(recorded[1].body_json.get("reasoning_effort").is_none());
    assert_eq!(recorded[2].path, "/v1/responses");
    assert_eq!(recorded[2].body_json["model"], "mock-responses");
    assert_eq!(recorded[2].body_json["reasoning"]["effort"], "medium");
    assert_eq!(recorded[3].path, "/v1/chat/completions");
    assert_eq!(recorded[3].body_json["model"], "gemini-4-flash");
    assert_eq!(recorded[3].body_json["reasoning_effort"], "medium");
    assert_eq!(recorded[4].path, "/v1/chat/completions");
    assert_eq!(recorded[4].body_json["model"], "custom-miner");
    assert_eq!(recorded[4].body_json["reasoning_effort"], "xhigh");
}

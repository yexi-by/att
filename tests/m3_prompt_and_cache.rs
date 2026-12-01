#[path = "m3_mock_common/mod.rs"]
mod mock_llm;

use std::process::Command;

use att::db::Database;
use att::db::repo::InitProjectParams;
use att::error::EXIT_VALIDATION_OR_CONFLICT;
use att::ir::{
    AdapterKind, EngineFlavor, GroupKind, IrGroup, IrScope, IrUnit, ResourceKind, UnitRole,
    UnitStatus, compute_source_hash,
};
use att::language::review_unit_translation;
use att::llm::prompt::{
    CharacterCardsFile, StaticPromptPrefix, TermsFile, build_allowed_terms,
    load_or_update_translation_resources,
};
use mock_llm::{MockAction, MockLlmServer};
use serde_json::Value;
use tempfile::TempDir;

fn att_bin() -> &'static str {
    env!("CARGO_BIN_EXE_att")
}

fn seed_single_pending_unit(db: &mut Database, source_text: &str) -> i64 {
    let project = db
        .init_project(&InitProjectParams {
            name: "prompt_test".to_string(),
            adapter: AdapterKind::RpgMaker,
            engine_flavor: Some(EngineFlavor::Mz),
            source_lang: "ja".to_string(),
            target_lang: "zh-Hans".to_string(),
            source_root: "D:/dummy".to_string(),
        })
        .expect("init project");

    let ir = vec![IrScope {
        scope_key: "rpgm:data/Map001.json".to_string(),
        scope_ordinal: 0,
        title: "Map001".to_string(),
        source_file: "data/Map001.json".to_string(),
        metadata_json: serde_json::json!({}),
        groups: vec![IrGroup {
            group_key: "ev1:p0:c0".to_string(),
            group_ordinal: 0,
            kind: GroupKind::Dialogue,
            context_note: String::new(),
            metadata_json: serde_json::json!({}),
            units: vec![IrUnit {
                unit_key: "body".to_string(),
                unit_ordinal: 0,
                role: UnitRole::Body,
                source_text: source_text.to_string(),
                source_hash: compute_source_hash("body", UnitRole::Body, source_text),
                locator_json: serde_json::json!({"kind": "rpgm_event_lines"}),
                protected_spans: Vec::new(),
                initial_status: UnitStatus::Pending,
            }],
        }],
    }];
    db.reextract_ir(project.project_id, &ir, false)
        .expect("reextract");
    let scopes = db.load_stored_scopes(project.project_id).expect("load");
    scopes[0].groups[0].units[0].unit_id
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cards_and_terms_validation_exit_2_and_resource_reuse() {
    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("att.db");
    let mut db = Database::open_or_create(&db_path).unwrap();
    let unit_id = seed_single_pending_unit(&mut db, "こんにちは");
    drop(db);

    let ok_json = serde_json::json!({
        "think": "ok",
        "items": [{"unit_id": unit_id, "translation": "你好"}]
    })
    .to_string();
    let server = MockLlmServer::start_scripted(vec![
        MockAction::chat_ok(&ok_json),
        MockAction::chat_ok(&ok_json),
    ])
    .await;

    let cfg_path = tmp.path().join("att.toml");
    std::fs::write(
        &cfg_path,
        format!(
            r#"
[llm.profiles.primary]
protocol = "chat_completions"
url = "{}"
api_key = "test-key"
model = "mock-model"
structured_outputs = "strict"
"#,
            server.base_url
        ),
    )
    .unwrap();

    // 1. 非法术语表（version != 1、未知字段、target 为空）-> 退出码 2
    let bad_terms_cases = [
        r#"{"version": 2, "terms": []}"#,
        r#"{"version": 1, "terms": [], "extra": 1}"#,
        r#"{"version": 1, "terms": [{"source": "A", "target": " "}]}"#,
    ];
    for (idx, bad) in bad_terms_cases.iter().enumerate() {
        let p = tmp.path().join(format!("bad_terms_{idx}.json"));
        std::fs::write(&p, bad).unwrap();
        let out = Command::new(att_bin())
            .args([
                "--db",
                db_path.to_str().unwrap(),
                "--config",
                cfg_path.to_str().unwrap(),
                "--json",
                "translate",
                "--terms",
                p.to_str().unwrap(),
            ])
            .output()
            .unwrap();
        assert_eq!(
            out.status.code(),
            Some(EXIT_VALIDATION_OR_CONFLICT),
            "{bad}"
        );
        let env: Value =
            serde_json::from_str(String::from_utf8(out.stdout).unwrap().trim()).unwrap();
        assert_eq!(env["exit_code"], 2);
        assert_eq!(env["error"]["code"], "invalid_terms");
    }

    // 2. 非法角色卡（重复 id、未知键、source_names 为空）-> 退出码 2
    let bad_cards_cases = [
        r#"{"version": 2, "characters": []}"#,
        r#"{"version": 1, "characters": [{"id": "a", "source_names": ["A"], "zh_name": "甲"}, {"id": "a", "source_names": ["B"], "zh_name": "乙"}]}"#,
        r#"{"version": 1, "characters": [{"id": "a", "source_names": [], "zh_name": "甲"}]}"#,
        r#"{"version": 1, "characters": [{"id": "a", "source_names": ["A"], "zh_name": "甲", "unknown": 1}]}"#,
    ];
    for (idx, bad) in bad_cards_cases.iter().enumerate() {
        let p = tmp.path().join(format!("bad_cards_{idx}.json"));
        std::fs::write(&p, bad).unwrap();
        let out = Command::new(att_bin())
            .args([
                "--db",
                db_path.to_str().unwrap(),
                "--config",
                cfg_path.to_str().unwrap(),
                "--json",
                "translate",
                "--cards",
                p.to_str().unwrap(),
            ])
            .output()
            .unwrap();
        assert_eq!(
            out.status.code(),
            Some(EXIT_VALIDATION_OR_CONFLICT),
            "{bad}"
        );
        let env: Value =
            serde_json::from_str(String::from_utf8(out.stdout).unwrap().trim()).unwrap();
        assert_eq!(env["exit_code"], 2);
        assert_eq!(env["error"]["code"], "invalid_character_cards");
    }

    // 校验失败时不应发送任何 HTTP 请求
    assert!(server.recorded_requests().is_empty());

    // 3. 合法的 --terms 与 --cards 会持久化到 resources 表并在后续调用中复用
    let terms_path = tmp.path().join("terms.json");
    let cards_path = tmp.path().join("cards.json");
    std::fs::write(
        &terms_path,
        include_str!("../docs/rpg-maker/examples/terms.json"),
    )
    .unwrap();
    std::fs::write(
        &cards_path,
        include_str!("../docs/rpg-maker/examples/character-cards.json"),
    )
    .unwrap();

    let first_out = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--config",
            cfg_path.to_str().unwrap(),
            "--json",
            "translate",
            "--terms",
            terms_path.to_str().unwrap(),
            "--cards",
            cards_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(first_out.status.code(), Some(0));

    let db = Database::open_existing(&db_path).unwrap();
    let project = db.get_project().unwrap();
    assert!(
        db.get_resource(project.project_id, ResourceKind::Terms)
            .unwrap()
            .is_some()
    );
    assert!(
        db.get_resource(project.project_id, ResourceKind::CharacterCards)
            .unwrap()
            .is_some()
    );
    drop(db);

    // 不传 --terms/--cards 重新加载，通过 load_or_update_translation_resources 验证资源复用
    let mut db = Database::open_existing(&db_path).unwrap();
    let (reused_terms, reused_cards) =
        load_or_update_translation_resources(&mut db, project.project_id, None, None).unwrap();
    assert_eq!(reused_terms.terms.len(), 3);
    assert_eq!(reused_cards.characters.len(), 1);
}

#[test]
fn static_prefix_canonical_byte_order_cache_key_and_allowed_terms() {
    let cards_a = CharacterCardsFile::parse_and_validate(
        r#"{
  "characters": [
    { "zh_name": "泽拉", "id": "zela", "source_names": ["ゼラ"], "gender": "female" },
    { "source_names": ["アリス"], "id": "alice", "zh_name": "爱丽丝", "first_person": "私" }
  ],
  "version": 1
}"#,
    )
    .unwrap();

    let cards_b = CharacterCardsFile::parse_and_validate(
        r#"{
  "version": 1,
  "characters": [
    { "id": "alice", "source_names": ["アリス"], "zh_name": "爱丽丝", "first_person": "私" },
    { "id": "zela", "source_names": ["ゼラ"], "zh_name": "泽拉", "gender": "female" }
  ]
}"#,
    )
    .unwrap();

    let terms_a = TermsFile::parse_and_validate(
        r#"{
  "terms": [
    { "note": "n2", "target": "HP", "source": "HP" },
    { "target": "王国骑士团", "source": "王国騎士団", "note": "n1" }
  ],
  "version": 1
}"#,
    )
    .unwrap();

    let terms_b = TermsFile::parse_and_validate(
        r#"{
  "version": 1,
  "terms": [
    { "source": "王国騎士団", "target": "王国骑士团", "note": "n1" },
    { "source": "HP", "target": "HP", "note": "n2" }
  ]
}"#,
    )
    .unwrap();

    let p1 = StaticPromptPrefix::build(1, "ja", "zh-Hans", &cards_a, &terms_a).unwrap();
    let p2 = StaticPromptPrefix::build(1, "ja", "zh-Hans", &cards_b, &terms_b).unwrap();

    assert_eq!(p1.standard_prefix, p2.standard_prefix);
    assert_eq!(p1.standard_cache_key, p2.standard_cache_key);
    assert_eq!(p1.standard_cache_key.len(), 64);

    // 校验确定的段落顺序：System -> 角色卡（按 id 排序）-> 术语表（按 source 排序）
    let card_hdr = p1
        .standard_prefix
        .find("## 角色卡（JSON）")
        .expect("cards header");
    let term_hdr = p1
        .standard_prefix
        .find("## 术语表（JSON）")
        .expect("terms header");
    assert!(card_hdr < term_hdr);
    let alice_pos = p1.standard_prefix.find("\"id\":\"alice\"").unwrap();
    let zela_pos = p1.standard_prefix.find("\"id\":\"zela\"").unwrap();
    assert!(alice_pos < zela_pos);

    // 修改 project_id 或 schema 提示会轮换 prompt_cache_key
    let p_other_proj = StaticPromptPrefix::build(2, "ja", "zh-Hans", &cards_a, &terms_a).unwrap();
    assert_ne!(p1.standard_cache_key, p_other_proj.standard_cache_key);
    assert_ne!(p1.standard_cache_key, p1.prompt_only_cache_key);

    // 针对 `zh-Hans`，allowed_terms 会排除纯汉字项（`爱丽丝`）并保留 `HP`
    let allowed = build_allowed_terms("zh-Hans", &terms_a, &cards_a);
    assert!(allowed.contains(&"HP".to_string()));
    assert!(!allowed.contains(&"爱丽丝".to_string()));

    // `"爱丽丝 Go"` 中 `"爱丽丝"` 仍计为汉字，不会误报 `target_script_missing`
    let flags = review_unit_translation("ja", "zh-Hans", "アリス Go", "爱丽丝 Go", &[], &allowed);
    assert!(flags.is_empty(), "unexpected flags: {flags:?}");
}

#[test]
fn build_user_message_remasks_raw_sibling_context_and_drops_unremaskable_translation() {
    use att::ir::ProtectedSpan;
    use att::kernel::batch::{TaskBlock, TaskGroup, TaskUnit};
    use att::llm::prompt::build_user_message;

    let span_n1 = ProtectedSpan::Opaque {
        token: "⟪n1⟫".to_string(),
        original: "\\N[1]".to_string(),
        start_byte: 0,
        end_byte: 5,
    };
    let block = TaskBlock {
        block_index: 0,
        scope_id: 1,
        scope_key: "rpgm:data/Map001.json".to_string(),
        scope_title: "Map001".to_string(),
        scope_ordinal: 0,
        previous_context: Vec::new(),
        target_groups: vec![TaskGroup {
            group_id: 1,
            group_key: "g0".to_string(),
            group_ordinal: 0,
            kind: GroupKind::Dialogue,
            context_note: String::new(),
            units: vec![
                // 模拟单组隔离时由 local_translations 填入的未重掩码原始控制符译文
                TaskUnit {
                    unit_id: 1,
                    unit_key: "u1".to_string(),
                    unit_ordinal: 0,
                    role: UnitRole::Body,
                    status: UnitStatus::Translated,
                    source_text: "\\N[1]こんにちは".to_string(),
                    masked_source: "⟪n1⟫こんにちは".to_string(),
                    protected_spans: vec![span_n1.clone()],
                    translated_text: Some("\\N[1]你好".to_string()),
                    is_target: false,
                },
                // 缺失必需控制符的异常上下文译文应安全省略，不输出错误格式
                TaskUnit {
                    unit_id: 2,
                    unit_key: "u2".to_string(),
                    unit_ordinal: 1,
                    role: UnitRole::Body,
                    status: UnitStatus::Translated,
                    source_text: "\\N[1]さようなら".to_string(),
                    masked_source: "⟪n1⟫さようなら".to_string(),
                    protected_spans: vec![span_n1],
                    translated_text: Some("缺失占位符".to_string()),
                    is_target: false,
                },
                TaskUnit {
                    unit_id: 3,
                    unit_key: "u3".to_string(),
                    unit_ordinal: 2,
                    role: UnitRole::Body,
                    status: UnitStatus::Pending,
                    source_text: "またね".to_string(),
                    masked_source: "またね".to_string(),
                    protected_spans: Vec::new(),
                    translated_text: None,
                    is_target: true,
                },
            ],
        }],
    };

    let msg = build_user_message(&block, None).unwrap();
    let payload: Value = serde_json::from_str(&msg).unwrap();
    let units = payload["target_groups"][0]["units"].as_array().unwrap();
    assert_eq!(units[0]["source_text"], "⟪n1⟫こんにちは");
    assert_eq!(units[0]["translated_text"], "⟪n1⟫你好");
    assert_eq!(units[1]["source_text"], "⟪n1⟫さようなら");
    assert!(units[1].get("translated_text").is_none());
    assert_eq!(units[2]["unit_id"], 3);
}

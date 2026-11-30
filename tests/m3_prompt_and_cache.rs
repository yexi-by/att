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

    // 1. Invalid terms (version != 1, unknown field, empty target) -> exit 2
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

    // 2. Invalid cards (duplicate id, unknown key, empty source_names) -> exit 2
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

    // No HTTP requests should have been sent for failed validation!
    assert!(server.recorded_requests().is_empty());

    // 3. Valid --terms and --cards are persisted in resources and reused on subsequent calls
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

    // Re-run without --terms/--cards (using --limit 0? No, reset unit or test load_or_update_translation_resources)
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

    // Check deterministic section order: System -> Character Cards (sorted by id) -> Terms (sorted by source)
    let card_hdr = p1
        .standard_prefix
        .find("## Character Cards (JSON)")
        .expect("cards header");
    let term_hdr = p1
        .standard_prefix
        .find("## Terminology Glossary (JSON)")
        .expect("terms header");
    assert!(card_hdr < term_hdr);
    let alice_pos = p1.standard_prefix.find("\"id\":\"alice\"").unwrap();
    let zela_pos = p1.standard_prefix.find("\"id\":\"zela\"").unwrap();
    assert!(alice_pos < zela_pos);

    // Changing project_id or schema hint rotates prompt_cache_key
    let p_other_proj = StaticPromptPrefix::build(2, "ja", "zh-Hans", &cards_a, &terms_a).unwrap();
    assert_ne!(p1.standard_cache_key, p_other_proj.standard_cache_key);
    assert_ne!(p1.standard_cache_key, p1.prompt_only_cache_key);

    // Allowed terms excludes pure-Han (`爱丽丝`) for `zh-Hans`, keeps `HP`
    let allowed = build_allowed_terms("zh-Hans", &terms_a, &cards_a);
    assert!(allowed.contains(&"HP".to_string()));
    assert!(!allowed.contains(&"爱丽丝".to_string()));

    // `"爱丽丝 Go"` still sees `"爱丽丝"` as Han so no false `target_script_missing`
    let flags = review_unit_translation("ja", "zh-Hans", "アリス Go", "爱丽丝 Go", &[], &allowed);
    assert!(flags.is_empty(), "unexpected flags: {flags:?}");
}

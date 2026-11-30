use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use att::adapter::rpg_maker::rules::{ExtractRules, MvDialogueRules};
use att::adapter::rpg_maker::{RpgMakerAdapter, probe_rpgm_layout};
use att::adapter::{ExtractContext, FormatAdapter, WriteBackInput, validate_isolated_target_root};
use att::db::Database;
use att::db::repo::{InitProjectParams, PatchEntry, QueryFilter, UnitTranslationOutcome};
use att::ir::{AdapterKind, EngineFlavor, GroupKind, ResolvedUnit, UnitRole, UnitStatus};
use att::kernel::placeholders::compile_protected_spans_with_context;
use att::layout::LayoutRules;
use serde_json::{Value, json};
use tempfile::TempDir;

fn write_json(path: &Path, val: &Value) {
    if let Some(p) = path.parent() {
        fs::create_dir_all(p).unwrap();
    }
    fs::write(path, serde_json::to_string_pretty(val).unwrap()).unwrap();
}

fn minimal_system_json(title: &str) -> Value {
    json!({
        "gameTitle": title,
        "currencyUnit": "G",
        "elements": ["", "物理", "炎"],
        "skillTypes": ["", "魔法"],
        "weaponTypes": ["", "剣"],
        "armorTypes": ["", "盾"],
        "equipTypes": ["", "武器"],
        "terms": {
            "basic": ["レベル", "Lv"],
            "commands": ["戦う", "逃げる"],
            "params": ["最大HP"],
            "messages": {
                "victory": "%1 の勝利！",
                "useItem": "%1は%2を使った！"
            }
        }
    })
}

fn build_mv_fixture(root: &Path, use_www: bool) {
    let content = if use_www {
        root.join("www")
    } else {
        root.to_path_buf()
    };
    fs::create_dir_all(content.join("data")).unwrap();
    fs::create_dir_all(content.join("js")).unwrap();
    fs::write(content.join("js").join("rpg_core.js"), "// MV core\n").unwrap();

    // Non-JSON file in data/ must be ignored
    fs::write(content.join("data").join("Quests.txt"), "not json!").unwrap();

    // UTF-8 BOM on System.json should be stripped cleanly on read
    let sys_str = format!(
        "\u{FEFF}{}",
        serde_json::to_string(&minimal_system_json("勇者の冒険 ")).unwrap()
    );
    fs::write(content.join("data").join("System.json"), sys_str).unwrap();

    write_json(
        &content.join("data").join("Actors.json"),
        &json!([
            null,
            {
                "id": 1,
                "name": "アリス",
                "nickname": "   ",
                "profile": "王国の剣士"
            }
        ]),
    );
    write_json(
        &content.join("data").join("Skills.json"),
        &json!([
            null,
            {
                "id": 1,
                "name": "ファイア",
                "description": "炎の魔法",
                "message1": "%1はファイアを唱えた！",
                "message2": ""
            }
        ]),
    );
    write_json(
        &content.join("data").join("States.json"),
        &json!([
            null,
            {
                "id": 1,
                "name": "毒",
                "message1": "%1は毒に侵された！",
                "message2": "%1は毒を受けた！",
                "message3": "",
                "message4": "%1の毒が消えた！"
            }
        ]),
    );
    // Read-only structural DB files (must NOT be extracted by default)
    write_json(
        &content.join("data").join("MapInfos.json"),
        &json!([null, {"id": 1, "name": "王城広場"}, {"id": 1000, "name": "深淵"}]),
    );
    write_json(
        &content.join("data").join("Animations.json"),
        &json!([null, {"id": 1, "name": "Slash"}]),
    );
    write_json(
        &content.join("data").join("Tilesets.json"),
        &json!([null, {"id": 1, "name": "Field"}]),
    );

    // CommonEvents & Troops
    write_json(
        &content.join("data").join("CommonEvents.json"),
        &json!([
            null,
            {
                "id": 1,
                "name": "CE1",
                "list": [
                    {"code": 320, "indent": 0, "parameters": [1, "覚醒アリス"]},
                    {"code": 324, "indent": 0, "parameters": [1, "蒼の剣"]},
                    {"code": 325, "indent": 0, "parameters": [1, "新たな決意"]},
                    {"code": 0, "indent": 0, "parameters": []}
                ]
            }
        ]),
    );
    write_json(
        &content.join("data").join("Troops.json"),
        &json!([
            null,
            {
                "id": 1,
                "name": "Goblin",
                "pages": [{
                    "list": [
                        {"code": 105, "indent": 1, "parameters": [2, false]},
                        {"code": 405, "indent": 1, "parameters": ["スクロール１"]},
                        {"code": 405, "indent": 1, "parameters": ["スクロール２"]},
                        {"code": 0, "indent": 0, "parameters": []}
                    ]
                }]
            }
        ]),
    );

    // Canonical maps Map001.json & Map1000.json, plus non-canonical Map000.json & Map01.json
    write_json(
        &content.join("data").join("Map001.json"),
        &json!({
            "displayName": "広場",
            "events": [
                null,
                {
                    "id": 1,
                    "name": "Guide",
                    "pages": [{
                        "list": [
                            {"code": 101, "indent": 2, "parameters": ["", 0, 0, 2, "IGNORED_IN_MV"]},
                            {"code": 401, "indent": 2, "parameters": ["\\N<アリス>こんにちは"], "extra_flag": 99},
                            {"code": 401, "indent": 2, "parameters": ["元気ですか？"], "extra_flag": 99},
                            {"code": 101, "indent": 0, "parameters": ["", 0, 0, 2]},
                            {"code": 401, "indent": 0, "parameters": ["\\N<>名無しの台詞"]},
                            {"code": 102, "indent": 0, "parameters": [["はい", "   ", "いいえ"], 1]},
                            {"code": 402, "indent": 0, "parameters": [0, "はい"]},
                            {"code": 404, "indent": 0, "parameters": []},
                            {"code": 102, "indent": 0, "parameters": [["", "   "], 0]},
                            {"code": 356, "indent": 0, "parameters": ["DisplayNotice ようこそ！"]},
                            {"code": 0, "indent": 0, "parameters": []}
                        ]
                    }]
                }
            ]
        }),
    );
    write_json(
        &content.join("data").join("Map1000.json"),
        &json!({
            "displayName": "最奥",
            "events": []
        }),
    );
    write_json(
        &content.join("data").join("Map000.json"),
        &json!({"displayName": "NON_CANONICAL_000", "events": []}),
    );
    write_json(
        &content.join("data").join("Map01.json"),
        &json!({"displayName": "NON_CANONICAL_01", "events": []}),
    );

    // Custom JSON & plugins.js
    write_json(
        &content.join("data").join("QuestEntries.json"),
        &json!([
            {"title": "最初のクエスト", "kebab-key": "サブテキスト"}
        ]),
    );

    let plugins_js = r#"// Generated by RPG Maker.
// Do not edit this file directly.
var $plugins =
[
{"name":"QuestWindow","status":true,"description":"","parameters":{"entries":"[{\"title\":\"秘密の依頼\"}]"}},
{"name":"DisabledPlugin","status":false,"description":"","parameters":{"title":"IGNORED"}}
];
"#;
    fs::write(content.join("js").join("plugins.js"), plugins_js).unwrap();

    // Dual package.json for MV www/ title sync
    if use_www {
        write_json(
            &root.join("package.json"),
            &json!({"name": "game", "main": "www/index.html", "window": {"title": "root-orig"}}),
        );
        write_json(
            &content.join("package.json"),
            &json!({"name": "game", "main": "index.html", "window": {"title": "www-orig"}}),
        );
    } else {
        write_json(
            &root.join("package.json"),
            &json!({"name": "game", "main": "index.html", "window": {"title": "root-orig"}}),
        );
    }
    fs::write(
        content.join("index.html"),
        "<!doctype html><html><head><title>勇者の冒険</title></head><body></body></html>",
    )
    .unwrap();
}

#[test]
fn mv_extract_and_write_back_full_contract_with_rules_and_title_sync() {
    let tmp = TempDir::new().unwrap();
    let src = tmp.path().join("mv_game");
    build_mv_fixture(&src, true);

    let mv_dialogue = MvDialogueRules::parse_toml(
        r#"
version = 2
[[rule]]
pattern = '\A\\N<(?<speaker>[^>]*)>'
"#,
    )
    .unwrap();
    let adapter_cfg = serde_json::json!({ "mv_dialogue": mv_dialogue }).to_string();

    let extract_rules = ExtractRules::parse_toml(
        r#"
version = 2

[[rule]]
file = 'QuestEntries.json'
path = '[].title'
pattern = '\A(?<text>.+)\z'
kind = 'database'
role = 'title'

[[rule]]
plugin = 'QuestWindow'
path = 'entries[].title'
kind = 'plugin'
role = 'title'

[[rule]]
code = 356
parameter = 0
pattern = '\ADisplayNotice\s+(?<text>.+)\z'
kind = 'plugin'
role = 'message'
"#,
    )
    .unwrap()
    .to_json_value()
    .unwrap();

    let ctx = ExtractContext {
        source_root: &src,
        engine_flavor: Some(EngineFlavor::Mv),
        adapter_config_json: &adapter_cfg,
        extract_rules_json: Some(&extract_rules),
        placeholder_rules: None,
    };

    let adapter = RpgMakerAdapter;
    let out = adapter.extract(&ctx).unwrap();

    // Verify scope ordering: DB files -> System -> CommonEvents -> Troops -> Map001 -> Map1000 -> QuestEntries -> Plugins
    let scope_keys: Vec<&str> = out.scopes.iter().map(|s| s.scope_key.as_str()).collect();
    assert!(scope_keys.contains(&"rpgm:data/Actors.json"));
    assert!(scope_keys.contains(&"rpgm:data/Skills.json"));
    assert!(scope_keys.contains(&"rpgm:data/States.json"));
    assert!(scope_keys.contains(&"rpgm:data/System.json"));
    assert!(scope_keys.contains(&"rpgm:data/CommonEvents.json"));
    assert!(scope_keys.contains(&"rpgm:data/Troops.json"));
    assert!(scope_keys.contains(&"rpgm:data/Map001.json"));
    assert!(scope_keys.contains(&"rpgm:data/Map1000.json"));
    assert!(scope_keys.contains(&"rpgm:data/QuestEntries.json"));
    assert!(scope_keys.contains(&"rpgm:js/plugins.js"));
    // Structural & non-canonical maps excluded by default
    assert!(!scope_keys.contains(&"rpgm:data/MapInfos.json"));
    assert!(!scope_keys.contains(&"rpgm:data/Animations.json"));
    assert!(!scope_keys.contains(&"rpgm:data/Tilesets.json"));
    assert!(!scope_keys.contains(&"rpgm:data/Map000.json"));
    assert!(!scope_keys.contains(&"rpgm:data/Map01.json"));

    let pos_map1 = scope_keys
        .iter()
        .position(|&k| k == "rpgm:data/Map001.json")
        .unwrap();
    let pos_map1000 = scope_keys
        .iter()
        .position(|&k| k == "rpgm:data/Map1000.json")
        .unwrap();
    assert!(pos_map1 < pos_map1000);

    // Check Map001 title from MapInfos.json
    assert_eq!(out.scopes[pos_map1].title, "Map001: 王城広場");
    assert_eq!(out.scopes[pos_map1000].title, "Map1000: 深淵");

    // Check Skills.json locator_json.file is exact basename "Skills.json" and integrates with M3 placeholders
    let skills_scope = out
        .scopes
        .iter()
        .find(|s| s.scope_key == "rpgm:data/Skills.json")
        .unwrap();
    let msg1_unit = skills_scope.groups[0]
        .units
        .iter()
        .find(|u| u.unit_key == "message1")
        .unwrap();
    assert_eq!(msg1_unit.locator_json["file"], "Skills.json");
    let compiled = compile_protected_spans_with_context(
        AdapterKind::RpgMaker,
        msg1_unit,
        &skills_scope.scope_key,
        GroupKind::Database,
        None,
        None,
        Some(EngineFlavor::Mv),
    )
    .unwrap();
    assert!(compiled.masked_source.contains("⟪v1⟫"));

    // Check trailing whitespace preserved verbatim on System.json gameTitle
    let sys_scope = out
        .scopes
        .iter()
        .find(|s| s.scope_key == "rpgm:data/System.json")
        .unwrap();
    let title_unit = sys_scope
        .groups
        .iter()
        .find(|g| g.group_key == "system:title")
        .unwrap()
        .units[0]
        .clone();
    assert_eq!(title_unit.source_text, "勇者の冒険 ");

    // Check MV speaker extraction: first 101 has speaker "アリス" + body "こんにちは\n元気ですか？";
    // second 101 has blank speaker -> no speaker unit, body "名無しの台詞"
    let map1_scope = &out.scopes[pos_map1];
    let dlg1 = map1_scope
        .groups
        .iter()
        .find(|g| g.kind == GroupKind::Dialogue && g.group_key.ends_with(":c0"))
        .unwrap();
    assert_eq!(dlg1.units.len(), 2);
    assert_eq!(dlg1.units[0].role, UnitRole::Speaker);
    assert_eq!(dlg1.units[0].source_text, "アリス");
    assert_eq!(dlg1.units[1].role, UnitRole::Body);
    assert_eq!(dlg1.units[1].source_text, "こんにちは\n元気ですか？");

    let dlg2 = map1_scope
        .groups
        .iter()
        .find(|g| g.kind == GroupKind::Dialogue && g.group_key.ends_with(":c3"))
        .unwrap();
    assert_eq!(dlg2.units.len(), 1);
    assert_eq!(dlg2.units[0].role, UnitRole::Body);
    assert_eq!(dlg2.units[0].source_text, "名無しの台詞");
    assert_eq!(
        dlg2.units[0].locator_json["speaker_mode"],
        "mv_blank_prefix"
    );

    // Check 102 choices (all-blank skipped, mixed keeps blank slot)
    let choice_groups: Vec<_> = map1_scope
        .groups
        .iter()
        .filter(|g| g.kind == GroupKind::Choice)
        .collect();
    assert_eq!(choice_groups.len(), 1);
    assert_eq!(choice_groups[0].units.len(), 3);
    assert_eq!(choice_groups[0].units[1].source_text, "   ");

    // Build ResolvedUnits simulating translations for title, dialogue, choices, plugin, custom JSON, code 356
    let mut resolved = Vec::new();
    let mut uid = 1i64;
    for s in &out.scopes {
        for g in &s.groups {
            for u in &g.units {
                let (status, final_text) = match (
                    s.scope_key.as_str(),
                    g.group_key.as_str(),
                    u.unit_key.as_str(),
                ) {
                    ("rpgm:data/System.json", "system:title", "gameTitle") => {
                        (UnitStatus::Translated, "勇者 & <冒险>".to_string())
                    }
                    ("rpgm:data/Map001.json", k, "speaker") if k.ends_with(":c0") => {
                        (UnitStatus::Translated, "爱丽丝".to_string())
                    }
                    ("rpgm:data/Map001.json", k, "body") if k.ends_with(":c0") => (
                        UnitStatus::Translated,
                        "你好\n最近好吗？\n第三行".to_string(),
                    ),
                    ("rpgm:data/Map001.json", k, "body") if k.ends_with(":c3") => {
                        (UnitStatus::Translated, "无名台词".to_string())
                    }
                    ("rpgm:data/Map001.json", _, "choice_0") => {
                        (UnitStatus::Translated, "是".to_string())
                    }
                    ("rpgm:data/Map001.json", _, "choice_1") => {
                        (UnitStatus::Skipped, u.source_text.clone())
                    }
                    ("rpgm:data/Map001.json", _, "choice_2") => {
                        (UnitStatus::Translated, "否".to_string())
                    }
                    ("rpgm:data/Map001.json", k, "m0") if k.contains(":r2:") => {
                        (UnitStatus::Patched, "欢迎！".to_string())
                    }
                    ("rpgm:data/QuestEntries.json", _, "m0") => {
                        (UnitStatus::Translated, "最初的任务".to_string())
                    }
                    ("rpgm:js/plugins.js", _, "m0") => {
                        (UnitStatus::Translated, "秘密委托".to_string())
                    }
                    _ => (UnitStatus::Pending, u.source_text.clone()),
                };
                resolved.push(ResolvedUnit {
                    unit_id: uid,
                    scope_key: s.scope_key.clone(),
                    source_file: s.source_file.clone(),
                    group_key: g.group_key.clone(),
                    unit_key: u.unit_key.clone(),
                    kind: g.kind,
                    role: u.role,
                    status,
                    source_text: u.source_text.clone(),
                    final_text,
                    review_flags: vec![],
                    locator_json: u.locator_json.clone(),
                });
                uid += 1;
            }
        }
    }

    let out_dir = tmp.path().join("mv_out");
    let wb_report = adapter
        .write_back(WriteBackInput {
            source_root: &src,
            target_root: &out_dir,
            engine_flavor: Some(EngineFlavor::Mv),
            units: &resolved,
            adapter_config_json: &out.adapter_config_json,
        })
        .unwrap();
    assert!(wb_report.roundtrip_verified);
    assert!(wb_report.files_written >= 5);
    assert!(wb_report.files_copied > 0);
    assert!(wb_report.units_fallback_source > 0);

    // Non-json file preserved in isolated copy
    assert_eq!(
        fs::read_to_string(out_dir.join("www/data/Quests.txt")).unwrap(),
        "not json!"
    );

    // Title 3-place sync: System.json + root package.json + www/index.html (HTML-escaped)
    let out_sys: Value =
        serde_json::from_str(&fs::read_to_string(out_dir.join("www/data/System.json")).unwrap())
            .unwrap();
    assert_eq!(out_sys["gameTitle"], "勇者 & <冒险>");

    let out_root_pkg: Value =
        serde_json::from_str(&fs::read_to_string(out_dir.join("package.json")).unwrap()).unwrap();
    assert_eq!(out_root_pkg["window"]["title"], "勇者 & <冒险>");
    // www/package.json was NOT the authoritative root package.json
    let out_www_pkg: Value =
        serde_json::from_str(&fs::read_to_string(out_dir.join("www/package.json")).unwrap())
            .unwrap();
    assert_eq!(out_www_pkg["window"]["title"], "www-orig");

    let out_html = fs::read_to_string(out_dir.join("www/index.html")).unwrap();
    assert!(out_html.contains("<title>勇者 &amp; &lt;冒险&gt;</title>"));

    // Verify Map001 401 reconstruction preserved indent=2, extra_flag=99, expanded 3 lines, kept 402 untouched!
    let out_map1: Value =
        serde_json::from_str(&fs::read_to_string(out_dir.join("www/data/Map001.json")).unwrap())
            .unwrap();
    let list = out_map1["events"][1]["pages"][0]["list"]
        .as_array()
        .unwrap();
    assert_eq!(list[1]["code"], 401);
    assert_eq!(list[1]["indent"], 2);
    assert_eq!(list[1]["extra_flag"], 99);
    assert_eq!(list[1]["parameters"][0], "\\N<爱丽丝>你好");
    assert_eq!(list[2]["parameters"][0], "最近好吗？");
    assert_eq!(list[3]["parameters"][0], "第三行");
    // Next command is 101 + 401 (blank speaker prefix preserved)
    assert_eq!(list[5]["parameters"][0], "\\N<>无名台词");
    // Choice 102 updated, 402 untouched
    assert_eq!(list[6]["code"], 102);
    assert_eq!(list[6]["parameters"][0], json!(["是", "   ", "否"]));
    assert_eq!(list[7]["code"], 402);
    assert_eq!(list[7]["parameters"], json!([0, "はい"]));
    // Code 356 rule preserved prefix `DisplayNotice `
    let cmd_356 = list.iter().find(|c| c["code"] == 356).unwrap();
    assert_eq!(cmd_356["parameters"][0], "DisplayNotice 欢迎！");

    // Custom JSON & plugin write-back
    let out_quest: Value = serde_json::from_str(
        &fs::read_to_string(out_dir.join("www/data/QuestEntries.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(out_quest[0]["title"], "最初的任务");
    let out_plugins = fs::read_to_string(out_dir.join("www/js/plugins.js")).unwrap();
    assert!(out_plugins.contains("秘密委托"));
    assert!(out_plugins.contains("IGNORED"));
}

#[test]
fn mz_extract_and_write_back_and_negative_validation_cases() {
    let tmp = TempDir::new().unwrap();
    let mz = tmp.path().join("mz_game");
    fs::create_dir_all(mz.join("data")).unwrap();
    fs::create_dir_all(mz.join("www").join("data")).unwrap();
    write_json(
        &mz.join("www/data/System.json"),
        &minimal_system_json("SHOULD_NOT_BE_USED"),
    );
    write_json(
        &mz.join("data/System.json"),
        &minimal_system_json("\u{200b}MZタイトル"),
    );
    write_json(
        &mz.join("data/Map001.json"),
        &json!({
            "displayName": "街",
            "events": [
                null,
                {
                    "id": 1,
                    "pages": [{
                        "list": [
                            {"code": 101, "indent": 0, "parameters": ["", 0, 0, 2, "アリス"]},
                            {"code": 401, "indent": 0, "parameters": ["こんにちは"]},
                            {"code": 101, "indent": 0, "parameters": ["", 0, 0, 2, false]},
                            {"code": 401, "indent": 0, "parameters": ["ナレーション"]},
                            {"code": 0, "indent": 0, "parameters": []}
                        ]
                    }]
                }
            ]
        }),
    );

    let adapter = RpgMakerAdapter;
    let out = adapter
        .extract(&ExtractContext {
            source_root: &mz,
            engine_flavor: Some(EngineFlavor::Mz),
            adapter_config_json: "{}",
            extract_rules_json: None,
            placeholder_rules: None,
        })
        .unwrap();

    // MZ never descended into www/
    let sys = out
        .scopes
        .iter()
        .find(|s| s.scope_key == "rpgm:data/System.json")
        .unwrap();
    assert_eq!(sys.groups[0].units[0].source_text, "\u{200b}MZタイトル");

    let map1 = out
        .scopes
        .iter()
        .find(|s| s.scope_key == "rpgm:data/Map001.json")
        .unwrap();
    let d1 = map1
        .groups
        .iter()
        .find(|g| g.group_key == "ev1:p0:c0")
        .unwrap();
    assert_eq!(d1.units[0].role, UnitRole::Speaker);
    assert_eq!(d1.units[0].source_text, "アリス");
    let d2 = map1
        .groups
        .iter()
        .find(|g| g.group_key == "ev1:p0:c2")
        .unwrap();
    assert_eq!(d2.units.len(), 1);
    assert_eq!(d2.units[0].role, UnitRole::Body);

    // Write back MZ speaker into 101.parameters[4]
    let resolved: Vec<ResolvedUnit> = out
        .scopes
        .iter()
        .flat_map(|s| {
            s.groups.iter().flat_map(move |g| {
                g.units.iter().map(move |u| ResolvedUnit {
                    unit_id: 1,
                    scope_key: s.scope_key.clone(),
                    source_file: s.source_file.clone(),
                    group_key: g.group_key.clone(),
                    unit_key: u.unit_key.clone(),
                    kind: g.kind,
                    role: u.role,
                    status: if u.role == UnitRole::Speaker {
                        UnitStatus::Translated
                    } else {
                        UnitStatus::Pending
                    },
                    source_text: u.source_text.clone(),
                    final_text: if u.role == UnitRole::Speaker {
                        "爱丽丝".to_string()
                    } else {
                        u.source_text.clone()
                    },
                    review_flags: vec![],
                    locator_json: u.locator_json.clone(),
                })
            })
        })
        .collect();

    let mz_out = tmp.path().join("mz_out");
    adapter
        .write_back(WriteBackInput {
            source_root: &mz,
            target_root: &mz_out,
            engine_flavor: Some(EngineFlavor::Mz),
            units: &resolved,
            adapter_config_json: "{}",
        })
        .unwrap();
    let out_map: Value =
        serde_json::from_str(&fs::read_to_string(mz_out.join("data/Map001.json")).unwrap())
            .unwrap();
    assert_eq!(
        out_map["events"][1]["pages"][0]["list"][0]["parameters"][4],
        "爱丽丝"
    );

    // Negative: MZ truthy non-string 101.parameters[4] -> exit 2
    let bad_mz = tmp.path().join("bad_mz");
    fs::create_dir_all(bad_mz.join("data")).unwrap();
    write_json(&bad_mz.join("data/System.json"), &minimal_system_json("T"));
    write_json(
        &bad_mz.join("data/Map001.json"),
        &json!({"events": [null, {"id": 1, "pages": [{"list": [{"code": 101, "indent": 0, "parameters": ["", 0, 0, 2, true]}, {"code": 0, "indent": 0, "parameters": []}]}]}]}),
    );
    let err = adapter
        .extract(&ExtractContext {
            source_root: &bad_mz,
            engine_flavor: Some(EngineFlavor::Mz),
            adapter_config_json: "{}",
            extract_rules_json: None,
            placeholder_rules: None,
        })
        .unwrap_err();
    assert_eq!(err.exit_code(), 2);

    // Negative: orphan 401 -> exit 2
    let orphan_401 = tmp.path().join("orphan_401");
    fs::create_dir_all(orphan_401.join("data")).unwrap();
    write_json(
        &orphan_401.join("data/System.json"),
        &minimal_system_json("T"),
    );
    write_json(
        &orphan_401.join("data/Map001.json"),
        &json!({"events": [null, {"id": 1, "pages": [{"list": [{"code": 401, "indent": 0, "parameters": ["orphan"]}, {"code": 0, "indent": 0, "parameters": []}]}]}]}),
    );
    assert_eq!(
        adapter
            .extract(&ExtractContext {
                source_root: &orphan_401,
                engine_flavor: Some(EngineFlavor::Mv),
                adapter_config_json: "{}",
                extract_rules_json: None,
                placeholder_rules: None,
            })
            .unwrap_err()
            .exit_code(),
        2
    );

    // Negative: orphan 405 -> exit 2
    let orphan_405 = tmp.path().join("orphan_405");
    fs::create_dir_all(orphan_405.join("data")).unwrap();
    write_json(
        &orphan_405.join("data/System.json"),
        &minimal_system_json("T"),
    );
    write_json(
        &orphan_405.join("data/CommonEvents.json"),
        &json!([null, {"id": 1, "list": [{"code": 405, "indent": 0, "parameters": ["orphan"]}, {"code": 0, "indent": 0, "parameters": []}]}]),
    );
    assert_eq!(
        adapter
            .extract(&ExtractContext {
                source_root: &orphan_405,
                engine_flavor: Some(EngineFlavor::Mv),
                adapter_config_json: "{}",
                extract_rules_json: None,
                placeholder_rules: None,
            })
            .unwrap_err()
            .exit_code(),
        2
    );
}

#[test]
fn extract_rules_collision_guard_ebnf_decode_json_and_isolation_guards() {
    let tmp = TempDir::new().unwrap();
    let game = tmp.path().join("game");
    build_mv_fixture(&game, false);

    // 1. Built-in vs file rule collision (`Skills.json` `[].name`) -> exit 2
    let colliding_file_rule =
        ExtractRules::parse_toml("version = 2\n[[rule]]\nfile = 'Skills.json'\npath = '[].name'\n")
            .unwrap()
            .to_json_value()
            .unwrap();
    let err = RpgMakerAdapter
        .extract(&ExtractContext {
            source_root: &game,
            engine_flavor: Some(EngineFlavor::Mv),
            adapter_config_json: "{}",
            extract_rules_json: Some(&colliding_file_rule),
            placeholder_rules: None,
        })
        .unwrap_err();
    assert_eq!(err.exit_code(), 2);
    assert_eq!(err.error_code(), "extract_rule_path_collision");

    // 2. Built-in vs code rule collision (`code = 401`, `parameter = 0`) -> exit 2
    let colliding_code_rule =
        ExtractRules::parse_toml("version = 2\n[[rule]]\ncode = 401\nparameter = 0\n")
            .unwrap()
            .to_json_value()
            .unwrap();
    let err2 = RpgMakerAdapter
        .extract(&ExtractContext {
            source_root: &game,
            engine_flavor: Some(EngineFlavor::Mv),
            adapter_config_json: "{}",
            extract_rules_json: Some(&colliding_code_rule),
            placeholder_rules: None,
        })
        .unwrap_err();
    assert_eq!(err2.exit_code(), 2);

    // 3. Invalid extract-rules.toml & mv-dialogue.toml rejections -> exit 2
    for bad_rules in [
        "",
        "# comment only\n",
        "version = 1\nrule = []\n",
        "version = 2\n",
        "version = 2\nrule = []\nextra = 1\n",
        "version = 2\n[[rule]]\nfile = 'CON.json'\npath = 'a'\n",
        "version = 2\n[[rule]]\nfile = '../evil.json'\npath = 'a'\n",
        "version = 2\n[[rule]]\nfile = 'Data.JSON'\npath = 'a'\n",
        "version = 2\n[[rule]]\nfile = 'a.json'\nplugin = 'p'\npath = 'a'\n",
        "version = 2\n[[rule]]\ncode = 356\n",
        "version = 2\n[[rule]]\ncode = 356\nparameter = 0\npattern = '(?<wrong>x)'\n",
    ] {
        assert_eq!(
            ExtractRules::parse_toml(bad_rules).unwrap_err().exit_code(),
            2
        );
    }

    for bad_dlg in [
        "",
        "version = 1\nrule = []\n",
        "version = 2\n[[rule]]\npattern = 'no_capture'\n",
        "version = 2\n[[rule]]\npattern = '(?<speaker>a)'\nextra = 1\n",
    ] {
        assert_eq!(
            MvDialogueRules::parse_toml(bad_dlg)
                .unwrap_err()
                .exit_code(),
            2
        );
    }

    // 4. Case-mismatch on disk on Windows (`questentries.json` vs `QuestEntries.json`)
    let case_rule = ExtractRules::parse_toml(
        "version = 2\n[[rule]]\nfile = 'questentries.json'\npath = '[].title'\n",
    )
    .unwrap()
    .to_json_value()
    .unwrap();
    let case_err = RpgMakerAdapter
        .extract(&ExtractContext {
            source_root: &game,
            engine_flavor: Some(EngineFlavor::Mv),
            adapter_config_json: "{}",
            extract_rules_json: Some(&case_rule),
            placeholder_rules: None,
        })
        .unwrap_err();
    assert_eq!(case_err.exit_code(), 2);

    // 5. Disjoint multi-match on same terminal string + `code = 357` `decode_json = true`
    write_json(
        &game.join("data/Map001.json"),
        &json!({
            "events": [null, {"id": 1, "pages": [{"list": [
                {"code": 357, "indent": 0, "parameters": ["MyPlug", "Cmd", "", {"": "{\"payload\":{\"title\":\"\\\"Hello\\\"\"}}"}]},
                {"code": 0, "indent": 0, "parameters": []}
            ]}]}]
        }),
    );
    write_json(
        &game.join("data/Multi.json"),
        &json!({"msg": "[A:alpha] and [B:beta]"}),
    );
    let multi_rules = ExtractRules::parse_toml(
        r#"
version = 2
[[rule]]
code = 357
parameter = 3
path = '[""].payload.title'
decode_json = true
role = 'title'

[[rule]]
file = 'Multi.json'
path = 'msg'
pattern = '\[A:(?<text>[^]]+)\]'

[[rule]]
file = 'Multi.json'
path = 'msg'
pattern = '\[B:(?<text>[^]]+)\]'
"#,
    )
    .unwrap()
    .to_json_value()
    .unwrap();
    let extracted = RpgMakerAdapter
        .extract(&ExtractContext {
            source_root: &game,
            engine_flavor: Some(EngineFlavor::Mv),
            adapter_config_json: "{}",
            extract_rules_json: Some(&multi_rules),
            placeholder_rules: None,
        })
        .unwrap();
    let multi_units: Vec<_> = extracted
        .scopes
        .iter()
        .filter(|s| s.scope_key == "rpgm:data/Multi.json")
        .flat_map(|s| s.groups.iter().flat_map(|g| g.units.iter()))
        .collect();
    assert_eq!(multi_units.len(), 2);
    let resolved: Vec<ResolvedUnit> = extracted
        .scopes
        .iter()
        .flat_map(|s| {
            s.groups.iter().flat_map(move |g| {
                g.units.iter().map(move |u| {
                    let txt = match u.source_text.as_str() {
                        "Hello" => "你好",
                        "alpha" => "甲",
                        "beta" => "乙",
                        other => other,
                    };
                    ResolvedUnit {
                        unit_id: 1,
                        scope_key: s.scope_key.clone(),
                        source_file: s.source_file.clone(),
                        group_key: g.group_key.clone(),
                        unit_key: u.unit_key.clone(),
                        kind: g.kind,
                        role: u.role,
                        status: UnitStatus::Translated,
                        source_text: u.source_text.clone(),
                        final_text: txt.to_string(),
                        review_flags: vec![],
                        locator_json: u.locator_json.clone(),
                    }
                })
            })
        })
        .collect();
    let out_dir = tmp.path().join("multi_out");
    RpgMakerAdapter
        .write_back(WriteBackInput {
            source_root: &game,
            target_root: &out_dir,
            engine_flavor: Some(EngineFlavor::Mv),
            units: &resolved,
            adapter_config_json: "{}",
        })
        .unwrap();
    let out_multi: Value =
        serde_json::from_str(&fs::read_to_string(out_dir.join("data/Multi.json")).unwrap())
            .unwrap();
    assert_eq!(out_multi["msg"], "[A:甲] and [B:乙]");
    let out_map: Value =
        serde_json::from_str(&fs::read_to_string(out_dir.join("data/Map001.json")).unwrap())
            .unwrap();
    let encoded_inner = out_map["events"][1]["pages"][0]["list"][0]["parameters"][3][""]
        .as_str()
        .unwrap();
    let inner_val: Value = serde_json::from_str(encoded_inner).unwrap();
    let decoded_title: Value =
        serde_json::from_str(inner_val["payload"]["title"].as_str().unwrap()).unwrap();
    assert_eq!(decoded_title, "你好");

    // 6. Isolation guards
    assert_eq!(
        validate_isolated_target_root(&game, &game, true)
            .unwrap_err()
            .exit_code(),
        2
    );
    assert_eq!(
        validate_isolated_target_root(&game, &game.join("sub"), true)
            .unwrap_err()
            .exit_code(),
        2
    );
    assert_eq!(
        validate_isolated_target_root(&game, tmp.path(), true)
            .unwrap_err()
            .exit_code(),
        2
    );
    let existing_file = tmp.path().join("file.txt");
    fs::write(&existing_file, "x").unwrap();
    assert_eq!(
        validate_isolated_target_root(&game, &existing_file, true)
            .unwrap_err()
            .exit_code(),
        2
    );
    assert_eq!(
        validate_isolated_target_root(&game, Path::new("  "), true)
            .unwrap_err()
            .exit_code(),
        2
    );
}

#[test]
fn optional_read_only_corpus_adapter_probes() {
    let corpus = Path::new(r"D:\att-test-corpus");
    if !corpus.is_dir() {
        return;
    }

    let cases: BTreeMap<&str, (&str, EngineFlavor)> = BTreeMap::from([
        (r"mv\SSPV0315", ("Summer Stolen v0.2 ", EngineFlavor::Mv)),
        (
            r"mv\プリンセス・ハニートラップ",
            ("プリンセス・ハニートラップ", EngineFlavor::Mv),
        ),
        (
            r"mz\ぼくとサキュバス",
            ("\u{200b}ぼくとサキュバス製品版ver.1.3", EngineFlavor::Mz),
        ),
    ]);

    let adapter = RpgMakerAdapter;
    let tmp = TempDir::new().unwrap();

    for (rel, (expected_title, flavor)) in cases {
        let game_dir = corpus.join(rel);
        if !game_dir.is_dir() {
            continue;
        }
        let extracted = adapter
            .extract(&ExtractContext {
                source_root: &game_dir,
                engine_flavor: Some(flavor),
                adapter_config_json: "{}",
                extract_rules_json: None,
                placeholder_rules: None,
            })
            .unwrap();
        let sys = extracted
            .scopes
            .iter()
            .find(|s| s.scope_key == "rpgm:data/System.json")
            .unwrap();
        let title_u = sys
            .groups
            .iter()
            .find(|g| g.group_key == "system:title")
            .unwrap()
            .units[0]
            .clone();
        assert_eq!(title_u.source_text, expected_title, "game={rel}");

        // Write back with translated gameTitle to TempDir on the smallest MV dual-package.json game
        if rel == r"mv\プリンセス・ハニートラップ" {
            let mut units: Vec<ResolvedUnit> = Vec::new();
            for s in &extracted.scopes {
                for g in &s.groups {
                    for u in &g.units {
                        let is_title = s.scope_key == "rpgm:data/System.json"
                            && g.group_key == "system:title"
                            && u.unit_key == "gameTitle";
                        units.push(ResolvedUnit {
                            unit_id: 1,
                            scope_key: s.scope_key.clone(),
                            source_file: s.source_file.clone(),
                            group_key: g.group_key.clone(),
                            unit_key: u.unit_key.clone(),
                            kind: g.kind,
                            role: u.role,
                            status: if is_title {
                                UnitStatus::Translated
                            } else {
                                UnitStatus::Pending
                            },
                            source_text: u.source_text.clone(),
                            final_text: if is_title {
                                "测试标题".to_string()
                            } else {
                                u.source_text.clone()
                            },
                            review_flags: vec![],
                            locator_json: u.locator_json.clone(),
                        });
                    }
                }
            }

            let out_dir = tmp.path().join(rel.replace('\\', "_"));
            let wb = adapter
                .write_back(WriteBackInput {
                    source_root: &game_dir,
                    target_root: &out_dir,
                    engine_flavor: Some(flavor),
                    units: &units,
                    adapter_config_json: "{}",
                })
                .unwrap();
            assert!(wb.roundtrip_verified);
        }
    }
}

#[test]
fn decode_json_multi_regex_matches_single_and_multi_rule_roundtrip() {
    let tmp = TempDir::new().unwrap();
    let game = tmp.path().join("game");
    fs::create_dir_all(game.join("data")).unwrap();
    write_json(&game.join("data/System.json"), &minimal_system_json("T"));
    write_json(
        &game.join("data/DecodedMulti.json"),
        &json!({
            "single_rule": "\"<a>こんにちは</a> <a>世界</a>\"",
            "two_rules": "\"[A:勇者][B:魔王]\""
        }),
    );
    write_json(
        &game.join("data/Map001.json"),
        &json!({
            "events": [null, {"id": 1, "pages": [{"list": [
                {"code": 357, "indent": 0, "parameters": ["MyPlug", "Cmd", "", {"payload": "{\"line\":\"\\\"<x>右</x> <x>左</x>\\\"\"}"}]},
                {"code": 0, "indent": 0, "parameters": []}
            ]}]}]
        }),
    );

    let rules = ExtractRules::parse_toml(
        r#"
version = 2

[[rule]]
file = 'DecodedMulti.json'
path = 'single_rule'
decode_json = true
pattern = '<a>(?<text>[^<]+)</a>'

[[rule]]
file = 'DecodedMulti.json'
path = 'two_rules'
decode_json = true
pattern = '\[A:(?<text>[^]]+)\]'

[[rule]]
file = 'DecodedMulti.json'
path = 'two_rules'
decode_json = true
pattern = '\[B:(?<text>[^]]+)\]'

[[rule]]
code = 357
parameter = 3
path = 'payload.line'
decode_json = true
pattern = '<x>(?<text>[^<]+)</x>'
"#,
    )
    .unwrap()
    .to_json_value()
    .unwrap();

    let adapter = RpgMakerAdapter;
    let extracted = adapter
        .extract(&ExtractContext {
            source_root: &game,
            engine_flavor: Some(EngineFlavor::Mz),
            adapter_config_json: "{}",
            extract_rules_json: Some(&rules),
            placeholder_rules: None,
        })
        .unwrap();

    let mut uid = 1i64;
    let resolved: Vec<ResolvedUnit> = extracted
        .scopes
        .iter()
        .flat_map(|s| {
            s.groups.iter().flat_map(move |g| {
                g.units.iter().map(move |u| {
                    let (status, final_text) = match u.source_text.as_str() {
                        "こんにちは" => (UnitStatus::Translated, "你好".to_string()),
                        "世界" => (UnitStatus::Translated, "世界_ZH".to_string()),
                        "勇者" => (UnitStatus::Translated, "勇者_ZH".to_string()),
                        "魔王" => (UnitStatus::Translated, "魔王_ZH".to_string()),
                        "右" => (UnitStatus::Translated, "RIGHT".to_string()),
                        "左" => (UnitStatus::Translated, "LEFT".to_string()),
                        other => (UnitStatus::Pending, other.to_string()),
                    };
                    let ru = ResolvedUnit {
                        unit_id: uid,
                        scope_key: s.scope_key.clone(),
                        source_file: s.source_file.clone(),
                        group_key: g.group_key.clone(),
                        unit_key: u.unit_key.clone(),
                        kind: g.kind,
                        role: u.role,
                        status,
                        source_text: u.source_text.clone(),
                        final_text,
                        review_flags: vec![],
                        locator_json: u.locator_json.clone(),
                    };
                    uid += 1;
                    ru
                })
            })
        })
        .collect();

    let out_dir = tmp.path().join("out");
    let report = adapter
        .write_back(WriteBackInput {
            source_root: &game,
            target_root: &out_dir,
            engine_flavor: Some(EngineFlavor::Mz),
            units: &resolved,
            adapter_config_json: "{}",
        })
        .unwrap();
    assert!(report.roundtrip_verified);

    let out_dm: Value =
        serde_json::from_str(&fs::read_to_string(out_dir.join("data/DecodedMulti.json")).unwrap())
            .unwrap();
    let decoded_single: Value =
        serde_json::from_str(out_dm["single_rule"].as_str().unwrap()).unwrap();
    assert_eq!(decoded_single, "<a>你好</a> <a>世界_ZH</a>");
    let decoded_two: Value = serde_json::from_str(out_dm["two_rules"].as_str().unwrap()).unwrap();
    assert_eq!(decoded_two, "[A:勇者_ZH][B:魔王_ZH]");

    let out_map: Value =
        serde_json::from_str(&fs::read_to_string(out_dir.join("data/Map001.json")).unwrap())
            .unwrap();
    let payload_val: Value = serde_json::from_str(
        out_map["events"][1]["pages"][0]["list"][0]["parameters"][3]["payload"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    let decoded_line: Value = serde_json::from_str(payload_val["line"].as_str().unwrap()).unwrap();
    assert_eq!(decoded_line, "<x>RIGHT</x> <x>LEFT</x>");

    // Negative LayoutRules check: targeting `decode_json = true` units must fail with `unsupported_layout_target` (exit 2)
    let dm_resolved: Vec<ResolvedUnit> = resolved
        .iter()
        .filter(|u| u.source_file == "data/DecodedMulti.json")
        .cloned()
        .collect();
    let layout_rules = LayoutRules::parse_toml(
        "version = 2\n[[rule]]\nmax_fullwidth_chars = 10\nsource_files = ['data/DecodedMulti.json']\n",
    )
    .unwrap();
    let layout_err = layout_rules
        .validate_against_units(&dm_resolved)
        .unwrap_err();
    assert_eq!(layout_err.exit_code(), 2);
    assert_eq!(layout_err.error_code(), "unsupported_layout_target");

    // Negative CollisionRegistry checks (`extract_rule_overlap`, exit 2)
    write_json(
        &game.join("data/Overlap.json"),
        &json!({ "s": "\"<a><b>hello</b></a>\"" }),
    );
    write_json(
        &game.join("data/Mixed.json"),
        &json!({ "s": "\"<a>foo</a> <b>bar</b>\"" }),
    );
    for bad_toml in [
        // 1. Overlapping spans with decode_json = true
        r#"
version = 2
[[rule]]
file = 'Overlap.json'
path = 's'
decode_json = true
pattern = '<a>(?<text>.*)</a>'
[[rule]]
file = 'Overlap.json'
path = 's'
decode_json = true
pattern = '<b>(?<text>.*)</b>'
"#,
        // 2. Mixed decode_json = true vs false on same physical path (even with disjoint spans)
        r#"
version = 2
[[rule]]
file = 'Mixed.json'
path = 's'
decode_json = true
pattern = '<a>(?<text>[^<]+)</a>'
[[rule]]
file = 'Mixed.json'
path = 's'
decode_json = false
pattern = '<b>(?<text>[^<]+)</b>'
"#,
        // 3. decode_json = true with pattern = None vs pattern = Some(...) on same path
        r#"
version = 2
[[rule]]
file = 'DecodedMulti.json'
path = 'single_rule'
decode_json = true
[[rule]]
file = 'DecodedMulti.json'
path = 'single_rule'
decode_json = true
pattern = '<a>(?<text>[^<]+)</a>'
"#,
    ] {
        let bad_val = ExtractRules::parse_toml(bad_toml)
            .unwrap()
            .to_json_value()
            .unwrap();
        let err = adapter
            .extract(&ExtractContext {
                source_root: &game,
                engine_flavor: Some(EngineFlavor::Mz),
                adapter_config_json: "{}",
                extract_rules_json: Some(&bad_val),
                placeholder_rules: None,
            })
            .unwrap_err();
        assert_eq!(err.exit_code(), 2);
        assert_eq!(err.error_code(), "extract_rule_overlap");
    }
}

#[test]
fn troops_mixed_356_357_and_401_expansion_roundtrip() {
    let tmp = TempDir::new().unwrap();
    let game = tmp.path().join("troops_game");
    fs::create_dir_all(game.join("data")).unwrap();
    write_json(&game.join("data/System.json"), &minimal_system_json("T"));
    write_json(
        &game.join("data/Troops.json"),
        &json!([
            null,
            {
                "id": 1,
                "name": "Troop1",
                "pages": [{
                    "list": [
                        {"code": 356, "indent": 0, "parameters": ["PreTroop 開始"]},
                        {"code": 101, "indent": 1, "parameters": ["", 0, 0, 2]},
                        {"code": 401, "indent": 1, "parameters": ["一行目"], "extra": 7},
                        {"code": 357, "indent": 0, "parameters": ["Plug", "Cmd", "", {"msg": "\"敵出現\""}]},
                        {"code": 101, "indent": 0, "parameters": ["", 0, 0, 2]},
                        {"code": 401, "indent": 0, "parameters": ["A"]},
                        {"code": 401, "indent": 0, "parameters": ["B"]},
                        {"code": 356, "indent": 0, "parameters": ["PostTroop 勝利"]},
                        {"code": 0, "indent": 0, "parameters": []}
                    ]
                }]
            }
        ]),
    );

    let rules = ExtractRules::parse_toml(
        r#"
version = 2

[[rule]]
code = 356
parameter = 0
pattern = '\A(?:PreTroop|PostTroop)\s+(?<text>.+)\z'

[[rule]]
code = 357
parameter = 3
path = 'msg'
decode_json = true
"#,
    )
    .unwrap()
    .to_json_value()
    .unwrap();

    let adapter = RpgMakerAdapter;
    let extracted = adapter
        .extract(&ExtractContext {
            source_root: &game,
            engine_flavor: Some(EngineFlavor::Mv),
            adapter_config_json: "{}",
            extract_rules_json: Some(&rules),
            placeholder_rules: None,
        })
        .unwrap();

    let mut uid = 1i64;
    let resolved: Vec<ResolvedUnit> = extracted
        .scopes
        .iter()
        .flat_map(|s| {
            s.groups.iter().flat_map(move |g| {
                g.units.iter().map(move |u| {
                    let (status, final_text) = match u.source_text.as_str() {
                        "開始" => (UnitStatus::Translated, "開始_ZH".to_string()),
                        "一行目" => (UnitStatus::Translated, "一\n二\n三".to_string()),
                        "敵出現" => (UnitStatus::Translated, "敌人出现".to_string()),
                        "A\nB" => (UnitStatus::Translated, "合并".to_string()),
                        "勝利" => (UnitStatus::Translated, "勝利_ZH".to_string()),
                        other => (UnitStatus::Pending, other.to_string()),
                    };
                    let ru = ResolvedUnit {
                        unit_id: uid,
                        scope_key: s.scope_key.clone(),
                        source_file: s.source_file.clone(),
                        group_key: g.group_key.clone(),
                        unit_key: u.unit_key.clone(),
                        kind: g.kind,
                        role: u.role,
                        status,
                        source_text: u.source_text.clone(),
                        final_text,
                        review_flags: vec![],
                        locator_json: u.locator_json.clone(),
                    };
                    uid += 1;
                    ru
                })
            })
        })
        .collect();

    let out_dir = tmp.path().join("troops_out");
    let wb = adapter
        .write_back(WriteBackInput {
            source_root: &game,
            target_root: &out_dir,
            engine_flavor: Some(EngineFlavor::Mv),
            units: &resolved,
            adapter_config_json: "{}",
        })
        .unwrap();
    assert!(wb.roundtrip_verified);

    let out_troops: Value =
        serde_json::from_str(&fs::read_to_string(out_dir.join("data/Troops.json")).unwrap())
            .unwrap();
    let list = out_troops[1]["pages"][0]["list"].as_array().unwrap();
    assert_eq!(list.len(), 10);
    assert_eq!(list[0]["code"], 356);
    assert_eq!(list[0]["parameters"][0], "PreTroop 開始_ZH");
    assert_eq!(list[1]["code"], 101);
    for (idx, expected) in ["一", "二", "三"].iter().enumerate() {
        assert_eq!(list[2 + idx]["code"], 401);
        assert_eq!(list[2 + idx]["indent"], 1);
        assert_eq!(list[2 + idx]["extra"], 7);
        assert_eq!(list[2 + idx]["parameters"][0], *expected);
    }
    assert_eq!(list[5]["code"], 357);
    let decoded_357: Value =
        serde_json::from_str(list[5]["parameters"][3]["msg"].as_str().unwrap()).unwrap();
    assert_eq!(decoded_357, "敌人出现");
    assert_eq!(list[6]["code"], 101);
    assert_eq!(list[7]["code"], 401);
    assert_eq!(list[7]["parameters"][0], "合并");
    assert_eq!(list[8]["code"], 356);
    assert_eq!(list[8]["parameters"][0], "PostTroop 勝利_ZH");
    assert_eq!(list[9]["code"], 0);
}

#[test]
fn write_back_pending_game_title_preserves_package_json_and_entry_html() {
    let tmp = TempDir::new().unwrap();
    let src = tmp.path().join("mv_game");
    build_mv_fixture(&src, true);

    let adapter = RpgMakerAdapter;
    let extracted = adapter
        .extract(&ExtractContext {
            source_root: &src,
            engine_flavor: Some(EngineFlavor::Mv),
            adapter_config_json: "{}",
            extract_rules_json: None,
            placeholder_rules: None,
        })
        .unwrap();

    // Keep gameTitle Pending while translating an actor name
    let resolved: Vec<ResolvedUnit> = extracted
        .scopes
        .iter()
        .flat_map(|s| {
            s.groups.iter().flat_map(move |g| {
                g.units.iter().map(move |u| {
                    let is_actor_name =
                        s.scope_key == "rpgm:data/Actors.json" && u.unit_key == "name";
                    ResolvedUnit {
                        unit_id: 1,
                        scope_key: s.scope_key.clone(),
                        source_file: s.source_file.clone(),
                        group_key: g.group_key.clone(),
                        unit_key: u.unit_key.clone(),
                        kind: g.kind,
                        role: u.role,
                        status: if is_actor_name {
                            UnitStatus::Translated
                        } else {
                            UnitStatus::Pending
                        },
                        source_text: u.source_text.clone(),
                        final_text: if is_actor_name {
                            "爱丽丝".to_string()
                        } else {
                            u.source_text.clone()
                        },
                        review_flags: vec![],
                        locator_json: u.locator_json.clone(),
                    }
                })
            })
        })
        .collect();

    let out_dir = tmp.path().join("mv_pending_title_out");
    let wb = adapter
        .write_back(WriteBackInput {
            source_root: &src,
            target_root: &out_dir,
            engine_flavor: Some(EngineFlavor::Mv),
            units: &resolved,
            adapter_config_json: &extracted.adapter_config_json,
        })
        .unwrap();
    assert!(wb.roundtrip_verified);

    let root_pkg: Value =
        serde_json::from_str(&fs::read_to_string(out_dir.join("package.json")).unwrap()).unwrap();
    assert_eq!(root_pkg["window"]["title"], "root-orig");
    let www_pkg: Value =
        serde_json::from_str(&fs::read_to_string(out_dir.join("www/package.json")).unwrap())
            .unwrap();
    assert_eq!(www_pkg["window"]["title"], "www-orig");
    let html = fs::read_to_string(out_dir.join("www/index.html")).unwrap();
    assert!(html.contains("<title>勇者の冒険</title>"));
}

#[test]
fn mv_root_data_symlink_escape_rejected() {
    let tmp = TempDir::new().unwrap();
    let outside = tmp.path().join("outside_data");
    write_json(&outside.join("System.json"), &minimal_system_json("T"));

    let game = tmp.path().join("mv_game");
    fs::create_dir_all(&game).unwrap();
    let game_data = game.join("data");

    #[cfg(windows)]
    {
        let status = std::process::Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                game_data.to_str().unwrap(),
                outside.to_str().unwrap(),
            ])
            .status()
            .unwrap();
        assert!(status.success());
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside, &game_data).unwrap();
    }

    let err = probe_rpgm_layout(&game, EngineFlavor::Mv).unwrap_err();
    assert_eq!(err.exit_code(), 2);
    assert_eq!(err.error_code(), "invalid_rpgm_layout");
}

#[test]
fn map_event_group_key_uses_stable_event_id_across_insertion_permutation_and_write_back() {
    let tmp = TempDir::new().unwrap();
    let game = tmp.path().join("mz_reextract");
    fs::create_dir_all(game.join("data")).unwrap();
    write_json(&game.join("data/System.json"), &minimal_system_json("T"));

    let make_ev = |id: usize, text: &str| {
        json!({
            "id": id,
            "name": format!("E{id}"),
            "pages": [{
                "list": [
                    {"code": 101, "indent": 0, "parameters": ["", 0, 0, 2, ""]},
                    {"code": 401, "indent": 0, "parameters": [text]},
                    {"code": 0, "indent": 0, "parameters": []}
                ]
            }]
        })
    };

    write_json(
        &game.join("data/Map001.json"),
        &json!({
            "displayName": "",
            "events": [
                null,
                make_ev(1, "台詞E1"),
                make_ev(2, "台詞E2"),
                make_ev(3, "台詞E3"),
            ]
        }),
    );

    let db_path = tmp.path().join("att.db");
    let mut db = Database::open_or_create(&db_path).unwrap();
    let proj = db
        .init_project(&InitProjectParams {
            name: "reextract-ev-id".to_string(),
            adapter: AdapterKind::RpgMaker,
            engine_flavor: Some(EngineFlavor::Mz),
            source_lang: "ja".to_string(),
            target_lang: "zh-Hans".to_string(),
            source_root: game.to_string_lossy().into_owned(),
        })
        .unwrap();

    let adapter = RpgMakerAdapter;
    let ext1 = adapter
        .extract(&ExtractContext {
            source_root: &game,
            engine_flavor: Some(EngineFlavor::Mz),
            adapter_config_json: "{}",
            extract_rules_json: None,
            placeholder_rules: None,
        })
        .unwrap();
    db.reextract_ir(proj.project_id, &ext1.scopes, false)
        .unwrap();

    let initial = db
        .query_units(
            proj.project_id,
            &QueryFilter {
                scope: Some("rpgm:data/Map001.json".to_string()),
                ..QueryFilter::default()
            },
        )
        .unwrap();
    assert_eq!(initial.results.len(), 3);
    assert_eq!(initial.results[0].group_key, "ev1:p0:c0");
    assert_eq!(initial.results[1].group_key, "ev2:p0:c0");
    assert_eq!(initial.results[2].group_key, "ev3:p0:c0");

    db.apply_translation_outcomes(
        proj.project_id,
        &[
            UnitTranslationOutcome::Translated {
                unit_id: initial.results[0].unit_id,
                translated_text: "译文E1".to_string(),
                review_flags: vec![],
            },
            UnitTranslationOutcome::Translated {
                unit_id: initial.results[1].unit_id,
                translated_text: "译文E2".to_string(),
                review_flags: vec![],
            },
            UnitTranslationOutcome::Translated {
                unit_id: initial.results[2].unit_id,
                translated_text: "译文E3".to_string(),
                review_flags: vec![],
            },
        ],
    )
    .unwrap();

    db.apply_patches(
        proj.project_id,
        &[PatchEntry {
            unit_id: initial.results[1].unit_id,
            translated_text: "人工定稿E2".to_string(),
            expected_source_hash: Some(initial.results[1].source_hash.clone()),
            clear_review_flags: false,
        }],
        false,
        &|_, _| Ok(()),
    )
    .unwrap();

    // Insert new event id=10 at front, permute [10, 3, 1, 2], and revise E2 source text
    write_json(
        &game.join("data/Map001.json"),
        &json!({
            "displayName": "",
            "events": [
                null,
                make_ev(10, "新規台詞E0"),
                make_ev(3, "台詞E3"),
                make_ev(1, "台詞E1"),
                make_ev(2, "台詞E2改訂1"),
            ]
        }),
    );

    let ext2 = adapter
        .extract(&ExtractContext {
            source_root: &game,
            engine_flavor: Some(EngineFlavor::Mz),
            adapter_config_json: "{}",
            extract_rules_json: None,
            placeholder_rules: None,
        })
        .unwrap();
    db.reextract_ir(proj.project_id, &ext2.scopes, false)
        .unwrap();

    let after = db
        .query_units(
            proj.project_id,
            &QueryFilter {
                scope: Some("rpgm:data/Map001.json".to_string()),
                ..QueryFilter::default()
            },
        )
        .unwrap();
    assert_eq!(after.results.len(), 4);
    assert_eq!(
        after
            .results
            .iter()
            .map(|r| r.group_key.as_str())
            .collect::<Vec<_>>(),
        vec!["ev10:p0:c0", "ev3:p0:c0", "ev1:p0:c0", "ev2:p0:c0"]
    );
    assert_eq!(
        after
            .results
            .iter()
            .map(|r| r.ordinal[1])
            .collect::<Vec<_>>(),
        vec![0, 1, 2, 3]
    );
    assert_eq!(after.results[0].status, UnitStatus::Pending);
    assert_eq!(after.results[1].status, UnitStatus::Translated);
    assert_eq!(after.results[1].translated_text.as_deref(), Some("译文E3"));
    assert_eq!(after.results[2].status, UnitStatus::Translated);
    assert_eq!(after.results[2].translated_text.as_deref(), Some("译文E1"));
    assert_eq!(after.results[3].status, UnitStatus::Patched);
    assert_eq!(
        after.results[3].translated_text.as_deref(),
        Some("人工定稿E2")
    );
    assert!(
        after.results[3]
            .review_flags
            .iter()
            .any(|f| f == "stale_patch_source_changed")
    );

    // Verify write_back uses updated locator_json.event_index for the permuted array slots
    let resolved = db.load_resolved_units(proj.project_id).unwrap();
    let out_dir = tmp.path().join("out");
    let wb = adapter
        .write_back(WriteBackInput {
            source_root: &game,
            target_root: &out_dir,
            engine_flavor: Some(EngineFlavor::Mz),
            units: &resolved,
            adapter_config_json: &ext2.adapter_config_json,
        })
        .unwrap();
    assert!(wb.roundtrip_verified);

    let out_map: Value =
        serde_json::from_str(&fs::read_to_string(out_dir.join("data/Map001.json")).unwrap())
            .unwrap();
    assert_eq!(
        out_map["events"][1]["pages"][0]["list"][1]["parameters"][0],
        "新規台詞E0"
    );
    assert_eq!(
        out_map["events"][2]["pages"][0]["list"][1]["parameters"][0],
        "译文E3"
    );
    assert_eq!(
        out_map["events"][3]["pages"][0]["list"][1]["parameters"][0],
        "译文E1"
    );
    assert_eq!(
        out_map["events"][4]["pages"][0]["list"][1]["parameters"][0],
        "人工定稿E2"
    );
}

#[test]
fn map_duplicate_or_invalid_event_id_rejected() {
    let tmp = TempDir::new().unwrap();
    let adapter = RpgMakerAdapter;

    let cases = [
        (
            "dup_explicit",
            json!({
                "events": [
                    null,
                    {"id": 1, "pages": [{"list": [{"code": 0, "indent": 0, "parameters": []}]}]},
                    {"id": 1, "pages": [{"list": [{"code": 0, "indent": 0, "parameters": []}]}]},
                ]
            }),
        ),
        (
            "missing_fallback_collision",
            json!({
                "events": [
                    null,
                    {"pages": [{"list": [{"code": 0, "indent": 0, "parameters": []}]}]},
                    {"id": 1, "pages": [{"list": [{"code": 0, "indent": 0, "parameters": []}]}]},
                ]
            }),
        ),
        (
            "non_integer_id",
            json!({
                "events": [
                    null,
                    {"id": -1, "pages": [{"list": [{"code": 0, "indent": 0, "parameters": []}]}]},
                ]
            }),
        ),
    ];

    for (name, map_json) in cases {
        let game = tmp.path().join(name);
        fs::create_dir_all(game.join("data")).unwrap();
        write_json(&game.join("data/System.json"), &minimal_system_json("T"));
        write_json(&game.join("data/Map001.json"), &map_json);

        let err = adapter
            .extract(&ExtractContext {
                source_root: &game,
                engine_flavor: Some(EngineFlavor::Mz),
                adapter_config_json: "{}",
                extract_rules_json: None,
                placeholder_rules: None,
            })
            .unwrap_err();
        assert_eq!(err.exit_code(), 2, "case={name}");
        assert_eq!(err.error_code(), "invalid_rpgm_json", "case={name}");
    }
}

#[test]
fn mz_write_back_uses_persisted_engine_flavor_over_decoy_www_data() {
    let tmp = TempDir::new().unwrap();
    let mz = tmp.path().join("mz_decoy_www");
    fs::create_dir_all(mz.join("data")).unwrap();
    fs::create_dir_all(mz.join("www").join("data")).unwrap();

    // Decoy www/data/System.json with no js/rmmz_core.js, no System.json.advanced, and blank 101.parameters[4]
    write_json(
        &mz.join("www/data/System.json"),
        &minimal_system_json("DECOY_WWW"),
    );
    write_json(
        &mz.join("data/System.json"),
        &minimal_system_json("MZ_REAL"),
    );
    write_json(
        &mz.join("data/Map001.json"),
        &json!({
            "displayName": "",
            "events": [
                null,
                {
                    "id": 1,
                    "pages": [{
                        "list": [
                            {"code": 101, "indent": 0, "parameters": ["", 0, 0, 2, ""]},
                            {"code": 401, "indent": 0, "parameters": ["こんにちは"]},
                            {"code": 0, "indent": 0, "parameters": []}
                        ]
                    }]
                }
            ]
        }),
    );

    let db_path = tmp.path().join("att.db");
    let att_bin = env!("CARGO_BIN_EXE_att");

    let init_out = std::process::Command::new(att_bin)
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "init",
            "--name",
            "mz-decoy",
            "--adapter",
            "rpg_maker",
            "--flavor",
            "mz",
            "--source-lang",
            "ja",
            "--target-lang",
            "zh-Hans",
            "--source",
            mz.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(init_out.status.code(), Some(0));

    let ext_out = std::process::Command::new(att_bin)
        .args(["--db", db_path.to_str().unwrap(), "--json", "extract"])
        .output()
        .unwrap();
    assert_eq!(ext_out.status.code(), Some(0));

    let db = Database::open_existing(&db_path).unwrap();
    let proj = db.get_project().unwrap();
    assert_eq!(proj.engine_flavor, Some(EngineFlavor::Mz));
    let units = db.load_resolved_units(proj.project_id).unwrap();
    let dlg_unit = units
        .iter()
        .find(|u| u.scope_key == "rpgm:data/Map001.json" && u.source_text == "こんにちは")
        .expect("Map001 dialogue unit");
    let dlg_uid = dlg_unit.unit_id;
    drop(db);

    let patch_out = std::process::Command::new(att_bin)
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "patch",
            "--unit-id",
            &dlg_uid.to_string(),
            "--text",
            "你好MZ",
        ])
        .output()
        .unwrap();
    assert_eq!(patch_out.status.code(), Some(0));

    let wb_dir = tmp.path().join("wb_out");
    let wb_out = std::process::Command::new(att_bin)
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "write-back",
            "--out",
            wb_dir.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(
        wb_out.status.code(),
        Some(0),
        "stdout={}, stderr={}",
        String::from_utf8_lossy(&wb_out.stdout),
        String::from_utf8_lossy(&wb_out.stderr)
    );
    let wb_env: Value =
        serde_json::from_str(String::from_utf8(wb_out.stdout).unwrap().trim()).unwrap();
    assert_eq!(wb_env["ok"], true);
    assert_eq!(wb_env["data"]["roundtrip_verified"], true);

    let out_map: Value =
        serde_json::from_str(&fs::read_to_string(wb_dir.join("data/Map001.json")).unwrap())
            .unwrap();
    assert_eq!(
        out_map["events"][1]["pages"][0]["list"][1]["parameters"][0],
        "你好MZ"
    );
    let out_decoy: Value =
        serde_json::from_str(&fs::read_to_string(wb_dir.join("www/data/System.json")).unwrap())
            .unwrap();
    assert_eq!(out_decoy["gameTitle"], "DECOY_WWW");
}

#[test]
fn title_sync_accepts_utf8_bom_index_html_and_syncs_all_three_targets() {
    let tmp = TempDir::new().unwrap();
    let game = tmp.path().join("mz_bom_title");
    fs::create_dir_all(game.join("data")).unwrap();

    fs::write(
        game.join("data/System.json"),
        format!(
            "\u{FEFF}{}",
            serde_json::to_string(&minimal_system_json("元のタイトル")).unwrap()
        ),
    )
    .unwrap();
    fs::write(
        game.join("package.json"),
        "\u{FEFF}{\"name\":\"mz\",\"main\":\"index.html\",\"window\":{\"title\":\"orig-pkg\"}}",
    )
    .unwrap();
    fs::write(
        game.join("index.html"),
        "\u{FEFF}<!doctype html><html><head><title>元のタイトル</title></head><body></body></html>",
    )
    .unwrap();

    let adapter = RpgMakerAdapter;
    let extracted = adapter
        .extract(&ExtractContext {
            source_root: &game,
            engine_flavor: Some(EngineFlavor::Mz),
            adapter_config_json: "{}",
            extract_rules_json: None,
            placeholder_rules: None,
        })
        .unwrap();

    let resolved: Vec<ResolvedUnit> = extracted
        .scopes
        .iter()
        .flat_map(|s| {
            s.groups.iter().flat_map(move |g| {
                g.units.iter().map(move |u| {
                    let is_title = s.scope_key == "rpgm:data/System.json"
                        && g.group_key == "system:title"
                        && u.unit_key == "gameTitle";
                    ResolvedUnit {
                        unit_id: 1,
                        scope_key: s.scope_key.clone(),
                        source_file: s.source_file.clone(),
                        group_key: g.group_key.clone(),
                        unit_key: u.unit_key.clone(),
                        kind: g.kind,
                        role: u.role,
                        status: if is_title {
                            UnitStatus::Translated
                        } else {
                            UnitStatus::Pending
                        },
                        source_text: u.source_text.clone(),
                        final_text: if is_title {
                            "新标题 & <BOM>".to_string()
                        } else {
                            u.source_text.clone()
                        },
                        review_flags: vec![],
                        locator_json: u.locator_json.clone(),
                    }
                })
            })
        })
        .collect();

    let out_dir = tmp.path().join("bom_out");
    let wb = adapter
        .write_back(WriteBackInput {
            source_root: &game,
            target_root: &out_dir,
            engine_flavor: Some(EngineFlavor::Mz),
            units: &resolved,
            adapter_config_json: "{}",
        })
        .unwrap();
    assert!(wb.roundtrip_verified);

    let out_sys: Value =
        serde_json::from_str(&fs::read_to_string(out_dir.join("data/System.json")).unwrap())
            .unwrap();
    assert_eq!(out_sys["gameTitle"], "新标题 & <BOM>");
    let out_pkg: Value =
        serde_json::from_str(&fs::read_to_string(out_dir.join("package.json")).unwrap()).unwrap();
    assert_eq!(out_pkg["window"]["title"], "新标题 & <BOM>");
    let out_html = fs::read_to_string(out_dir.join("index.html")).unwrap();
    assert!(out_html.contains("<title>新标题 &amp; &lt;BOM&gt;</title>"));
}

#[test]
fn title_sync_invalid_entry_html_aborts_before_copying_target_root() {
    let tmp = TempDir::new().unwrap();
    let adapter = RpgMakerAdapter;

    for (case_name, html_body) in [
        (
            "uppercase_title",
            "<!doctype html><html><head><TITLE>Orig</TITLE></head><body></body></html>",
        ),
        (
            "missing_title",
            "<!doctype html><html><head></head><body></body></html>",
        ),
    ] {
        let game = tmp.path().join(case_name);
        fs::create_dir_all(game.join("data")).unwrap();
        write_json(&game.join("data/System.json"), &minimal_system_json("Orig"));
        write_json(
            &game.join("package.json"),
            &json!({"name": "mz", "main": "index.html", "window": {"title": "Orig"}}),
        );
        fs::write(game.join("index.html"), html_body).unwrap();

        let extracted = adapter
            .extract(&ExtractContext {
                source_root: &game,
                engine_flavor: Some(EngineFlavor::Mz),
                adapter_config_json: "{}",
                extract_rules_json: None,
                placeholder_rules: None,
            })
            .unwrap();

        let resolved: Vec<ResolvedUnit> = extracted
            .scopes
            .iter()
            .flat_map(|s| {
                s.groups.iter().flat_map(move |g| {
                    g.units.iter().map(move |u| {
                        let is_title = s.scope_key == "rpgm:data/System.json"
                            && g.group_key == "system:title"
                            && u.unit_key == "gameTitle";
                        ResolvedUnit {
                            unit_id: 1,
                            scope_key: s.scope_key.clone(),
                            source_file: s.source_file.clone(),
                            group_key: g.group_key.clone(),
                            unit_key: u.unit_key.clone(),
                            kind: g.kind,
                            role: u.role,
                            status: if is_title {
                                UnitStatus::Translated
                            } else {
                                UnitStatus::Pending
                            },
                            source_text: u.source_text.clone(),
                            final_text: if is_title {
                                "新标题".to_string()
                            } else {
                                u.source_text.clone()
                            },
                            review_flags: vec![],
                            locator_json: u.locator_json.clone(),
                        }
                    })
                })
            })
            .collect();

        let out_dir = tmp.path().join(format!("{case_name}_out"));
        let err = adapter
            .write_back(WriteBackInput {
                source_root: &game,
                target_root: &out_dir,
                engine_flavor: Some(EngineFlavor::Mz),
                units: &resolved,
                adapter_config_json: "{}",
            })
            .unwrap_err();
        assert_eq!(err.exit_code(), 2, "case={case_name}");
        assert_eq!(
            err.error_code(),
            "invalid_entry_html_title",
            "case={case_name}"
        );
        assert!(
            !out_dir.exists(),
            "case={case_name}: target_root must remain completely unwritten on pre-copy title_sync failure"
        );
    }
}

#[test]
fn title_sync_accepts_crlf_opening_title_tag_and_preserves_attributes() {
    let tmp = TempDir::new().unwrap();
    let adapter = RpgMakerAdapter;

    let game = tmp.path().join("mz_crlf_title");
    fs::create_dir_all(game.join("data")).unwrap();
    write_json(
        &game.join("data/System.json"),
        &minimal_system_json("元のタイトル"),
    );
    write_json(
        &game.join("package.json"),
        &json!({"name": "mz", "main": "index.html", "window": {"title": "orig"}}),
    );
    fs::write(
        game.join("index.html"),
        "\u{FEFF}<!doctype html><html><head><title\r\n  lang=\"ja\">元のタイトル</title></head><body></body></html>",
    )
    .unwrap();

    let extracted = adapter
        .extract(&ExtractContext {
            source_root: &game,
            engine_flavor: Some(EngineFlavor::Mz),
            adapter_config_json: "{}",
            extract_rules_json: None,
            placeholder_rules: None,
        })
        .unwrap();

    let resolved: Vec<ResolvedUnit> = extracted
        .scopes
        .iter()
        .flat_map(|s| {
            s.groups.iter().flat_map(move |g| {
                g.units.iter().map(move |u| {
                    let is_title = s.scope_key == "rpgm:data/System.json"
                        && g.group_key == "system:title"
                        && u.unit_key == "gameTitle";
                    ResolvedUnit {
                        unit_id: 1,
                        scope_key: s.scope_key.clone(),
                        source_file: s.source_file.clone(),
                        group_key: g.group_key.clone(),
                        unit_key: u.unit_key.clone(),
                        kind: g.kind,
                        role: u.role,
                        status: if is_title {
                            UnitStatus::Translated
                        } else {
                            UnitStatus::Pending
                        },
                        source_text: u.source_text.clone(),
                        final_text: if is_title {
                            "新标题".to_string()
                        } else {
                            u.source_text.clone()
                        },
                        review_flags: vec![],
                        locator_json: u.locator_json.clone(),
                    }
                })
            })
        })
        .collect();

    let out_dir = tmp.path().join("crlf_out");
    let wb = adapter
        .write_back(WriteBackInput {
            source_root: &game,
            target_root: &out_dir,
            engine_flavor: Some(EngineFlavor::Mz),
            units: &resolved,
            adapter_config_json: "{}",
        })
        .unwrap();
    assert!(wb.roundtrip_verified);

    let out_html = fs::read_to_string(out_dir.join("index.html")).unwrap();
    assert_eq!(
        out_html,
        "<!doctype html><html><head><title\r\n  lang=\"ja\">新标题</title></head><body></body></html>"
    );

    // Ensure `<title2>` / `<titles>` remain rejected
    for bad_tag_html in [
        "<!doctype html><html><head><title2>Orig</title2></head></html>",
        "<!doctype html><html><head><titles>Orig</titles></head></html>",
    ] {
        let bad_game = tmp.path().join("bad_tag");
        fs::create_dir_all(bad_game.join("data")).unwrap();
        write_json(
            &bad_game.join("data/System.json"),
            &minimal_system_json("Orig"),
        );
        write_json(
            &bad_game.join("package.json"),
            &json!({"name": "mz", "main": "index.html", "window": {"title": "Orig"}}),
        );
        fs::write(bad_game.join("index.html"), bad_tag_html).unwrap();

        let bad_out = tmp.path().join("bad_tag_out");
        let _ = fs::remove_dir_all(&bad_out);
        let err = adapter
            .write_back(WriteBackInput {
                source_root: &bad_game,
                target_root: &bad_out,
                engine_flavor: Some(EngineFlavor::Mz),
                units: &resolved,
                adapter_config_json: "{}",
            })
            .unwrap_err();
        assert_eq!(err.exit_code(), 2);
        assert_eq!(err.error_code(), "invalid_entry_html_title");
        assert!(!bad_out.exists());
    }
}

#[test]
fn plugins_js_ignores_leading_comments_strings_and_similar_identifiers_on_extract_and_write_back() {
    let tmp = TempDir::new().unwrap();
    let game = tmp.path().join("plugins_comments_game");
    fs::create_dir_all(game.join("data")).unwrap();
    fs::create_dir_all(game.join("js")).unwrap();
    write_json(&game.join("data/System.json"), &minimal_system_json("T"));

    let plugins_src = concat!(
        "// Note: format is var $plugins = [...];\n",
        "/*\n",
        " * var $plugins = [];\n",
        " */\n",
        "var $plugins_backup = [];\n",
        "var decoy_str = \"var $plugins = [];\";\n",
        "var /* inline comment */ $plugins /* eq */ =\n",
        "[\n",
        "{\"name\":\"QuestWindow\",\"status\":true,\"description\":\"\",\"parameters\":{\"title\":\"最初のクエスト\"}}\n",
        "];\n",
    );
    fs::write(game.join("js/plugins.js"), plugins_src).unwrap();

    let extract_rules = ExtractRules::parse_toml(
        "version = 2\n[[rule]]\nplugin = 'QuestWindow'\npath = 'title'\nrole = 'title'\n",
    )
    .unwrap()
    .to_json_value()
    .unwrap();

    let adapter = RpgMakerAdapter;
    let extracted = adapter
        .extract(&ExtractContext {
            source_root: &game,
            engine_flavor: Some(EngineFlavor::Mz),
            adapter_config_json: "{}",
            extract_rules_json: Some(&extract_rules),
            placeholder_rules: None,
        })
        .unwrap();

    let plugin_scope = extracted
        .scopes
        .iter()
        .find(|s| s.scope_key == "rpgm:js/plugins.js")
        .expect("plugins scope");
    assert_eq!(
        plugin_scope.groups[0].units[0].source_text,
        "最初のクエスト"
    );

    let resolved: Vec<ResolvedUnit> = extracted
        .scopes
        .iter()
        .flat_map(|s| {
            s.groups.iter().flat_map(move |g| {
                g.units.iter().map(move |u| {
                    let is_plugin = s.scope_key == "rpgm:js/plugins.js";
                    ResolvedUnit {
                        unit_id: 1,
                        scope_key: s.scope_key.clone(),
                        source_file: s.source_file.clone(),
                        group_key: g.group_key.clone(),
                        unit_key: u.unit_key.clone(),
                        kind: g.kind,
                        role: u.role,
                        status: if is_plugin {
                            UnitStatus::Translated
                        } else {
                            UnitStatus::Pending
                        },
                        source_text: u.source_text.clone(),
                        final_text: if is_plugin {
                            "最初的任务".to_string()
                        } else {
                            u.source_text.clone()
                        },
                        review_flags: vec![],
                        locator_json: u.locator_json.clone(),
                    }
                })
            })
        })
        .collect();

    let out_dir = tmp.path().join("plugins_comments_out");
    let wb = adapter
        .write_back(WriteBackInput {
            source_root: &game,
            target_root: &out_dir,
            engine_flavor: Some(EngineFlavor::Mz),
            units: &resolved,
            adapter_config_json: "{}",
        })
        .unwrap();
    assert!(wb.roundtrip_verified);

    let out_plugins = fs::read_to_string(out_dir.join("js/plugins.js")).unwrap();
    assert!(out_plugins.starts_with(concat!(
        "// Note: format is var $plugins = [...];\n",
        "/*\n",
        " * var $plugins = [];\n",
        " */\n",
        "var $plugins_backup = [];\n",
        "var decoy_str = \"var $plugins = [];\";\n",
        "var /* inline comment */ $plugins /* eq */ =\n",
    )));
    assert!(out_plugins.contains("最初的任务"));

    // Negative: only comment or `var $plugins_backup` without real `var $plugins` fails with exit 2
    for bad_plugins in [
        "// var $plugins = [];\nvar $plugins_backup = [];\n",
        "/* var $plugins = []; */\nvar decoy = \"var $plugins = []\";\n",
    ] {
        let err = att::adapter::rpg_maker::parse_plugins_js_str(bad_plugins).unwrap_err();
        assert_eq!(err.exit_code(), 2);
        assert_eq!(err.error_code(), "invalid_plugins_js");
    }
}

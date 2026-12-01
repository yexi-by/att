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

    // data/ 下的非 JSON 文件必须被忽略
    fs::write(content.join("data").join("Quests.txt"), "not json!").unwrap();

    // 读取 System.json 时应自动剥离 UTF-8 BOM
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
    // 只读结构类数据库文件（默认不得提取）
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

    // CommonEvents 与 Troops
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

    // 规范地图 Map001.json、Map1000.json，以及非规范地图 Map000.json、Map01.json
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

    // 自定义 JSON 与 plugins.js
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

    // MV www/ 布局下的双 package.json，用于测试标题同步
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

    // 校验 Scope 顺序：数据库文件 -> System -> CommonEvents -> Troops -> Map001 -> Map1000 -> QuestEntries -> Plugins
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
    // 默认排除结构类文件与非规范地图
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

    // 校验源自 MapInfos.json 的地图标题
    assert_eq!(out.scopes[pos_map1].title, "Map001: 王城広場");
    assert_eq!(out.scopes[pos_map1000].title, "Map1000: 深淵");

    // 校验 Skills.json 的 locator_json.file 为精确文件名 "Skills.json"，且与 M3 占位符联动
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

    // 校验 System.json 中 gameTitle 的尾随空白原样保留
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

    // 校验 MV 说话人提取：首段 101 含说话人 "アリス" 与正文 "こんにちは\n元気ですか？"；
    // 第二段 101 说话人为空 -> 不生成 speaker 单元，正文为 "名無しの台詞"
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

    // 校验 102 选项（全空白选项组跳过，混合组保留空白槽位）
    let choice_groups: Vec<_> = map1_scope
        .groups
        .iter()
        .filter(|g| g.kind == GroupKind::Choice)
        .collect();
    assert_eq!(choice_groups.len(), 1);
    assert_eq!(choice_groups[0].units.len(), 3);
    assert_eq!(choice_groups[0].units[1].source_text, "   ");

    // 构造 ResolvedUnit，模拟标题、对话、选项、插件、自定义 JSON 与事件码 356 的译文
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
                    ("rpgm:data/Map001.json", k, "m0")
                        if k.starts_with("ev1:p0:c9:p0:root:pat:") =>
                    {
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

    // 隔离输出副本中应保留非 JSON 文件
    assert_eq!(
        fs::read_to_string(out_dir.join("www/data/Quests.txt")).unwrap(),
        "not json!"
    );

    // 三处标题同步：System.json + 根目录 package.json + www/index.html（HTML 转义）
    let out_sys: Value =
        serde_json::from_str(&fs::read_to_string(out_dir.join("www/data/System.json")).unwrap())
            .unwrap();
    assert_eq!(out_sys["gameTitle"], "勇者 & <冒险>");

    let out_root_pkg: Value =
        serde_json::from_str(&fs::read_to_string(out_dir.join("package.json")).unwrap()).unwrap();
    assert_eq!(out_root_pkg["window"]["title"], "勇者 & <冒险>");
    // www/package.json 并非根目录的权威 package.json，应保持原样
    let out_www_pkg: Value =
        serde_json::from_str(&fs::read_to_string(out_dir.join("www/package.json")).unwrap())
            .unwrap();
    assert_eq!(out_www_pkg["window"]["title"], "www-orig");

    let out_html = fs::read_to_string(out_dir.join("www/index.html")).unwrap();
    assert!(out_html.contains("<title>勇者 &amp; &lt;冒险&gt;</title>"));

    // 校验 Map001 的 401 重建保留了 indent=2 与 extra_flag=99，扩展为 3 行且未改动 402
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
    // 下一组指令为 101 + 401（保留空白说话人前缀）
    assert_eq!(list[5]["parameters"][0], "\\N<>无名台词");
    // 102 选项已更新，402 保持不变
    assert_eq!(list[6]["code"], 102);
    assert_eq!(list[6]["parameters"][0], json!(["是", "   ", "否"]));
    assert_eq!(list[7]["code"], 402);
    assert_eq!(list[7]["parameters"], json!([0, "はい"]));
    // 事件码 356 规则保留前缀 `DisplayNotice `
    let cmd_356 = list.iter().find(|c| c["code"] == 356).unwrap();
    assert_eq!(cmd_356["parameters"][0], "DisplayNotice 欢迎！");

    // 自定义 JSON 与插件回写结果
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

    // MZ 不会下钻读取 www/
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

    // 将 MZ 说话人回写至 101.parameters[4]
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

    // 异常用例：MZ 的 101.parameters[4] 为真值非字符串 -> 退出码 2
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

    // 异常用例：孤立的 401 -> 退出码 2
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

    // 异常用例：孤立的 405 -> 退出码 2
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

    // 1. 内置提取与 file 规则冲突（`Skills.json` `[].name`）-> 退出码 2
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

    // 2. 内置提取与 code 规则冲突（`code = 401`、`parameter = 0`）-> 退出码 2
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

    // 3. 非法 extract-rules.toml 与 mv-dialogue.toml 拒绝校验 -> 退出码 2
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

    // 4. Windows 磁盘文件名大小写不匹配（`questentries.json` 与 `QuestEntries.json`）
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

    // 5. 同一终端字符串上的不重叠多匹配，以及 `code = 357` 的 `decode_json = true`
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

    // 6. 输出目录隔离校验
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

        // 对体积最小的双 package.json MV 样本，用译后 gameTitle 回写到 TempDir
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

    // LayoutRules 异常校验：命中 `decode_json = true` 单元时必须返回 `unsupported_layout_target`（退出码 2）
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

    // CollisionRegistry 异常校验（`extract_rule_overlap`，退出码 2）
    write_json(
        &game.join("data/Overlap.json"),
        &json!({ "s": "\"<a><b>hello</b></a>\"" }),
    );
    write_json(
        &game.join("data/Mixed.json"),
        &json!({ "s": "\"<a>foo</a> <b>bar</b>\"" }),
    );
    for bad_toml in [
        // 1. decode_json = true 下的重叠匹配区间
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
        // 2. 同一物理路径混用 decode_json = true 与 false（即使区间不重叠）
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
        // 3. 同一路径在 decode_json = true 下混用 pattern = None 与 pattern = Some(...)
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

    // 保持 gameTitle 为 Pending，同时翻译角色名称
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

    // 在头部插入新事件 id=10，将顺序重排为 [10, 3, 1, 2]，并修改 E2 原文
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

    // 校验 write_back 使用重排后更新的 locator_json.event_index 定位数组槽位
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

    // 干扰项 www/data/System.json（不含 js/rmmz_core.js、不含 System.json.advanced，且 101.parameters[4] 为空）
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
fn title_sync_supports_uppercase_skips_decoys_and_gracefully_degrades_with_warnings() {
    let tmp = TempDir::new().unwrap();
    let adapter = RpgMakerAdapter;

    // 1. 大写 <TITLE> + 注释/script/style/textarea/template 诱饵应正常同步，无告警
    {
        let game = tmp.path().join("uppercase_and_decoys");
        fs::create_dir_all(game.join("data")).unwrap();
        write_json(&game.join("data/System.json"), &minimal_system_json("Orig"));
        write_json(
            &game.join("package.json"),
            &json!({"name": "mz", "main": "index.html", "window": {"title": "Orig"}}),
        );
        fs::write(
            game.join("index.html"),
            concat!(
                "<!doctype html><html><head>",
                "<!-- <title>comment decoy</title> -->",
                "<script>var x = '<title>script decoy</title>';</script>",
                "<style>/* <title>style decoy</title> */</style>",
                "<textarea><title>textarea decoy</title></textarea>",
                "<template><template></template><title>template decoy</title></template>",
                "<TITLE>Orig</TITLE>",
                "</head><body></body></html>"
            ),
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

        let out_dir = tmp.path().join("uppercase_and_decoys_out");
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
        assert!(
            wb.warnings.is_empty(),
            "unexpected warnings: {:?}",
            wb.warnings
        );
        let out_html = fs::read_to_string(out_dir.join("index.html")).unwrap();
        assert!(out_html.contains("<TITLE>新标题</TITLE>"));
        assert!(out_html.contains("<!-- <title>comment decoy</title> -->"));
        assert!(out_html.contains("var x = '<title>script decoy</title>';"));
    }

    // 2. 缺失 <title>、多个有效 <title>、仅存在 <title2>/<titles>、或 package.json.main 异常：
    //    不再阻断 write-back，记录 warning 并优雅跳过 HTML 标题同步
    for (case_name, pkg_json, html_body) in [
        (
            "missing_title",
            json!({"name": "mz", "main": "index.html", "window": {"title": "Orig"}}),
            Some("<!doctype html><html><head></head><body></body></html>"),
        ),
        (
            "duplicate_titles",
            json!({"name": "mz", "main": "index.html", "window": {"title": "Orig"}}),
            Some("<!doctype html><html><head><title>A</title><TITLE>B</TITLE></head></html>"),
        ),
        (
            "bad_tag_title2",
            json!({"name": "mz", "main": "index.html", "window": {"title": "Orig"}}),
            Some("<!doctype html><html><head><title2>Orig</title2></head></html>"),
        ),
        (
            "missing_main_html",
            json!({"name": "mz", "main": "missing.html", "window": {"title": "Orig"}}),
            None,
        ),
        (
            "remote_main_url",
            json!({"name": "mz", "main": "https://example.com/index.html", "window": {"title": "Orig"}}),
            Some("<!doctype html><html><head><title>Orig</title></head></html>"),
        ),
    ] {
        let game = tmp.path().join(case_name);
        fs::create_dir_all(game.join("data")).unwrap();
        write_json(&game.join("data/System.json"), &minimal_system_json("Orig"));
        write_json(&game.join("package.json"), &pkg_json);
        if let Some(body) = html_body {
            fs::write(game.join("index.html"), body).unwrap();
        }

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
        let wb = adapter
            .write_back(WriteBackInput {
                source_root: &game,
                target_root: &out_dir,
                engine_flavor: Some(EngineFlavor::Mz),
                units: &resolved,
                adapter_config_json: "{}",
            })
            .unwrap();
        assert!(wb.roundtrip_verified, "case={case_name}");
        assert!(
            wb.warnings
                .iter()
                .any(|w| w.code == "title_sync_html_skipped"),
            "case={case_name} expected title_sync_html_skipped warning, got {:?}",
            wb.warnings
        );
        // System.json 与 package.json 仍然成功同步
        let out_sys: Value =
            serde_json::from_str(&fs::read_to_string(out_dir.join("data/System.json")).unwrap())
                .unwrap();
        assert_eq!(out_sys["gameTitle"], "新标题", "case={case_name}");
        let out_pkg: Value =
            serde_json::from_str(&fs::read_to_string(out_dir.join("package.json")).unwrap())
                .unwrap();
        assert_eq!(out_pkg["window"]["title"], "新标题", "case={case_name}");
        if let Some(body) = html_body {
            // 原 index.html 未被破坏
            assert_eq!(
                fs::read_to_string(out_dir.join("index.html")).unwrap(),
                body,
                "case={case_name}"
            );
        }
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
    assert!(wb.warnings.is_empty());

    let out_html = fs::read_to_string(out_dir.join("index.html")).unwrap();
    assert_eq!(
        out_html,
        "<!doctype html><html><head><title\r\n  lang=\"ja\">新标题</title></head><body></body></html>"
    );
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

    // 异常用例：仅有注释或 `var $plugins_backup` 而无实际 `var $plugins` 时，应返回退出码 2
    for bad_plugins in [
        "// var $plugins = [];\nvar $plugins_backup = [];\n",
        "/* var $plugins = []; */\nvar decoy = \"var $plugins = []\";\n",
    ] {
        let err = att::adapter::rpg_maker::parse_plugins_js_str(bad_plugins).unwrap_err();
        assert_eq!(err.exit_code(), 2);
        assert_eq!(err.error_code(), "invalid_plugins_js");
    }
}

#[test]
fn extract_rules_group_key_stable_across_insert_delete_reorder_and_multi_span() {
    let tmp = TempDir::new().unwrap();
    let game = tmp.path().join("stable_rules_game");
    fs::create_dir_all(game.join("data")).unwrap();
    fs::create_dir_all(game.join("js")).unwrap();
    write_json(&game.join("data/System.json"), &minimal_system_json("T"));
    write_json(
        &game.join("data/QuestEntries.json"),
        &json!([{"title": "最初のクエスト"}]),
    );
    write_json(
        &game.join("data/Multi.json"),
        &json!({"msg": "[A:甲原文] / [B:乙原文]"}),
    );
    write_json(
        &game.join("data/ExtraNew.json"),
        &json!({"label": "新追加ラベル"}),
    );
    write_json(
        &game.join("data/Map001.json"),
        &json!({
            "displayName": "",
            "events": [null, {"id": 1, "pages": [{"list": [
                {"code": 356, "indent": 0, "parameters": ["Notice ようこそ"]},
                {"code": 0, "indent": 0, "parameters": []}
            ]}]}]
        }),
    );
    fs::write(
        game.join("js/plugins.js"),
        "var $plugins = [\n{\"name\":\"QuestWindow\",\"status\":true,\"description\":\"\",\"parameters\":{\"title\":\"秘密の依頼\"}}\n];\n",
    )
    .unwrap();

    let rules_v1 = ExtractRules::parse_toml(
        r#"
version = 2

[[rule]]
file = 'QuestEntries.json'
path = '[].title'
role = 'title'

[[rule]]
file = 'Multi.json'
path = 'msg'
pattern = '\[A:(?<text>[^]]+)\]'

[[rule]]
file = 'Multi.json'
path = 'msg'
pattern = '\[B:(?<text>[^]]+)\]'

[[rule]]
plugin = 'QuestWindow'
path = 'title'
role = 'title'

[[rule]]
code = 356
parameter = 0
pattern = '\ANotice\s+(?<text>.+)\z'
role = 'message'
"#,
    )
    .unwrap()
    .to_json_value()
    .unwrap();

    let db_path = tmp.path().join("att.db");
    let mut db = Database::open_or_create(&db_path).unwrap();
    let proj = db
        .init_project(&InitProjectParams {
            name: "stable-rules".to_string(),
            adapter: AdapterKind::RpgMaker,
            engine_flavor: Some(EngineFlavor::Mv),
            source_lang: "ja".to_string(),
            target_lang: "zh-Hans".to_string(),
            source_root: game.to_string_lossy().into_owned(),
        })
        .unwrap();

    let adapter = RpgMakerAdapter;
    let ext1 = adapter
        .extract(&ExtractContext {
            source_root: &game,
            engine_flavor: Some(EngineFlavor::Mv),
            adapter_config_json: "{}",
            extract_rules_json: Some(&rules_v1),
            placeholder_rules: None,
        })
        .unwrap();
    assert!(ext1.warnings.is_empty(), "warnings: {:?}", ext1.warnings);

    // 确认任何规则 group_key 都不含 `rule:` 或 `:r<idx>:`
    let mut keys_before: BTreeMap<(String, String), String> = BTreeMap::new();
    for s in &ext1.scopes {
        for g in &s.groups {
            if g.units
                .iter()
                .any(|u| u.locator_json.get("kind").and_then(Value::as_str) == Some("rpgm_rule"))
            {
                assert!(
                    !g.group_key.starts_with("rule:")
                        && g.group_key.split(':').all(|seg| {
                            !(seg.starts_with('r')
                                && seg.len() > 1
                                && seg[1..].bytes().all(|b| b.is_ascii_digit()))
                        }),
                    "unexpected rule_index in group_key: {}",
                    g.group_key
                );
                keys_before.insert(
                    (s.scope_key.clone(), g.units[0].source_text.clone()),
                    g.group_key.clone(),
                );
            }
        }
    }
    assert_eq!(
        keys_before[&(
            "rpgm:data/QuestEntries.json".to_string(),
            "最初のクエスト".to_string()
        )],
        "file:i0.k5:title"
    );
    assert_eq!(
        keys_before[&("rpgm:js/plugins.js".to_string(), "秘密の依頼".to_string())],
        "plugin:QuestWindow:k5:title"
    );
    let multi_a_key = &keys_before[&("rpgm:data/Multi.json".to_string(), "甲原文".to_string())];
    let multi_b_key = &keys_before[&("rpgm:data/Multi.json".to_string(), "乙原文".to_string())];
    assert_ne!(multi_a_key, multi_b_key);
    assert!(multi_a_key.starts_with("file:k3:msg:pat:"));
    assert!(multi_b_key.starts_with("file:k3:msg:pat:"));

    db.reextract_ir(proj.project_id, &ext1.scopes, false)
        .unwrap();

    let all_before = db.load_resolved_units(proj.project_id).unwrap();
    let rule_units_before: Vec<_> = all_before
        .iter()
        .filter(|u| u.locator_json.get("kind").and_then(Value::as_str) == Some("rpgm_rule"))
        .collect();
    assert_eq!(rule_units_before.len(), 5);

    // 将前 3 条标记为 Translated，后 2 条标记为 Patched
    for u in &rule_units_before[..3] {
        db.apply_translation_outcomes(
            proj.project_id,
            &[UnitTranslationOutcome::Translated {
                unit_id: u.unit_id,
                translated_text: format!("译_{}", u.source_text),
                review_flags: vec![],
            }],
        )
        .unwrap();
    }
    for u in &rule_units_before[3..] {
        db.apply_patches(
            proj.project_id,
            &[PatchEntry {
                unit_id: u.unit_id,
                translated_text: format!("定稿_{}", u.source_text),
                expected_source_hash: None,
                clear_review_flags: false,
            }],
            false,
            &|_, _| Ok(()),
        )
        .unwrap();
    }

    // 在 plugins.js 头部插入新插件（偏移 plugin_index），并在 extract-rules.toml 头部插入新规则 + 颠倒既有规则顺序
    fs::write(
        game.join("js/plugins.js"),
        concat!(
            "var $plugins = [\n",
            "{\"name\":\"OtherPlugin\",\"status\":true,\"description\":\"\",\"parameters\":{}},\n",
            "{\"name\":\"QuestWindow\",\"status\":true,\"description\":\"\",\"parameters\":{\"title\":\"秘密の依頼\"}}\n",
            "];\n"
        ),
    )
    .unwrap();

    let rules_v2 = ExtractRules::parse_toml(
        r#"
version = 2

[[rule]]
file = 'ExtraNew.json'
path = 'label'
role = 'label'

[[rule]]
code = 356
parameter = 0
pattern = '\ANotice\s+(?<text>.+)\z'
role = 'message'

[[rule]]
plugin = 'QuestWindow'
path = 'title'
role = 'title'

[[rule]]
file = 'Multi.json'
path = 'msg'
pattern = '\[B:(?<text>[^]]+)\]'

[[rule]]
file = 'Multi.json'
path = 'msg'
pattern = '\[A:(?<text>[^]]+)\]'

[[rule]]
file = 'QuestEntries.json'
path = '[].title'
role = 'title'
"#,
    )
    .unwrap()
    .to_json_value()
    .unwrap();

    let ext2 = adapter
        .extract(&ExtractContext {
            source_root: &game,
            engine_flavor: Some(EngineFlavor::Mv),
            adapter_config_json: "{}",
            extract_rules_json: Some(&rules_v2),
            placeholder_rules: None,
        })
        .unwrap();
    let stats2 = db
        .reextract_ir(proj.project_id, &ext2.scopes, false)
        .unwrap();
    assert_eq!(stats2.deleted_units, 0);
    assert_eq!(stats2.inserted, 1);

    let all_after = db.load_resolved_units(proj.project_id).unwrap();
    for old_u in &rule_units_before {
        let found = all_after
            .iter()
            .find(|u| {
                u.scope_key == old_u.scope_key
                    && u.group_key == old_u.group_key
                    && u.unit_key == old_u.unit_key
            })
            .unwrap_or_else(|| {
                panic!(
                    "expected stable group_key `{}` in scope `{}`",
                    old_u.group_key, old_u.scope_key
                )
            });
        assert_eq!(found.unit_id, old_u.unit_id);
        assert!(matches!(
            found.status,
            UnitStatus::Translated | UnitStatus::Patched
        ));
    }
    // 校验 plugins.js 更新后的 plugin_index=1 可正常写回
    let out_dir = tmp.path().join("reordered_out");
    let wb = adapter
        .write_back(WriteBackInput {
            source_root: &game,
            target_root: &out_dir,
            engine_flavor: Some(EngineFlavor::Mv),
            units: &all_after,
            adapter_config_json: "{}",
        })
        .unwrap();
    assert!(wb.roundtrip_verified);
    let out_plugins = fs::read_to_string(out_dir.join("js/plugins.js")).unwrap();
    assert!(out_plugins.contains("定稿_秘密の依頼"));
    let out_multi: Value =
        serde_json::from_str(&fs::read_to_string(out_dir.join("data/Multi.json")).unwrap())
            .unwrap();
    assert_eq!(out_multi["msg"], "[A:译_甲原文] / [B:译_乙原文]");
}

#[test]
fn mz_and_mv_speaker_with_blank_401_preserves_401_and_per_line_templates() {
    let tmp = TempDir::new().unwrap();
    let adapter = RpgMakerAdapter;

    // 1. MZ: 101 有说话人但后续 401 全空白 + 多行 401/405 保留各自原行 indent 与未知字段
    let mz_game = tmp.path().join("mz_blank_401");
    fs::create_dir_all(mz_game.join("data")).unwrap();
    write_json(&mz_game.join("data/System.json"), &minimal_system_json("T"));
    write_json(
        &mz_game.join("data/Map001.json"),
        &json!({
            "displayName": "",
            "events": [null, {"id": 1, "pages": [{"list": [
                {"code": 101, "indent": 0, "parameters": ["", 0, 0, 2, "アリス"]},
                {"code": 401, "indent": 1, "parameters": [""], "meta": "blank0"},
                {"code": 401, "indent": 2, "parameters": ["   "], "meta": "blank1"},
                {"code": 101, "indent": 0, "parameters": ["", 0, 0, 2, ""]},
                {"code": 401, "indent": 1, "parameters": ["一行目"], "meta": "L0"},
                {"code": 401, "indent": 3, "parameters": ["二行目"], "meta": "L1"},
                {"code": 105, "indent": 0, "parameters": [2, false]},
                {"code": 405, "indent": 1, "parameters": ["巻物1"], "smeta": "S0"},
                {"code": 405, "indent": 4, "parameters": ["巻物2"], "smeta": "S1"},
                {"code": 0, "indent": 0, "parameters": []}
            ]}]}]
        }),
    );

    let mz_ext = adapter
        .extract(&ExtractContext {
            source_root: &mz_game,
            engine_flavor: Some(EngineFlavor::Mz),
            adapter_config_json: "{}",
            extract_rules_json: None,
            placeholder_rules: None,
        })
        .unwrap();
    let mz_resolved: Vec<ResolvedUnit> = mz_ext
        .scopes
        .iter()
        .flat_map(|s| {
            s.groups.iter().flat_map(move |g| {
                g.units.iter().map(move |u| {
                    let (status, final_text) = match u.source_text.as_str() {
                        "アリス" => (UnitStatus::Translated, "爱丽丝".to_string()),
                        "一行目\n二行目" => {
                            (UnitStatus::Translated, "第一行\n第二行\n第三行".to_string())
                        }
                        "巻物1\n巻物2" => (UnitStatus::Translated, "滚1\n滚2\n滚3".to_string()),
                        other => (UnitStatus::Pending, other.to_string()),
                    };
                    ResolvedUnit {
                        unit_id: 1,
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
                    }
                })
            })
        })
        .collect();

    let mz_out = tmp.path().join("mz_blank_401_out");
    let wb = adapter
        .write_back(WriteBackInput {
            source_root: &mz_game,
            target_root: &mz_out,
            engine_flavor: Some(EngineFlavor::Mz),
            units: &mz_resolved,
            adapter_config_json: "{}",
        })
        .unwrap();
    assert!(wb.roundtrip_verified);

    let out_mz_map: Value =
        serde_json::from_str(&fs::read_to_string(mz_out.join("data/Map001.json")).unwrap())
            .unwrap();
    let list = out_mz_map["events"][1]["pages"][0]["list"]
        .as_array()
        .unwrap();
    // 原空 401 指令完整保留（未被删除）
    assert_eq!(list[0]["code"], 101);
    assert_eq!(list[0]["parameters"][4], "爱丽丝");
    assert_eq!(list[1]["code"], 401);
    assert_eq!(list[1]["indent"], 1);
    assert_eq!(list[1]["parameters"][0], "");
    assert_eq!(list[1]["meta"], "blank0");
    assert_eq!(list[2]["code"], 401);
    assert_eq!(list[2]["indent"], 2);
    assert_eq!(list[2]["parameters"][0], "   ");
    assert_eq!(list[2]["meta"], "blank1");

    // 401 按行索引克隆对应原行模板，超出行回退首条模板
    assert_eq!(list[3]["code"], 101);
    assert_eq!(list[4]["parameters"][0], "第一行");
    assert_eq!(list[4]["indent"], 1);
    assert_eq!(list[4]["meta"], "L0");
    assert_eq!(list[5]["parameters"][0], "第二行");
    assert_eq!(list[5]["indent"], 3);
    assert_eq!(list[5]["meta"], "L1");
    assert_eq!(list[6]["parameters"][0], "第三行");
    assert_eq!(list[6]["indent"], 1);
    assert_eq!(list[6]["meta"], "L0");

    // 405 按行索引克隆对应原行模板，超出行回退首条模板
    assert_eq!(list[7]["code"], 105);
    assert_eq!(list[8]["parameters"][0], "滚1");
    assert_eq!(list[8]["indent"], 1);
    assert_eq!(list[8]["smeta"], "S0");
    assert_eq!(list[9]["parameters"][0], "滚2");
    assert_eq!(list[9]["indent"], 4);
    assert_eq!(list[9]["smeta"], "S1");
    assert_eq!(list[10]["parameters"][0], "滚3");
    assert_eq!(list[10]["indent"], 1);
    assert_eq!(list[10]["smeta"], "S0");

    // 2. MV mv_regex 首行纯说话人后接空 401：写回第 1 行说话人并原样保留第 2..N 条空 401
    let mv_game = tmp.path().join("mv_blank_401");
    fs::create_dir_all(mv_game.join("data")).unwrap();
    write_json(&mv_game.join("data/System.json"), &minimal_system_json("T"));
    write_json(
        &mv_game.join("data/Map001.json"),
        &json!({
            "displayName": "",
            "events": [null, {"id": 1, "pages": [{"list": [
                {"code": 101, "indent": 0, "parameters": ["", 0, 0, 2]},
                {"code": 401, "indent": 1, "parameters": ["\\N<アリス>"], "tag": "spk"},
                {"code": 401, "indent": 2, "parameters": [""], "tag": "e1"},
                {"code": 401, "indent": 3, "parameters": ["   "], "tag": "e2"},
                {"code": 0, "indent": 0, "parameters": []}
            ]}]}]
        }),
    );

    let mv_dialogue = MvDialogueRules::parse_toml(
        "version = 2\n[[rule]]\npattern = '\\A\\\\N<(?<speaker>[^>]*)>'\n",
    )
    .unwrap();
    let mv_cfg = serde_json::json!({ "mv_dialogue": mv_dialogue }).to_string();
    let mv_ext = adapter
        .extract(&ExtractContext {
            source_root: &mv_game,
            engine_flavor: Some(EngineFlavor::Mv),
            adapter_config_json: &mv_cfg,
            extract_rules_json: None,
            placeholder_rules: None,
        })
        .unwrap();
    let mv_resolved: Vec<ResolvedUnit> = mv_ext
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

    let mv_out = tmp.path().join("mv_blank_401_out");
    let wb_mv = adapter
        .write_back(WriteBackInput {
            source_root: &mv_game,
            target_root: &mv_out,
            engine_flavor: Some(EngineFlavor::Mv),
            units: &mv_resolved,
            adapter_config_json: &mv_cfg,
        })
        .unwrap();
    assert!(wb_mv.roundtrip_verified);

    let out_mv_map: Value =
        serde_json::from_str(&fs::read_to_string(mv_out.join("data/Map001.json")).unwrap())
            .unwrap();
    let mv_list = out_mv_map["events"][1]["pages"][0]["list"]
        .as_array()
        .unwrap();
    assert_eq!(mv_list.len(), 5);
    assert_eq!(mv_list[1]["parameters"][0], "\\N<爱丽丝>");
    assert_eq!(mv_list[1]["indent"], 1);
    assert_eq!(mv_list[1]["tag"], "spk");
    assert_eq!(mv_list[2]["parameters"][0], "");
    assert_eq!(mv_list[2]["indent"], 2);
    assert_eq!(mv_list[2]["tag"], "e1");
    assert_eq!(mv_list[3]["parameters"][0], "   ");
    assert_eq!(mv_list[3]["indent"], 3);
    assert_eq!(mv_list[3]["tag"], "e2");
}

#[test]
fn write_back_incremental_preserves_existing_static_assets_and_unmodified_data() {
    let tmp = TempDir::new().unwrap();
    let src = tmp.path().join("src_game");
    fs::create_dir_all(src.join("data")).unwrap();
    fs::create_dir_all(src.join("fonts")).unwrap();
    fs::create_dir_all(src.join("css")).unwrap();
    fs::create_dir_all(src.join("js/plugins")).unwrap();
    fs::create_dir_all(src.join("audio/bgm")).unwrap();

    write_json(&src.join("data/System.json"), &minimal_system_json("原題"));
    write_json(
        &src.join("data/Actors.json"),
        &json!([null, {"id": 1, "name": "アリス", "nickname": "", "profile": ""}]),
    );
    write_json(
        &src.join("data/Map001.json"),
        &json!({
            "displayName": "街",
            "events": [null, {"id": 1, "pages": [{"list": [
                {"code": 101, "indent": 0, "parameters": ["", 0, 0, 2, ""]},
                {"code": 401, "indent": 0, "parameters": ["こんにちは"]},
                {"code": 0, "indent": 0, "parameters": []}
            ]}]}]
        }),
    );
    fs::write(src.join("fonts/mplus.ttf"), b"ORIG_FONT").unwrap();
    fs::write(src.join("css/game.css"), "/* orig css */").unwrap();
    fs::write(src.join("js/plugins/Custom.js"), "// orig plugin").unwrap();
    fs::write(src.join("audio/bgm/theme.ogg"), b"ORIG_AUDIO").unwrap();

    let adapter = RpgMakerAdapter;
    let ext = adapter
        .extract(&ExtractContext {
            source_root: &src,
            engine_flavor: Some(EngineFlavor::Mz),
            adapter_config_json: "{}",
            extract_rules_json: None,
            placeholder_rules: None,
        })
        .unwrap();

    let make_resolved = |translate_map: bool| -> Vec<ResolvedUnit> {
        ext.scopes
            .iter()
            .flat_map(|s| {
                s.groups.iter().flat_map(move |g| {
                    g.units.iter().map(move |u| {
                        let is_target = translate_map
                            && s.scope_key == "rpgm:data/Map001.json"
                            && u.source_text == "こんにちは";
                        ResolvedUnit {
                            unit_id: 1,
                            scope_key: s.scope_key.clone(),
                            source_file: s.source_file.clone(),
                            group_key: g.group_key.clone(),
                            unit_key: u.unit_key.clone(),
                            kind: g.kind,
                            role: u.role,
                            status: if is_target {
                                UnitStatus::Translated
                            } else {
                                UnitStatus::Pending
                            },
                            source_text: u.source_text.clone(),
                            final_text: if is_target {
                                "你好世界".to_string()
                            } else {
                                u.source_text.clone()
                            },
                            review_flags: vec![],
                            locator_json: u.locator_json.clone(),
                        }
                    })
                })
            })
            .collect()
    };

    // 第 1 次写回空目录：完整输出可运行副本
    let out_dir = tmp.path().join("out_game");
    let wb1 = adapter
        .write_back(WriteBackInput {
            source_root: &src,
            target_root: &out_dir,
            engine_flavor: Some(EngineFlavor::Mz),
            units: &make_resolved(false),
            adapter_config_json: "{}",
        })
        .unwrap();
    assert!(wb1.roundtrip_verified);
    assert!(wb1.files_copied >= 4);
    assert!(out_dir.join("data/Actors.json").is_file());
    assert!(out_dir.join("fonts/mplus.ttf").is_file());

    // 在目标目录替换字体/CSS/插件，并对未翻的 data/Actors.json 写入标记字段
    fs::write(out_dir.join("fonts/mplus.ttf"), b"CUSTOM_ZH_FONT").unwrap();
    fs::write(out_dir.join("css/game.css"), "/* custom zh css */").unwrap();
    fs::write(out_dir.join("js/plugins/Custom.js"), "// patched plugin").unwrap();
    fs::write(out_dir.join("js/plugins/ATT_NamePlate.js"), "// nameplate").unwrap();
    write_json(
        &out_dir.join("data/Actors.json"),
        &json!([null, {"id": 1, "name": "アリス", "custom_preserve": true}]),
    );

    // 第 2 次写回（仅 Map001.json 有 Translated 改动）
    let wb2 = adapter
        .write_back(WriteBackInput {
            source_root: &src,
            target_root: &out_dir,
            engine_flavor: Some(EngineFlavor::Mz),
            units: &make_resolved(true),
            adapter_config_json: "{}",
        })
        .unwrap();
    assert!(wb2.roundtrip_verified);
    assert_eq!(wb2.files_copied, 0);
    assert_eq!(wb2.files_written, 1);

    // 已有静态资产与无改动的 data/Actors.json 均未被覆盖
    assert_eq!(
        fs::read(out_dir.join("fonts/mplus.ttf")).unwrap(),
        b"CUSTOM_ZH_FONT"
    );
    assert_eq!(
        fs::read_to_string(out_dir.join("css/game.css")).unwrap(),
        "/* custom zh css */"
    );
    assert_eq!(
        fs::read_to_string(out_dir.join("js/plugins/Custom.js")).unwrap(),
        "// patched plugin"
    );
    assert_eq!(
        fs::read_to_string(out_dir.join("js/plugins/ATT_NamePlate.js")).unwrap(),
        "// nameplate"
    );
    let out_actors: Value =
        serde_json::from_str(&fs::read_to_string(out_dir.join("data/Actors.json")).unwrap())
            .unwrap();
    assert_eq!(out_actors[1]["custom_preserve"], true);

    // 有改动的 data/Map001.json 正确更新
    let out_map: Value =
        serde_json::from_str(&fs::read_to_string(out_dir.join("data/Map001.json")).unwrap())
            .unwrap();
    assert_eq!(
        out_map["events"][1]["pages"][0]["list"][1]["parameters"][0],
        "你好世界"
    );
}

#[test]
fn rpgm_write_back_rejects_source_text_and_structure_mismatch() {
    let tmp = TempDir::new().unwrap();
    let adapter = RpgMakerAdapter;

    let build_base_game = |dir: &Path| {
        fs::create_dir_all(dir.join("data")).unwrap();
        fs::create_dir_all(dir.join("js")).unwrap();
        write_json(
            &dir.join("data/System.json"),
            &minimal_system_json("元の題"),
        );
        write_json(
            &dir.join("data/Actors.json"),
            &json!([null, {"id": 1, "name": "アリス", "nickname": "", "profile": ""}]),
        );
        write_json(
            &dir.join("data/Multi.json"),
            &json!({"msg": "[A:甲] and [B:乙]"}),
        );
        write_json(
            &dir.join("data/Map001.json"),
            &json!({
                "displayName": "街",
                "events": [null, {"id": 1, "pages": [{"list": [
                    {"code": 101, "indent": 0, "parameters": ["", 0, 0, 2, "アリス"]},
                    {"code": 401, "indent": 0, "parameters": ["こんにちは"]},
                    {"code": 102, "indent": 0, "parameters": [["はい", "いいえ"], 0]},
                    {"code": 105, "indent": 0, "parameters": [2, false]},
                    {"code": 405, "indent": 0, "parameters": ["スクロール"]},
                    {"code": 320, "indent": 0, "parameters": [1, "新名"]},
                    {"code": 356, "indent": 0, "parameters": ["Notice 通知"]},
                    {"code": 0, "indent": 0, "parameters": []}
                ]}]}]
            }),
        );
        fs::write(
            dir.join("js/plugins.js"),
            "var $plugins = [\n{\"name\":\"PlugA\",\"status\":true,\"description\":\"\",\"parameters\":{\"title\":\"案内\"}}\n];\n",
        )
        .unwrap();
    };

    let rules = ExtractRules::parse_toml(
        r#"
version = 2
[[rule]]
file = 'Multi.json'
path = 'msg'
pattern = '\[A:(?<text>[^]]+)\]'
[[rule]]
plugin = 'PlugA'
path = 'title'
[[rule]]
code = 356
parameter = 0
pattern = '\ANotice\s+(?<text>.+)\z'
"#,
    )
    .unwrap()
    .to_json_value()
    .unwrap();

    type TamperCase = (&'static str, fn(&Path));
    let tamper_cases: Vec<TamperCase> = vec![
        ("db_text_changed", |d| {
            write_json(
                &d.join("data/Actors.json"),
                &json!([null, {"id": 1, "name": "ボブ", "nickname": "", "profile": ""}]),
            );
        }),
        ("system_text_changed", |d| {
            write_json(&d.join("data/System.json"), &minimal_system_json("別の題"));
        }),
        ("event_401_code_changed", |d| {
            let mut map: Value =
                serde_json::from_str(&fs::read_to_string(d.join("data/Map001.json")).unwrap())
                    .unwrap();
            map["events"][1]["pages"][0]["list"][1]["code"] = json!(108);
            write_json(&d.join("data/Map001.json"), &map);
        }),
        ("event_401_extra_line_added", |d| {
            let mut map: Value =
                serde_json::from_str(&fs::read_to_string(d.join("data/Map001.json")).unwrap())
                    .unwrap();
            map["events"][1]["pages"][0]["list"]
                .as_array_mut()
                .unwrap()
                .insert(
                    2,
                    json!({"code": 401, "indent": 0, "parameters": ["追加行"]}),
                );
            write_json(&d.join("data/Map001.json"), &map);
        }),
        ("event_102_text_changed", |d| {
            let mut map: Value =
                serde_json::from_str(&fs::read_to_string(d.join("data/Map001.json")).unwrap())
                    .unwrap();
            map["events"][1]["pages"][0]["list"][2]["parameters"][0][0] = json!("変更");
            write_json(&d.join("data/Map001.json"), &map);
        }),
        ("event_405_text_changed", |d| {
            let mut map: Value =
                serde_json::from_str(&fs::read_to_string(d.join("data/Map001.json")).unwrap())
                    .unwrap();
            map["events"][1]["pages"][0]["list"][4]["parameters"][0] = json!("改変");
            write_json(&d.join("data/Map001.json"), &map);
        }),
        ("event_320_code_changed", |d| {
            let mut map: Value =
                serde_json::from_str(&fs::read_to_string(d.join("data/Map001.json")).unwrap())
                    .unwrap();
            map["events"][1]["pages"][0]["list"][5]["code"] = json!(324);
            write_json(&d.join("data/Map001.json"), &map);
        }),
        ("plugin_name_mismatch", |d| {
            fs::write(
                d.join("js/plugins.js"),
                "var $plugins = [\n{\"name\":\"PlugB\",\"status\":true,\"description\":\"\",\"parameters\":{\"title\":\"案内\"}}\n];\n",
            )
            .unwrap();
        }),
        ("rule_span_source_changed", |d| {
            write_json(
                &d.join("data/Multi.json"),
                &json!({"msg": "[A:丙] and [B:乙]"}),
            );
        }),
        ("code_rule_cmd_code_changed", |d| {
            let mut map: Value =
                serde_json::from_str(&fs::read_to_string(d.join("data/Map001.json")).unwrap())
                    .unwrap();
            map["events"][1]["pages"][0]["list"][6]["code"] = json!(108);
            write_json(&d.join("data/Map001.json"), &map);
        }),
    ];

    for (case_name, tamper) in tamper_cases {
        let game = tmp.path().join(case_name);
        build_base_game(&game);

        let ext = adapter
            .extract(&ExtractContext {
                source_root: &game,
                engine_flavor: Some(EngineFlavor::Mz),
                adapter_config_json: "{}",
                extract_rules_json: Some(&rules),
                placeholder_rules: None,
            })
            .unwrap();
        let resolved: Vec<ResolvedUnit> = ext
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
                        status: UnitStatus::Translated,
                        source_text: u.source_text.clone(),
                        final_text: format!("ZH_{}", u.source_text),
                        review_flags: vec![],
                        locator_json: u.locator_json.clone(),
                    })
                })
            })
            .collect();

        tamper(&game);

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
            "write_back_source_mismatch",
            "case={case_name}, err={err}"
        );
        assert!(
            !out_dir.exists(),
            "case={case_name}: target_root must not be created when source verification fails"
        );
    }
}

#[test]
fn rpgm_tolerant_mixed_code_params_and_lazy_plugins_js() {
    let tmp = TempDir::new().unwrap();
    let adapter = RpgMakerAdapter;

    // 1. 无 plugin 规则时，即使 js/plugins.js 语法破损也不阻断提取
    let game = tmp.path().join("tolerant_game");
    fs::create_dir_all(game.join("data")).unwrap();
    fs::create_dir_all(game.join("js")).unwrap();
    write_json(&game.join("data/System.json"), &minimal_system_json("T"));
    fs::write(game.join("js/plugins.js"), "CORRUPTED NOT JS {{{{[").unwrap();
    write_json(
        &game.join("data/Map001.json"),
        &json!({
            "displayName": "",
            "events": [null, {"id": 1, "pages": [{"list": [
                {"code": 122, "indent": 0, "parameters": [1, 1, 0, 0, 42]},
                {"code": 122, "indent": 0, "parameters": [1, 1, 0, 0, true]},
                {"code": 122, "indent": 0, "parameters": [1, 1, 0, 0, [1, 2]]},
                {"code": 122, "indent": 0, "parameters": [1, 1, 0, 0, {"k": 1}]},
                {"code": 122, "indent": 0, "parameters": [1, 1, 0, 4, "挨拶"]},
                {"code": 111, "indent": 0, "parameters": [1, 1, 0, 100]},
                {"code": 111, "indent": 0, "parameters": [12, 0, 0, "秘密鍵"]},
                {"code": 357, "indent": 0, "parameters": ["PlugA", "Show", "", {"msg": "こんにちは"}]},
                {"code": 357, "indent": 0, "parameters": ["PlugB", "Num", "", {"msg": 123}]},
                {"code": 357, "indent": 0, "parameters": ["PlugC", "Arr", "", {"msg": ["x"]}]},
                {"code": 357, "indent": 0, "parameters": ["PlugD", "Bad", "", 999]},
                {"code": 357, "indent": 0, "parameters": ["PlugE", "Other", "", {"other": "ok"}]},
                {"code": 0, "indent": 0, "parameters": []}
            ]}]}]
        }),
    );

    let code_rules = ExtractRules::parse_toml(
        r#"
version = 2
[[rule]]
code = 122
parameter = 4
[[rule]]
code = 111
parameter = 3
[[rule]]
code = 357
parameter = 3
path = 'msg'
"#,
    )
    .unwrap()
    .to_json_value()
    .unwrap();

    let ext = adapter
        .extract(&ExtractContext {
            source_root: &game,
            engine_flavor: Some(EngineFlavor::Mz),
            adapter_config_json: "{}",
            extract_rules_json: Some(&code_rules),
            placeholder_rules: None,
        })
        .unwrap();

    let extracted_texts: Vec<&str> = ext
        .scopes
        .iter()
        .filter(|s| s.scope_key == "rpgm:data/Map001.json")
        .flat_map(|s| s.groups.iter().flat_map(|g| g.units.iter()))
        .map(|u| u.source_text.as_str())
        .collect();
    assert_eq!(extracted_texts, vec!["挨拶", "秘密鍵", "こんにちは"]);
    assert!(
        ext.warnings
            .iter()
            .filter(|w| w.code == "code_rule_non_string_skipped")
            .count()
            == 3,
        "expected 3 code_rule_non_string_skipped warnings, got {:?}",
        ext.warnings
    );

    // 2. 存在 plugin 规则时，允许已禁用或未命中插件的 parameters 缺失/非对象；仅对命中且启用的插件强校验
    fs::write(
        game.join("js/plugins.js"),
        concat!(
            "var $plugins = [\n",
            "{\"name\":\"DisabledNoParams\",\"status\":false,\"description\":\"\"},\n",
            "{\"name\":\"UnmatchedNullParams\",\"status\":true,\"description\":\"\",\"parameters\":null},\n",
            "{\"name\":\"ActiveTarget\",\"status\":true,\"description\":\"\",\"parameters\":{\"title\":\"有効プラグイン\"}}\n",
            "];\n"
        ),
    )
    .unwrap();
    let plugin_rule = ExtractRules::parse_toml(
        "version = 2\n[[rule]]\nplugin = 'ActiveTarget'\npath = 'title'\n",
    )
    .unwrap()
    .to_json_value()
    .unwrap();
    let ext_plug = adapter
        .extract(&ExtractContext {
            source_root: &game,
            engine_flavor: Some(EngineFlavor::Mz),
            adapter_config_json: "{}",
            extract_rules_json: Some(&plugin_rule),
            placeholder_rules: None,
        })
        .unwrap();
    let plug_scope = ext_plug
        .scopes
        .iter()
        .find(|s| s.scope_key == "rpgm:js/plugins.js")
        .unwrap();
    assert_eq!(plug_scope.groups[0].units[0].source_text, "有効プラグイン");

    // 对启用且被规则命中的插件，若 parameters 为 null 则仍报错 invalid_plugins_js
    let bad_plugin_rule = ExtractRules::parse_toml(
        "version = 2\n[[rule]]\nplugin = 'UnmatchedNullParams'\npath = 'title'\n",
    )
    .unwrap()
    .to_json_value()
    .unwrap();
    let err = adapter
        .extract(&ExtractContext {
            source_root: &game,
            engine_flavor: Some(EngineFlavor::Mz),
            adapter_config_json: "{}",
            extract_rules_json: Some(&bad_plugin_rule),
            placeholder_rules: None,
        })
        .unwrap_err();
    assert_eq!(err.exit_code(), 2);
    assert_eq!(err.error_code(), "invalid_plugins_js");
}

#[test]
fn rpgm_rule_control_contract_inheritance_and_extract_warnings() {
    let tmp = TempDir::new().unwrap();
    let game = tmp.path().join("contract_and_warnings");
    fs::create_dir_all(game.join("data")).unwrap();
    fs::create_dir_all(game.join("js")).unwrap();
    write_json(&game.join("data/System.json"), &minimal_system_json("T"));
    // 非规范地图 Map000.json 不走内置提取，可通过 file 规则命中标准事件指令验证控制符契约继承
    write_json(
        &game.join("data/Map000.json"),
        &json!({
            "displayName": "",
            "events": [null, {"id": 1, "pages": [{"list": [
                {"code": 101, "indent": 0, "parameters": ["", 0, 0, 2, "\\N[1]"]},
                {"code": 401, "indent": 0, "parameters": ["\\C[1]勇者\\."]},
                {"code": 102, "indent": 0, "parameters": [["\\C[2]はい"], 0]},
                {"code": 105, "indent": 0, "parameters": [2, false]},
                {"code": 405, "indent": 0, "parameters": ["\\I[5]巻物"]},
                {"code": 320, "indent": 0, "parameters": [1, "\\N[2]"]},
                {"code": 325, "indent": 0, "parameters": [1, "\\C[3]紹介"]},
                {"code": 0, "indent": 0, "parameters": []}
            ]}]}]
        }),
    );
    write_json(
        &game.join("data/Map001.json"),
        &json!({
            "displayName": "",
            "events": [null, {"id": 1, "pages": [{"list": [
                {"code": 101, "indent": 0, "parameters": ["", 0, 0, 2]},
                {"code": 401, "indent": 0, "parameters": ["普通の台詞"]},
                {"code": 0, "indent": 0, "parameters": []}
            ]}]}]
        }),
    );
    fs::write(
        game.join("js/plugins.js"),
        "var $plugins = [\n{\"name\":\"OffPlugin\",\"status\":false,\"description\":\"\",\"parameters\":{\"title\":\"オフ\"}}\n];\n",
    )
    .unwrap();

    let rules_mz = ExtractRules::parse_toml(
        r#"
version = 2
[[rule]]
file = 'Map000.json'
path = 'events[].pages[].list[0].parameters[4]'
[[rule]]
file = 'Map000.json'
path = 'events[].pages[].list[1].parameters[0]'
[[rule]]
file = 'Map000.json'
path = 'events[].pages[].list[2].parameters[0][]'
[[rule]]
file = 'Map000.json'
path = 'events[].pages[].list[4].parameters[0]'
[[rule]]
file = 'Map000.json'
path = 'events[].pages[].list[5].parameters[1]'
[[rule]]
file = 'Map000.json'
path = 'events[].pages[].list[6].parameters[1]'
[[rule]]
file = 'MissingCustom.json'
path = 'title'
[[rule]]
plugin = 'OffPlugin'
path = 'title'
[[rule]]
code = 999
parameter = 0
"#,
    )
    .unwrap()
    .to_json_value()
    .unwrap();

    let adapter = RpgMakerAdapter;
    let ext_mz = adapter
        .extract(&ExtractContext {
            source_root: &game,
            engine_flavor: Some(EngineFlavor::Mz),
            adapter_config_json: "{}",
            extract_rules_json: Some(&rules_mz),
            placeholder_rules: None,
        })
        .unwrap();

    let map0_scope = ext_mz
        .scopes
        .iter()
        .find(|s| s.scope_key == "rpgm:data/Map000.json")
        .unwrap();
    let find_unit = |src: &str| {
        map0_scope
            .groups
            .iter()
            .flat_map(|g| g.units.iter())
            .find(|u| u.source_text == src)
            .unwrap()
    };

    assert_eq!(
        find_unit("\\N[1]").locator_json["consumer"],
        "extended_text"
    );
    assert_eq!(
        find_unit("\\C[1]勇者\\.").locator_json["consumer"],
        "message_text"
    );
    assert_eq!(
        find_unit("\\C[2]はい").locator_json["consumer"],
        "extended_text"
    );
    assert_eq!(
        find_unit("\\I[5]巻物").locator_json["consumer"],
        "extended_text"
    );
    assert_eq!(find_unit("\\N[2]").locator_json["consumer"], "message_text");
    assert_eq!(
        find_unit("\\C[3]紹介").locator_json["consumer"],
        "extended_text"
    );

    // 验证与 placeholders.rs:838-854 接通：401 的 \C[1] 和 \. 都被正确编译为受保护占位符
    let u_401 = find_unit("\\C[1]勇者\\.");
    let compiled = compile_protected_spans_with_context(
        AdapterKind::RpgMaker,
        u_401,
        &map0_scope.scope_key,
        GroupKind::Database,
        None,
        None,
        Some(EngineFlavor::Mz),
    )
    .unwrap();
    assert_eq!(compiled.spans.len(), 2);
    assert!(compiled.masked_source.contains("⟪c1⟫"));
    assert!(compiled.masked_source.contains("⟪c2⟫"));

    // 验证各类提取告警全部上报
    assert!(
        ext_mz
            .warnings
            .iter()
            .any(|w| w.code == "missing_rule_target_file"),
        "warnings: {:?}",
        ext_mz.warnings
    );
    assert!(
        ext_mz
            .warnings
            .iter()
            .any(|w| w.code == "disabled_plugin_skipped"),
        "warnings: {:?}",
        ext_mz.warnings
    );
    assert!(
        ext_mz
            .warnings
            .iter()
            .any(|w| w.code == "extract_rule_zero_matches"),
        "warnings: {:?}",
        ext_mz.warnings
    );

    // MV 对话规则零捕获告警
    let mv_dlg = MvDialogueRules::parse_toml(
        "version = 2\n[[rule]]\npattern = '\\A【(?<speaker>[^】]+)】'\n",
    )
    .unwrap();
    let mv_cfg = serde_json::json!({ "mv_dialogue": mv_dlg }).to_string();
    let ext_mv = adapter
        .extract(&ExtractContext {
            source_root: &game,
            engine_flavor: Some(EngineFlavor::Mv),
            adapter_config_json: &mv_cfg,
            extract_rules_json: None,
            placeholder_rules: None,
        })
        .unwrap();
    assert!(
        ext_mv
            .warnings
            .iter()
            .any(|w| w.code == "mv_dialogue_rule_zero_matches"),
        "warnings: {:?}",
        ext_mv.warnings
    );
}

#[test]
fn rpgm_rule_non_standard_targets_keep_default_builtin_control_protection() {
    let tmp = TempDir::new().unwrap();
    let game = tmp.path().join("plugin_and_custom_controls");
    fs::create_dir_all(game.join("data")).unwrap();
    fs::create_dir_all(game.join("js")).unwrap();
    write_json(&game.join("data/System.json"), &minimal_system_json("T"));
    write_json(
        &game.join("data/Actors.json"),
        &json!([null, {"id": 1, "name": "アリス", "nickname": "", "profile": "", "note": "<tag:\\C[2]>"}]),
    );
    write_json(
        &game.join("data/Quests.json"),
        &json!([{"desc": "\\C[2]討伐\\V[1]体"}]),
    );
    write_json(
        &game.join("data/Map001.json"),
        &json!({
            "displayName": "",
            "events": [null, {"id": 1, "pages": [{"list": [
                {"code": 356, "indent": 0, "parameters": ["D_TEXT \\C[2]勇者\\N[1]"]},
                {"code": 357, "indent": 0, "parameters": ["QuestPlug", "Show", "", {"msg": "\\I[5]報酬\\V[2]G"}]},
                {"code": 0, "indent": 0, "parameters": []}
            ]}]}]
        }),
    );
    fs::write(
        game.join("js/plugins.js"),
        r#"var $plugins = [
{"name":"BannerPlug","status":true,"description":"","parameters":{"banner":"\\C[3]告知\\V[9]"}}
];
"#,
    )
    .unwrap();

    let rules = ExtractRules::parse_toml(
        r#"
version = 2
[[rule]]
file = 'Quests.json'
path = '[].desc'
[[rule]]
plugin = 'BannerPlug'
path = 'banner'
[[rule]]
code = 356
parameter = 0
pattern = '\AD_TEXT\s+(?<text>.+)\z'
[[rule]]
code = 357
parameter = 3
path = 'msg'
[[rule]]
file = 'Actors.json'
path = '[].note'
"#,
    )
    .unwrap()
    .to_json_value()
    .unwrap();

    let adapter = RpgMakerAdapter;
    let ext = adapter
        .extract(&ExtractContext {
            source_root: &game,
            engine_flavor: Some(EngineFlavor::Mz),
            adapter_config_json: "{}",
            extract_rules_json: Some(&rules),
            placeholder_rules: None,
        })
        .unwrap();

    let find_rule_unit = |scope_key: &str, src: &str| {
        let scope = ext
            .scopes
            .iter()
            .find(|s| s.scope_key == scope_key)
            .unwrap();
        let (group, unit) = scope
            .groups
            .iter()
            .flat_map(|g| g.units.iter().map(move |u| (g, u)))
            .find(|(_, u)| u.source_text == src)
            .unwrap();
        (scope, group, unit)
    };

    // 自定义 JSON、js/plugins.js 与 code=356/357 不写 `consumer`，默认受内置控制符保护
    for (scope_key, src) in [
        ("rpgm:data/Quests.json", "\\C[2]討伐\\V[1]体"),
        ("rpgm:js/plugins.js", "\\C[3]告知\\V[9]"),
        ("rpgm:data/Map001.json", "\\C[2]勇者\\N[1]"),
        ("rpgm:data/Map001.json", "\\I[5]報酬\\V[2]G"),
    ] {
        let (scope, group, unit) = find_rule_unit(scope_key, src);
        assert!(
            unit.locator_json.get("consumer").is_none(),
            "expected omitted consumer for {scope_key} ({src}), got {}",
            unit.locator_json
        );
        let compiled = compile_protected_spans_with_context(
            AdapterKind::RpgMaker,
            unit,
            &scope.scope_key,
            group.kind,
            None,
            None,
            Some(EngineFlavor::Mz),
        )
        .unwrap();
        assert_eq!(
            compiled.spans.len(),
            2,
            "expected 2 builtin control spans for {scope_key} ({src}), got {:?}",
            compiled.spans
        );
    }

    // 已知标准纯文本槽 Actors.note 显式写入 `consumer = "plain_text"`，不误保护 `\C[2]`
    let (actors_scope, actors_group, note_unit) =
        find_rule_unit("rpgm:data/Actors.json", "<tag:\\C[2]>");
    assert_eq!(note_unit.locator_json["consumer"], "plain_text");
    let compiled_note = compile_protected_spans_with_context(
        AdapterKind::RpgMaker,
        note_unit,
        &actors_scope.scope_key,
        actors_group.kind,
        None,
        None,
        Some(EngineFlavor::Mz),
    )
    .unwrap();
    assert!(compiled_note.spans.is_empty());
}

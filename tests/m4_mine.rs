mod m3_mock_common;

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use att::config::{
    AppConfig, LlmConfig, LlmProfileConfig, LlmProtocol, MineConfig, StructuredOutputsMode,
    TranslationConfig, WriteBackConfig,
};
use att::db::Database;
use att::ir::{ResourceKind, RunCommand, RunStatus};
use att::kernel::mine::{CharactersCandidatesFile, TermsCandidatesFile};
use att::kernel::{MineOptions, run_mine_with_client};
use att::llm::client::LlmClient;
use m3_mock_common::{MockAction, MockLlmServer};
use secrecy::SecretString;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

fn att_bin() -> &'static str {
    env!("CARGO_BIN_EXE_att")
}

fn cli_init_and_extract(
    db_path: &Path,
    name: &str,
    adapter: &str,
    flavor: Option<&str>,
    source_dir: &Path,
) {
    let mut init_args = vec![
        "--db".to_string(),
        db_path.to_str().unwrap().to_string(),
        "--json".to_string(),
        "init".to_string(),
        "--name".to_string(),
        name.to_string(),
        "--adapter".to_string(),
        adapter.to_string(),
        "--source-lang".to_string(),
        "ja".to_string(),
        "--target-lang".to_string(),
        "zh-Hans".to_string(),
        "--source".to_string(),
        source_dir.to_str().unwrap().to_string(),
    ];
    if let Some(f) = flavor {
        init_args.push("--flavor".to_string());
        init_args.push(f.to_string());
    }
    let init = Command::new(att_bin()).args(&init_args).output().unwrap();
    assert_eq!(
        init.status.code(),
        Some(0),
        "init failed: {}",
        String::from_utf8_lossy(&init.stdout)
    );
    let ext = Command::new(att_bin())
        .args(["--db", db_path.to_str().unwrap(), "--json", "extract"])
        .output()
        .unwrap();
    assert_eq!(
        ext.status.code(),
        Some(0),
        "extract failed: {}",
        String::from_utf8_lossy(&ext.stdout)
    );
}

fn make_config(
    base_url: &str,
    protocol: LlmProtocol,
    mode: StructuredOutputsMode,
    chunk_chars: usize,
) -> AppConfig {
    let mut profiles = BTreeMap::new();
    profiles.insert(
        "fast".to_string(),
        LlmProfileConfig {
            protocol,
            url: base_url.to_string(),
            api_key_env: None,
            api_key: Some(SecretString::from("test-key".to_string())),
            model: Some("mock-fast-model".to_string()),
            structured_outputs: mode,
            reasoning_effort: None,
            stream: true,
            send_prompt_cache_key: true,
            max_concurrent_requests: 4,
            rpm_limit: 10_000,
            max_transport_retries: 2,
            request_timeout_ms: 10_000,
            read_timeout_ms: 10_000,
            max_retry_after_ms: 120_000,
            proxy: None,
            extra_headers: BTreeMap::new(),
            parameters: BTreeMap::new(),
        },
    );
    AppConfig {
        translation: TranslationConfig::default(),
        mine: MineConfig {
            default_profile: Some("fast".to_string()),
            model: None,
            target_chunk_characters: chunk_chars,
            reasoning_effort: None,
        },
        write_back: WriteBackConfig::default(),
        llm: LlmConfig { profiles },
    }
}

#[tokio::test]
async fn mine_jsonl_anti_hallucination_cross_chunk_merge_and_resume() {
    let tmp = TempDir::new().unwrap();
    let input_dir = tmp.path().join("input");
    fs::create_dir_all(&input_dir).unwrap();

    // 构造跨 2 个章节（Scope）的非 RPG Maker JSONL 剧本
    let ch1 = concat!(
        "{\"scope\":\"ch01.ks\",\"scope_title\":\"第一章 王都\",\"group_id\":\"g1\",\"kind\":\"dialogue\",\"units\":[",
        "{\"unit_id\":\"speaker\",\"role\":\"speaker\",\"text\":\"アリス\"},",
        "{\"unit_id\":\"body\",\"role\":\"body\",\"text\":\"王国騎士団の魔導石を必ず見つけ出すわ。\"}",
        "]}\n",
        "{\"scope\":\"ch01.ks\",\"group_id\":\"g2\",\"kind\":\"narration\",\"units\":[",
        "{\"unit_id\":\"body\",\"role\":\"body\",\"text\":\"騎士団の拠点は王都の北にある。\"}",
        "]}\n"
    );
    let ch2 = concat!(
        "{\"scope\":\"ch02.ks\",\"scope_title\":\"第二章 遗迹\",\"group_id\":\"g1\",\"kind\":\"dialogue\",\"units\":[",
        "{\"unit_id\":\"speaker\",\"role\":\"speaker\",\"text\":\"アリスちゃん\"},",
        "{\"unit_id\":\"body\",\"role\":\"body\",\"text\":\"魔導石がこんなに輝くなんて……っ！\"}",
        "]}\n"
    );
    fs::write(input_dir.join("ch01.jsonl"), ch1).unwrap();
    fs::write(input_dir.join("ch02.jsonl"), ch2).unwrap();

    let db_path = tmp.path().join(".att/att.db");
    cli_init_and_extract(&db_path, "vn-demo", "jsonl", None, &input_dir);
    let mut db = Database::open_existing(&db_path).unwrap();
    let project = db.get_project().unwrap();

    // 启动本地 Mock LLM：根据 user message 中的 scope_key 返回不同章节的挖掘结果（含刻意注入的幻觉词）
    let call_counter = Arc::new(AtomicUsize::new(0));
    let counter_clone = Arc::clone(&call_counter);
    let server = MockLlmServer::start_with_handler(Arc::new(move |req| {
        counter_clone.fetch_add(1, Ordering::SeqCst);
        assert_eq!(
            req.body_json["response_format"]["json_schema"]["name"],
            "att_mine_batch"
        );
        assert_eq!(
            req.body_json["response_format"]["json_schema"]["strict"],
            true
        );
        let user_content = req.body_json["messages"][1]["content"]
            .as_str()
            .unwrap_or_default();
        if user_content.contains("ch01.ks") {
            MockAction::chat_ok(
                &json!({
                    "terms": [
                        {
                            "source": "王国騎士団",
                            "category": "org",
                            "suggested_target": "王国骑士团",
                            "note": "王都直属武装组织"
                        },
                        {
                            "source": "騎士団",
                            "category": "org",
                            "suggested_target": "骑士团",
                            "note": "王国骑士团简称"
                        },
                        {
                            "source": "魔導石",
                            "category": "item",
                            "suggested_target": "魔导石",
                            "note": "核心道具"
                        },
                        {
                            "source": "存在しない幻覚語",
                            "category": "world",
                            "suggested_target": "空气词",
                            "note": "模型幻觉测试"
                        }
                    ],
                    "characters": [
                        {
                            "id": "alice",
                            "source_names": ["アリス"],
                            "zh_name": "爱丽丝",
                            "gender": "female",
                            "first_person": "私",
                            "speech_style": "傲娇自信",
                            "personality": "果断",
                            "relationships": [
                                { "target_id": "hero", "relation": "搭档", "address_as": "你" }
                            ],
                            "nsfw_register_notes": ""
                        },
                        {
                            "id": "ghost_char",
                            "source_names": ["不在の幽霊"],
                            "zh_name": "幽灵",
                            "gender": "unknown",
                            "first_person": "",
                            "speech_style": "",
                            "personality": "",
                            "relationships": [],
                            "nsfw_register_notes": ""
                        }
                    ]
                })
                .to_string(),
            )
        } else {
            MockAction::chat_ok(
                &json!({
                    "terms": [
                        {
                            "source": "魔導石",
                            "category": "item",
                            "suggested_target": "魔力石",
                            "note": "第二章中的译名分歧"
                        }
                    ],
                    "characters": [
                        {
                            "id": "alice",
                            "source_names": ["アリスちゃん"],
                            "zh_name": "爱丽丝",
                            "gender": "female",
                            "first_person": "あたし",
                            "speech_style": "激动时带喘息",
                            "personality": "易动摇",
                            "relationships": [],
                            "nsfw_register_notes": "失控时转为直白粗喘"
                        }
                    ]
                })
                .to_string(),
            )
        }
    }))
    .await;

    let cfg = make_config(
        &server.base_url,
        LlmProtocol::ChatCompletions,
        StructuredOutputsMode::Strict,
        24_000,
    );
    let out_dir = tmp.path().join("mine-out");
    let opts = MineOptions {
        profile_name: None,
        model: None,
        reasoning_effort: None,
        out_dir: Some(out_dir.clone()),
        scopes: Vec::new(),
        chunk_chars: None,
        limit: None,
        reset: false,
    };

    let client = LlmClient::new("fast", cfg.mine_profile(None).unwrap().1)
        .unwrap()
        .with_base_retry_delay_ms(5);
    let report = run_mine_with_client(&mut db, &cfg, &opts, client, CancellationToken::new())
        .await
        .unwrap();

    assert_eq!(report.status, RunStatus::Completed);
    assert_eq!(report.chunks_total, 2);
    assert_eq!(report.chunks_reused, 0);
    assert_eq!(report.chunks_mined, 2);
    assert_eq!(report.chunks_failed, 0);
    assert_eq!(report.term_candidates, 3);
    assert_eq!(report.filtered_term_hallucinations, 1);
    assert_eq!(report.character_candidates, 1);
    assert_eq!(report.filtered_character_hallucinations, 1);
    assert_eq!(call_counter.load(Ordering::SeqCst), 2);

    // 校验输出文件：反幻觉剔除、重叠词频次准确、冲突建议译名并排保留
    let terms_doc: TermsCandidatesFile =
        serde_json::from_str(&fs::read_to_string(out_dir.join("terms.candidates.json")).unwrap())
            .unwrap();
    assert_eq!(terms_doc.version, 1);
    assert_eq!(terms_doc.filtered_hallucinations, 1);
    let magic_stone = terms_doc
        .candidates
        .iter()
        .find(|t| t.source == "魔導石")
        .unwrap();
    assert_eq!(magic_stone.occurrences, 2);
    assert_eq!(magic_stone.scope_count, 2);
    assert_eq!(magic_stone.suggested_targets.len(), 2);
    assert!(
        magic_stone
            .suggested_targets
            .contains(&"魔导石".to_string())
    );
    assert!(
        magic_stone
            .suggested_targets
            .contains(&"魔力石".to_string())
    );
    assert_eq!(magic_stone.sample_unit_ids.len(), 2);

    // 重叠词“王国騎士団”(1次) 与 “騎士団”(2次：包含在“王国騎士団”里1次 + 独立1次) 均应精确计数
    let order_short = terms_doc
        .candidates
        .iter()
        .find(|t| t.source == "騎士団")
        .unwrap();
    let order_full = terms_doc
        .candidates
        .iter()
        .find(|t| t.source == "王国騎士団")
        .unwrap();
    assert_eq!(order_full.occurrences, 1);
    assert_eq!(order_short.occurrences, 2);

    // 校验跨块角色归并
    let chars_doc: CharactersCandidatesFile = serde_json::from_str(
        &fs::read_to_string(out_dir.join("characters.candidates.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(chars_doc.candidates.len(), 1);
    let alice = &chars_doc.candidates[0];
    assert_eq!(alice.id, "alice");
    assert!(alice.source_names.contains(&"アリス".to_string()));
    assert!(alice.source_names.contains(&"アリスちゃん".to_string()));
    assert_eq!(alice.speech_style_notes.len(), 2);
    assert_eq!(alice.nsfw_register_notes, vec!["失控时转为直白粗喘"]);

    // 验证数据库持久化了 mine_state 与 translation_runs(command = 'mine')
    assert!(
        db.get_resource(project.project_id, ResourceKind::MineState)
            .unwrap()
            .is_some()
    );
    let runs = db.recent_runs(project.project_id, 10).unwrap();
    assert!(runs.iter().any(|r| r.command == RunCommand::Mine));

    // 二次运行：应 100% 复用断点缓存，0 次新 LLM 请求
    let client2 = LlmClient::new("fast", cfg.mine_profile(None).unwrap().1)
        .unwrap()
        .with_base_retry_delay_ms(5);
    let report2 = run_mine_with_client(&mut db, &cfg, &opts, client2, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(report2.chunks_reused, 2);
    assert_eq!(report2.chunks_mined, 0);
    assert_eq!(call_counter.load(Ordering::SeqCst), 2);

    // 传 --reset 应强制重新挖掘全部 2 块
    let mut reset_opts = opts.clone();
    reset_opts.reset = true;
    let client3 = LlmClient::new("fast", cfg.mine_profile(None).unwrap().1)
        .unwrap()
        .with_base_retry_delay_ms(5);
    let report3 = run_mine_with_client(
        &mut db,
        &cfg,
        &reset_opts,
        client3,
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(report3.chunks_reused, 0);
    assert_eq!(report3.chunks_mined, 2);
    assert_eq!(call_counter.load(Ordering::SeqCst), 4);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mine_cli_responses_repair_fallback_tier2_split_and_bad_scope() {
    let tmp = TempDir::new().unwrap();
    let input_dir = tmp.path().join("input");
    fs::create_dir_all(&input_dir).unwrap();
    let story = concat!(
        "{\"scope\":\"story.jsonl\",\"group_id\":\"g1\",\"kind\":\"dialogue\",\"units\":[{\"unit_id\":\"body\",\"role\":\"body\",\"text\":\"聖剣エクスカリバーを手に入れた。\"}]}\n",
        "{\"scope\":\"story.jsonl\",\"group_id\":\"g2\",\"kind\":\"dialogue\",\"units\":[{\"unit_id\":\"body\",\"role\":\"body\",\"text\":\"魔王ガルムが復活した！\"}]}\n"
    );
    fs::write(input_dir.join("story.jsonl"), story).unwrap();

    // 模拟：整块（2 个 group）首轮与 Tier 1 均返回畸形 JSON，触发 Tier 2 二分拆块后分别成功
    let server = MockLlmServer::start_with_handler(Arc::new(|req| {
        let user = req.body_json["input"][1]["content"]
            .as_str()
            .unwrap_or_default();
        if user.contains("エクスカリバー") && user.contains("ガルム") {
            MockAction::responses_ok("not valid json at all {{{")
        } else if user.contains("エクスカリバー") {
            MockAction::responses_ok(
                "```json\n{\"terms\":[{\"source\":\"エクスカリバー\",\"category\":\"item\",\"suggested_target\":\"圣剑 Excalibur\",\"note\":\"传说之剑\",}],\"characters\":[]}\n```",
            )
        } else {
            MockAction::responses_ok(
                &json!({
                    "terms": [
                        {
                            "source": "ガルム",
                            "category": "person",
                            "suggested_target": "加尔姆",
                            "note": "魔王"
                        }
                    ],
                    "characters": []
                })
                .to_string(),
            )
        }
    }))
    .await;

    let db_path = tmp.path().join(".att/att.db");
    cli_init_and_extract(&db_path, "split-demo", "jsonl", None, &input_dir);

    let cfg_path = tmp.path().join("att.toml");
    fs::write(
        &cfg_path,
        format!(
            "[mine]\ndefault_profile = \"fast\"\ntarget_chunk_characters = 24000\n\n[llm.profiles.fast]\nprotocol = \"responses\"\nurl = \"{}\"\napi_key = \"test-key\"\nmodel = \"mock-resp\"\nstructured_outputs = \"repair_fallback\"\n",
            server.base_url
        ),
    )
    .unwrap();

    let out_dir = tmp.path().join("candidates");
    let mine = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--config",
            cfg_path.to_str().unwrap(),
            "--json",
            "mine",
            "--out",
            out_dir.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(
        mine.status.code(),
        Some(0),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&mine.stdout),
        String::from_utf8_lossy(&mine.stderr)
    );
    let env: Value = serde_json::from_str(String::from_utf8(mine.stdout).unwrap().trim()).unwrap();
    assert_eq!(env["ok"], true);
    assert_eq!(env["command"], "mine");
    assert_eq!(env["data"]["status"], "completed");
    assert_eq!(env["data"]["term_candidates"], 2);

    // 传入不存在的 --scope 必须返回退出码 2
    let bad_scope = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--config",
            cfg_path.to_str().unwrap(),
            "--json",
            "mine",
            "--scope",
            "nonexistent.jsonl",
        ])
        .output()
        .unwrap();
    assert_eq!(bad_scope.status.code(), Some(2));
}

#[tokio::test]
async fn mine_works_identically_on_rpg_maker_mz_project() {
    let tmp = TempDir::new().unwrap();
    let game_dir = tmp.path().join("mz_game");
    fs::create_dir_all(game_dir.join("data")).unwrap();
    fs::create_dir_all(game_dir.join("js")).unwrap();
    fs::write(
        game_dir.join("data/System.json"),
        json!({
            "gameTitle": "聖域クロニクル",
            "currencyUnit": "G",
            "terms": { "basic": [], "commands": [], "params": [], "messages": {} },
            "elements": [],
            "skillTypes": [],
            "weaponTypes": [],
            "armorTypes": [],
            "equipTypes": []
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        game_dir.join("data/Map001.json"),
        json!({
            "displayName": "翡翠の塔",
            "events": [
                null,
                {
                    "id": 1,
                    "name": "EV001",
                    "pages": [{
                        "list": [
                            { "code": 101, "indent": 0, "parameters": ["", 0, 0, 2, "ルナ"] },
                            { "code": 401, "indent": 0, "parameters": ["翡翠の塔の最上階に蒼穹の鍵が眠っているの。"] },
                            { "code": 0, "indent": 0, "parameters": [] }
                        ]
                    }]
                }
            ]
        })
        .to_string(),
    )
    .unwrap();
    fs::write(game_dir.join("js/plugins.js"), "var $plugins = [];\n").unwrap();

    let server = MockLlmServer::start_with_handler(Arc::new(|req| {
        let user = req.body_json["messages"][1]["content"]
            .as_str()
            .unwrap_or_default();
        if user.contains("蒼穹の鍵") {
            MockAction::chat_ok(
                &json!({
                    "terms": [
                        {
                            "source": "蒼穹の鍵",
                            "category": "item",
                            "suggested_target": "苍穹之钥",
                            "note": "剧情对话中提到的关键道具（不在数据库 Items.json 中）"
                        },
                        {
                            "source": "翡翠の塔",
                            "category": "place",
                            "suggested_target": "翡翠之塔",
                            "note": "地名"
                        }
                    ],
                    "characters": [
                        {
                            "id": "luna",
                            "source_names": ["ルナ"],
                            "zh_name": "露娜",
                            "gender": "female",
                            "first_person": "",
                            "speech_style": "温柔柔和（句尾带 の）",
                            "personality": "神秘",
                            "relationships": [],
                            "nsfw_register_notes": ""
                        }
                    ]
                })
                .to_string(),
            )
        } else {
            MockAction::chat_ok(&json!({ "terms": [], "characters": [] }).to_string())
        }
    }))
    .await;

    let db_path = tmp.path().join(".att/att.db");
    cli_init_and_extract(&db_path, "mz-demo", "rpg_maker", Some("mz"), &game_dir);
    let mut db = Database::open_existing(&db_path).unwrap();

    let cfg = make_config(
        &server.base_url,
        LlmProtocol::ChatCompletions,
        StructuredOutputsMode::Strict,
        24_000,
    );
    let out_dir = tmp.path().join("mz-mine");
    let client = LlmClient::new("fast", cfg.mine_profile(None).unwrap().1)
        .unwrap()
        .with_base_retry_delay_ms(5);
    let report = run_mine_with_client(
        &mut db,
        &cfg,
        &MineOptions {
            out_dir: Some(out_dir.clone()),
            ..MineOptions::default()
        },
        client,
        CancellationToken::new(),
    )
    .await
    .unwrap();

    assert_eq!(report.status, RunStatus::Completed);
    assert_eq!(report.term_candidates, 2);
    assert_eq!(report.character_candidates, 1);

    let terms: TermsCandidatesFile =
        serde_json::from_str(&fs::read_to_string(out_dir.join("terms.candidates.json")).unwrap())
            .unwrap();
    assert!(terms.candidates.iter().any(|t| t.source == "蒼穹の鍵"));
}

#[tokio::test]
async fn mine_tier2_partial_split_failure_keeps_partial_results_warns_and_retries_on_resume() {
    let tmp = TempDir::new().unwrap();
    let input_dir = tmp.path().join("input");
    fs::create_dir_all(&input_dir).unwrap();
    let story = concat!(
        "{\"scope\":\"story.jsonl\",\"group_id\":\"g1\",\"kind\":\"dialogue\",\"units\":[{\"unit_id\":\"body\",\"role\":\"body\",\"text\":\"聖剣エクスカリバーを手に入れた。\"}]}\n",
        "{\"scope\":\"story.jsonl\",\"group_id\":\"g2\",\"kind\":\"dialogue\",\"units\":[{\"unit_id\":\"body\",\"role\":\"body\",\"text\":\"魔王ガルムが復活した！\"}]}\n"
    );
    fs::write(input_dir.join("story.jsonl"), story).unwrap();

    let db_path = tmp.path().join(".att/att.db");
    cli_init_and_extract(&db_path, "partial-split", "jsonl", None, &input_dir);
    let mut db = Database::open_existing(&db_path).unwrap();
    let project = db.get_project().unwrap();

    let phase = Arc::new(AtomicUsize::new(0));
    let phase_cl = Arc::clone(&phase);

    let server = MockLlmServer::start_with_handler(Arc::new(move |req| {
        let user = req.body_json["messages"][1]["content"]
            .as_str()
            .unwrap_or_default();
        if phase_cl.load(Ordering::SeqCst) == 0 {
            // 第一轮：整块失败 -> 二分后左半块成功（エクスカリバー），右半块始终失败（ガルム）
            if user.contains("エクスカリバー") && user.contains("ガルム") {
                MockAction::chat_ok("broken full chunk {{{")
            } else if user.contains("エクスカリバー") {
                MockAction::chat_ok(
                    &json!({
                        "terms": [{
                            "source": "エクスカリバー",
                            "category": "item",
                            "suggested_target": "圣剑 Excalibur",
                            "note": "左半块成功"
                        }],
                        "characters": []
                    })
                    .to_string(),
                )
            } else {
                MockAction::chat_ok("broken right half {{{")
            }
        } else {
            // 第二轮续跑（不传 --reset）：整块成功返回全部术语
            MockAction::chat_ok(
                &json!({
                    "terms": [
                        {
                            "source": "エクスカリバー",
                            "category": "item",
                            "suggested_target": "圣剑 Excalibur",
                            "note": "左半块"
                        },
                        {
                            "source": "ガルム",
                            "category": "person",
                            "suggested_target": "加尔姆",
                            "note": "右半块恢复"
                        }
                    ],
                    "characters": []
                })
                .to_string(),
            )
        }
    }))
    .await;

    let cfg = make_config(
        &server.base_url,
        LlmProtocol::ChatCompletions,
        StructuredOutputsMode::Strict,
        24_000,
    );
    let out_dir = tmp.path().join("out");
    let opts = MineOptions {
        out_dir: Some(out_dir.clone()),
        ..MineOptions::default()
    };

    // 第一轮运行：二分单边失败
    let client1 = LlmClient::new("fast", cfg.mine_profile(None).unwrap().1)
        .unwrap()
        .with_base_retry_delay_ms(5);
    let rep1 = run_mine_with_client(&mut db, &cfg, &opts, client1, CancellationToken::new())
        .await
        .unwrap();

    assert_eq!(rep1.status, RunStatus::Partial);
    assert_eq!(rep1.chunks_total, 1);
    assert_eq!(rep1.chunks_mined, 0);
    assert_eq!(rep1.chunks_failed, 1);
    assert_eq!(rep1.chunks_remaining, 1);
    assert!(
        rep1.warnings
            .iter()
            .any(|w| w.contains("mine_chunk_partial_failed")),
        "expected mine_chunk_partial_failed warning, got {:?}",
        rep1.warnings
    );
    // 左半块结果必须被保留到候选输出中
    assert_eq!(rep1.term_candidates, 1);
    let terms1: TermsCandidatesFile =
        serde_json::from_str(&fs::read_to_string(out_dir.join("terms.candidates.json")).unwrap())
            .unwrap();
    assert_eq!(terms1.candidates.len(), 1);
    assert_eq!(terms1.candidates[0].source, "エクスカリバー");

    // 校验父块绝对没有被写入 completed_chunks
    let persisted = db
        .get_resource(project.project_id, ResourceKind::MineState)
        .unwrap();
    if let Some(res) = persisted {
        assert!(
            res.content_json["completed_chunks"]
                .as_object()
                .is_none_or(|m| m.is_empty()),
            "partial-failed parent chunk must not be marked completed: {}",
            res.content_json
        );
    }

    // 第二轮续跑（reset = false）：因为父块未记入 completed_chunks，应重新挖掘并补齐 ガルム
    phase.store(1, Ordering::SeqCst);
    let client2 = LlmClient::new("fast", cfg.mine_profile(None).unwrap().1)
        .unwrap()
        .with_base_retry_delay_ms(5);
    let rep2 = run_mine_with_client(&mut db, &cfg, &opts, client2, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(rep2.status, RunStatus::Completed);
    assert_eq!(rep2.chunks_reused, 0);
    assert_eq!(rep2.chunks_mined, 1);
    assert_eq!(rep2.chunks_failed, 0);
    assert_eq!(rep2.term_candidates, 2);
}

use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use att::db::Database;
use att::ir::{ResourceKind, RunCommand, UnitStatus};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn att_bin() -> &'static str {
    env!("CARGO_BIN_EXE_att")
}

fn write_json(path: &Path, val: &Value) {
    if let Some(p) = path.parent() {
        fs::create_dir_all(p).unwrap();
    }
    fs::write(path, serde_json::to_string_pretty(val).unwrap()).unwrap();
}

async fn spawn_mock_openai_server() -> (String, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let count = Arc::new(AtomicUsize::new(0));
    let count_clone = Arc::clone(&count);

    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let cnt = Arc::clone(&count_clone);
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let mut header_end = None;
                let mut content_len = 0usize;

                while let Ok(n) = stream.read(&mut tmp).await {
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if header_end.is_none()
                        && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        header_end = Some(pos + 4);
                        let headers = String::from_utf8_lossy(&buf[..pos]);
                        for line in headers.lines() {
                            if let Some((k, v)) = line.split_once(':')
                                && k.trim().eq_ignore_ascii_case("content-length")
                            {
                                content_len = v.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                    if let Some(he) = header_end
                        && buf.len() >= he + content_len
                    {
                        break;
                    }
                }

                let he = header_end.unwrap_or(buf.len());
                let body_bytes = &buf[he..buf.len().min(he + content_len)];
                let req_json: Value = serde_json::from_slice(body_bytes).unwrap_or(json!({}));
                cnt.fetch_add(1, Ordering::SeqCst);

                let user_content = req_json["messages"]
                    .as_array()
                    .and_then(|arr| arr.last())
                    .and_then(|m| m["content"].as_str())
                    .unwrap_or("");

                // 从 prompt 用户负载中提取待翻译的 unit_id 与 masked_source
                let mut items = Vec::new();
                if let Some(start) = user_content.find('{')
                    && let Ok(payload) = serde_json::from_str::<Value>(&user_content[start..])
                    && let Some(groups) = payload["target_groups"].as_array()
                {
                    for g in groups {
                        if let Some(units) = g["units"].as_array() {
                            for u in units {
                                let Some(uid) = u["unit_id"].as_i64() else {
                                    continue;
                                };
                                let src = u["source_text"].as_str().unwrap_or("");
                                // 在生成合法简体中文译文的同时保留 `src` 中的全部占位符 token
                                let translated = if src.contains("⟪") {
                                    format!("译文：{src}")
                                } else {
                                    format!("译文_{uid}")
                                };
                                items.push(json!({"unit_id": uid, "translation": translated}));
                            }
                        }
                    }
                }

                let content_json = serde_json::to_string(&json!({
                    "think": "ok",
                    "items": items
                }))
                .unwrap();
                let resp_body = serde_json::to_string(&json!({
                    "id": "mock-1",
                    "choices": [{
                        "index": 0,
                        "message": {
                            "role": "assistant",
                            "content": content_json
                        },
                        "finish_reason": "stop"
                    }]
                }))
                .unwrap();

                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    resp_body.len(),
                    resp_body
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });

    (format!("http://{addr}/v1"), count, handle)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn full_cli_pipeline_init_extract_translate_patch_write_back_and_negative_guards() {
    let tmp = TempDir::new().unwrap();
    let game_dir = tmp.path().join("mv_game");
    let www = game_dir.join("www");
    fs::create_dir_all(www.join("data")).unwrap();
    fs::create_dir_all(www.join("js")).unwrap();
    fs::write(www.join("js/rpg_core.js"), "// MV\n").unwrap();

    write_json(
        &www.join("data/System.json"),
        &json!({
            "gameTitle": "冒険物語",
            "terms": {"basic": [], "commands": [], "params": [], "messages": {}}
        }),
    );
    write_json(
        &www.join("data/Actors.json"),
        &json!([null, {"id": 1, "name": "アリス", "nickname": "   ", "profile": "12345"}]),
    );
    write_json(
        &www.join("data/Map001.json"),
        &json!({
            "displayName": "街",
            "events": [null, {"id": 1, "pages": [{"list": [
                {"code": 101, "indent": 0, "parameters": ["", 0, 0, 2]},
                {"code": 401, "indent": 0, "parameters": ["\\N<アリス>こんにちは！<tag>仲間</tag>長い長い日本語のセリフをここに書いて折り返し警告をテストします。"]},
                {"code": 0, "indent": 0, "parameters": []}
            ]}]}]
        }),
    );
    write_json(
        &www.join("data/Extra.json"),
        &json!([{"label": "追加ラベル"}]),
    );
    write_json(
        &game_dir.join("package.json"),
        &json!({"name": "mv", "main": "www/index.html", "window": {"title": "orig"}}),
    );
    fs::write(
        www.join("index.html"),
        "<html><head><title>冒険物語</title></head></html>",
    )
    .unwrap();

    let db_path = tmp.path().join(".att/att.db");
    let (mock_url, _req_cnt, server_handle) = spawn_mock_openai_server().await;
    let cfg_path = tmp.path().join("att.toml");
    fs::write(
        &cfg_path,
        format!(
            r#"
[translation]
default_profile = "mock"
target_task_user_message_characters = 8000
sliding_window_groups = 2
tier1_max_retries = 1

[write_back]
repair_punctuation = true
complete_continuation_whitespace = true

[llm.profiles.mock]
protocol = "chat_completions"
url = "{mock_url}"
api_key = "test-key"
model = "mock-gpt"
structured_outputs = "strict"
max_concurrent_requests = 2
rpm_limit = 500
max_transport_retries = 1
request_timeout_ms = 5000
"#
        ),
    )
    .unwrap();

    // 1. 执行 init
    let init = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "init",
            "--name",
            "mv-e2e",
            "--adapter",
            "rpg_maker",
            "--flavor",
            "mv",
            "--source-lang",
            "ja",
            "--target-lang",
            "zh-Hans",
            "--source",
            game_dir.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(init.status.code(), Some(0));

    // 2. 首次执行 extract（携带 --rules、--dialogue-rules 与 --placeholders）
    let rules_path = tmp.path().join("extract-rules.toml");
    fs::write(
        &rules_path,
        "version = 2\n[[rule]]\nfile = 'Extra.json'\npath = '[].label'\nrole = 'label'\n",
    )
    .unwrap();
    let dlg_path = tmp.path().join("mv-dialogue.toml");
    fs::write(
        &dlg_path,
        "version = 2\n[[rule]]\npattern = '\\A\\\\N<(?<speaker>[^>]*)>'\n",
    )
    .unwrap();
    let ph_path = tmp.path().join("placeholders.toml");
    fs::write(
        &ph_path,
        "version = 2\n[[rule]]\npattern = '<tag>(?<text>.*?)</tag>'\n",
    )
    .unwrap();

    let ext1 = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "extract",
            "--rules",
            rules_path.to_str().unwrap(),
            "--dialogue-rules",
            dlg_path.to_str().unwrap(),
            "--placeholders",
            ph_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(
        ext1.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&ext1.stderr)
    );
    let ext1_env: Value =
        serde_json::from_str(String::from_utf8(ext1.stdout).unwrap().trim()).unwrap();
    assert_eq!(ext1_env["ok"], true);
    // Actors.json 的 profile "12345" 不含日语或自然语言字母 -> 经语言准入判定为 Skipped
    assert!(ext1_env["data"]["skipped"].as_u64().unwrap() >= 1);

    // 验证重提取时的 `unit_ids` 选择器：获取 Extra.json 的 unit_id
    let extra_uid: i64 = {
        let db = Database::open_existing(&db_path).unwrap();
        let proj = db.get_project().unwrap();
        let resolved = db.load_resolved_units(proj.project_id).unwrap();
        resolved
            .iter()
            .find(|u| u.scope_key == "rpgm:data/Extra.json")
            .unwrap()
            .unit_id
    };
    let ph_uid_path = tmp.path().join("placeholders_uid.toml");
    fs::write(
        &ph_uid_path,
        format!("version = 2\n[[rule]]\nunit_ids = [{extra_uid}]\npattern = '追加'\n"),
    )
    .unwrap();

    // 省略 --rules 与 --dialogue-rules（复用数据库快照）重提取，并传入带 unit_ids 的 --placeholders
    let ext2 = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "extract",
            "--placeholders",
            ph_uid_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(ext2.status.code(), Some(0));
    {
        let db = Database::open_existing(&db_path).unwrap();
        let proj = db.get_project().unwrap();
        let spans = db.load_unit_protected_spans(proj.project_id).unwrap();
        assert_eq!(spans[&extra_uid].len(), 1);
    }

    // 翻译前恢复 Map001 body 的 Wrapper 占位符规则
    let ext3 = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "extract",
            "--placeholders",
            ph_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(ext3.status.code(), Some(0));

    // 提取异常用例：规则冲突 -> 退出码 2 且数据库零写入
    let bad_rules = tmp.path().join("bad_rules.toml");
    fs::write(
        &bad_rules,
        "version = 2\n[[rule]]\nfile = 'Actors.json'\npath = '[].name'\n",
    )
    .unwrap();
    let runs_before = {
        let db = Database::open_existing(&db_path).unwrap();
        let proj = db.get_project().unwrap();
        db.recent_runs(proj.project_id, 50).unwrap().len()
    };
    let bad_ext = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "extract",
            "--rules",
            bad_rules.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(bad_ext.status.code(), Some(2));
    {
        let db = Database::open_existing(&db_path).unwrap();
        let proj = db.get_project().unwrap();
        // 未产生新运行记录，且 ExtractRules 资源仍保留原有的 Extra.json 规则
        assert_eq!(
            db.recent_runs(proj.project_id, 50).unwrap().len(),
            runs_before
        );
        let res = db
            .get_resource(proj.project_id, ResourceKind::ExtractRules)
            .unwrap()
            .unwrap();
        assert_eq!(res.content_json["rule"][0]["file"], "Extra.json");
    }

    // 4. 通过本地 Mock HTTP 服务器执行翻译
    let tr = Command::new(att_bin())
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
        tr.status.code(),
        Some(0),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&tr.stdout),
        String::from_utf8_lossy(&tr.stderr)
    );
    let tr_env: Value = serde_json::from_str(String::from_utf8(tr.stdout).unwrap().trim()).unwrap();
    assert_eq!(tr_env["ok"], true);
    assert!(tr_env["data"]["units_translated"].as_u64().unwrap() >= 4);

    // 5. 手动 patch System.json 的 gameTitle
    let title_uid: i64 = {
        let db = Database::open_existing(&db_path).unwrap();
        let proj = db.get_project().unwrap();
        db.load_resolved_units(proj.project_id)
            .unwrap()
            .into_iter()
            .find(|u| u.unit_key == "gameTitle")
            .unwrap()
            .unit_id
    };
    let patch = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "patch",
            "--unit-id",
            &title_uid.to_string(),
            "--text",
            "冒险物语_定稿",
        ])
        .output()
        .unwrap();
    assert_eq!(patch.status.code(), Some(0));

    // 6. 使用紧凑的 layout-rules.toml 执行回写，触发非阻断的 `layout_overflow` 警告并返回退出码 0
    let layout_rules_path = tmp.path().join("layout-rules.toml");
    fs::write(
        &layout_rules_path,
        "version = 2\n[[rule]]\nmax_fullwidth_chars = 6\nkinds = ['dialogue']\nroles = ['body']\n",
    )
    .unwrap();

    // 先验证指向 game_dir 内部的不安全 --out -> 退出码 2 且数据库零写入
    let bad_wb = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "write-back",
            "--out",
            game_dir.join("bad_out").to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(bad_wb.status.code(), Some(2));
    {
        let db = Database::open_existing(&db_path).unwrap();
        let proj = db.get_project().unwrap();
        assert!(proj.last_write_back_at.is_none());
    }

    let out_dir = tmp.path().join("wb_out");
    let wb = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--config",
            cfg_path.to_str().unwrap(),
            "--json",
            "write-back",
            "--out",
            out_dir.to_str().unwrap(),
            "--layout-rules",
            layout_rules_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(
        wb.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&wb.stderr)
    );
    let wb_env: Value = serde_json::from_str(String::from_utf8(wb.stdout).unwrap().trim()).unwrap();
    assert_eq!(wb_env["ok"], true);
    assert_eq!(wb_env["data"]["roundtrip_verified"], true);
    assert!(
        wb_env["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w.as_str().unwrap().contains("layout_overflow")),
        "expected layout_overflow warning: {}",
        wb_env
    );

    // 校验数据库中的 last_write_back_at 与 translation_runs
    {
        let db = Database::open_existing(&db_path).unwrap();
        let proj = db.get_project().unwrap();
        assert!(proj.last_write_back_at.is_some());
        let runs = db.recent_runs(proj.project_id, 10).unwrap();
        assert!(runs.iter().any(|r| r.command == RunCommand::WriteBack));
    }

    // 校验 wb_out 中三处标题同步结果
    let out_pkg: Value =
        serde_json::from_str(&fs::read_to_string(out_dir.join("package.json")).unwrap()).unwrap();
    assert_eq!(out_pkg["window"]["title"], "冒险物语_定稿");
    let out_html = fs::read_to_string(out_dir.join("www/index.html")).unwrap();
    assert!(out_html.contains("<title>冒险物语_定稿</title>"));

    // 7. 使用 `rule = []` 清空提取规则与排版规则快照
    let empty_rules = tmp.path().join("empty_rules.toml");
    fs::write(&empty_rules, "version = 2\nrule = []\n").unwrap();
    let ext_clear = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "extract",
            "--rules",
            empty_rules.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(ext_clear.status.code(), Some(0));
    {
        let db = Database::open_existing(&db_path).unwrap();
        let proj = db.get_project().unwrap();
        assert!(
            db.load_resolved_units(proj.project_id)
                .unwrap()
                .iter()
                .all(|u| u.scope_key != "rpgm:data/Extra.json")
        );
        // gameTitle 的 source_hash 未变化，因此其 Patched 状态应保持不变
        let title_u = db
            .load_resolved_units(proj.project_id)
            .unwrap()
            .into_iter()
            .find(|u| u.unit_key == "gameTitle")
            .unwrap();
        assert_eq!(title_u.status, UnitStatus::Patched);
    }

    // 8. `att status` 正常上报统计计数与运行记录
    let status_out = Command::new(att_bin())
        .args(["--db", db_path.to_str().unwrap(), "--json", "status"])
        .output()
        .unwrap();
    assert_eq!(status_out.status.code(), Some(0));

    server_handle.abort();
}

#[test]
fn cli_extract_rejects_dialogue_rules_on_mz_and_rules_on_jsonl_with_zero_db_writes() {
    let tmp = TempDir::new().unwrap();

    // MZ 游戏
    let mz_dir = tmp.path().join("mz");
    fs::create_dir_all(mz_dir.join("data")).unwrap();
    write_json(
        &mz_dir.join("data/System.json"),
        &json!({"gameTitle": "MZ"}),
    );
    let mz_db = tmp.path().join("mz.db");
    assert_eq!(
        Command::new(att_bin())
            .args([
                "--db",
                mz_db.to_str().unwrap(),
                "init",
                "--name",
                "mz",
                "--adapter",
                "rpg_maker",
                "--flavor",
                "mz",
                "--source-lang",
                "ja",
                "--target-lang",
                "zh-Hans",
                "--source",
                mz_dir.to_str().unwrap(),
            ])
            .output()
            .unwrap()
            .status
            .code(),
        Some(0)
    );

    let dlg_path = tmp.path().join("mv-dialogue.toml");
    fs::write(&dlg_path, "version = 2\nrule = []\n").unwrap();
    let bad_mz = Command::new(att_bin())
        .args([
            "--db",
            mz_db.to_str().unwrap(),
            "--json",
            "extract",
            "--dialogue-rules",
            dlg_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(bad_mz.status.code(), Some(2));
    {
        let db = Database::open_existing(&mz_db).unwrap();
        let proj = db.get_project().unwrap();
        assert_eq!(db.recent_runs(proj.project_id, 10).unwrap().len(), 1); // 仅含 `init`
    }

    // JSONL 项目
    let j_dir = tmp.path().join("jsonl");
    fs::create_dir_all(&j_dir).unwrap();
    fs::write(
        j_dir.join("s.jsonl"),
        "{\"scope\":\"s\",\"group_id\":\"g\",\"kind\":\"other\",\"units\":[{\"unit_id\":\"u\",\"role\":\"text\",\"text\":\"テスト\"}]}\n",
    )
    .unwrap();
    let j_db = tmp.path().join("j.db");
    assert_eq!(
        Command::new(att_bin())
            .args([
                "--db",
                j_db.to_str().unwrap(),
                "init",
                "--name",
                "j",
                "--adapter",
                "jsonl",
                "--source-lang",
                "ja",
                "--target-lang",
                "zh-Hans",
                "--source",
                j_dir.to_str().unwrap(),
            ])
            .output()
            .unwrap()
            .status
            .code(),
        Some(0)
    );

    let rules_path = tmp.path().join("rules.toml");
    fs::write(&rules_path, "version = 2\nrule = []\n").unwrap();
    let bad_j = Command::new(att_bin())
        .args([
            "--db",
            j_db.to_str().unwrap(),
            "--json",
            "extract",
            "--rules",
            rules_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(bad_j.status.code(), Some(2));

    // 通过 CLI 执行常规 JSONL 提取、补丁与回写
    assert_eq!(
        Command::new(att_bin())
            .args(["--db", j_db.to_str().unwrap(), "--json", "extract"])
            .output()
            .unwrap()
            .status
            .code(),
        Some(0)
    );
    let uid = {
        let db = Database::open_existing(&j_db).unwrap();
        let proj = db.get_project().unwrap();
        db.load_resolved_units(proj.project_id).unwrap()[0].unit_id
    };
    assert_eq!(
        Command::new(att_bin())
            .args([
                "--db",
                j_db.to_str().unwrap(),
                "patch",
                "--unit-id",
                &uid.to_string(),
                "--text",
                "测试",
            ])
            .output()
            .unwrap()
            .status
            .code(),
        Some(0)
    );
    let j_out = tmp.path().join("jsonl_out");
    assert_eq!(
        Command::new(att_bin())
            .args([
                "--db",
                j_db.to_str().unwrap(),
                "--json",
                "write-back",
                "--out",
                j_out.to_str().unwrap(),
            ])
            .output()
            .unwrap()
            .status
            .code(),
        Some(0)
    );
    let written: Value =
        serde_json::from_str(fs::read_to_string(j_out.join("s.jsonl")).unwrap().trim()).unwrap();
    assert_eq!(written["units"][0]["translation"], "测试");
    assert_eq!(written["units"][0]["status"], "patched");
}

#[test]
fn cli_decode_json_multi_regex_extract_patch_write_back_and_layout_guard() {
    let tmp = TempDir::new().unwrap();
    let game_dir = tmp.path().join("mz_bug");
    fs::create_dir_all(game_dir.join("data")).unwrap();
    write_json(
        &game_dir.join("data/System.json"),
        &json!({"gameTitle": "T"}),
    );
    write_json(
        &game_dir.join("data/Bug.json"),
        &json!({"s": "\"<a>こんにちは</a> <a>世界</a>\""}),
    );

    let db_path = tmp.path().join(".att/bug.db");
    let init = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "init",
            "--name",
            "bug-repro",
            "--adapter",
            "rpg_maker",
            "--flavor",
            "mz",
            "--source-lang",
            "ja",
            "--target-lang",
            "zh-Hans",
            "--source",
            game_dir.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(init.status.code(), Some(0));

    let rules_path = tmp.path().join("r_bug.toml");
    fs::write(
        &rules_path,
        "version = 2\n[[rule]]\nfile = 'Bug.json'\npath = 's'\ndecode_json = true\npattern = '<a>(?<text>[^<]+)</a>'\n",
    )
    .unwrap();

    let ext = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "extract",
            "--rules",
            rules_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(
        ext.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&ext.stderr)
    );

    let bug_units = {
        let db = Database::open_existing(&db_path).unwrap();
        let proj = db.get_project().unwrap();
        db.load_resolved_units(proj.project_id)
            .unwrap()
            .into_iter()
            .filter(|u| u.scope_key == "rpgm:data/Bug.json")
            .collect::<Vec<_>>()
    };
    assert_eq!(bug_units.len(), 2);
    assert_eq!(bug_units[0].source_text, "こんにちは");
    assert_eq!(bug_units[1].source_text, "世界");

    for (u, new_text) in [(&bug_units[0], "你好"), (&bug_units[1], "世界_ZH")] {
        let p = Command::new(att_bin())
            .args([
                "--db",
                db_path.to_str().unwrap(),
                "--json",
                "patch",
                "--unit-id",
                &u.unit_id.to_string(),
                "--text",
                new_text,
            ])
            .output()
            .unwrap();
        assert_eq!(p.status.code(), Some(0));
    }

    // 异常用例：LayoutRules 命中 decode_json=true 的单元时，必须返回退出码 2 且 last_write_back_at 保持为 None
    let bad_layout = tmp.path().join("bad_layout.toml");
    fs::write(
        &bad_layout,
        "version = 2\n[[rule]]\nmax_fullwidth_chars = 10\nsource_files = ['data/Bug.json']\n",
    )
    .unwrap();
    let bad_wb_dir = tmp.path().join("bad_wb");
    let bad_wb = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "write-back",
            "--out",
            bad_wb_dir.to_str().unwrap(),
            "--layout-rules",
            bad_layout.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(bad_wb.status.code(), Some(2));
    {
        let db = Database::open_existing(&db_path).unwrap();
        let proj = db.get_project().unwrap();
        assert!(proj.last_write_back_at.is_none());
    }

    // 正常用例：回写成功并生成合法的重编码 JSON 字符串
    let wb_dir = tmp.path().join("wb_out");
    let wb = Command::new(att_bin())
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
        wb.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&wb.stderr)
    );
    let wb_env: Value = serde_json::from_str(String::from_utf8(wb.stdout).unwrap().trim()).unwrap();
    assert_eq!(wb_env["ok"], true);
    assert_eq!(wb_env["data"]["roundtrip_verified"], true);

    let out_bug: Value =
        serde_json::from_str(&fs::read_to_string(wb_dir.join("data/Bug.json")).unwrap()).unwrap();
    let decoded_s: Value = serde_json::from_str(out_bug["s"].as_str().unwrap()).unwrap();
    assert_eq!(decoded_s, "<a>你好</a> <a>世界_ZH</a>");
}

#[test]
fn extract_rule_intermediate_json_decoded_rejected_by_layout_rules() {
    let tmp = TempDir::new().unwrap();
    let game = tmp.path().join("mz_nested_json");
    fs::create_dir_all(game.join("data")).unwrap();
    fs::write(
        game.join("data/System.json"),
        serde_json::to_string_pretty(&json!({
            "gameTitle": "T",
            "currencyUnit": "G",
            "elements": ["", "物理"],
            "skillTypes": ["", "魔法"],
            "weaponTypes": ["", "剣"],
            "armorTypes": ["", "盾"],
            "equipTypes": ["", "武器"],
            "terms": {"basic": [], "commands": [], "params": [], "messages": {}}
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        game.join("data/Extra.json"),
        serde_json::to_string_pretty(&json!({
            "outer": "{\"inner\":\"これはとても長い日本語の文字列です。\"}"
        }))
        .unwrap(),
    )
    .unwrap();

    let extract_rules_path = tmp.path().join("extract-rules.toml");
    fs::write(
        &extract_rules_path,
        "version = 2\n\n[[rule]]\nfile = 'Extra.json'\npath = 'outer.inner'\n",
    )
    .unwrap();

    let db_path = tmp.path().join("att.db");
    let init = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "init",
            "--name",
            "nested-json-layout",
            "--adapter",
            "rpg_maker",
            "--flavor",
            "mz",
            "--source-lang",
            "ja",
            "--target-lang",
            "zh-Hans",
            "--source",
            game.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(init.status.code(), Some(0));

    let ext = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "extract",
            "--rules",
            extract_rules_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(ext.status.code(), Some(0));

    let extra_unit = {
        let db = Database::open_existing(&db_path).unwrap();
        let proj = db.get_project().unwrap();
        db.load_resolved_units(proj.project_id)
            .unwrap()
            .into_iter()
            .find(|u| u.scope_key == "rpgm:data/Extra.json")
            .expect("Extra.json unit")
    };
    assert_eq!(extra_unit.locator_json["decode_json"], false);
    assert_eq!(
        extra_unit.locator_json["resolved_steps"][1]["json_decoded"],
        true
    );

    let patch_out = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "patch",
            "--unit-id",
            &extra_unit.unit_id.to_string(),
            "--text",
            "这是一段很长的中文字符串用来测试换行规则拦截。",
        ])
        .output()
        .unwrap();
    assert_eq!(patch_out.status.code(), Some(0));

    let layout_rules_path = tmp.path().join("layout-rules.toml");
    fs::write(
        &layout_rules_path,
        "version = 2\n\n[[rule]]\nmax_fullwidth_chars = 10\nsource_files = ['data/Extra.json']\n",
    )
    .unwrap();
    let bad_wb_dir = tmp.path().join("bad_wb_out");
    let bad_wb = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "write-back",
            "--out",
            bad_wb_dir.to_str().unwrap(),
            "--layout-rules",
            layout_rules_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(bad_wb.status.code(), Some(2));
    let bad_env: Value =
        serde_json::from_str(String::from_utf8(bad_wb.stdout).unwrap().trim()).unwrap();
    assert_eq!(bad_env["ok"], false);
    assert_eq!(bad_env["error"]["code"], "unsupported_layout_target");
    assert!(!bad_wb_dir.exists());

    {
        let db = Database::open_existing(&db_path).unwrap();
        let proj = db.get_project().unwrap();
        assert!(proj.last_write_back_at.is_none());
    }

    // 未针对 Extra.json 配置排版规则时，回写成功并正确重编码中间层 JSON
    let ok_wb_dir = tmp.path().join("ok_wb_out");
    let ok_wb = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "write-back",
            "--out",
            ok_wb_dir.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(ok_wb.status.code(), Some(0));
    let out_extra: Value =
        serde_json::from_str(&fs::read_to_string(ok_wb_dir.join("data/Extra.json")).unwrap())
            .unwrap();
    let decoded_outer: Value = serde_json::from_str(out_extra["outer"].as_str().unwrap()).unwrap();
    assert_eq!(
        decoded_outer["inner"],
        "这是一段很长的中文字符串用来测试换行规则拦截。"
    );
}

#[test]
fn extract_rule_prefix_partial_regex_match_rejected_by_layout_rules() {
    let tmp = TempDir::new().unwrap();
    let game = tmp.path().join("mz_partial_prefix");
    fs::create_dir_all(game.join("data")).unwrap();
    fs::create_dir_all(game.join("js")).unwrap();
    write_json(
        &game.join("data/System.json"),
        &json!({
            "gameTitle": "T",
            "currencyUnit": "G",
            "elements": ["", "物理"],
            "skillTypes": ["", "魔法"],
            "weaponTypes": ["", "剣"],
            "armorTypes": ["", "盾"],
            "equipTypes": ["", "武器"],
            "terms": {"basic": [], "commands": [], "params": [], "messages": {}}
        }),
    );
    write_json(
        &game.join("data/Extra.json"),
        &json!({"entry": "これはとても長い前半部分です:これは後半部分"}),
    );
    write_json(
        &game.join("data/Map001.json"),
        &json!({
            "displayName": "",
            "events": [null, {
                "id": 1,
                "pages": [{
                    "list": [
                        {"code": 357, "indent": 0, "parameters": ["MyPlug", "Cmd", "", {"msg": "前半イベントテキスト:後半"}]},
                        {"code": 0, "indent": 0, "parameters": []}
                    ]
                }]
            }]
        }),
    );
    fs::write(
        game.join("js/plugins.js"),
        "var $plugins = [\n{\"name\":\"MyPlug\",\"status\":true,\"description\":\"\",\"parameters\":{\"notice\":\"プラグイン前半:後半\"}}\n];\n",
    )
    .unwrap();

    let extract_rules_path = tmp.path().join("extract-rules.toml");
    fs::write(
        &extract_rules_path,
        r#"
version = 2

[[rule]]
file = 'Extra.json'
path = 'entry'
pattern = '\A(?<text>[^:]+)'

[[rule]]
plugin = 'MyPlug'
path = 'notice'
pattern = '\A(?<text>[^:]+)'

[[rule]]
code = 357
parameter = 3
path = 'msg'
pattern = '\A(?<text>[^:]+)'
"#,
    )
    .unwrap();

    let db_path = tmp.path().join("att.db");
    assert_eq!(
        Command::new(att_bin())
            .args([
                "--db",
                db_path.to_str().unwrap(),
                "--json",
                "init",
                "--name",
                "partial-prefix-layout",
                "--adapter",
                "rpg_maker",
                "--flavor",
                "mz",
                "--source-lang",
                "ja",
                "--target-lang",
                "zh-Hans",
                "--source",
                game.to_str().unwrap(),
            ])
            .output()
            .unwrap()
            .status
            .code(),
        Some(0)
    );

    let ext = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "extract",
            "--rules",
            extract_rules_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(
        ext.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&ext.stderr)
    );

    let rule_units = {
        let db = Database::open_existing(&db_path).unwrap();
        let proj = db.get_project().unwrap();
        db.load_resolved_units(proj.project_id)
            .unwrap()
            .into_iter()
            .filter(|u| u.locator_json.get("kind").and_then(Value::as_str) == Some("rpgm_rule"))
            .collect::<Vec<_>>()
    };
    assert_eq!(rule_units.len(), 3);
    for u in &rule_units {
        assert_eq!(u.locator_json["match_span"][0], 0);
        assert_eq!(u.locator_json["partial_match"], true);
        assert!(
            u.locator_json["match_span"][1].as_u64().unwrap()
                < u.locator_json["terminal_len"].as_u64().unwrap()
        );
        let p = Command::new(att_bin())
            .args([
                "--db",
                db_path.to_str().unwrap(),
                "--json",
                "patch",
                "--unit-id",
                &u.unit_id.to_string(),
                "--text",
                "这是一段很长的前半部分译文内容，应该被拒绝换行",
            ])
            .output()
            .unwrap();
        assert_eq!(p.status.code(), Some(0));
    }

    // 三类规则（`file`、`plugin`、`code`）中，只要 match_span=[0, K] 且 K < terminal_len，
    // 均必须被 layout-rules.toml 拒绝并返回退出码 2（`unsupported_layout_target`）。
    for (idx, selector) in [
        "source_files = ['data/Extra.json']",
        "source_files = ['js/plugins.js']",
        "source_files = ['data/Map001.json']",
    ]
    .iter()
    .enumerate()
    {
        let layout_path = tmp.path().join(format!("layout_{idx}.toml"));
        fs::write(
            &layout_path,
            format!("version = 2\n\n[[rule]]\nmax_fullwidth_chars = 6\n{selector}\n"),
        )
        .unwrap();
        let bad_wb_dir = tmp.path().join(format!("bad_wb_{idx}"));
        let bad_wb = Command::new(att_bin())
            .args([
                "--db",
                db_path.to_str().unwrap(),
                "--json",
                "write-back",
                "--out",
                bad_wb_dir.to_str().unwrap(),
                "--layout-rules",
                layout_path.to_str().unwrap(),
            ])
            .output()
            .unwrap();
        assert_eq!(bad_wb.status.code(), Some(2), "selector={selector}");
        let bad_env: Value =
            serde_json::from_str(String::from_utf8(bad_wb.stdout).unwrap().trim()).unwrap();
        assert_eq!(bad_env["ok"], false);
        assert_eq!(bad_env["error"]["code"], "unsupported_layout_target");
        assert!(!bad_wb_dir.exists());
    }

    // 若排版规则未命中这些局部槽位，回写应成功并完整保留后缀文本
    let ok_wb_dir = tmp.path().join("ok_wb");
    let ok_wb = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "write-back",
            "--out",
            ok_wb_dir.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(ok_wb.status.code(), Some(0));
    let out_extra: Value =
        serde_json::from_str(&fs::read_to_string(ok_wb_dir.join("data/Extra.json")).unwrap())
            .unwrap();
    assert_eq!(
        out_extra["entry"],
        "这是一段很长的前半部分译文内容，应该被拒绝换行:これは後半部分"
    );
}

#[test]
fn cli_extract_rule_reorder_preserves_patched_and_incremental_write_back_preserves_fonts() {
    let tmp = TempDir::new().unwrap();
    let game = tmp.path().join("mz_cli_incremental");
    fs::create_dir_all(game.join("data")).unwrap();
    fs::create_dir_all(game.join("fonts")).unwrap();
    write_json(
        &game.join("data/System.json"),
        &json!({
            "gameTitle": "元のタイトル",
            "terms": {"basic": [], "commands": [], "params": [], "messages": {}}
        }),
    );
    write_json(&game.join("data/Extra0.json"), &json!({"title": "ゼロ"}));
    write_json(&game.join("data/Extra1.json"), &json!({"title": "イチ"}));
    write_json(&game.join("data/Extra2.json"), &json!({"title": "ニ"}));
    fs::write(game.join("fonts/mplus.ttf"), b"ORIG_FONT").unwrap();

    let db_path = tmp.path().join(".att/att.db");
    assert_eq!(
        Command::new(att_bin())
            .args([
                "--db",
                db_path.to_str().unwrap(),
                "--json",
                "init",
                "--name",
                "cli-incremental",
                "--adapter",
                "rpg_maker",
                "--flavor",
                "mz",
                "--source-lang",
                "ja",
                "--target-lang",
                "zh-Hans",
                "--source",
                game.to_str().unwrap(),
            ])
            .output()
            .unwrap()
            .status
            .code(),
        Some(0)
    );

    let rules_v1 = tmp.path().join("rules_v1.toml");
    fs::write(
        &rules_v1,
        "version = 2\n[[rule]]\nfile = 'Extra1.json'\npath = 'title'\n[[rule]]\nfile = 'Extra2.json'\npath = 'title'\n",
    )
    .unwrap();
    let ext1 = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "extract",
            "--rules",
            rules_v1.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(ext1.status.code(), Some(0));

    let extra2_uid = {
        let db = Database::open_existing(&db_path).unwrap();
        let proj = db.get_project().unwrap();
        db.load_resolved_units(proj.project_id)
            .unwrap()
            .into_iter()
            .find(|u| u.scope_key == "rpgm:data/Extra2.json")
            .unwrap()
            .unit_id
    };
    assert_eq!(
        Command::new(att_bin())
            .args([
                "--db",
                db_path.to_str().unwrap(),
                "--json",
                "patch",
                "--unit-id",
                &extra2_uid.to_string(),
                "--text",
                "二号定稿",
            ])
            .output()
            .unwrap()
            .status
            .code(),
        Some(0)
    );

    // 头部插入新规则并颠倒顺序重提，验证 Extra2 的 Patched 定稿零丢失
    let rules_v2 = tmp.path().join("rules_v2.toml");
    fs::write(
        &rules_v2,
        "version = 2\n[[rule]]\nfile = 'Extra0.json'\npath = 'title'\n[[rule]]\nfile = 'Extra2.json'\npath = 'title'\n[[rule]]\nfile = 'Extra1.json'\npath = 'title'\n",
    )
    .unwrap();
    let ext2 = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "extract",
            "--rules",
            rules_v2.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(ext2.status.code(), Some(0));
    let ext2_env: Value =
        serde_json::from_str(String::from_utf8(ext2.stdout).unwrap().trim()).unwrap();
    assert_eq!(ext2_env["data"]["deleted_units"], 0);
    {
        let db = Database::open_existing(&db_path).unwrap();
        let proj = db.get_project().unwrap();
        let u = db
            .load_resolved_units(proj.project_id)
            .unwrap()
            .into_iter()
            .find(|u| u.scope_key == "rpgm:data/Extra2.json")
            .unwrap();
        assert_eq!(u.unit_id, extra2_uid);
        assert_eq!(u.status, UnitStatus::Patched);
        assert_eq!(u.final_text, "二号定稿");
    }

    // 首次写回 -> 替换字体 -> 二次增量写回不覆盖已有字体
    let out_dir = tmp.path().join("wb_inc_out");
    let wb1 = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "write-back",
            "--out",
            out_dir.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(wb1.status.code(), Some(0));
    assert_eq!(
        fs::read(out_dir.join("fonts/mplus.ttf")).unwrap(),
        b"ORIG_FONT"
    );

    fs::write(out_dir.join("fonts/mplus.ttf"), b"CUSTOM_FONT").unwrap();
    let wb2 = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "write-back",
            "--out",
            out_dir.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(wb2.status.code(), Some(0));
    let wb2_env: Value =
        serde_json::from_str(String::from_utf8(wb2.stdout).unwrap().trim()).unwrap();
    assert_eq!(wb2_env["data"]["files_copied"], 0);
    assert_eq!(
        fs::read(out_dir.join("fonts/mplus.ttf")).unwrap(),
        b"CUSTOM_FONT"
    );

    // 篡改源文件后写回 -> 退出码 2 且返回 write_back_source_mismatch
    write_json(&game.join("data/Extra2.json"), &json!({"title": "改変済"}));
    let bad_out = tmp.path().join("wb_mismatch_out");
    let wb3 = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "write-back",
            "--out",
            bad_out.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(wb3.status.code(), Some(2));
    let wb3_env: Value =
        serde_json::from_str(String::from_utf8(wb3.stdout).unwrap().trim()).unwrap();
    assert_eq!(wb3_env["error"]["code"], "write_back_source_mismatch");
    assert!(!bad_out.exists());
}

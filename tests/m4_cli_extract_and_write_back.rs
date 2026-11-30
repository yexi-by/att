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

                // Extract pending unit_ids and masked_source from the prompt user payload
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
                                // Preserve any placeholder tokens in `src` while producing valid zh-Hans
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
async fn full_cli_pipeline_init_scan_extract_translate_patch_write_back_and_negative_guards() {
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

    // 1. init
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

    // 2. scan --save-to-db --emit-scaffold
    let scaffold = tmp.path().join("scaffold");
    let scan = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "scan",
            "--save-to-db",
            "--emit-scaffold",
            scaffold.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(scan.status.code(), Some(0));

    // 3. Initial extract with --rules & --dialogue-rules & --placeholders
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
    // Actors.json profile "12345" has no Japanese/natural letters -> Skipped by language admission
    assert!(ext1_env["data"]["skipped"].as_u64().unwrap() >= 1);

    // Check `unit_ids` selector on re-extract! Find Extra.json unit_id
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

    // Re-extract omitting --rules and --dialogue-rules (reuses DB snapshots!) while passing --placeholders with unit_ids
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

    // Restore wrapper placeholder for Map001 body before translating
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

    // Negative extract test: colliding rule -> exit 2 AND zero DB writes!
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
        // Zero new runs, and ExtractRules resource still holds old Extra.json rule!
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

    // 4. Translate via local Mock HTTP server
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

    // 5. Patch System.json gameTitle manually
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

    // 6. Write-back with tight layout-rules.toml triggering non-blocking `layout_overflow` warning + exit 0
    let layout_rules_path = tmp.path().join("layout-rules.toml");
    fs::write(
        &layout_rules_path,
        "version = 2\n[[rule]]\nmax_fullwidth_chars = 6\nkinds = ['dialogue']\nroles = ['body']\n",
    )
    .unwrap();

    // First test unsafe --out inside game_dir -> exit 2, zero DB writes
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

    // Check DB last_write_back_at & translation_runs
    {
        let db = Database::open_existing(&db_path).unwrap();
        let proj = db.get_project().unwrap();
        assert!(proj.last_write_back_at.is_some());
        let runs = db.recent_runs(proj.project_id, 10).unwrap();
        assert!(runs.iter().any(|r| r.command == RunCommand::WriteBack));
    }

    // Check 3-place title sync in wb_out
    let out_pkg: Value =
        serde_json::from_str(&fs::read_to_string(out_dir.join("package.json")).unwrap()).unwrap();
    assert_eq!(out_pkg["window"]["title"], "冒险物语_定稿");
    let out_html = fs::read_to_string(out_dir.join("www/index.html")).unwrap();
    assert!(out_html.contains("<title>冒险物语_定稿</title>"));

    // 7. `rule = []` clears extract rules & layout rules snapshots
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
        // Patched title unit should have remained Patched because its source_hash did not change
        let title_u = db
            .load_resolved_units(proj.project_id)
            .unwrap()
            .into_iter()
            .find(|u| u.unit_key == "gameTitle")
            .unwrap();
        assert_eq!(title_u.status, UnitStatus::Patched);
    }

    // 8. `att status` reports counts & runs cleanly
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

    // MZ game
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
        assert_eq!(db.recent_runs(proj.project_id, 10).unwrap().len(), 1); // only `init`
    }

    // JSONL project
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

    // Normal JSONL extract + patch + write-back via CLI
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

    // Negative: LayoutRules targeting decode_json=true unit must fail with exit 2 and leave last_write_back_at None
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

    // Positive: write-back succeeds and produces valid re-encoded JSON string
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

    // Without layout rules targeting Extra.json, write-back succeeds and re-encodes intermediate JSON cleanly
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

    // All three rule types (`file`, `plugin`, `code`) with match_span=[0, K] where K < terminal_len
    // must be rejected by layout-rules.toml with exit 2 (`unsupported_layout_target`).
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

    // Without layout-rules targeting those partial slots, write-back succeeds and preserves suffixes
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

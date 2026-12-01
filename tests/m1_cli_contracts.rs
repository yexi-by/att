use std::process::Command;

use att::cli::{self, execute_cli, parse_from_args};
use att::db::Database;
use att::error::EXIT_CANCELLED;
use att::ir::{
    GroupKind, IrGroup, IrScope, IrUnit, RunCommand, RunStatus, UnitRole, UnitStatus,
    compute_source_hash,
};
use serde_json::Value;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

fn att_bin() -> &'static str {
    env!("CARGO_BIN_EXE_att")
}

#[test]
fn cli_help_exits_zero_and_rejects_legacy_subcommands_with_json_exit_2() {
    let help = Command::new(att_bin()).arg("--help").output().unwrap();
    assert_eq!(help.status.code(), Some(0));

    // 传入 --json 时，1.0 遗留子命令 `mv` 必须以退出码 2 失败并输出单行 JSON 信封
    let bad = Command::new(att_bin())
        .args(["--json", "mv", "extract"])
        .output()
        .unwrap();
    assert_eq!(bad.status.code(), Some(2));
    let stdout = String::from_utf8(bad.stdout).unwrap();
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 1, "JSON output must be single-line: {stdout}");
    let env: Value = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(env["ok"], false);
    assert_eq!(env["command"], "cli");
    assert_eq!(env["exit_code"], 2);
    assert_eq!(env["error"]["code"], "invalid_arguments");

    // 未知位置参数后接合法子命令时，仍应将 command 上报为 "cli"
    let bad_mv_query = Command::new(att_bin())
        .args(["--db", "dummy.db", "--json", "mv", "query"])
        .output()
        .unwrap();
    assert_eq!(bad_mv_query.status.code(), Some(2));
    let env_mv_query: Value =
        serde_json::from_str(String::from_utf8(bad_mv_query.stdout).unwrap().trim()).unwrap();
    assert_eq!(env_mv_query["ok"], false);
    assert_eq!(env_mv_query["command"], "cli");
    assert_eq!(env_mv_query["exit_code"], 2);
    assert_eq!(env_mv_query["error"]["code"], "invalid_arguments");

    // 已知子命令携带未知选项时，JSON 信封应保留子命令名称
    let bad_query = Command::new(att_bin())
        .args(["query", "--json", "--unknown-flag"])
        .output()
        .unwrap();
    assert_eq!(bad_query.status.code(), Some(2));
    let env_q: Value =
        serde_json::from_str(String::from_utf8(bad_query.stdout).unwrap().trim()).unwrap();
    assert_eq!(env_q["command"], "query");
    assert_eq!(env_q["exit_code"], 2);
}

#[test]
fn cli_mine_on_uninitialized_db_exits_1() {
    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("missing.db");

    let out = Command::new(att_bin())
        .args(["--db", db_path.to_str().unwrap(), "--json", "mine"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(!db_path.exists());
    let env: Value = serde_json::from_str(String::from_utf8(out.stdout).unwrap().trim()).unwrap();
    assert_eq!(env["ok"], false);
    assert_eq!(env["command"], "mine");
    assert_eq!(env["exit_code"], 1);
    assert_eq!(env["error"]["code"], "db_not_found");
}

#[test]
fn cli_end_to_end_init_query_patch_and_status_with_json_envelopes() {
    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join(".att").join("att.db");
    let game_dir = tmp.path().join("game");
    std::fs::create_dir_all(&game_dir).unwrap();

    // 1. 执行 init
    let init_out = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "init",
            "--name",
            "demo",
            "--adapter",
            "rpg_maker",
            "--flavor",
            "mv",
            "--source-lang",
            "ja",
            "--target-lang",
            "zh-hans",
            "--source",
            game_dir.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(
        init_out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&init_out.stderr)
    );
    let init_env: Value =
        serde_json::from_str(String::from_utf8(init_out.stdout).unwrap().trim()).unwrap();
    assert_eq!(init_env["ok"], true);
    assert_eq!(init_env["command"], "init");
    assert_eq!(init_env["data"]["target_lang"], "zh-Hans");

    // 通过 Database API 预置一条单元，用于端到端测试 query 与 patch CLI
    let unit_hash = compute_source_hash("body", UnitRole::Body, "テスト");
    {
        let mut db = Database::open_existing(&db_path).unwrap();
        let proj = db.get_project().unwrap();
        db.reextract_ir(
            proj.project_id,
            &[IrScope {
                scope_key: "rpgm:data/Map001.json".to_string(),
                scope_ordinal: 0,
                title: "Map001".to_string(),
                source_file: "data/Map001.json".to_string(),
                metadata_json: serde_json::json!({}),
                groups: vec![IrGroup {
                    group_key: "g0".to_string(),
                    group_ordinal: 0,
                    kind: GroupKind::Dialogue,
                    context_note: String::new(),
                    metadata_json: serde_json::json!({}),
                    units: vec![IrUnit {
                        unit_key: "body".to_string(),
                        unit_ordinal: 0,
                        role: UnitRole::Body,
                        source_text: "テスト".to_string(),
                        source_hash: unit_hash.clone(),
                        locator_json: serde_json::json!({"kind": "rpgm_db", "file": "data/Actors.json", "entry_index": 1, "field": "name"}),
                        protected_spans: vec![],
                        initial_status: UnitStatus::Pending,
                    }],
                }],
            }],
            false,
        )
        .unwrap();
    }

    // 2. 执行 query --json
    let query_out = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "query",
            "--status",
            "pending",
        ])
        .output()
        .unwrap();
    assert_eq!(query_out.status.code(), Some(0));
    let query_env: Value =
        serde_json::from_str(String::from_utf8(query_out.stdout).unwrap().trim()).unwrap();
    assert_eq!(query_env["data"]["total_matched"], 1);
    let unit_id = query_env["data"]["results"][0]["unit_id"].as_i64().unwrap();

    // 3. patch 冲突 -> 退出码 2，且 data 为 {applied: 0, rolled_back: true}
    let bad_patch = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "patch",
            "--unit-id",
            &unit_id.to_string(),
            "--text",
            "测试",
            "--expected-source-hash",
            &"f".repeat(64),
        ])
        .output()
        .unwrap();
    assert_eq!(bad_patch.status.code(), Some(2));
    let bad_patch_env: Value =
        serde_json::from_str(String::from_utf8(bad_patch.stdout).unwrap().trim()).unwrap();
    assert_eq!(bad_patch_env["ok"], false);
    assert_eq!(bad_patch_env["exit_code"], 2);
    assert_eq!(bad_patch_env["data"]["applied"], 0);
    assert_eq!(bad_patch_env["data"]["rolled_back"], true);
    assert_eq!(
        bad_patch_env["error"]["code"],
        "patch_validation_or_conflict"
    );

    // 4. 通过 --input JSONL 批量 patch -> 退出码 0
    let patch_file = tmp.path().join("patches.jsonl");
    std::fs::write(
        &patch_file,
        format!(
            "{{\"unit_id\":{},\"translated_text\":\"测试\",\"expected_source_hash\":\"{}\",\"clear_review_flags\":true}}\n",
            unit_id, unit_hash
        ),
    )
    .unwrap();
    let good_patch = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "patch",
            "--input",
            patch_file.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(good_patch.status.code(), Some(0));
    let good_patch_env: Value =
        serde_json::from_str(String::from_utf8(good_patch.stdout).unwrap().trim()).unwrap();
    assert_eq!(good_patch_env["ok"], true);
    assert_eq!(good_patch_env["data"]["applied"], 1);

    // 5. 执行 status --json（必须保持只读，即 translation_runs 中不产生 'status' 记录）
    let status_out = Command::new(att_bin())
        .args(["--db", db_path.to_str().unwrap(), "--json", "status"])
        .output()
        .unwrap();
    assert_eq!(status_out.status.code(), Some(0));
    let status_env: Value =
        serde_json::from_str(String::from_utf8(status_out.stdout).unwrap().trim()).unwrap();
    assert_eq!(status_env["ok"], true);
    assert_eq!(status_env["data"]["counts_by_status"]["patched"], 1);
    assert_eq!(
        status_env["data"]["recent_runs"].as_array().unwrap().len(),
        2
    ); // 仅含 init 与 patch

    // 6. 通过标准输入（`--input -`）传入 JSON 数组并执行 --dry-run
    use std::io::Write;
    let mut child = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "patch",
            "--input",
            "-",
            "--dry-run",
        ])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    {
        let stdin = child.stdin.as_mut().unwrap();
        write!(
            stdin,
            "[{{\"unit_id\":{},\"translated_text\":\"测试2\",\"expected_source_hash\":\"{}\"}}]",
            unit_id, unit_hash
        )
        .unwrap();
    }
    let dry_out = child.wait_with_output().unwrap();
    assert_eq!(dry_out.status.code(), Some(0));
    let dry_env: Value =
        serde_json::from_str(String::from_utf8(dry_out.stdout).unwrap().trim()).unwrap();
    assert_eq!(dry_env["data"]["dry_run"], true);
    assert_eq!(dry_env["data"]["applied"], 0);
    assert_eq!(dry_env["data"]["validated"], 1);

    // 7. 对已有数据库重复执行 init -> 退出码 1
    let dup_init = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "init",
            "--name",
            "demo2",
            "--adapter",
            "jsonl",
            "--source-lang",
            "ja",
            "--target-lang",
            "zh-Hans",
            "--source",
            game_dir.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(dup_init.status.code(), Some(1));
    let dup_env: Value =
        serde_json::from_str(String::from_utf8(dup_init.stdout).unwrap().trim()).unwrap();
    assert_eq!(dup_env["error"]["code"], "project_already_exists");
}

#[test]
fn cli_init_validation_and_config_parameters_parsing() {
    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("init_val.db");
    let game_dir = tmp.path().join("game");
    std::fs::create_dir_all(&game_dir).unwrap();

    // jsonl 搭配 --flavor 必须返回退出码 2
    let bad_flavor = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "init",
            "--name",
            "j",
            "--adapter",
            "jsonl",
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
    assert_eq!(bad_flavor.status.code(), Some(2));
    assert!(!db_path.exists());

    // --name 为空必须返回退出码 2 且不得创建 --db 文件
    let empty_name_db = tmp.path().join("empty_name.db");
    let bad_name = Command::new(att_bin())
        .args([
            "--db",
            empty_name_db.to_str().unwrap(),
            "--json",
            "init",
            "--name",
            "",
            "--adapter",
            "jsonl",
            "--source-lang",
            "ja",
            "--target-lang",
            "zh-Hans",
            "--source",
            game_dir.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(bad_name.status.code(), Some(2));
    assert!(
        !empty_name_db.exists(),
        "att init with empty --name must not create DB file"
    );

    // 规范化后的 source_lang 与 target_lang 相同时，必须返回退出码 2 且不得创建 --db 文件
    let same_lang_db = tmp.path().join("same_lang.db");
    let bad_lang = Command::new(att_bin())
        .args([
            "--db",
            same_lang_db.to_str().unwrap(),
            "--json",
            "init",
            "--name",
            "same-lang-proj",
            "--adapter",
            "jsonl",
            "--source-lang",
            "ja",
            "--target-lang",
            "JA",
            "--source",
            game_dir.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(bad_lang.status.code(), Some(2));
    assert!(
        !same_lang_db.exists(),
        "att init with equal source/target lang must not create DB file"
    );

    // 含 [llm.profiles.primary.parameters] 的合法配置应在 arbitrary_precision 模式下正确解析
    let valid_toml = tmp.path().join("att.toml");
    std::fs::write(
        &valid_toml,
        r#"
[translation]
default_profile = "primary"
target_task_user_message_characters = 16000
sliding_window_groups = 3
tier1_max_retries = 1

[write_back]
repair_punctuation = true
complete_continuation_whitespace = true

[llm.profiles.primary]
protocol = "chat_completions"
url = "https://api.example.com/v1"
api_key_env = "ATT_LLM_API_KEY"
model = "gpt-4o-mini"
structured_outputs = "strict"
proxy = "http://127.0.0.1:7890"

[llm.profiles.primary.parameters]
max_output_tokens = 2048
reasoning_effort = "medium"
"#,
    )
    .unwrap();
    let (cfg, _) = att::config::AppConfig::load(Some(&valid_toml), true).unwrap();
    let (_, prof) = cfg.profile(None).unwrap();
    assert_eq!(prof.parameters["max_output_tokens"].as_i64(), Some(2048));
}

#[test]
fn config_validation_rejects_blank_api_key_env_and_bad_urls() {
    let tmp = TempDir::new().unwrap();
    let bad_env_toml = tmp.path().join("bad_env.toml");
    std::fs::write(
        &bad_env_toml,
        r#"
[llm.profiles.primary]
protocol = "chat_completions"
url = "https://api.example.com/v1"
api_key_env = "   "
model = "gpt-4o-mini"
"#,
    )
    .unwrap();
    let err1 = att::config::AppConfig::load(Some(&bad_env_toml), true).unwrap_err();
    assert_eq!(err1.exit_code(), 1);

    let bad_scheme_toml = tmp.path().join("bad_scheme.toml");
    std::fs::write(
        &bad_scheme_toml,
        r#"
[llm.profiles.primary]
protocol = "responses"
url = "ftp://api.example.com/v1"
api_key_env = "ATT_LLM_API_KEY"
model = "gpt-4.1"
"#,
    )
    .unwrap();
    let err2 = att::config::AppConfig::load(Some(&bad_scheme_toml), true).unwrap_err();
    assert_eq!(err2.exit_code(), 1);

    let bad_proxy_toml = tmp.path().join("bad_proxy.toml");
    std::fs::write(
        &bad_proxy_toml,
        r#"
[llm.profiles.primary]
protocol = "chat_completions"
url = "https://api.example.com/v1"
api_key_env = "ATT_LLM_API_KEY"
model = "gpt-4o-mini"
proxy = "not a url"
"#,
    )
    .unwrap();
    let err3 = att::config::AppConfig::load(Some(&bad_proxy_toml), true).unwrap_err();
    assert_eq!(err3.exit_code(), 1);
}

#[tokio::test]
async fn cancellation_token_marks_open_runs_cancelled_and_returns_130() {
    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join(".att").join("att.db");
    let game_dir = tmp.path().join("game");
    std::fs::create_dir_all(&game_dir).unwrap();

    let mut db = Database::open_or_create(&db_path).unwrap();
    let proj = db
        .init_project(&att::db::repo::InitProjectParams {
            name: "cancel-test".to_string(),
            adapter: att::ir::AdapterKind::Jsonl,
            engine_flavor: None,
            source_lang: "ja".to_string(),
            target_lang: "zh-Hans".to_string(),
            source_root: game_dir.to_string_lossy().into_owned(),
        })
        .unwrap();
    let run_id = db
        .start_run(proj.project_id, RunCommand::Translate, None, None)
        .unwrap();
    drop(db);

    let parsed =
        parse_from_args(["att", "--db", db_path.to_str().unwrap(), "--json", "status"]).unwrap();

    let cancel = CancellationToken::new();
    cancel.cancel();
    let err = execute_cli(&parsed, cancel).await.expect_err("must cancel");
    assert_eq!(err.exit_code(), EXIT_CANCELLED);
    assert_eq!(
        cli::error_data_for_command("status", &err),
        serde_json::json!({})
    );

    let db_after = Database::open_existing(&db_path).unwrap();
    let runs = db_after.recent_runs(proj.project_id, 5).unwrap();
    let r = runs.iter().find(|r| r.run_id == run_id).unwrap();
    assert_eq!(r.status, RunStatus::Cancelled);
}

#[test]
fn cli_patch_accepts_overlapping_opaque_spans_and_rejects_cross_nested_symmetric_wrappers() {
    use att::ir::{AdapterKind, ProtectedSpan};

    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join(".att").join("att.db");
    let src_dir = tmp.path().join("src");
    std::fs::create_dir_all(&src_dir).unwrap();

    let overlap_src = "⟪foo⟫ and ⟪";
    let wrapper_src = "<msg>*hi*</msg>";
    let overlap_hash = compute_source_hash("u_overlap", UnitRole::Body, overlap_src);
    let wrapper_hash = compute_source_hash("u_wrapper", UnitRole::Body, wrapper_src);

    let (uid_overlap, uid_wrapper) = {
        let mut db = Database::open_or_create(&db_path).unwrap();
        let proj = db
            .init_project(&att::db::repo::InitProjectParams {
                name: "span-cli-test".to_string(),
                adapter: AdapterKind::Jsonl,
                engine_flavor: None,
                source_lang: "ja".to_string(),
                target_lang: "zh-Hans".to_string(),
                source_root: src_dir.to_string_lossy().into_owned(),
            })
            .unwrap();

        db.reextract_ir(
            proj.project_id,
            &[IrScope {
                scope_key: "jsonl:test.jsonl".to_string(),
                scope_ordinal: 0,
                title: "test".to_string(),
                source_file: "test.jsonl".to_string(),
                metadata_json: serde_json::json!({}),
                groups: vec![IrGroup {
                    group_key: "g0".to_string(),
                    group_ordinal: 0,
                    kind: GroupKind::Dialogue,
                    context_note: String::new(),
                    metadata_json: serde_json::json!({}),
                    units: vec![
                        IrUnit {
                            unit_key: "u_overlap".to_string(),
                            unit_ordinal: 0,
                            role: UnitRole::Body,
                            source_text: overlap_src.to_string(),
                            source_hash: overlap_hash.clone(),
                            locator_json: serde_json::json!({"kind": "jsonl", "line": 1}),
                            protected_spans: vec![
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
                            ],
                            initial_status: UnitStatus::Pending,
                        },
                        IrUnit {
                            unit_key: "u_wrapper".to_string(),
                            unit_ordinal: 1,
                            role: UnitRole::Body,
                            source_text: wrapper_src.to_string(),
                            source_hash: wrapper_hash.clone(),
                            locator_json: serde_json::json!({"kind": "jsonl", "line": 2}),
                            protected_spans: vec![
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
                            ],
                            initial_status: UnitStatus::Pending,
                        },
                    ],
                }],
            }],
            false,
        )
        .unwrap();

        let q = db
            .query_units(proj.project_id, &att::db::repo::QueryFilter::default())
            .unwrap();
        (q.results[0].unit_id, q.results[1].unit_id)
    };

    // (a) 子串重叠的 Opaque span 校验通过 -> 退出码 0
    let ok_overlap = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "patch",
            "--dry-run",
            "--unit-id",
            &uid_overlap.to_string(),
            "--text",
            "⟪foo⟫ 与 ⟪",
            "--expected-source-hash",
            &overlap_hash,
        ])
        .output()
        .unwrap();
    assert_eq!(
        ok_overlap.status.code(),
        Some(0),
        "stdout: {}",
        String::from_utf8_lossy(&ok_overlap.stdout)
    );

    // (b) 嵌套合法的对称 Wrapper 校验通过 -> 退出码 0
    let ok_wrapper = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "patch",
            "--dry-run",
            "--unit-id",
            &uid_wrapper.to_string(),
            "--text",
            "<msg>*你好*</msg>",
            "--expected-source-hash",
            &wrapper_hash,
        ])
        .output()
        .unwrap();
    assert_eq!(
        ok_wrapper.status.code(),
        Some(0),
        "stdout: {}",
        String::from_utf8_lossy(&ok_wrapper.stdout)
    );

    // (b) 交叉嵌套的对称 Wrapper 被拒绝 -> 退出码 2 且原因为 protected_span_mismatch
    let bad_wrapper = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "patch",
            "--dry-run",
            "--unit-id",
            &uid_wrapper.to_string(),
            "--text",
            "<msg>*hi</msg>*",
            "--expected-source-hash",
            &wrapper_hash,
        ])
        .output()
        .unwrap();
    assert_eq!(bad_wrapper.status.code(), Some(2));
    let env_bad: Value =
        serde_json::from_str(String::from_utf8(bad_wrapper.stdout).unwrap().trim()).unwrap();
    assert_eq!(env_bad["ok"], false);
    assert_eq!(env_bad["exit_code"], 2);
    assert_eq!(
        env_bad["error"]["details"]["conflicts"][0]["reason"],
        "protected_span_mismatch"
    );
}

#[test]
fn cli_patch_accepts_nested_sym_around_asym_and_substring_overlapping_wrappers() {
    use att::ir::{AdapterKind, ProtectedSpan};

    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join(".att").join("att.db");
    let src_dir = tmp.path().join("src");
    std::fs::create_dir_all(&src_dir).unwrap();

    let sym_asym_src = "*a<msg>*b*</msg>*";
    let asym_sym_src = "<msg>*hi*</msg>";
    let substr_wrap_src = "<<hi>> <there>";
    let sym_asym_hash = compute_source_hash("u_sym_asym", UnitRole::Body, sym_asym_src);
    let asym_sym_hash = compute_source_hash("u_asym_sym", UnitRole::Body, asym_sym_src);
    let substr_wrap_hash = compute_source_hash("u_substr", UnitRole::Body, substr_wrap_src);

    let (uid_sym_asym, uid_asym_sym, uid_substr) = {
        let mut db = Database::open_or_create(&db_path).unwrap();
        let proj = db
            .init_project(&att::db::repo::InitProjectParams {
                name: "wrapper-edge-cli-test".to_string(),
                adapter: AdapterKind::Jsonl,
                engine_flavor: None,
                source_lang: "ja".to_string(),
                target_lang: "zh-Hans".to_string(),
                source_root: src_dir.to_string_lossy().into_owned(),
            })
            .unwrap();

        db.reextract_ir(
            proj.project_id,
            &[IrScope {
                scope_key: "jsonl:edge.jsonl".to_string(),
                scope_ordinal: 0,
                title: "edge".to_string(),
                source_file: "edge.jsonl".to_string(),
                metadata_json: serde_json::json!({}),
                groups: vec![IrGroup {
                    group_key: "g0".to_string(),
                    group_ordinal: 0,
                    kind: GroupKind::Dialogue,
                    context_note: String::new(),
                    metadata_json: serde_json::json!({}),
                    units: vec![
                        IrUnit {
                            unit_key: "u_sym_asym".to_string(),
                            unit_ordinal: 0,
                            role: UnitRole::Body,
                            source_text: sym_asym_src.to_string(),
                            source_hash: sym_asym_hash.clone(),
                            locator_json: serde_json::json!({"kind": "jsonl", "line": 1}),
                            protected_spans: vec![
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
                            ],
                            initial_status: UnitStatus::Pending,
                        },
                        IrUnit {
                            unit_key: "u_asym_sym".to_string(),
                            unit_ordinal: 1,
                            role: UnitRole::Body,
                            source_text: asym_sym_src.to_string(),
                            source_hash: asym_sym_hash.clone(),
                            locator_json: serde_json::json!({"kind": "jsonl", "line": 2}),
                            protected_spans: vec![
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
                            ],
                            initial_status: UnitStatus::Pending,
                        },
                        IrUnit {
                            unit_key: "u_substr".to_string(),
                            unit_ordinal: 2,
                            role: UnitRole::Body,
                            source_text: substr_wrap_src.to_string(),
                            source_hash: substr_wrap_hash.clone(),
                            locator_json: serde_json::json!({"kind": "jsonl", "line": 3}),
                            protected_spans: vec![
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
                            ],
                            initial_status: UnitStatus::Pending,
                        },
                    ],
                }],
            }],
            false,
        )
        .unwrap();

        let q = db
            .query_units(proj.project_id, &att::db::repo::QueryFilter::default())
            .unwrap();
        (
            q.results[0].unit_id,
            q.results[1].unit_id,
            q.results[2].unit_id,
        )
    };

    // (a) 外层对称 Wrapper 包裹非对称 Wrapper -> 退出码 0
    let ok_sym_asym = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "patch",
            "--dry-run",
            "--unit-id",
            &uid_sym_asym.to_string(),
            "--text",
            "*甲<msg>*乙*</msg>*",
            "--expected-source-hash",
            &sym_asym_hash,
        ])
        .output()
        .unwrap();
    assert_eq!(
        ok_sym_asym.status.code(),
        Some(0),
        "stdout: {}",
        String::from_utf8_lossy(&ok_sym_asym.stdout)
    );

    // (a-neg) 交叉嵌套的对称 + 非对称 Wrapper 仍应被拒绝 -> 退出码 2
    let bad_asym_sym = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "patch",
            "--dry-run",
            "--unit-id",
            &uid_asym_sym.to_string(),
            "--text",
            "<msg>*hi</msg>*",
            "--expected-source-hash",
            &asym_sym_hash,
        ])
        .output()
        .unwrap();
    assert_eq!(bad_asym_sym.status.code(), Some(2));
    let env_bad_asym: Value =
        serde_json::from_str(String::from_utf8(bad_asym_sym.stdout).unwrap().trim()).unwrap();
    assert_eq!(
        env_bad_asym["error"]["details"]["conflicts"][0]["reason"],
        "protected_span_mismatch"
    );

    // (b) 定界符存在子串重叠的 Wrapper `<<hi>> <there>` -> 退出码 0
    let ok_substr = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "patch",
            "--dry-run",
            "--unit-id",
            &uid_substr.to_string(),
            "--text",
            "<<你好>> <这里>",
            "--expected-source-hash",
            &substr_wrap_hash,
        ])
        .output()
        .unwrap();
    assert_eq!(
        ok_substr.status.code(),
        Some(0),
        "stdout: {}",
        String::from_utf8_lossy(&ok_substr.stdout)
    );

    // (b-neg) 交叉嵌套的子串重叠 Wrapper `<<hi> <there>>` -> 退出码 2
    let bad_substr = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "patch",
            "--dry-run",
            "--unit-id",
            &uid_substr.to_string(),
            "--text",
            "<<hi> <there>>",
            "--expected-source-hash",
            &substr_wrap_hash,
        ])
        .output()
        .unwrap();
    assert_eq!(bad_substr.status.code(), Some(2));
    let env_bad_substr: Value =
        serde_json::from_str(String::from_utf8(bad_substr.stdout).unwrap().trim()).unwrap();
    assert_eq!(
        env_bad_substr["error"]["details"]["conflicts"][0]["reason"],
        "protected_span_mismatch"
    );
    let msg = env_bad_substr["error"]["details"]["conflicts"][0]["message"]
        .as_str()
        .unwrap();
    assert!(
        msg.contains("mismatched wrapper nesting"),
        "unexpected error message: {msg}"
    );
}

#[test]
fn cli_patch_accepts_shared_wrapper_delimiters_and_opaque_containing_wrapper_delimiters() {
    use att::ir::{AdapterKind, ProtectedSpan};

    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join(".att").join("att.db");
    let src_dir = tmp.path().join("src");
    std::fs::create_dir_all(&src_dir).unwrap();

    let shared_close_src = "[color=1]a[/color] [color=2]b[/color]";
    let cross_nest_src = "[color=1]a<msg>b</msg>[/color]";
    let bracket_var_src = "\\V[12] [hp]";
    let angle_br_src = "<br> <hi>";

    let shared_close_hash = compute_source_hash("u_shared_close", UnitRole::Body, shared_close_src);
    let cross_nest_hash = compute_source_hash("u_cross_nest", UnitRole::Body, cross_nest_src);
    let bracket_var_hash = compute_source_hash("u_bracket_var", UnitRole::Body, bracket_var_src);
    let angle_br_hash = compute_source_hash("u_angle_br", UnitRole::Body, angle_br_src);

    let (uid_shared_close, uid_cross_nest, uid_bracket_var, uid_angle_br) = {
        let mut db = Database::open_or_create(&db_path).unwrap();
        let proj = db
            .init_project(&att::db::repo::InitProjectParams {
                name: "shared-and-opaque-cli-test".to_string(),
                adapter: AdapterKind::Jsonl,
                engine_flavor: None,
                source_lang: "ja".to_string(),
                target_lang: "zh-Hans".to_string(),
                source_root: src_dir.to_string_lossy().into_owned(),
            })
            .unwrap();

        db.reextract_ir(
            proj.project_id,
            &[IrScope {
                scope_key: "jsonl:r4.jsonl".to_string(),
                scope_ordinal: 0,
                title: "r4".to_string(),
                source_file: "r4.jsonl".to_string(),
                metadata_json: serde_json::json!({}),
                groups: vec![IrGroup {
                    group_key: "g0".to_string(),
                    group_ordinal: 0,
                    kind: GroupKind::Dialogue,
                    context_note: String::new(),
                    metadata_json: serde_json::json!({}),
                    units: vec![
                        IrUnit {
                            unit_key: "u_shared_close".to_string(),
                            unit_ordinal: 0,
                            role: UnitRole::Body,
                            source_text: shared_close_src.to_string(),
                            source_hash: shared_close_hash.clone(),
                            locator_json: serde_json::json!({"kind": "jsonl", "line": 1}),
                            protected_spans: vec![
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
                            ],
                            initial_status: UnitStatus::Pending,
                        },
                        IrUnit {
                            unit_key: "u_cross_nest".to_string(),
                            unit_ordinal: 1,
                            role: UnitRole::Body,
                            source_text: cross_nest_src.to_string(),
                            source_hash: cross_nest_hash.clone(),
                            locator_json: serde_json::json!({"kind": "jsonl", "line": 2}),
                            protected_spans: vec![
                                ProtectedSpan::Wrapper {
                                    open_token: "⟪w1⟫".to_string(),
                                    close_token: "⟪/w1⟫".to_string(),
                                    open_original: "[color=1]".to_string(),
                                    close_original: "[/color]".to_string(),
                                    start_byte: 0,
                                    end_byte: 29,
                                },
                                ProtectedSpan::Wrapper {
                                    open_token: "⟪w2⟫".to_string(),
                                    close_token: "⟪/w2⟫".to_string(),
                                    open_original: "<msg>".to_string(),
                                    close_original: "</msg>".to_string(),
                                    start_byte: 10,
                                    end_byte: 22,
                                },
                            ],
                            initial_status: UnitStatus::Pending,
                        },
                        IrUnit {
                            unit_key: "u_bracket_var".to_string(),
                            unit_ordinal: 2,
                            role: UnitRole::Body,
                            source_text: bracket_var_src.to_string(),
                            source_hash: bracket_var_hash.clone(),
                            locator_json: serde_json::json!({"kind": "jsonl", "line": 3}),
                            protected_spans: vec![
                                ProtectedSpan::Wrapper {
                                    open_token: "⟪w1⟫".to_string(),
                                    close_token: "⟪/w1⟫".to_string(),
                                    open_original: "[".to_string(),
                                    close_original: "]".to_string(),
                                    start_byte: 7,
                                    end_byte: 11,
                                },
                                ProtectedSpan::Opaque {
                                    token: "⟪v1⟫".to_string(),
                                    original: "\\V[12]".to_string(),
                                    start_byte: 0,
                                    end_byte: 6,
                                },
                            ],
                            initial_status: UnitStatus::Pending,
                        },
                        IrUnit {
                            unit_key: "u_angle_br".to_string(),
                            unit_ordinal: 3,
                            role: UnitRole::Body,
                            source_text: angle_br_src.to_string(),
                            source_hash: angle_br_hash.clone(),
                            locator_json: serde_json::json!({"kind": "jsonl", "line": 4}),
                            protected_spans: vec![
                                ProtectedSpan::Wrapper {
                                    open_token: "⟪w1⟫".to_string(),
                                    close_token: "⟪/w1⟫".to_string(),
                                    open_original: "<".to_string(),
                                    close_original: ">".to_string(),
                                    start_byte: 5,
                                    end_byte: 9,
                                },
                                ProtectedSpan::Opaque {
                                    token: "⟪nl⟫".to_string(),
                                    original: "<br>".to_string(),
                                    start_byte: 0,
                                    end_byte: 4,
                                },
                            ],
                            initial_status: UnitStatus::Pending,
                        },
                    ],
                }],
            }],
            false,
        )
        .unwrap();

        let q = db
            .query_units(proj.project_id, &att::db::repo::QueryFilter::default())
            .unwrap();
        (
            q.results[0].unit_id,
            q.results[1].unit_id,
            q.results[2].unit_id,
            q.results[3].unit_id,
        )
    };

    let run_dry_patch = |unit_id: i64, text: &str, hash: &str| {
        Command::new(att_bin())
            .args([
                "--db",
                db_path.to_str().unwrap(),
                "--json",
                "patch",
                "--dry-run",
                "--unit-id",
                &unit_id.to_string(),
                "--text",
                text,
                "--expected-source-hash",
                hash,
            ])
            .output()
            .unwrap()
    };

    // (a) 共享闭合定界符：并列与嵌套均通过 -> 退出码 0
    let ok_seq = run_dry_patch(
        uid_shared_close,
        "[color=1]a[/color] [color=2]b[/color]",
        &shared_close_hash,
    );
    assert_eq!(
        ok_seq.status.code(),
        Some(0),
        "stdout: {}",
        String::from_utf8_lossy(&ok_seq.stdout)
    );

    let ok_nested = run_dry_patch(
        uid_shared_close,
        "[color=1]a[color=2]b[/color][/color]",
        &shared_close_hash,
    );
    assert_eq!(
        ok_nested.status.code(),
        Some(0),
        "stdout: {}",
        String::from_utf8_lossy(&ok_nested.stdout)
    );

    // (a-neg) 交叉嵌套 -> 退出码 2
    let bad_cross = run_dry_patch(
        uid_cross_nest,
        "[color=1]a<msg>b[/color]</msg>",
        &cross_nest_hash,
    );
    assert_eq!(bad_cross.status.code(), Some(2));
    let env_cross: Value =
        serde_json::from_str(String::from_utf8(bad_cross.stdout).unwrap().trim()).unwrap();
    assert_eq!(
        env_cross["error"]["details"]["conflicts"][0]["reason"],
        "protected_span_mismatch"
    );

    // (b) 包含 Wrapper 定界符的 Opaque：`\V[12]` 与 `[`/`]` -> 退出码 0
    let ok_var_sep = run_dry_patch(uid_bracket_var, "\\V[12] [hp]", &bracket_var_hash);
    assert_eq!(
        ok_var_sep.status.code(),
        Some(0),
        "stdout: {}",
        String::from_utf8_lossy(&ok_var_sep.stdout)
    );

    let ok_var_nested = run_dry_patch(uid_bracket_var, "[\\V[12]]", &bracket_var_hash);
    assert_eq!(
        ok_var_nested.status.code(),
        Some(0),
        "stdout: {}",
        String::from_utf8_lossy(&ok_var_nested.stdout)
    );

    // (b) Opaque `<br>` 与 `<`/`>` -> 退出码 0；缺失 `>` -> 退出码 2
    let ok_br = run_dry_patch(uid_angle_br, "<br> <hi>", &angle_br_hash);
    assert_eq!(
        ok_br.status.code(),
        Some(0),
        "stdout: {}",
        String::from_utf8_lossy(&ok_br.stdout)
    );

    let bad_br = run_dry_patch(uid_angle_br, "<br> <hi", &angle_br_hash);
    assert_eq!(bad_br.status.code(), Some(2));
    let env_bad_br: Value =
        serde_json::from_str(String::from_utf8(bad_br.stdout).unwrap().trim()).unwrap();
    assert_eq!(
        env_bad_br["error"]["details"]["conflicts"][0]["reason"],
        "protected_span_mismatch"
    );
}

#[test]
fn cli_explicit_invalid_or_missing_config_exits_1_across_init_mine_query_patch() {
    let tmp = TempDir::new().unwrap();
    let src_dir = tmp.path().join("src");
    std::fs::create_dir_all(&src_dir).unwrap();

    let bad_toml = tmp.path().join("bad.toml");
    std::fs::write(
        &bad_toml,
        "[translation]\ndefault_profile = \"primary\"\nunknown_secret_knob = 42\n",
    )
    .unwrap();
    let missing_toml = tmp.path().join("missing.toml");

    for (cfg_path, expected_code) in [
        (&bad_toml, "invalid_config"),
        (&missing_toml, "config_not_found"),
    ] {
        let init_db = tmp.path().join(format!("init_{expected_code}.db"));
        let init_out = Command::new(att_bin())
            .args([
                "--db",
                init_db.to_str().unwrap(),
                "--config",
                cfg_path.to_str().unwrap(),
                "--json",
                "init",
                "--name",
                "bad-cfg",
                "--adapter",
                "jsonl",
                "--source-lang",
                "ja",
                "--target-lang",
                "zh-Hans",
                "--source",
                src_dir.to_str().unwrap(),
            ])
            .output()
            .unwrap();
        assert_eq!(init_out.status.code(), Some(1));
        assert!(
            !init_db.exists(),
            "init with {expected_code} must not create --db"
        );
        let init_env: Value =
            serde_json::from_str(String::from_utf8(init_out.stdout).unwrap().trim()).unwrap();
        assert_eq!(init_env["ok"], false);
        assert_eq!(init_env["command"], "init");
        assert_eq!(init_env["exit_code"], 1);
        assert_eq!(init_env["error"]["code"], expected_code);

        let mine_out = Command::new(att_bin())
            .args([
                "--db",
                init_db.to_str().unwrap(),
                "--config",
                cfg_path.to_str().unwrap(),
                "--json",
                "mine",
            ])
            .output()
            .unwrap();
        assert_eq!(mine_out.status.code(), Some(1));
        let mine_env: Value =
            serde_json::from_str(String::from_utf8(mine_out.stdout).unwrap().trim()).unwrap();
        assert_eq!(mine_env["ok"], false);
        assert_eq!(mine_env["command"], "mine");
        assert_eq!(mine_env["exit_code"], 1);
        assert_eq!(mine_env["error"]["code"], expected_code);

        let query_out = Command::new(att_bin())
            .args([
                "--db",
                init_db.to_str().unwrap(),
                "--config",
                cfg_path.to_str().unwrap(),
                "--json",
                "query",
            ])
            .output()
            .unwrap();
        assert_eq!(query_out.status.code(), Some(1));
        let query_env: Value =
            serde_json::from_str(String::from_utf8(query_out.stdout).unwrap().trim()).unwrap();
        assert_eq!(query_env["ok"], false);
        assert_eq!(query_env["command"], "query");
        assert_eq!(query_env["exit_code"], 1);
        assert_eq!(query_env["error"]["code"], expected_code);

        use std::io::Write;
        let mut child = Command::new(att_bin())
            .args([
                "--db",
                init_db.to_str().unwrap(),
                "--config",
                cfg_path.to_str().unwrap(),
                "--json",
                "patch",
                "--dry-run",
                "--input",
                "-",
            ])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        if let Some(stdin) = child.stdin.as_mut() {
            let _ = write!(stdin, "[]");
        }
        let patch_out = child.wait_with_output().unwrap();
        assert_eq!(patch_out.status.code(), Some(1));
        let patch_env: Value =
            serde_json::from_str(String::from_utf8(patch_out.stdout).unwrap().trim()).unwrap();
        assert_eq!(patch_env["ok"], false);
        assert_eq!(patch_env["command"], "patch");
        assert_eq!(patch_env["exit_code"], 1);
        assert_eq!(patch_env["error"]["code"], expected_code);
    }
}

#[test]
fn cli_patch_reset_to_pending_batch_reset_and_single_clear_review_flags() {
    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join(".att").join("att.db");
    let src_dir = tmp.path().join("src");
    std::fs::create_dir_all(&src_dir).unwrap();

    let h1 = compute_source_hash("u1", UnitRole::Body, "テスト一");
    let h2 = compute_source_hash("u2", UnitRole::Body, "テスト二");
    let (u1, u2) = {
        let mut db = Database::open_or_create(&db_path).unwrap();
        let proj = db
            .init_project(&att::db::repo::InitProjectParams {
                name: "patch-cli-enh".to_string(),
                adapter: att::ir::AdapterKind::Jsonl,
                engine_flavor: None,
                source_lang: "ja".to_string(),
                target_lang: "zh-Hans".to_string(),
                source_root: src_dir.to_string_lossy().into_owned(),
            })
            .unwrap();
        db.reextract_ir(
            proj.project_id,
            &[IrScope {
                scope_key: "jsonl:ch01.jsonl".to_string(),
                scope_ordinal: 0,
                title: "ch01".to_string(),
                source_file: "ch01.jsonl".to_string(),
                metadata_json: serde_json::json!({}),
                groups: vec![IrGroup {
                    group_key: "g0".to_string(),
                    group_ordinal: 0,
                    kind: GroupKind::Dialogue,
                    context_note: "序章".to_string(),
                    metadata_json: serde_json::json!({}),
                    units: vec![
                        IrUnit {
                            unit_key: "u1".to_string(),
                            unit_ordinal: 0,
                            role: UnitRole::Body,
                            source_text: "テスト一".to_string(),
                            source_hash: h1.clone(),
                            locator_json: serde_json::json!({"kind": "jsonl", "file": "ch01.jsonl", "line": 1, "group_id": "g0", "unit_id": "u1"}),
                            protected_spans: vec![],
                            initial_status: UnitStatus::Pending,
                        },
                        IrUnit {
                            unit_key: "u2".to_string(),
                            unit_ordinal: 1,
                            role: UnitRole::Body,
                            source_text: "テスト二".to_string(),
                            source_hash: h2.clone(),
                            locator_json: serde_json::json!({"kind": "jsonl", "file": "ch01.jsonl", "line": 2, "group_id": "g0", "unit_id": "u2"}),
                            protected_spans: vec![],
                            initial_status: UnitStatus::Pending,
                        },
                    ],
                }],
            }],
            false,
        )
        .unwrap();
        let q = db
            .query_units(proj.project_id, &att::db::repo::QueryFilter::default())
            .unwrap();
        (q.results[0].unit_id, q.results[1].unit_id)
    };

    // 1. 单条 patch 不传 --clear-review-flags 时自动重算 review_flags（检出假名残余）
    let p_res = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "patch",
            "--unit-id",
            &u1.to_string(),
            "--text",
            "测试テスト",
        ])
        .output()
        .unwrap();
    assert_eq!(p_res.status.code(), Some(0));

    let q1 = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "query",
            "--unit-id",
            &u1.to_string(),
        ])
        .output()
        .unwrap();
    let q1_env: Value = serde_json::from_slice(&q1.stdout).unwrap();
    assert_eq!(
        q1_env["data"]["results"][0]["review_flags"],
        serde_json::json!(["source_residual"])
    );

    // 2. 单条 patch 传 --clear-review-flags 清空标旗
    let p_clear = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "patch",
            "--unit-id",
            &u1.to_string(),
            "--text",
            "测试テスト",
            "--clear-review-flags",
        ])
        .output()
        .unwrap();
    assert_eq!(p_clear.status.code(), Some(0));
    let q2 = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "query",
            "--unit-id",
            &u1.to_string(),
        ])
        .output()
        .unwrap();
    let q2_env: Value = serde_json::from_slice(&q2.stdout).unwrap();
    assert_eq!(
        q2_env["data"]["results"][0]["review_flags"],
        serde_json::json!([])
    );

    // 3. --reset-to-pending 不带任何筛选条件 -> 退出码 2 防误清全库
    let bad_reset = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "patch",
            "--reset-to-pending",
        ])
        .output()
        .unwrap();
    assert_eq!(bad_reset.status.code(), Some(2));
    let bad_reset_env: Value = serde_json::from_slice(&bad_reset.stdout).unwrap();
    assert_eq!(bad_reset_env["error"]["code"], "missing_reset_filter");

    // 4. --reset-to-pending --dry-run 返回受影响数与样例但不写库
    let dry_reset = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "patch",
            "--reset-to-pending",
            "--status",
            "patched",
            "--dry-run",
        ])
        .output()
        .unwrap();
    assert_eq!(dry_reset.status.code(), Some(0));
    let dry_reset_env: Value = serde_json::from_slice(&dry_reset.stdout).unwrap();
    assert_eq!(dry_reset_env["data"]["matched"], 1);
    assert_eq!(dry_reset_env["data"]["reset"], 0);
    assert_eq!(dry_reset_env["data"]["dry_run"], true);
    assert_eq!(dry_reset_env["data"]["samples"][0]["unit_id"], u1);

    // 5. 批量 JSONL 混合 patch u2 与 action="reset" 重置 u1（无需 translated_text）
    let batch_file = tmp.path().join("mixed.jsonl");
    std::fs::write(
        &batch_file,
        format!(
            "{{\"unit_id\":{u1},\"action\":\"reset\",\"expected_source_hash\":\"{h1}\"}}\n{{\"unit_id\":{u2},\"translated_text\":\"测试二\",\"expected_source_hash\":\"{h2}\"}}\n"
        ),
    )
    .unwrap();
    let mix_out = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "patch",
            "--input",
            batch_file.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(
        mix_out.status.code(),
        Some(0),
        "stdout={}",
        String::from_utf8_lossy(&mix_out.stdout)
    );
    let mix_env: Value = serde_json::from_slice(&mix_out.stdout).unwrap();
    assert_eq!(mix_env["data"]["applied"], 2);
    assert_eq!(mix_env["data"]["patched"], 1);
    assert_eq!(mix_env["data"]["reset"], 1);

    // 6. --reset-to-pending 实际提交重置 u2
    let real_reset = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "patch",
            "--reset-to-pending",
            "--unit-id",
            &u2.to_string(),
            "--scope",
            "jsonl:ch01.jsonl",
        ])
        .output()
        .unwrap();
    assert_eq!(real_reset.status.code(), Some(0));
    let real_reset_env: Value = serde_json::from_slice(&real_reset.stdout).unwrap();
    assert_eq!(real_reset_env["data"]["reset"], 1);
}

#[test]
fn cli_human_mode_prints_warnings_and_error_details_and_write_back_guards_and_lock() {
    let tmp = TempDir::new().unwrap();
    let src_dir = tmp.path().join("jsonl_src");
    std::fs::create_dir_all(&src_dir).unwrap();
    std::fs::write(
        src_dir.join("ch01.jsonl"),
        concat!(
            "{\"scope\":\"ch01\",\"group_id\":\"g0\",\"kind\":\"dialogue\",\"units\":[{\"unit_id\":\"body\",\"role\":\"body\",\"text\":\"こんにちは世界\"}]}\n",
            "{\"scope\":\"ch01\",\"group_id\":\"g1\",\"kind\":\"ui\",\"units\":[{\"unit_id\":\"title\",\"role\":\"title\",\"text\":\"長いタイトル文字列\"}]}\n"
        ),
    )
    .unwrap();

    let db_path = tmp.path().join(".att").join("att.db");
    let init = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "init",
            "--name",
            "human-guard-test",
            "--adapter",
            "jsonl",
            "--source-lang",
            "ja",
            "--target-lang",
            "zh-Hans",
            "--source",
            src_dir.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(init.status.code(), Some(0));

    let ext = Command::new(att_bin())
        .args(["--db", db_path.to_str().unwrap(), "extract"])
        .output()
        .unwrap();
    assert_eq!(ext.status.code(), Some(0));

    let q_out = Command::new(att_bin())
        .args(["--db", db_path.to_str().unwrap(), "--json", "query"])
        .output()
        .unwrap();
    let q_env: Value = serde_json::from_slice(&q_out.stdout).unwrap();
    let body_id = q_env["data"]["results"][0]["unit_id"].as_i64().unwrap();
    let title_id = q_env["data"]["results"][1]["unit_id"].as_i64().unwrap();

    // 1. 非 --json 模式下，patch 冲突必须在 stderr 打印可读 details（含原因与哈希对比）
    let bad_patch_human = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "patch",
            "--unit-id",
            &body_id.to_string(),
            "--text",
            "你好世界",
            "--expected-source-hash",
            &"a".repeat(64),
        ])
        .output()
        .unwrap();
    assert_eq!(bad_patch_human.status.code(), Some(2));
    let stderr_bad = String::from_utf8_lossy(&bad_patch_human.stderr);
    assert!(stderr_bad.contains("error [patch_validation_or_conflict]:"));
    assert!(stderr_bad.contains("source_hash_mismatch"));
    assert!(stderr_bad.contains(&"a".repeat(64)));

    // 2. 写入一条超长不可断词的合法译文以在 write-back 触发 layout_overflow 告警
    let ok_patch = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "patch",
            "--unit-id",
            &body_id.to_string(),
            "--text",
            "ABCDEFGHIJKLMNOPQRSTUVWXYZ",
            "--clear-review-flags",
        ])
        .output()
        .unwrap();
    assert_eq!(ok_patch.status.code(), Some(0));

    let layout_rules = tmp.path().join("layout.toml");
    std::fs::write(
        &layout_rules,
        "version = 2\n\n[[rule]]\nmax_fullwidth_chars = 6\nroles = ['body']\n",
    )
    .unwrap();
    let out_warn = tmp.path().join("out_warn");
    let wb_human = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "write-back",
            "--out",
            out_warn.to_str().unwrap(),
            "--layout-rules",
            layout_rules.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(wb_human.status.code(), Some(0));
    let wb_stderr = String::from_utf8_lossy(&wb_human.stderr);
    assert!(
        wb_stderr.contains("warning [layout_overflow]:"),
        "expected layout_overflow warning on stderr, got: {wb_stderr}"
    );

    // --quiet 静默成功路径的人类输出与告警
    let out_quiet = tmp.path().join("out_quiet");
    let wb_quiet = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--quiet",
            "write-back",
            "--out",
            out_quiet.to_str().unwrap(),
            "--layout-rules",
            layout_rules.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(wb_quiet.status.code(), Some(0));
    assert!(wb_quiet.stdout.is_empty());
    assert!(!String::from_utf8_lossy(&wb_quiet.stderr).contains("warning ["));

    // 3. 排版后守卫：若 layout-rules 将单行 Title 折行，write-back 必须以退出码 2 拒绝写出坏文件
    let p_title = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "patch",
            "--unit-id",
            &title_id.to_string(),
            "--text",
            "第一部分，第二部分标题",
        ])
        .output()
        .unwrap();
    assert_eq!(p_title.status.code(), Some(0));

    let bad_title_layout = tmp.path().join("bad_title_layout.toml");
    std::fs::write(
        &bad_title_layout,
        "version = 2\n\n[[rule]]\nmax_fullwidth_chars = 4\nroles = ['title']\n",
    )
    .unwrap();
    let out_post_fail = tmp.path().join("out_post_fail");
    let wb_post = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "write-back",
            "--out",
            out_post_fail.to_str().unwrap(),
            "--layout-rules",
            bad_title_layout.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(wb_post.status.code(), Some(2));
    let wb_post_env: Value = serde_json::from_slice(&wb_post.stdout).unwrap();
    assert_eq!(wb_post_env["error"]["code"], "write_back_validation_failed");
    assert_eq!(wb_post_env["error"]["details"]["stage"], "post_layout");
    assert!(
        !out_post_fail.exists(),
        "post-layout failure must not write output files"
    );

    // 4. 排版前守卫：绕过 patch 直接把脏空白译文写入 DB -> write-back 拒绝写出任何文件
    {
        let db = Database::open_existing(&db_path).unwrap();
        db.connection()
            .execute(
                "UPDATE units SET status = 'translated', translated_text = '   ' WHERE unit_id = ?1",
                [body_id],
            )
            .unwrap();
    }
    let out_pre_fail = tmp.path().join("out_pre_fail");
    let wb_pre = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "write-back",
            "--out",
            out_pre_fail.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(wb_pre.status.code(), Some(2));
    let wb_pre_env: Value = serde_json::from_slice(&wb_pre.stdout).unwrap();
    assert_eq!(wb_pre_env["error"]["code"], "write_back_validation_failed");
    assert_eq!(wb_pre_env["error"]["details"]["stage"], "pre_layout");
    assert!(
        !out_pre_fail.exists(),
        "pre-layout failure must not write output files"
    );

    // 5. 跨进程项目锁：持有 ProjectLock 时写命令返回 project_locked，读命令（query/status）仍正常放行
    let lock = att::db::ProjectLock::try_acquire(&db_path).unwrap();
    let locked_patch = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "patch",
            "--unit-id",
            &body_id.to_string(),
            "--text",
            "恢复有效译文",
        ])
        .output()
        .unwrap();
    assert_eq!(locked_patch.status.code(), Some(1));
    let locked_env: Value = serde_json::from_slice(&locked_patch.stdout).unwrap();
    assert_eq!(locked_env["error"]["code"], "project_locked");

    let unlocked_query = Command::new(att_bin())
        .args(["--db", db_path.to_str().unwrap(), "--json", "query"])
        .output()
        .unwrap();
    assert_eq!(unlocked_query.status.code(), Some(0));

    let unlocked_status = Command::new(att_bin())
        .args(["--db", db_path.to_str().unwrap(), "--json", "status"])
        .output()
        .unwrap();
    assert_eq!(unlocked_status.status.code(), Some(0));

    drop(lock);
    let after_unlock = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "patch",
            "--unit-id",
            &body_id.to_string(),
            "--text",
            "恢复有效译文",
        ])
        .output()
        .unwrap();
    assert_eq!(after_unlock.status.code(), Some(0));
}

#[test]
fn cli_query_all_role_source_file_and_init_update_source_migration() {
    let tmp = TempDir::new().unwrap();
    let src_v1 = tmp.path().join("src_v1");
    let src_v2 = tmp.path().join("src_v2");
    std::fs::create_dir_all(&src_v1).unwrap();
    std::fs::create_dir_all(&src_v2).unwrap();

    let mut ch1_lines = String::new();
    for i in 0..55 {
        let role = if i % 5 == 0 { "speaker" } else { "body" };
        ch1_lines.push_str(&format!(
            "{{\"scope\":\"ch01\",\"group_id\":\"g{i}\",\"kind\":\"dialogue\",\"context_note\":\"scene_{i}\",\"units\":[{{\"unit_id\":\"u{i}\",\"role\":\"{role}\",\"text\":\"台詞{i}\"}}]}}\n"
        ));
    }
    let ch2_lines = "{\"scope\":\"ch02\",\"group_id\":\"g0\",\"kind\":\"ui\",\"context_note\":\"chapter2\",\"units\":[{\"unit_id\":\"u0\",\"role\":\"title\",\"text\":\"第二章\"}]}\n";
    std::fs::write(src_v1.join("ch01.jsonl"), &ch1_lines).unwrap();
    std::fs::write(src_v1.join("ch02.jsonl"), ch2_lines).unwrap();
    std::fs::write(src_v2.join("ch01.jsonl"), &ch1_lines).unwrap();
    std::fs::write(src_v2.join("ch02.jsonl"), ch2_lines).unwrap();

    let db_path = tmp.path().join(".att").join("att.db");
    let init = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "init",
            "--name",
            "query-migrate-test",
            "--adapter",
            "jsonl",
            "--source-lang",
            "ja",
            "--target-lang",
            "zh-Hans",
            "--source",
            src_v1.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(init.status.code(), Some(0));

    let ext = Command::new(att_bin())
        .args(["--db", db_path.to_str().unwrap(), "--json", "extract"])
        .output()
        .unwrap();
    assert_eq!(ext.status.code(), Some(0));

    // 默认 query 截断为 50 条；--all 返回全部 56 条
    let q_default = Command::new(att_bin())
        .args(["--db", db_path.to_str().unwrap(), "--json", "query"])
        .output()
        .unwrap();
    let q_default_env: Value = serde_json::from_slice(&q_default.stdout).unwrap();
    assert_eq!(q_default_env["data"]["total_matched"], 56);
    assert_eq!(
        q_default_env["data"]["results"].as_array().unwrap().len(),
        50
    );

    let q_all = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "query",
            "--all",
            "--before",
            "0",
            "--after",
            "0",
        ])
        .output()
        .unwrap();
    let q_all_env: Value = serde_json::from_slice(&q_all.stdout).unwrap();
    assert_eq!(q_all_env["data"]["total_matched"], 56);
    assert_eq!(q_all_env["data"]["results"].as_array().unwrap().len(), 56);

    // --role 与 --source-file 筛选，且暴露 source_file 与 context_note
    let q_filtered = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "query",
            "--role",
            "title",
            "--source-file",
            "ch02.jsonl",
        ])
        .output()
        .unwrap();
    assert_eq!(q_filtered.status.code(), Some(0));
    let q_filtered_env: Value = serde_json::from_slice(&q_filtered.stdout).unwrap();
    assert_eq!(q_filtered_env["data"]["total_matched"], 1);
    assert_eq!(
        q_filtered_env["data"]["results"][0]["source_file"],
        "ch02.jsonl"
    );
    assert_eq!(
        q_filtered_env["data"]["results"][0]["context_note"],
        "chapter2"
    );

    // att init --update-source 安全迁移 source_root（无需重复传 --name/--adapter 等必填项）
    let bad_meta = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "init",
            "--update-source",
            "--adapter",
            "rpg_maker",
            "--source",
            src_v2.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(bad_meta.status.code(), Some(2));
    let bad_meta_env: Value = serde_json::from_slice(&bad_meta.stdout).unwrap();
    assert_eq!(bad_meta_env["error"]["code"], "immutable_project_metadata");

    let migrate = Command::new(att_bin())
        .args([
            "--db",
            db_path.to_str().unwrap(),
            "--json",
            "init",
            "--update-source",
            "--source",
            src_v2.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(
        migrate.status.code(),
        Some(0),
        "stdout={}",
        String::from_utf8_lossy(&migrate.stdout)
    );
    let migrate_env: Value = serde_json::from_slice(&migrate.stdout).unwrap();
    assert_eq!(migrate_env["data"]["updated_source"], true);
    assert!(
        migrate_env["data"]["source_root"]
            .as_str()
            .unwrap()
            .ends_with("src_v2")
    );

    // 删除旧目录 src_v1 后，extract 应直接使用新路径 src_v2 正常成功
    std::fs::remove_dir_all(&src_v1).unwrap();
    let ext_after = Command::new(att_bin())
        .args(["--db", db_path.to_str().unwrap(), "--json", "extract"])
        .output()
        .unwrap();
    assert_eq!(ext_after.status.code(), Some(0));
    let ext_after_env: Value = serde_json::from_slice(&ext_after.stdout).unwrap();
    assert_eq!(ext_after_env["data"]["unchanged"], 56);
}

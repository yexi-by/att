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

    // 1.0 subcommand `mv` must fail with exit code 2 and single-line JSON envelope when --json is passed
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

    // Unknown positional token followed by a valid subcommand must still report "cli"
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

    // Unknown flag on known subcommand preserves command name in JSON envelope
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
fn cli_scan_without_source_on_uninitialized_db_exits_1() {
    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("missing.db");

    let out = Command::new(att_bin())
        .args(["--db", db_path.to_str().unwrap(), "--json", "scan"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(!db_path.exists());
    let env: Value = serde_json::from_str(String::from_utf8(out.stdout).unwrap().trim()).unwrap();
    assert_eq!(env["ok"], false);
    assert_eq!(env["command"], "scan");
    assert_eq!(env["exit_code"], 1);
    assert_eq!(env["error"]["code"], "db_not_found");
}

#[test]
fn cli_end_to_end_init_query_patch_and_status_with_json_envelopes() {
    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join(".att").join("att.db");
    let game_dir = tmp.path().join("game");
    std::fs::create_dir_all(&game_dir).unwrap();

    // 1. init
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

    // Seed one unit via Database API to exercise query & patch CLI end-to-end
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

    // 2. query --json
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

    // 3. patch conflict -> exit 2 with data: {applied: 0, rolled_back: true}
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

    // 4. patch batch via --input JSONL -> exit 0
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

    // 5. status --json (must remain read-only, i.e. no 'status' row in translation_runs)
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
    ); // init + patch

    // 6. patch via stdin (`--input -`) JSON array with --dry-run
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

    // 7. duplicate init on existing DB -> exit 1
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

    // jsonl + --flavor must exit 2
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

    // Empty --name must exit 2 and MUST NOT create --db file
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

    // Identical normalized source_lang and target_lang must exit 2 and MUST NOT create --db file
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

    // Valid config with [llm.profiles.primary.parameters] parses under arbitrary_precision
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

    // (a) Substring-overlapping opaque spans succeed -> exit 0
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

    // (b) Properly nested symmetric wrapper succeeds -> exit 0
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

    // (b) Cross-nested symmetric wrapper rejected -> exit 2 with protected_span_mismatch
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

    // (a) Nested symmetric wrapper around asymmetric wrapper -> exit 0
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

    // (a-neg) Cross-nested symmetric + asymmetric wrapper still rejected -> exit 2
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

    // (b) Substring-overlapping wrapper delimiters `<<hi>> <there>` -> exit 0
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

    // (b-neg) Cross-nested substring-overlapping wrapper delimiters `<<hi> <there>>` -> exit 2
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

    // (a) Shared closing delimiter: sequential and nested -> exit 0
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

    // (a-neg) Cross-nested -> exit 2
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

    // (b) Opaque containing wrapper delimiter: `\V[12]` with `[`/`]` -> exit 0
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

    // (b) Opaque `<br>` with `<`/`>` -> exit 0; missing `>` -> exit 2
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
fn cli_explicit_invalid_or_missing_config_exits_1_across_init_scan_query_patch() {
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

        let scan_out = Command::new(att_bin())
            .args([
                "--db",
                init_db.to_str().unwrap(),
                "--config",
                cfg_path.to_str().unwrap(),
                "--json",
                "scan",
                "--source",
                src_dir.to_str().unwrap(),
            ])
            .output()
            .unwrap();
        assert_eq!(scan_out.status.code(), Some(1));
        let scan_env: Value =
            serde_json::from_str(String::from_utf8(scan_out.stdout).unwrap().trim()).unwrap();
        assert_eq!(scan_env["ok"], false);
        assert_eq!(scan_env["command"], "scan");
        assert_eq!(scan_env["exit_code"], 1);
        assert_eq!(scan_env["error"]["code"], expected_code);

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

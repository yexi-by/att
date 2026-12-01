use std::fs;
use std::path::Path;

use att::adapter::jsonl::JsonlAdapter;
use att::adapter::{ExtractContext, FormatAdapter, WriteBackInput};
use att::ir::{GroupKind, ResolvedUnit, UnitRole, UnitStatus};
use serde_json::{Value, json};
use tempfile::TempDir;

#[test]
fn jsonl_directory_extract_and_write_back_preserves_order_and_fields() {
    let tmp = TempDir::new().unwrap();
    let src_dir = tmp.path().join("jsonl_in");
    fs::create_dir_all(src_dir.join("nested")).unwrap();

    let line_a1 = r#"{"scope":"ch01","scope_title":"第一章","group_id":"g1","kind":"dialogue","context_note":"intro","metadata":{"file":"a.ks","extra":1},"units":[{"unit_id":"u1","role":"speaker","text":"アリス","meta":{"line":10}},{"unit_id":"u2","role":"body","text":"こんにちは"}]}"#;
    let line_b1 = r#"{"scope":"ch01","group_id":"g2","kind":"choice","units":[{"unit_id":"c0","role":"choice","text":"はい"},{"unit_id":"c1","role":"choice","text":"いいえ"}]}"#;

    fs::write(src_dir.join("01_ch.jsonl"), format!("{line_a1}\n")).unwrap();
    fs::write(src_dir.join("nested/02_ch.jsonl"), format!("{line_b1}\n")).unwrap();

    let adapter = JsonlAdapter;
    let out = adapter
        .extract(&ExtractContext {
            source_root: &src_dir,
            engine_flavor: None,
            adapter_config_json: "{}",
            extract_rules_json: None,
            placeholder_rules: None,
        })
        .unwrap();

    assert_eq!(out.scopes.len(), 1);
    let scope = &out.scopes[0];
    assert_eq!(scope.scope_key, "jsonl:ch01");
    assert_eq!(scope.title, "第一章");
    assert_eq!(scope.groups.len(), 2);
    assert_eq!(scope.groups[0].group_key, "g1");
    assert_eq!(scope.groups[1].group_key, "g2");
    assert_eq!(scope.groups[0].units[0].locator_json["kind"], "jsonl");
    assert_eq!(scope.groups[0].units[0].locator_json["file"], "01_ch.jsonl");
    assert_eq!(
        scope.groups[1].units[0].locator_json["file"],
        "nested/02_ch.jsonl"
    );

    let resolved = vec![
        ResolvedUnit {
            unit_id: 1,
            scope_key: "jsonl:ch01".to_string(),
            source_file: "01_ch.jsonl".to_string(),
            group_key: "g1".to_string(),
            unit_key: "u1".to_string(),
            kind: GroupKind::Dialogue,
            role: UnitRole::Speaker,
            status: UnitStatus::Translated,
            source_text: "アリス".to_string(),
            final_text: "爱丽丝".to_string(),
            review_flags: vec![],
            locator_json: scope.groups[0].units[0].locator_json.clone(),
        },
        ResolvedUnit {
            unit_id: 2,
            scope_key: "jsonl:ch01".to_string(),
            source_file: "01_ch.jsonl".to_string(),
            group_key: "g1".to_string(),
            unit_key: "u2".to_string(),
            kind: GroupKind::Dialogue,
            role: UnitRole::Body,
            status: UnitStatus::Pending,
            source_text: "こんにちは".to_string(),
            final_text: "こんにちは".to_string(),
            review_flags: vec!["source_residual".to_string()],
            locator_json: scope.groups[0].units[1].locator_json.clone(),
        },
        ResolvedUnit {
            unit_id: 3,
            scope_key: "jsonl:ch01".to_string(),
            source_file: "nested/02_ch.jsonl".to_string(),
            group_key: "g2".to_string(),
            unit_key: "c0".to_string(),
            kind: GroupKind::Choice,
            role: UnitRole::Choice,
            status: UnitStatus::Patched,
            source_text: "はい".to_string(),
            final_text: "是的".to_string(),
            review_flags: vec![],
            locator_json: scope.groups[1].units[0].locator_json.clone(),
        },
        ResolvedUnit {
            unit_id: 4,
            scope_key: "jsonl:ch01".to_string(),
            source_file: "nested/02_ch.jsonl".to_string(),
            group_key: "g2".to_string(),
            unit_key: "c1".to_string(),
            kind: GroupKind::Choice,
            role: UnitRole::Choice,
            status: UnitStatus::Skipped,
            source_text: "いいえ".to_string(),
            final_text: "いいえ".to_string(),
            review_flags: vec![],
            locator_json: scope.groups[1].units[1].locator_json.clone(),
        },
    ];

    let out_dir = tmp.path().join("jsonl_out");
    let wb = adapter
        .write_back(WriteBackInput {
            source_root: &src_dir,
            target_root: &out_dir,
            engine_flavor: None,
            units: &resolved,
            adapter_config_json: "{}",
        })
        .unwrap();
    assert!(wb.roundtrip_verified);
    assert_eq!(wb.files_written, 2);
    assert_eq!(wb.units_written, 4);
    assert_eq!(wb.units_fallback_source, 2);

    let out_a = fs::read_to_string(out_dir.join("01_ch.jsonl")).unwrap();
    let parsed_a: Value = serde_json::from_str(out_a.trim()).unwrap();
    // 保留 Group 与 Unit 原有的键顺序
    let group_keys: Vec<&str> = parsed_a
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        group_keys,
        vec![
            "scope",
            "scope_title",
            "group_id",
            "kind",
            "context_note",
            "metadata",
            "units"
        ]
    );
    assert_eq!(parsed_a["metadata"]["extra"], 1);
    let u0_keys: Vec<&str> = parsed_a["units"][0]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        u0_keys,
        vec![
            "unit_id",
            "role",
            "text",
            "meta",
            "translation",
            "status",
            "review_flags"
        ]
    );
    assert_eq!(parsed_a["units"][0]["translation"], "爱丽丝");
    assert_eq!(parsed_a["units"][0]["status"], "translated");
    assert_eq!(parsed_a["units"][1]["translation"], "こんにちは");
    assert_eq!(parsed_a["units"][1]["status"], "pending");
    assert_eq!(
        parsed_a["units"][1]["review_flags"],
        json!(["source_residual"])
    );

    let out_b = fs::read_to_string(out_dir.join("nested/02_ch.jsonl")).unwrap();
    let parsed_b: Value = serde_json::from_str(out_b.trim()).unwrap();
    assert_eq!(parsed_b["units"][0]["translation"], "是的");
    assert_eq!(parsed_b["units"][0]["status"], "patched");
    assert_eq!(parsed_b["units"][1]["translation"], "いいえ");
    assert_eq!(parsed_b["units"][1]["status"], "skipped");
}

#[test]
fn jsonl_single_file_and_strict_schema_rejections() {
    let tmp = TempDir::new().unwrap();
    let adapter = JsonlAdapter;

    // 单文件模式
    let single = tmp.path().join("single.jsonl");
    fs::write(
        &single,
        "{\"scope\":\"s\",\"group_id\":\"g\",\"kind\":\"other\",\"units\":[{\"unit_id\":\"u\",\"role\":\"text\",\"text\":\"hello\"}]}\n",
    )
    .unwrap();
    let out = adapter
        .extract(&ExtractContext {
            source_root: &single,
            engine_flavor: None,
            adapter_config_json: "{}",
            extract_rules_json: None,
            placeholder_rules: None,
        })
        .unwrap();
    assert_eq!(out.scopes.len(), 1);
    let out_dir = tmp.path().join("single_out");
    let resolved = vec![ResolvedUnit {
        unit_id: 1,
        scope_key: "jsonl:s".to_string(),
        source_file: "single.jsonl".to_string(),
        group_key: "g".to_string(),
        unit_key: "u".to_string(),
        kind: GroupKind::Other,
        role: UnitRole::Text,
        status: UnitStatus::Translated,
        source_text: "hello".to_string(),
        final_text: "你好".to_string(),
        review_flags: vec![],
        locator_json: out.scopes[0].groups[0].units[0].locator_json.clone(),
    }];
    adapter
        .write_back(WriteBackInput {
            source_root: &single,
            target_root: &out_dir,
            engine_flavor: None,
            units: &resolved,
            adapter_config_json: "{}",
        })
        .unwrap();
    assert!(out_dir.join("single.jsonl").is_file());

    // 异常用例 -> 退出码 2
    let invalid_cases = [
        (
            "bom.jsonl",
            "\u{FEFF}{\"scope\":\"s\",\"group_id\":\"g\",\"kind\":\"other\",\"units\":[{\"unit_id\":\"u\",\"role\":\"text\",\"text\":\"x\"}]}\n",
        ),
        ("empty.jsonl", ""),
        (
            "blank_line.jsonl",
            "{\"scope\":\"s\",\"group_id\":\"g\",\"kind\":\"other\",\"units\":[{\"unit_id\":\"u\",\"role\":\"text\",\"text\":\"x\"}]}\n\n{\"scope\":\"s\",\"group_id\":\"g2\",\"kind\":\"other\",\"units\":[{\"unit_id\":\"u\",\"role\":\"text\",\"text\":\"y\"}]}\n",
        ),
        (
            "unknown_group.jsonl",
            "{\"scope\":\"s\",\"group_id\":\"g\",\"kind\":\"other\",\"extra\":1,\"units\":[{\"unit_id\":\"u\",\"role\":\"text\",\"text\":\"x\"}]}\n",
        ),
        (
            "unknown_unit.jsonl",
            "{\"scope\":\"s\",\"group_id\":\"g\",\"kind\":\"other\",\"units\":[{\"unit_id\":\"u\",\"role\":\"text\",\"text\":\"x\",\"extra\":1}]}\n",
        ),
        (
            "null_meta.jsonl",
            "{\"scope\":\"s\",\"group_id\":\"g\",\"kind\":\"other\",\"metadata\":null,\"units\":[{\"unit_id\":\"u\",\"role\":\"text\",\"text\":\"x\"}]}\n",
        ),
        (
            "empty_units.jsonl",
            "{\"scope\":\"s\",\"group_id\":\"g\",\"kind\":\"other\",\"units\":[]}\n",
        ),
        (
            "dup_group.jsonl",
            "{\"scope\":\"s\",\"group_id\":\"g\",\"kind\":\"other\",\"units\":[{\"unit_id\":\"u\",\"role\":\"text\",\"text\":\"x\"}]}\n{\"scope\":\"s\",\"group_id\":\"g\",\"kind\":\"other\",\"units\":[{\"unit_id\":\"u\",\"role\":\"text\",\"text\":\"y\"}]}\n",
        ),
        (
            "dup_unit.jsonl",
            "{\"scope\":\"s\",\"group_id\":\"g\",\"kind\":\"other\",\"units\":[{\"unit_id\":\"u\",\"role\":\"text\",\"text\":\"x\"},{\"unit_id\":\"u\",\"role\":\"text\",\"text\":\"y\"}]}\n",
        ),
    ];

    for (name, content) in invalid_cases {
        let p = tmp.path().join(name);
        fs::write(&p, content).unwrap();
        let err = adapter
            .extract(&ExtractContext {
                source_root: &p,
                engine_flavor: None,
                adapter_config_json: "{}",
                extract_rules_json: None,
                placeholder_rules: None,
            })
            .unwrap_err();
        assert_eq!(err.exit_code(), 2, "case={name}");
    }

    // 空目录（不含任何 .jsonl 文件）-> 退出码 2
    let empty_dir = tmp.path().join("empty_dir");
    fs::create_dir_all(&empty_dir).unwrap();
    fs::write(empty_dir.join("readme.txt"), "not jsonl").unwrap();
    assert_eq!(
        adapter
            .extract(&ExtractContext {
                source_root: &empty_dir,
                engine_flavor: None,
                adapter_config_json: "{}",
                extract_rules_json: None,
                placeholder_rules: None,
            })
            .unwrap_err()
            .exit_code(),
        2
    );

    // 不安全的 target_root（与单文件父目录相同）-> 退出码 2
    assert_eq!(
        adapter
            .write_back(WriteBackInput {
                source_root: &single,
                target_root: Path::new(tmp.path()),
                engine_flavor: None,
                units: &resolved,
                adapter_config_json: "{}",
            })
            .unwrap_err()
            .exit_code(),
        2
    );
}

#[test]
fn jsonl_write_back_rejects_source_text_mismatch_without_writing_output() {
    let tmp = TempDir::new().unwrap();
    let src_dir = tmp.path().join("jsonl_src");
    fs::create_dir_all(&src_dir).unwrap();
    fs::write(
        src_dir.join("01.jsonl"),
        "{\"scope\":\"s1\",\"group_id\":\"g1\",\"kind\":\"dialogue\",\"units\":[{\"unit_id\":\"u1\",\"role\":\"body\",\"text\":\"元のセリフ\"}]}\n",
    )
    .unwrap();
    fs::write(
        src_dir.join("02.jsonl"),
        "{\"scope\":\"s1\",\"group_id\":\"g2\",\"kind\":\"dialogue\",\"units\":[{\"unit_id\":\"u2\",\"role\":\"body\",\"text\":\"次のセリフ\"}]}\n",
    )
    .unwrap();

    let adapter = JsonlAdapter;
    let out = adapter
        .extract(&ExtractContext {
            source_root: &src_dir,
            engine_flavor: None,
            adapter_config_json: "{}",
            extract_rules_json: None,
            placeholder_rules: None,
        })
        .unwrap();
    assert!(out.warnings.is_empty());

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
                    status: UnitStatus::Translated,
                    source_text: u.source_text.clone(),
                    final_text: "译文".to_string(),
                    review_flags: vec![],
                    locator_json: u.locator_json.clone(),
                })
            })
        })
        .collect();

    // 篡改第 2 个源文件的 text，验证写回拒绝错位覆盖且不写出任何输出文件
    fs::write(
        src_dir.join("02.jsonl"),
        "{\"scope\":\"s1\",\"group_id\":\"g2\",\"kind\":\"dialogue\",\"units\":[{\"unit_id\":\"u2\",\"role\":\"body\",\"text\":\"改変されたセリフ\"}]}\n",
    )
    .unwrap();

    let out_dir = tmp.path().join("jsonl_mismatch_out");
    let err = adapter
        .write_back(WriteBackInput {
            source_root: &src_dir,
            target_root: &out_dir,
            engine_flavor: None,
            units: &resolved,
            adapter_config_json: "{}",
        })
        .unwrap_err();
    assert_eq!(err.exit_code(), 2);
    assert_eq!(err.error_code(), "write_back_source_mismatch");
    assert!(!out_dir.exists());
}

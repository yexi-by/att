use std::collections::HashMap;

use att::ir::{GroupKind, ProtectedSpan, ResolvedUnit, UnitRole, UnitStatus};
use att::layout::{
    LayoutOptions, LayoutRules, LayoutWarning, WriteBackUnit, apply_write_back_layout,
    apply_write_back_layout_with_spans,
};
use serde_json::json;

fn make_unit(
    unit_id: i64,
    kind: GroupKind,
    role: UnitRole,
    status: UnitStatus,
    source_text: &str,
    output_text: &str,
) -> WriteBackUnit {
    WriteBackUnit {
        resolved: ResolvedUnit {
            unit_id,
            scope_key: "rpgm:data/Map001.json".to_string(),
            source_file: "data/Map001.json".to_string(),
            group_key: format!("ev1:p0:c{unit_id}"),
            unit_key: "body".to_string(),
            kind,
            role,
            status,
            source_text: source_text.to_string(),
            final_text: output_text.to_string(),
            review_flags: Vec::new(),
            locator_json: json!({"kind": "rpgm_event_lines", "file": "data/Map001.json"}),
        },
        output_text: output_text.to_string(),
    }
}

#[test]
fn layout_rules_v2_parse_validate_and_reject_invalid_targets() {
    let rules = LayoutRules::parse_toml(
        r#"
version = 2

[defaults]
repair_punctuation = true
continuation_indent = true

[[rule]]
max_fullwidth_chars = 22
kinds = ['dialogue', 'scrolling']
roles = ['body']
exclude_unit_ids = [1042]

[[rule]]
max_fullwidth_chars = 18
unit_ids = [1042]
continuation_indent = true

[[rule]]
max_fullwidth_chars = 26
source_files = ['data/Items.json', 'data/Skills.json']
kinds = ['database']
roles = ['description']
"#,
    )
    .unwrap();

    let u1 = make_unit(
        1,
        GroupKind::Dialogue,
        UnitRole::Body,
        UnitStatus::Translated,
        "「こんにちは」",
        "「你好」",
    )
    .resolved;
    let u2 = make_unit(
        1042,
        GroupKind::Dialogue,
        UnitRole::Body,
        UnitStatus::Translated,
        "テスト",
        "测试",
    )
    .resolved;
    let mut u3 = make_unit(
        3,
        GroupKind::Database,
        UnitRole::Description,
        UnitStatus::Translated,
        "道具説明",
        "道具说明",
    )
    .resolved;
    u3.scope_key = "rpgm:data/Items.json".to_string();
    u3.source_file = "data/Items.json".to_string();
    u3.locator_json = json!({"kind": "rpgm_db", "file": "data/Items.json"});

    assert!(rules.validate_against_units(&[u1, u2, u3]).is_ok());

    // 空规则重置会清空限制，且允许包含 speaker/choice 单元
    let reset = LayoutRules::parse_toml("version = 2\nrule = []\n").unwrap();
    let speaker = make_unit(
        9,
        GroupKind::Dialogue,
        UnitRole::Speaker,
        UnitStatus::Translated,
        "アリス",
        "爱丽丝",
    )
    .resolved;
    assert!(reset.validate_against_units(&[speaker]).is_ok());
}

#[test]
fn symbol_repair_runs_only_on_translated_and_skips_patched_and_non_translated() {
    let mut units = vec![
        make_unit(
            1,
            GroupKind::Dialogue,
            UnitRole::Body,
            UnitStatus::Translated,
            "「Hello」",
            "”你好“",
        ),
        make_unit(
            2,
            GroupKind::Dialogue,
            UnitRole::Body,
            UnitStatus::Patched,
            "「Hello」",
            "”人工定稿“",
        ),
        make_unit(
            3,
            GroupKind::Dialogue,
            UnitRole::Body,
            UnitStatus::Pending,
            "「Hello」",
            "「Hello」",
        ),
        make_unit(
            4,
            GroupKind::Dialogue,
            UnitRole::Body,
            UnitStatus::Skipped,
            "---",
            "---",
        ),
        make_unit(
            5,
            GroupKind::Dialogue,
            UnitRole::Body,
            UnitStatus::Rejected,
            "「Hello」",
            "「Hello」",
        ),
    ];

    let warnings = apply_write_back_layout(&mut units, None, true, false).unwrap();
    assert!(warnings.is_empty());
    assert_eq!(units[0].output_text, "「你好」");
    assert_eq!(units[1].output_text, "”人工定稿“");
    assert_eq!(units[2].output_text, "「Hello」");
    assert_eq!(units[3].output_text, "---");
    assert_eq!(units[4].output_text, "「Hello」");
}

#[test]
fn layout_options_force_disable_and_rule_precedence() {
    let rules = LayoutRules::parse_toml(
        r#"
version = 2

[defaults]
repair_punctuation = true
continuation_indent = true

[[rule]]
max_fullwidth_chars = 6
unit_ids = [1]
repair_punctuation = true
continuation_indent = true
"#,
    )
    .unwrap();

    // 即使规则中启用了标点修复与续行缩进，CLI 强制关闭标志仍优先
    let mut units = vec![make_unit(
        1,
        GroupKind::Dialogue,
        UnitRole::Body,
        UnitStatus::Translated,
        "「Hello, world」",
        "”甲乙丙丁，戊己“",
    )];
    apply_write_back_layout_with_spans(
        &mut units,
        None,
        Some(&rules),
        LayoutOptions {
            repair_punctuation: true,
            continuation_indent: true,
            force_disable_symbol_repair: true,
            force_disable_continuation_indent: true,
        },
    )
    .unwrap();
    assert_eq!(units[0].output_text, "”甲乙丙丁，\n戊己“");

    // 未开启强制关闭时，规则中的配置覆盖基础 `false` 值
    let mut units2 = vec![make_unit(
        1,
        GroupKind::Dialogue,
        UnitRole::Body,
        UnitStatus::Translated,
        "「Hello, world」",
        "”甲乙，丙丁“",
    )];
    apply_write_back_layout(&mut units2, Some(&rules), false, false).unwrap();
    assert_eq!(units2[0].output_text, "「甲乙，\n　丙丁」");
}

#[test]
fn patched_unit_skips_symbol_repair_but_receives_text_layout() {
    let rules = LayoutRules::parse_toml(
        r#"
version = 2
[[rule]]
max_fullwidth_chars = 4
kinds = ['dialogue']
roles = ['body']
"#,
    )
    .unwrap();

    let mut units = vec![make_unit(
        1,
        GroupKind::Dialogue,
        UnitRole::Body,
        UnitStatus::Patched,
        "「Hello」",
        "「甲乙，丙丁“",
    )];

    let warnings = apply_write_back_layout(&mut units, Some(&rules), true, true).unwrap();
    assert!(warnings.is_empty());
    // 因 status == Patched，闭合 `“` 不会被修复为 `」`，
    // 但自动换行与 U+3000 续行缩进仍会执行
    assert_eq!(units[0].output_text, "「甲乙，\n　丙丁“");
}

#[test]
fn spans_protect_custom_placeholders_and_wrappers_while_measuring_zero_width() {
    let rules = LayoutRules::parse_toml(
        r#"
version = 2
[[rule]]
max_fullwidth_chars = 4
kinds = ['dialogue']
roles = ['body']
"#,
    )
    .unwrap();

    let src_text = r"<msg>「Hello\SE[2]」</msg>";
    let se_start = src_text.find(r"\SE[2]").unwrap();
    let mut units = vec![make_unit(
        1,
        GroupKind::Dialogue,
        UnitRole::Body,
        UnitStatus::Translated,
        src_text,
        "<msg>「甲乙，\n\\SE[2]丙丁“</msg>",
    )];

    let mut spans_by_unit = HashMap::new();
    spans_by_unit.insert(
        1,
        vec![
            ProtectedSpan::Wrapper {
                open_token: "⟪w1⟫".into(),
                close_token: "⟪/w1⟫".into(),
                open_original: "<msg>".into(),
                close_original: "</msg>".into(),
                start_byte: 0,
                end_byte: src_text.len(),
            },
            ProtectedSpan::Opaque {
                token: "⟪p1⟫".into(),
                original: r"\SE[2]".into(),
                start_byte: se_start,
                end_byte: se_start + r"\SE[2]".len(),
            },
        ],
    );

    let warnings = apply_write_back_layout_with_spans(
        &mut units,
        Some(&spans_by_unit),
        Some(&rules),
        LayoutOptions {
            repair_punctuation: true,
            continuation_indent: true,
            ..Default::default()
        },
    )
    .unwrap();

    assert!(warnings.is_empty());
    assert_eq!(units[0].output_text, "<msg>「甲乙，\n\\SE[2]　丙丁」</msg>");
}

#[test]
fn unbreakable_overflow_never_truncates_and_emits_non_blocking_warning() {
    let rules = LayoutRules::parse_toml(
        r#"
version = 2
[[rule]]
max_fullwidth_chars = 8
kinds = ['dialogue']
roles = ['body']
"#,
    )
    .unwrap();

    let url = "https://example.com/very/long/unbreakable/path";
    let mut units = vec![make_unit(
        42,
        GroupKind::Dialogue,
        UnitRole::Body,
        UnitStatus::Translated,
        "URL: https://example.com/very/long/unbreakable/path end",
        "请访问 https://example.com/very/long/unbreakable/path 结束",
    )];

    let warnings: Vec<LayoutWarning> =
        apply_write_back_layout(&mut units, Some(&rules), true, true).unwrap();

    assert_eq!(units[0].output_text, format!("请访问\n{url}\n结束"));
    assert_eq!(warnings.len(), 1);
    assert_eq!(warnings[0].unit_id, 42);
    assert_eq!(warnings[0].code, "layout_overflow");
    assert!(warnings[0].message.contains("46"));
    assert!(warnings[0].message.contains("16"));
}

#[test]
fn repairs_nested_broken_quotes_brackets_and_preserves_topology_via_write_back() {
    let cases = [
        ("「『Hello』」", "「『你好“」", "「『你好』」"),
        ("((Hello))", "((你好】)", "((你好))"),
        ("([Hello])", "((你好】)", "([你好])"),
        ("「『Hello』」", "「“你好』」", "「『你好』」"),
        ("((Hello))", "【(你好))", "((你好))"),
        ("(((Hello)))", "(((你好】))", "(((你好)))"),
        ("「『“Hello”』」", "「『“你好“』」", "「『“你好”』」"),
        ("「A」「『B』」", "“甲”“『乙“」", "“甲”「『乙』」"),
        ("「First」「Second」", "“第一「第二”」", "“第一「第二”」"),
        ("(A) (B)", "((你好】)", "((你好】)"),
        (
            "「First」「Second」「Third」",
            "“第一「第二”」「第三“",
            "“第一「第二”」「第三」",
        ),
    ];

    let mut units: Vec<WriteBackUnit> = cases
        .iter()
        .enumerate()
        .map(|(i, (src, tgt, _))| {
            make_unit(
                (i + 1) as i64,
                GroupKind::Dialogue,
                UnitRole::Body,
                UnitStatus::Translated,
                src,
                tgt,
            )
        })
        .collect();

    let warnings = apply_write_back_layout(&mut units, None, true, false).unwrap();
    assert!(warnings.is_empty());

    for (i, (_, _, expected)) in cases.iter().enumerate() {
        assert_eq!(units[i].output_text, *expected, "case #{i}");
    }

    // 第二次执行应满足幂等性
    let warnings_second = apply_write_back_layout(&mut units, None, true, false).unwrap();
    assert!(warnings_second.is_empty());
    for (i, (_, _, expected)) in cases.iter().enumerate() {
        assert_eq!(units[i].output_text, *expected, "idempotency case #{i}");
    }
}

#[test]
fn layout_rules_from_json_value_rejects_invalid_mutations() {
    for payload in [
        json!({"version": 1, "rule": []}),
        json!({"version": "2", "rule": []}),
        json!({"rule": []}),
        json!({"version": 2, "rule": [{"max_fullwidth_chars": 0, "kinds": ["dialogue"]}]}),
        json!({"version": 2, "rule": [{"max_fullwidth_chars": -1, "kinds": ["dialogue"]}]}),
        json!({"version": 2, "rule": [{"max_fullwidth_chars": 12.5, "kinds": ["dialogue"]}]}),
        json!({"version": 2, "rule": [], "extra": 1}),
        json!({"version": 2, "defaults": {"extra": false}, "rule": []}),
        json!({"version": 2, "rule": [{"max_fullwidth_chars": 20, "kinds": ["dialogue"], "extra": 1}]}),
        json!({"version": 2, "defaults": null, "rule": []}),
        json!({"version": 2}),
        json!({"version": 2, "rule": null}),
        json!({"version": 2, "rule": [{"max_fullwidth_chars": 20, "kinds": []}]}),
        json!({"version": 2, "rule": [{"max_fullwidth_chars": 20, "scopes": ["  "]}]}),
        json!({"version": 2, "rule": [{"max_fullwidth_chars": 20, "unit_ids": [0]}]}),
        json!({"version": 2, "rule": [{"max_fullwidth_chars": 20, "roles": ["speaker"]}]}),
        json!({"version": 2, "rule": [{"max_fullwidth_chars": 20, "roles": ["choice"]}]}),
        json!({"version": 2, "rule": [{"max_fullwidth_chars": 20, "kinds": ["invalid_kind"]}]}),
    ] {
        let err = LayoutRules::from_json_value(&payload).unwrap_err();
        assert_eq!(err.exit_code(), 2, "payload={payload}");
    }
}

#[test]
fn write_back_layout_handles_long_dense_line_over_5000_graphemes_with_overflow_warning() {
    let rules = LayoutRules::parse_toml(
        r#"
version = 2
[[rule]]
max_fullwidth_chars = 20
kinds = ['dialogue']
roles = ['body']
"#,
    )
    .unwrap();

    let tail = "x".repeat(50);
    let long_output = format!("{}{tail}", "甲，".repeat(3000));
    let mut units = vec![make_unit(
        99,
        GroupKind::Dialogue,
        UnitRole::Body,
        UnitStatus::Translated,
        "long source",
        &long_output,
    )];

    let warnings = apply_write_back_layout(&mut units, Some(&rules), false, false).unwrap();
    assert_eq!(units[0].output_text.replace('\n', ""), long_output);
    assert!(units[0].output_text.ends_with(&format!("\n{tail}")));
    assert_eq!(warnings.len(), 1);
    assert_eq!(warnings[0].unit_id, 99);
    assert_eq!(warnings[0].code, "layout_overflow");
    assert!(warnings[0].message.contains("50"));
    assert!(warnings[0].message.contains("40"));
}

#[test]
fn write_back_layout_handles_huge_symbol_count_without_panic_or_mutation() {
    let src = "=".repeat(2005);
    let tgt = "＝".repeat(2005);
    let mut units = vec![make_unit(
        100,
        GroupKind::Dialogue,
        UnitRole::Body,
        UnitStatus::Translated,
        &src,
        &tgt,
    )];

    let warnings = apply_write_back_layout(&mut units, None, true, false).unwrap();
    assert!(warnings.is_empty());
    assert_eq!(units[0].output_text, tgt);
}

#[test]
fn write_back_layout_handles_multi_clause_overflow_and_cjk_ascii_isolation() {
    let rules = LayoutRules::parse_toml(
        r#"
version = 2
[[rule]]
max_fullwidth_chars = 8
unit_ids = [1]
[[rule]]
max_fullwidth_chars = 6
unit_ids = [2, 3]
"#,
    )
    .unwrap();

    let mut units = vec![
        make_unit(
            1,
            GroupKind::Dialogue,
            UnitRole::Body,
            UnitStatus::Translated,
            "「長い台詞のテスト」",
            "「这是一段很长的对话，需要自动换行处理。」",
        ),
        make_unit(
            2,
            GroupKind::Dialogue,
            UnitRole::Body,
            UnitStatus::Translated,
            "改行ルールテスト",
            "第一句很长的话，第二句继续接上。",
        ),
        make_unit(
            3,
            GroupKind::Dialogue,
            UnitRole::Body,
            UnitStatus::Translated,
            "Open LongAsciiToken here",
            "请打开这里LongAsciiToken在这里",
        ),
    ];

    let warnings = apply_write_back_layout(&mut units, Some(&rules), true, true).unwrap();
    assert_eq!(
        units[0].output_text,
        "「这是一段很长的对话，\n　需要自动换行处理。」"
    );
    assert_eq!(units[1].output_text, "第一句很长的话，\n第二句继续接上。");
    assert_eq!(units[2].output_text, "请打开这里\nLongAsciiToken\n在这里");
    assert_eq!(warnings.len(), 3);
    assert!(warnings.iter().all(|w| w.code == "layout_overflow"));

    // 关闭续行缩进时省略 U+3000，同时保留多分句断行
    let mut no_indent_units = vec![make_unit(
        1,
        GroupKind::Dialogue,
        UnitRole::Body,
        UnitStatus::Translated,
        "「長い台詞のテスト」",
        "「这是一段很长的对话，需要自动换行处理。」",
    )];
    let no_indent_warnings =
        apply_write_back_layout(&mut no_indent_units, Some(&rules), true, false).unwrap();
    assert_eq!(
        no_indent_units[0].output_text,
        "「这是一段很长的对话，\n需要自动换行处理。」"
    );
    assert_eq!(no_indent_warnings.len(), 1);
}

#[test]
fn write_back_layout_keeps_asymmetric_wrapper_closer_on_line_1_and_balances_peak_overflow() {
    let rules = LayoutRules::parse_toml(
        r#"
version = 2
[[rule]]
max_fullwidth_chars = 12
unit_ids = [10]
[[rule]]
max_fullwidth_chars = 1
unit_ids = [11]
"#,
    )
    .unwrap();

    let src = "「\\V[1]と<tag>魔法</tag>のとても長い説明文です。」";
    let tgt = "「\\V[1]和<tag>魔法</tag>的非常长的说明文字在这里需要自动换行。」";
    let v_start = src.find("\\V[1]").unwrap();
    let tag_start = src.find("<tag>").unwrap();
    let tag_end = src.find("</tag>").unwrap() + "</tag>".len();

    let mut spans_by_unit = HashMap::new();
    spans_by_unit.insert(
        10,
        vec![
            ProtectedSpan::Opaque {
                token: "⟪v1⟫".into(),
                original: "\\V[1]".into(),
                start_byte: v_start,
                end_byte: v_start + "\\V[1]".len(),
            },
            ProtectedSpan::Wrapper {
                open_token: "⟪w1⟫".into(),
                close_token: "⟪/w1⟫".into(),
                open_original: "<tag>".into(),
                close_original: "</tag>".into(),
                start_byte: tag_start,
                end_byte: tag_end,
            },
        ],
    );

    let mut units = vec![
        make_unit(
            10,
            GroupKind::Dialogue,
            UnitRole::Body,
            UnitStatus::Translated,
            src,
            tgt,
        ),
        make_unit(
            11,
            GroupKind::Dialogue,
            UnitRole::Body,
            UnitStatus::Translated,
            "「甲乙丙，丁，戊己」",
            "「甲乙丙，丁，戊己」",
        ),
    ];

    let warnings = apply_write_back_layout_with_spans(
        &mut units,
        Some(&spans_by_unit),
        Some(&rules),
        LayoutOptions {
            repair_punctuation: true,
            continuation_indent: true,
            ..Default::default()
        },
    )
    .unwrap();

    let lines_10: Vec<&str> = units[0].output_text.lines().collect();
    assert_eq!(lines_10.len(), 2);
    assert_eq!(lines_10[0], "「\\V[1]和<tag>魔法</tag>");
    assert_eq!(lines_10[1], "　的非常长的说明文字在这里需要自动换行。」");

    assert_eq!(units[1].output_text, "「甲乙丙，\n　丁，\n　戊己」");
    assert_eq!(warnings.len(), 2);
}

#[test]
fn write_back_layout_handles_nested_and_adjacent_wrapper_closers_with_opaque_and_symmetric_spans() {
    let rules = LayoutRules::parse_toml(
        r#"
version = 2
[[rule]]
max_fullwidth_chars = 12
kinds = ['dialogue']
roles = ['body']
"#,
    )
    .unwrap();

    let src1 = "「<tag><ruby>X</ruby></tag>」";
    let tgt1 = "「和<tag><ruby>魔法</ruby></tag>的非常长的说明文字在这里需要自动换行。」";
    let src2 = "「<tag>X</tag>\\V[1]」";
    let tgt2 = "「和<tag>魔法</tag>\\V[1]的非常长的说明文字在这里需要自动换行。」";
    let src3 = "「\\C[1]<tag>X</tag>」";
    let tgt3 = "「和\\C[1]<tag>魔法</tag>的非常长的说明文字在这里需要自动换行。」";
    let src4 = "「*X*」";
    let tgt4 = "「*魔法*的非常长的说明文字在这里需要自动换行。」";

    let mut spans_by_unit = HashMap::new();
    spans_by_unit.insert(
        20,
        vec![
            ProtectedSpan::Wrapper {
                open_token: "⟪w1⟫".into(),
                close_token: "⟪/w1⟫".into(),
                open_original: "<tag>".into(),
                close_original: "</tag>".into(),
                start_byte: src1.find("<tag>").unwrap(),
                end_byte: src1.find("</tag>").unwrap() + "</tag>".len(),
            },
            ProtectedSpan::Wrapper {
                open_token: "⟪w2⟫".into(),
                close_token: "⟪/w2⟫".into(),
                open_original: "<ruby>".into(),
                close_original: "</ruby>".into(),
                start_byte: src1.find("<ruby>").unwrap(),
                end_byte: src1.find("</ruby>").unwrap() + "</ruby>".len(),
            },
        ],
    );
    spans_by_unit.insert(
        21,
        vec![
            ProtectedSpan::Wrapper {
                open_token: "⟪w1⟫".into(),
                close_token: "⟪/w1⟫".into(),
                open_original: "<tag>".into(),
                close_original: "</tag>".into(),
                start_byte: src2.find("<tag>").unwrap(),
                end_byte: src2.find("</tag>").unwrap() + "</tag>".len(),
            },
            ProtectedSpan::Opaque {
                token: "⟪v1⟫".into(),
                original: "\\V[1]".into(),
                start_byte: src2.find("\\V[1]").unwrap(),
                end_byte: src2.find("\\V[1]").unwrap() + "\\V[1]".len(),
            },
        ],
    );
    spans_by_unit.insert(
        22,
        vec![
            ProtectedSpan::Opaque {
                token: "⟪c1⟫".into(),
                original: "\\C[1]".into(),
                start_byte: src3.find("\\C[1]").unwrap(),
                end_byte: src3.find("\\C[1]").unwrap() + "\\C[1]".len(),
            },
            ProtectedSpan::Wrapper {
                open_token: "⟪w1⟫".into(),
                close_token: "⟪/w1⟫".into(),
                open_original: "<tag>".into(),
                close_original: "</tag>".into(),
                start_byte: src3.find("<tag>").unwrap(),
                end_byte: src3.find("</tag>").unwrap() + "</tag>".len(),
            },
        ],
    );
    spans_by_unit.insert(
        23,
        vec![ProtectedSpan::Wrapper {
            open_token: "⟪w1⟫".into(),
            close_token: "⟪/w1⟫".into(),
            open_original: "*".into(),
            close_original: "*".into(),
            start_byte: src4.find('*').unwrap(),
            end_byte: src4.rfind('*').unwrap() + 1,
        }],
    );

    let mut units = vec![
        make_unit(
            20,
            GroupKind::Dialogue,
            UnitRole::Body,
            UnitStatus::Translated,
            src1,
            tgt1,
        ),
        make_unit(
            21,
            GroupKind::Dialogue,
            UnitRole::Body,
            UnitStatus::Translated,
            src2,
            tgt2,
        ),
        make_unit(
            22,
            GroupKind::Dialogue,
            UnitRole::Body,
            UnitStatus::Translated,
            src3,
            tgt3,
        ),
        make_unit(
            23,
            GroupKind::Dialogue,
            UnitRole::Body,
            UnitStatus::Translated,
            src4,
            tgt4,
        ),
    ];

    let warnings = apply_write_back_layout_with_spans(
        &mut units,
        Some(&spans_by_unit),
        Some(&rules),
        LayoutOptions {
            repair_punctuation: true,
            continuation_indent: true,
            ..Default::default()
        },
    )
    .unwrap();

    assert_eq!(
        units[0].output_text,
        "「和<tag><ruby>魔法</ruby></tag>\n　的非常长的说明文字在这里需要自动换行。」"
    );
    assert_eq!(
        units[1].output_text,
        "「和<tag>魔法</tag>\\V[1]\n　的非常长的说明文字在这里需要自动换行。」"
    );
    assert_eq!(
        units[2].output_text,
        "「和\\C[1]<tag>魔法</tag>\n　的非常长的说明文字在这里需要自动换行。」"
    );
    assert_eq!(
        units[3].output_text,
        "「*魔法\n*　的非常长的说明文字在这里需要自动换行。」"
    );
    assert_eq!(warnings.len(), 4);
}

#[test]
fn write_back_layout_with_spans_does_not_blindly_scan_unlisted_rpgm_controls() {
    // 传入 Some(&spans_by_unit) 时完全信任落库 protected_spans：
    // MV 游戏的 \PX[5] 与 Plain 槽位的 \C[1] 若不在 spans 中，不得被盲扫当作 0 宽控制码。
    let mut spans_by_unit: HashMap<i64, Vec<ProtectedSpan>> = HashMap::new();
    spans_by_unit.insert(1, Vec::new());
    spans_by_unit.insert(2, Vec::new());

    let mut plain_unit = make_unit(
        2,
        GroupKind::Ui,
        UnitRole::Title,
        UnitStatus::Translated,
        "「甲\n\\C[1]乙」",
        "「甲\n\\C[1]乙」",
    );
    plain_unit.resolved.locator_json = json!({"kind": "rpgm_map_display"});

    let mut units = vec![
        make_unit(
            1,
            GroupKind::Dialogue,
            UnitRole::Body,
            UnitStatus::Translated,
            "「甲\n\\PX[5]乙」",
            "「甲\n\\PX[5]乙」",
        ),
        plain_unit,
    ];

    let rules = LayoutRules::parse_toml(
        r#"
version = 2
[[rule]]
max_fullwidth_chars = 5
unit_ids = [1, 2]
"#,
    )
    .unwrap();

    let warnings = apply_write_back_layout_with_spans(
        &mut units,
        Some(&spans_by_unit),
        Some(&rules),
        LayoutOptions {
            repair_punctuation: false,
            continuation_indent: true,
            ..Default::default()
        },
    )
    .unwrap();

    // U+3000 必须插在可见文本 `\PX[5]` / `\C[1]` 之前（而不是被误认控制符后插到其后）
    assert_eq!(units[0].output_text, "「甲\n　\\PX[5]乙」");
    assert_eq!(units[1].output_text, "「甲\n　\\C[1]乙」");
    // 两行宽度均为 2 + 6 + 4 = 12 cells 与 2 + 5 + 4 = 11 cells，超过上限 10 cells 必须上报溢出
    assert_eq!(warnings.len(), 2);
    assert!(warnings[0].message.contains("12"));
    assert!(warnings[1].message.contains("11"));
}

#[test]
fn write_back_layout_default_path_exempts_prohibited_roles_and_partial_rpgm_rules() {
    let mut choice_loc_unit = make_unit(
        3,
        GroupKind::Choice,
        UnitRole::Text,
        UnitStatus::Translated,
        "「甲\n乙」",
        "「甲\n乙」",
    );
    choice_loc_unit.resolved.locator_json = json!({"kind": "rpgm_event_choice"});

    let mut partial_rule_unit = make_unit(
        4,
        GroupKind::Plugin,
        UnitRole::Text,
        UnitStatus::Translated,
        "「甲\n乙」",
        "「甲\n乙」",
    );
    partial_rule_unit.resolved.locator_json = json!({
        "kind": "rpgm_rule",
        "decode_json": false,
        "partial_match": true,
        "literal_prefix": "",
        "literal_suffix": ""
    });

    let mut nested_rule_unit = make_unit(
        5,
        GroupKind::Plugin,
        UnitRole::Text,
        UnitStatus::Translated,
        "「甲\n乙」",
        "「甲\n乙」",
    );
    nested_rule_unit.resolved.locator_json = json!({
        "kind": "rpgm_rule",
        "decode_json": true,
        "literal_prefix": "",
        "literal_suffix": ""
    });

    let mut full_rule_unit = make_unit(
        6,
        GroupKind::Plugin,
        UnitRole::Text,
        UnitStatus::Translated,
        "「甲\n乙」",
        "「甲\n乙」",
    );
    full_rule_unit.resolved.locator_json = json!({
        "kind": "rpgm_rule",
        "decode_json": false,
        "partial_match": false,
        "match_span": null,
        "literal_prefix": "",
        "literal_suffix": ""
    });

    let mut units = vec![
        make_unit(
            1,
            GroupKind::Dialogue,
            UnitRole::Speaker,
            UnitStatus::Translated,
            "「甲\n乙」",
            "「甲\n乙」",
        ),
        make_unit(
            2,
            GroupKind::Choice,
            UnitRole::Choice,
            UnitStatus::Translated,
            "「甲\n乙」",
            "「甲\n乙」",
        ),
        choice_loc_unit,
        partial_rule_unit,
        nested_rule_unit,
        full_rule_unit,
        make_unit(
            7,
            GroupKind::Dialogue,
            UnitRole::Body,
            UnitStatus::Translated,
            "「甲\n乙」",
            "「甲\n乙」",
        ),
    ];

    let spans_by_unit: HashMap<i64, Vec<ProtectedSpan>> = HashMap::new();
    let warnings = apply_write_back_layout_with_spans(
        &mut units,
        Some(&spans_by_unit),
        None,
        LayoutOptions {
            repair_punctuation: true,
            continuation_indent: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(warnings.is_empty());

    // 禁止排版的角色与局部/嵌套 rpgm_rule 在默认路径下绝不插入 U+3000
    assert_eq!(units[0].output_text, "「甲\n乙」");
    assert_eq!(units[1].output_text, "「甲\n乙」");
    assert_eq!(units[2].output_text, "「甲\n乙」");
    assert_eq!(units[3].output_text, "「甲\n乙」");
    assert_eq!(units[4].output_text, "「甲\n乙」");
    // 整串 rpgm_rule 与普通对话正文仍正常执行续行缩进
    assert_eq!(units[5].output_text, "「甲\n　乙」");
    assert_eq!(units[6].output_text, "「甲\n　乙」");
}

#[test]
fn write_back_layout_preserves_global_span_quota_across_lines() {
    let spans = vec![ProtectedSpan::Opaque {
        token: "⟪p1⟫".into(),
        original: "　".into(),
        start_byte: 0,
        end_byte: "　".len(),
    }];
    let mut spans_by_unit = HashMap::new();
    spans_by_unit.insert(1, spans);

    let rules = LayoutRules::parse_toml(
        r#"
version = 2
[[rule]]
max_fullwidth_chars = 5
unit_ids = [1]
"#,
    )
    .unwrap();

    // 第 1 行消费掉唯一的 `　` 保护段（0 宽）；第 2 行自动插入的续行缩进 `　` 必须计入 2 cells，
    // 总宽 12 cells > 10 cells 上限，绝不可因按行重扫而误算成 0 宽掩盖溢出！
    let mut units = vec![make_unit(
        1,
        GroupKind::Dialogue,
        UnitRole::Body,
        UnitStatus::Translated,
        "　「甲乙丙丁\n戊己庚辛」",
        "　「甲乙丙丁\n戊己庚辛」",
    )];

    let warnings = apply_write_back_layout_with_spans(
        &mut units,
        Some(&spans_by_unit),
        Some(&rules),
        LayoutOptions {
            repair_punctuation: false,
            continuation_indent: true,
            ..Default::default()
        },
    )
    .unwrap();

    assert_eq!(units[0].output_text, "　「甲乙丙丁\n　戊己庚辛」");
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].message.contains("12"));
    assert!(warnings[0].message.contains("10"));
}

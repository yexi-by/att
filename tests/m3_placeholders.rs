use att::error::EXIT_VALIDATION_OR_CONFLICT;
use att::ir::{AdapterKind, EngineFlavor, GroupKind, IrUnit, ProtectedSpan, UnitRole, UnitStatus};
use att::kernel::placeholders::{
    PlaceholderRules, compile_protected_spans, compile_protected_spans_with_context,
    remask_translated_text, validate_and_restore_llm_text, validate_and_restore_llm_text_for_unit,
    validate_restored_patch_text, validate_restored_patch_text_for_unit,
    validate_translation_invariants,
};
use serde_json::json;

fn make_unit(key: &str, role: UnitRole, source: &str, locator: serde_json::Value) -> IrUnit {
    IrUnit {
        unit_key: key.to_string(),
        unit_ordinal: 0,
        role,
        source_text: source.to_string(),
        source_hash: String::new(),
        locator_json: locator,
        protected_spans: Vec::new(),
        initial_status: UnitStatus::Pending,
    }
}

#[test]
fn placeholders_toml_v2_parses_examples_and_rejects_invalid_with_exit_2() {
    let example = include_str!("../docs/rpg-maker/examples/placeholders.toml");
    let parsed = PlaceholderRules::parse_toml(example).expect("valid example placeholders.toml");
    assert_eq!(parsed.version, 2);
    assert_eq!(parsed.rule.len(), 3);

    let json_val = parsed.to_json_value().expect("to_json_value");
    let roundtrip = PlaceholderRules::from_json_value(&json_val).expect("from_json_value");
    assert_eq!(parsed, roundtrip);

    let empty_rules = PlaceholderRules::parse_toml("version = 2\nrule = []\n").expect("rule = []");
    assert!(empty_rules.rule.is_empty());

    let bad_cases: Vec<&str> = vec![
        "",
        "# comment only\n",
        "\u{FEFF}version = 2\nrule = []\n",
        "version = 1\nrule = []\n",
        "version = 2\n",
        "version = 2\nunknown_root = true\nrule = []\n",
        "version = 2\n[[rule]]\npattern = '\\V'\nunknown_key = 1\n",
        "version = 2\n[[rule]]\npattern = '   '\n",
        "version = 2\n[[rule]]\npattern = '([unclosed'\n",
        "version = 2\n[[rule]]\npattern = '(?<speaker>.*)'\n",
        "version = 2\n[[rule]]\npattern = '(?<text>a)(?<other>b)'\n",
        "version = 2\n[[rule]]\npattern = 'foo'\nscopes = []\n",
        "version = 2\n[[rule]]\npattern = 'foo'\nscopes = ['  ']\n",
        "version = 2\n[[rule]]\npattern = 'foo'\nscopes = ['a', 'a']\n",
        "version = 2\n[[rule]]\npattern = 'foo'\nunit_ids = [0]\n",
        "version = 2\n[[rule]]\npattern = 'foo'\nunit_ids = [1, 1]\n",
    ];
    for case in bad_cases {
        let err = PlaceholderRules::parse_toml(case).expect_err(&format!("must fail: {case:?}"));
        assert_eq!(
            err.exit_code(),
            EXIT_VALIDATION_OR_CONFLICT,
            "case={case:?}"
        );
    }

    let bad_utf8 = PlaceholderRules::parse_toml_bytes(&[0xff, 0xfe]).expect_err("invalid utf8");
    assert_eq!(bad_utf8.exit_code(), EXIT_VALIDATION_OR_CONFLICT);

    let bom_bytes = PlaceholderRules::parse_toml_bytes(b"\xEF\xBB\xBFversion = 2\nrule = []\n")
        .expect_err("utf8 bom");
    assert_eq!(bom_bytes.exit_code(), EXIT_VALIDATION_OR_CONFLICT);

    let mut mutated_json = json_val;
    mutated_json["version"] = json!(1);
    let err = PlaceholderRules::from_json_value(&mutated_json).expect_err("bad version json");
    assert_eq!(err.exit_code(), EXIT_VALIDATION_OR_CONFLICT);
}

#[test]
fn compile_protected_spans_handles_rpgm_controls_mv_vs_mz_literals_and_wrappers() {
    let rules = PlaceholderRules::parse_toml(
        r#"
version = 2

[[rule]]
pattern = '\\SE\[[^]]+\]'

[[rule]]
kinds = ['dialogue']
roles = ['body']
pattern = '<msg>(?<text>.*?)</msg>'
"#,
    )
    .expect("parse rules");

    let unit = make_unit(
        "body",
        UnitRole::Body,
        "Hello\\SE[1] <msg>HP\\V[12]\\PX[5]\\!⟪x⟫</msg> \\\\V[1]\u{000C}End",
        json!({"kind": "rpgm_event_lines"}),
    );

    let compiled_mz = compile_protected_spans_with_context(
        AdapterKind::RpgMaker,
        &unit,
        "rpgm:data/Map001.json",
        GroupKind::Dialogue,
        Some(&rules),
        None,
        Some(EngineFlavor::Mz),
    )
    .expect("compile mz");

    assert_eq!(
        compiled_mz.masked_source,
        "Hello⟪p1⟫ ⟪w1⟫HP⟪v1⟫⟪c1⟫⟪c2⟫⟪lbr⟫x⟪rbr⟫⟪/w1⟫ ⟪c3⟫V[1]⟪nl⟫End"
    );

    let restored = validate_and_restore_llm_text(
        &compiled_mz.masked_source,
        &compiled_mz.spans,
        "你好⟪p1⟫ ⟪w1⟫生命值⟪v1⟫⟪c1⟫⟪c2⟫⟪lbr⟫x⟪rbr⟫⟪/w1⟫ ⟪c3⟫V[1]⟪nl⟫结束",
    )
    .expect("restore ordered valid tokens");
    assert_eq!(
        restored,
        "你好\\SE[1] <msg>生命值\\V[12]\\PX[5]\\!⟪x⟫</msg> \\\\V[1]\u{000C}结束"
    );
    validate_restored_patch_text(&compiled_mz.spans, &restored)
        .expect("restored LLM output must also pass patch validator");

    // 颠倒内置控制符相对顺序（如将 \PX[5] 调至 \V[12] 之前）必须被拦截
    let reordered_err = validate_and_restore_llm_text(
        &compiled_mz.masked_source,
        &compiled_mz.spans,
        "你好⟪p1⟫ ⟪w1⟫生命值⟪c1⟫⟪v1⟫⟪c2⟫⟪lbr⟫x⟪rbr⟫⟪/w1⟫ ⟪c3⟫V[1]⟪nl⟫结束",
    )
    .expect_err("reordering RPG Maker builtin controls must fail");
    assert_eq!(reordered_err.error_code, "placeholder_mismatch");
    assert!(reordered_err.message.contains("relative order"));

    // MV 不将 \PX[5] 视为内置控制码
    let compiled_mv = compile_protected_spans_with_context(
        AdapterKind::RpgMaker,
        &unit,
        "rpgm:data/Map001.json",
        GroupKind::Dialogue,
        Some(&rules),
        None,
        Some(EngineFlavor::Mv),
    )
    .expect("compile mv");
    assert!(compiled_mv.masked_source.contains("\\PX[5]"));

    // format_arity 校验（Skills.message1：MV=1，MZ=2）
    let skill_unit = make_unit(
        "message1",
        UnitRole::Message,
        "%1 used %2 and %3!",
        json!({"kind": "rpgm_db", "file": "Skills.json", "field": "message1"}),
    );
    let skill_mv = compile_protected_spans_with_context(
        AdapterKind::RpgMaker,
        &skill_unit,
        "rpgm:data/Skills.json",
        GroupKind::Database,
        None,
        None,
        Some(EngineFlavor::Mv),
    )
    .expect("skill mv");
    assert_eq!(skill_mv.masked_source, "⟪v1⟫ used %2 and %3!");

    let skill_mz = compile_protected_spans_with_context(
        AdapterKind::RpgMaker,
        &skill_unit,
        "rpgm:data/Skills.json",
        GroupKind::Database,
        None,
        None,
        Some(EngineFlavor::Mz),
    )
    .expect("skill mz");
    assert_eq!(skill_mz.masked_source, "⟪v1⟫ used ⟪v2⟫ and %3!");

    // JSONL 适配器仅转义裸露的 ⟪ / ⟫，不执行 RPG Maker 控制码规则
    let jsonl_unit = make_unit("body", UnitRole::Body, "⟪tag⟫ \\V[1]", json!({}));
    let jsonl_compiled = compile_protected_spans(
        AdapterKind::Jsonl,
        &jsonl_unit,
        "chapter-01.ks",
        GroupKind::Dialogue,
        None,
    )
    .expect("jsonl compile");
    assert_eq!(jsonl_compiled.masked_source, "⟪lbr⟫tag⟪rbr⟫ \\V[1]");
}

#[test]
fn compile_protected_spans_rejects_empty_and_overlapping_custom_matches_and_uses_unit_ids() {
    let empty_rule = PlaceholderRules::parse_toml("version = 2\n[[rule]]\npattern = 'a*'\n")
        .expect("parse empty match rule");
    let u = make_unit("body", UnitRole::Body, "bbb", json!({}));
    let err = compile_protected_spans(
        AdapterKind::Jsonl,
        &u,
        "s",
        GroupKind::Dialogue,
        Some(&empty_rule),
    )
    .expect_err("empty match must fail");
    assert_eq!(err.exit_code(), EXIT_VALIDATION_OR_CONFLICT);

    let overlap_rules = PlaceholderRules::parse_toml(
        "version = 2\n[[rule]]\npattern = 'abc'\n[[rule]]\npattern = 'bcd'\n",
    )
    .expect("parse overlap");
    let u2 = make_unit("body", UnitRole::Body, "abcd", json!({}));
    let err2 = compile_protected_spans(
        AdapterKind::Jsonl,
        &u2,
        "s",
        GroupKind::Dialogue,
        Some(&overlap_rules),
    )
    .expect_err("overlapping custom matches must fail");
    assert_eq!(err2.exit_code(), EXIT_VALIDATION_OR_CONFLICT);

    // unit_ids 选择器要求匹配对应 unit_id
    let id_rules = PlaceholderRules::parse_toml(
        "version = 2\n[[rule]]\nunit_ids = [42]\npattern = 'SECRET'\n",
    )
    .expect("parse id rule");
    let u3 = make_unit("body", UnitRole::Body, "SECRET", json!({}));
    let without_id = compile_protected_spans_with_context(
        AdapterKind::Jsonl,
        &u3,
        "s",
        GroupKind::Dialogue,
        Some(&id_rules),
        None,
        None,
    )
    .expect("without id");
    assert_eq!(without_id.masked_source, "SECRET");

    let with_id = compile_protected_spans_with_context(
        AdapterKind::Jsonl,
        &u3,
        "s",
        GroupKind::Dialogue,
        Some(&id_rules),
        Some(42),
        None,
    )
    .expect("with matching id");
    assert_eq!(with_id.masked_source, "⟪p1⟫");
}

#[test]
fn validate_and_restore_llm_text_enforces_reserved_namespace_multiset_and_wrapper_nesting() {
    let spans = vec![
        ProtectedSpan::Wrapper {
            open_token: "⟪w1⟫".into(),
            close_token: "⟪/w1⟫".into(),
            open_original: "<b>".into(),
            close_original: "</b>".into(),
            start_byte: 0,
            end_byte: 18,
        },
        ProtectedSpan::Wrapper {
            open_token: "⟪w2⟫".into(),
            close_token: "⟪/w2⟫".into(),
            open_original: "<i>".into(),
            close_original: "</i>".into(),
            start_byte: 3,
            end_byte: 14,
        },
        ProtectedSpan::Opaque {
            token: "⟪v1⟫".into(),
            original: "\\V[1]".into(),
            start_byte: 6,
            end_byte: 11,
        },
    ];

    let ok = validate_and_restore_llm_text("", &spans, "⟪w1⟫外⟪w2⟫内⟪v1⟫⟪/w2⟫⟪/w1⟫")
        .expect("valid nested");
    assert_eq!(ok, "<b>外<i>内\\V[1]</i></b>");

    // 交叉嵌套的 Wrapper
    let crossed = validate_and_restore_llm_text("", &spans, "⟪w1⟫a⟪w2⟫b⟪/w1⟫c⟪/w2⟫")
        .expect_err("crossed nesting");
    assert_eq!(crossed.error_code, "placeholder_mismatch");

    // 缺失 Opaque token
    let missing =
        validate_and_restore_llm_text("", &spans, "⟪w1⟫⟪w2⟫⟪/w2⟫⟪/w1⟫").expect_err("missing v1");
    assert!(missing.missing_tokens.contains(&"⟪v1⟫".to_string()));

    // 多余或伪造的 token
    let forged = validate_and_restore_llm_text("", &spans, "⟪w1⟫⟪w2⟫⟪v1⟫⟪v9⟫⟪/w2⟫⟪/w1⟫")
        .expect_err("forged v9");
    assert!(forged.extra_tokens.contains(&"⟪v9⟫".to_string()));

    // 即使 spans 为空，也不允许未闭合的 ⟪ 或孤立的 ⟫
    let unclosed = validate_and_restore_llm_text("", &[], "hello ⟪v1 world").expect_err("unclosed");
    assert!(unclosed.extra_tokens.contains(&"⟪".to_string()));

    let stray = validate_and_restore_llm_text("", &[], "hello ⟫ world").expect_err("stray");
    assert!(stray.extra_tokens.contains(&"⟫".to_string()));
}

#[test]
fn validate_restored_patch_text_handles_wrapper_and_opaque_with_identical_literal() {
    // 对称 Wrapper `*...*` 与不重叠的 Opaque `*`
    let sym_rules = PlaceholderRules::parse_toml(
        r#"
version = 2

[[rule]]
pattern = '\*(?<text>[^*\n]+)\*'

[[rule]]
pattern = '\*(?=b)'
"#,
    )
    .expect("parse symmetric rules");

    let sym_unit = make_unit(
        "body",
        UnitRole::Body,
        "*hello* *b",
        json!({"kind": "rpgm_event_lines"}),
    );
    let sym_compiled = compile_protected_spans(
        AdapterKind::RpgMaker,
        &sym_unit,
        "rpgm:data/Map001.json",
        GroupKind::Dialogue,
        Some(&sym_rules),
    )
    .expect("compile symmetric + opaque");
    assert_eq!(sym_compiled.masked_source, "⟪w1⟫hello⟪/w1⟫ ⟪p1⟫b");

    assert!(validate_restored_patch_text(&sym_compiled.spans, "*你好* *乙").is_ok());
    assert!(validate_restored_patch_text(&sym_compiled.spans, "*乙 *你好*").is_ok());
    assert!(validate_restored_patch_text(&sym_compiled.spans, "*你好*").is_err());
    assert!(validate_restored_patch_text(&sym_compiled.spans, "*你好* *乙*").is_err());

    // 非对称 Wrapper `<tag>...</tag>` 与不重叠的 Opaque `<tag>`
    let asym_rules = PlaceholderRules::parse_toml(
        r#"
version = 2

[[rule]]
pattern = '<tag>(?<text>.*?)</tag>'

[[rule]]
pattern = '<tag>(?=b)'
"#,
    )
    .expect("parse asymmetric rules");

    let asym_unit = make_unit(
        "body",
        UnitRole::Body,
        "<tag>hello</tag> <tag>b",
        json!({"kind": "rpgm_event_lines"}),
    );
    let asym_compiled = compile_protected_spans(
        AdapterKind::RpgMaker,
        &asym_unit,
        "rpgm:data/Map001.json",
        GroupKind::Dialogue,
        Some(&asym_rules),
    )
    .expect("compile asymmetric + opaque");
    assert_eq!(asym_compiled.masked_source, "⟪w1⟫hello⟪/w1⟫ ⟪p1⟫b");

    assert!(validate_restored_patch_text(&asym_compiled.spans, "<tag>你好</tag> <tag>").is_ok());
    assert!(validate_restored_patch_text(&asym_compiled.spans, "<tag> <tag>你好</tag>").is_ok());
    assert!(validate_restored_patch_text(&asym_compiled.spans, "<tag>你好</tag>").is_err());
    assert!(validate_restored_patch_text(&asym_compiled.spans, "</tag> <tag>你好<tag>").is_err());

    // 叠加额外 Wrapper，验证共享 Opaque 字面量时仍能拒绝非法嵌套
    let mut asym_with_bold = asym_compiled.spans.clone();
    asym_with_bold.push(ProtectedSpan::Wrapper {
        open_token: "⟪w2⟫".into(),
        close_token: "⟪/w2⟫".into(),
        open_original: "<b>".into(),
        close_original: "</b>".into(),
        start_byte: 0,
        end_byte: 10,
    });
    assert!(validate_restored_patch_text(&asym_with_bold, "<tag><b>你好</b></tag> <tag>").is_ok());
    assert!(validate_restored_patch_text(&asym_with_bold, "<tag><b>你好</tag></b> <tag>").is_err());

    // 与闭合定界符 `</tag>` 共享字面量的 Opaque
    let shared_close_spans = vec![
        ProtectedSpan::Wrapper {
            open_token: "⟪w1⟫".into(),
            close_token: "⟪/w1⟫".into(),
            open_original: "<tag>".into(),
            close_original: "</tag>".into(),
            start_byte: 0,
            end_byte: 16,
        },
        ProtectedSpan::Opaque {
            token: "⟪p1⟫".into(),
            original: "</tag>".into(),
            start_byte: 17,
            end_byte: 23,
        },
    ];
    assert!(validate_restored_patch_text(&shared_close_spans, "</tag> <tag>你好</tag>").is_ok());
    assert!(validate_restored_patch_text(&shared_close_spans, "<tag>你好</tag> </tag>").is_ok());
    assert!(validate_restored_patch_text(&shared_close_spans, "</tag> </tag> <tag>你好").is_err());
}

#[test]
fn validate_translation_invariants_enforces_blank_control_chars_and_single_line_roles() {
    // 非空原文不得产出空/纯空白译文
    assert!(validate_translation_invariants("こんにちは", "", UnitRole::Body).is_err());
    assert!(validate_translation_invariants("こんにちは", "   \t\n　", UnitRole::Body).is_err());
    assert!(validate_translation_invariants("こんにちは", "\u{000C}", UnitRole::Body).is_err());

    // 豁免含 U+000C 换页符的特例与纯空白原文
    assert!(validate_translation_invariants("\u{000C}", "\u{000C}", UnitRole::Body).is_ok());
    assert!(validate_translation_invariants("A\u{000C}", "\u{000C}", UnitRole::Body).is_ok());
    assert!(validate_translation_invariants("A\u{000C}", "", UnitRole::Body).is_err());
    assert!(validate_translation_invariants("", "", UnitRole::Body).is_ok());
    assert!(validate_translation_invariants("   ", "   ", UnitRole::Body).is_ok());

    // 拦截 \r、\0 与 UTF-8 BOM
    assert!(validate_translation_invariants("テスト", "测试\r\n", UnitRole::Body).is_err());
    assert!(validate_translation_invariants("テスト", "测\0试", UnitRole::Body).is_err());
    assert!(validate_translation_invariants("テスト", "\u{FEFF}测试", UnitRole::Body).is_err());

    // 单行结构角色在原文不含 \n 时禁止输出 \n
    for role in [
        UnitRole::Speaker,
        UnitRole::Choice,
        UnitRole::Name,
        UnitRole::Title,
        UnitRole::Label,
    ] {
        assert!(
            validate_translation_invariants("アリス", "爱丽\n丝", role).is_err(),
            "role={role:?} must reject newline"
        );
        assert!(
            validate_translation_invariants("アリス", "爱丽丝", role).is_ok(),
            "role={role:?} single-line should pass"
        );
        // 原文自身含 \n 时允许译文含 \n
        assert!(
            validate_translation_invariants("一行\n二行", "第一行\n第二行", role).is_ok(),
            "role={role:?} should allow newline when source already has newline"
        );
    }

    // 多行角色允许引入 \n
    for role in [
        UnitRole::Body,
        UnitRole::Description,
        UnitRole::Profile,
        UnitRole::Message,
        UnitRole::Text,
    ] {
        assert!(validate_translation_invariants("一段话", "第一行\n第二行", role).is_ok());
    }
}

#[test]
fn validate_and_restore_enforces_builtin_order_wrapper_shape_and_rescan() {
    // 1. 颜色/字号/停顿控制符不可颠倒顺序
    let color_unit = make_unit(
        "body",
        UnitRole::Body,
        "\\C[2]警告\\C[0]",
        json!({"kind": "rpgm_event_lines"}),
    );
    let color_compiled = compile_protected_spans_with_context(
        AdapterKind::RpgMaker,
        &color_unit,
        "rpgm:data/Map001.json",
        GroupKind::Dialogue,
        None,
        None,
        Some(EngineFlavor::Mz),
    )
    .unwrap();
    assert_eq!(color_compiled.masked_source, "⟪c1⟫警告⟪c2⟫");
    assert_eq!(
        validate_and_restore_llm_text(
            &color_compiled.masked_source,
            &color_compiled.spans,
            "⟪c1⟫危险警告⟪c2⟫",
        )
        .unwrap(),
        "\\C[2]危险警告\\C[0]"
    );
    let reversed_color = validate_and_restore_llm_text(
        &color_compiled.masked_source,
        &color_compiled.spans,
        "⟪c2⟫危险警告⟪c1⟫",
    )
    .expect_err("reversed \\C[2]/\\C[0] must fail");
    assert!(reversed_color.message.contains("relative order"));

    let size_unit = make_unit(
        "body",
        UnitRole::Body,
        "\\{大声\\}\\.停顿\\!",
        json!({"kind": "rpgm_event_lines"}),
    );
    let size_compiled = compile_protected_spans(
        AdapterKind::RpgMaker,
        &size_unit,
        "rpgm:data/Map001.json",
        GroupKind::Dialogue,
        None,
    )
    .unwrap();
    assert!(
        validate_and_restore_llm_text(
            &size_compiled.masked_source,
            &size_compiled.spans,
            "⟪v2⟫大声⟪v1⟫⟪c1⟫停顿⟪c2⟫",
        )
        .is_err()
    );

    // 2. 豁免 %N 格式参数，允许按中文语序重排，同时保持外围颜色控制符顺序
    let fmt_unit = make_unit(
        "message1",
        UnitRole::Message,
        "\\C[2]%1は%2を唱えた！\\C[0]",
        json!({"kind": "rpgm_db", "file": "Skills.json", "field": "message1"}),
    );
    let fmt_compiled = compile_protected_spans_with_context(
        AdapterKind::RpgMaker,
        &fmt_unit,
        "rpgm:data/Skills.json",
        GroupKind::Database,
        None,
        None,
        Some(EngineFlavor::Mz),
    )
    .unwrap();
    assert_eq!(fmt_compiled.masked_source, "⟪c1⟫⟪v1⟫は⟪v2⟫を唱えた！⟪c2⟫");
    let reordered_fmt = validate_and_restore_llm_text(
        &fmt_compiled.masked_source,
        &fmt_compiled.spans,
        "⟪c1⟫由⟪v2⟫被⟪v1⟫咏唱了！⟪c2⟫",
    )
    .expect("%N format args may be reordered");
    assert_eq!(reordered_fmt, "\\C[2]由%2被%1咏唱了！\\C[0]");
    // 颜色控制符反转依然失败
    assert!(
        validate_and_restore_llm_text(
            &fmt_compiled.masked_source,
            &fmt_compiled.spans,
            "⟪c2⟫由⟪v2⟫被⟪v1⟫咏唱了！⟪c1⟫",
        )
        .is_err()
    );

    // 3. Wrapper 内部内容形状保护
    let wrapper_rules = PlaceholderRules::parse_toml(
        "version = 2\n[[rule]]\npattern = '<msg>(?<text>.*?)</msg>'\n",
    )
    .unwrap();
    let wrap_unit = make_unit(
        "body",
        UnitRole::Body,
        "<msg>HP\\V[1]</msg>",
        json!({"kind": "rpgm_event_lines"}),
    );
    let wrap_compiled = compile_protected_spans(
        AdapterKind::RpgMaker,
        &wrap_unit,
        "rpgm:data/Map001.json",
        GroupKind::Dialogue,
        Some(&wrapper_rules),
    )
    .unwrap();
    assert_eq!(wrap_compiled.masked_source, "⟪w1⟫HP⟪v1⟫⟪/w1⟫");
    assert!(
        validate_and_restore_llm_text(
            &wrap_compiled.masked_source,
            &wrap_compiled.spans,
            "⟪w1⟫生命值⟪v1⟫⟪/w1⟫",
        )
        .is_ok()
    );
    // 把正文移出标签留下空壳或仅剩占位符必须拦截
    assert!(
        validate_and_restore_llm_text(
            &wrap_compiled.masked_source,
            &wrap_compiled.spans,
            "⟪w1⟫⟪/w1⟫生命值⟪v1⟫",
        )
        .is_err()
    );
    assert!(
        validate_and_restore_llm_text(
            &wrap_compiled.masked_source,
            &wrap_compiled.spans,
            "⟪w1⟫   ⟪/w1⟫生命值⟪v1⟫",
        )
        .is_err()
    );
    assert!(
        validate_and_restore_llm_text(
            &wrap_compiled.masked_source,
            &wrap_compiled.spans,
            "⟪w1⟫⟪v1⟫⟪/w1⟫生命值",
        )
        .is_err()
    );

    // 原文为空壳时禁止填入正文
    let empty_wrap_unit = make_unit(
        "body",
        UnitRole::Body,
        "<msg></msg>本文",
        json!({"kind": "rpgm_event_lines"}),
    );
    let empty_wrap_compiled = compile_protected_spans(
        AdapterKind::RpgMaker,
        &empty_wrap_unit,
        "rpgm:data/Map001.json",
        GroupKind::Dialogue,
        Some(&wrapper_rules),
    )
    .unwrap();
    assert_eq!(empty_wrap_compiled.masked_source, "⟪w1⟫⟪/w1⟫本文");
    assert!(
        validate_and_restore_llm_text(
            &empty_wrap_compiled.masked_source,
            &empty_wrap_compiled.spans,
            "⟪w1⟫⟪/w1⟫正文",
        )
        .is_ok()
    );
    assert!(
        validate_and_restore_llm_text(
            &empty_wrap_compiled.masked_source,
            &empty_wrap_compiled.spans,
            "⟪w1⟫塞入正文⟪/w1⟫正文",
        )
        .is_err()
    );

    // 4. 还原后重扫：拦截模型或补丁凭空编造的新内置控制符
    let plain_msg = make_unit(
        "body",
        UnitRole::Body,
        "こんにちは",
        json!({"kind": "rpgm_event_lines"}),
    );
    let plain_msg_compiled = compile_protected_spans_with_context(
        AdapterKind::RpgMaker,
        &plain_msg,
        "rpgm:data/Map001.json",
        GroupKind::Dialogue,
        None,
        None,
        Some(EngineFlavor::Mz),
    )
    .unwrap();
    for bad in ["\\C[1]你好", "你好\\V[9]", "\\N[1]你好", "你好\\."] {
        assert!(
            validate_and_restore_llm_text(
                &plain_msg_compiled.masked_source,
                &plain_msg_compiled.spans,
                bad,
            )
            .is_err(),
            "fabricated control `{bad}` must fail in validate_and_restore_llm_text"
        );
        assert!(
            validate_and_restore_llm_text_for_unit(
                AdapterKind::RpgMaker,
                Some(EngineFlavor::Mz),
                Some(GroupKind::Dialogue),
                UnitRole::Body,
                Some(&plain_msg.locator_json),
                &plain_msg_compiled.masked_source,
                &plain_msg_compiled.spans,
                bad,
            )
            .is_err(),
            "fabricated control `{bad}` must fail in validate_and_restore_llm_text_for_unit"
        );
        assert!(
            validate_restored_patch_text_for_unit(
                AdapterKind::RpgMaker,
                Some(EngineFlavor::Mz),
                Some(GroupKind::Dialogue),
                UnitRole::Body,
                Some(&plain_msg.locator_json),
                &plain_msg.source_text,
                &plain_msg_compiled.spans,
                bad,
            )
            .is_err(),
            "fabricated control `{bad}` must fail in validate_restored_patch_text_for_unit"
        );
    }

    // MV 游戏不把 \PX[5] 当内置控制符，Plain 槽位与 JSONL 亦不误杀
    assert!(
        validate_and_restore_llm_text_for_unit(
            AdapterKind::RpgMaker,
            Some(EngineFlavor::Mv),
            Some(GroupKind::Dialogue),
            UnitRole::Body,
            Some(&plain_msg.locator_json),
            "こんにちは",
            &[],
            "你好\\PX[5]",
        )
        .is_ok()
    );
    assert!(
        validate_restored_patch_text_for_unit(
            AdapterKind::RpgMaker,
            Some(EngineFlavor::Mz),
            Some(GroupKind::Ui),
            UnitRole::Title,
            Some(&json!({"kind": "rpgm_map_display"})),
            "森",
            &[],
            "森林\\C[1]",
        )
        .is_ok()
    );
    assert!(
        validate_and_restore_llm_text_for_unit(
            AdapterKind::Jsonl,
            None,
            Some(GroupKind::Dialogue),
            UnitRole::Body,
            None,
            "こんにちは",
            &[],
            "你好\\C[1]\\V[9]",
        )
        .is_ok()
    );
}

#[test]
fn form_feed_0x0c_is_only_protected_for_message_consumer_profile() {
    let msg_unit = make_unit(
        "body",
        UnitRole::Body,
        "第一页\u{000C}第二页",
        json!({"kind": "rpgm_event_lines"}),
    );
    let msg_compiled = compile_protected_spans_with_context(
        AdapterKind::RpgMaker,
        &msg_unit,
        "rpgm:data/Map001.json",
        GroupKind::Dialogue,
        None,
        None,
        Some(EngineFlavor::Mz),
    )
    .unwrap();
    assert_eq!(msg_compiled.masked_source, "第一页⟪nl⟫第二页");
    assert_eq!(msg_compiled.spans.len(), 1);

    // Extended（Scrolling、Choice、Description）不得把 0x0C 编成 ⟪nl⟫
    let scroll_compiled = compile_protected_spans_with_context(
        AdapterKind::RpgMaker,
        &msg_unit,
        "rpgm:data/Map001.json",
        GroupKind::Scrolling,
        None,
        None,
        Some(EngineFlavor::Mz),
    )
    .unwrap();
    assert_eq!(scroll_compiled.masked_source, "第一页\u{000C}第二页");
    assert!(scroll_compiled.spans.is_empty());

    let choice_unit = make_unit(
        "choice_0",
        UnitRole::Choice,
        "甲\u{000C}乙",
        json!({"kind": "rpgm_event_choice"}),
    );
    let choice_compiled = compile_protected_spans(
        AdapterKind::RpgMaker,
        &choice_unit,
        "rpgm:data/Map001.json",
        GroupKind::Choice,
        None,
    )
    .unwrap();
    assert_eq!(choice_compiled.masked_source, "甲\u{000C}乙");
    assert!(choice_compiled.spans.is_empty());

    // Plain（Map displayName）不得把 0x0C 编成 ⟪nl⟫
    let plain_unit = make_unit(
        "display_name",
        UnitRole::Title,
        "森\u{000C}林",
        json!({"kind": "rpgm_map_display"}),
    );
    let plain_compiled = compile_protected_spans(
        AdapterKind::RpgMaker,
        &plain_unit,
        "rpgm:data/Map001.json",
        GroupKind::Ui,
        None,
    )
    .unwrap();
    assert_eq!(plain_compiled.masked_source, "森\u{000C}林");
    assert!(plain_compiled.spans.is_empty());
}

#[test]
fn validate_restored_patch_text_relaxes_position_sensitive_whitespace_and_keeps_controls_strict() {
    let rules = PlaceholderRules::parse_toml(
        r#"
version = 2

[[rule]]
pattern = '\A　'

[[rule]]
pattern = '\\SE\[[^]]+\]'
"#,
    )
    .unwrap();

    let unit = make_unit(
        "body",
        UnitRole::Body,
        "　こんにちは\\SE[1]",
        json!({"kind": "rpgm_event_lines"}),
    );
    let compiled = compile_protected_spans(
        AdapterKind::RpgMaker,
        &unit,
        "rpgm:data/Map001.json",
        GroupKind::Dialogue,
        Some(&rules),
    )
    .unwrap();
    assert_eq!(compiled.masked_source, "⟪p1⟫こんにちは⟪p2⟫");

    // 正文或续行缩进含额外全角空格不再误杀，只要行首全角空格仍保留
    assert!(validate_restored_patch_text(&compiled.spans, "　你好\n　世界\\SE[1]").is_ok());
    // 丢失行首全角空格（即使正文别处有全角空格）仍必须拦截
    assert!(validate_restored_patch_text(&compiled.spans, "你好　世界\\SE[1]").is_err());
    assert!(validate_restored_patch_text(&compiled.spans, "你好世界\\SE[1]").is_err());
    // 明确控制符 \SE[1] 仍执行严格计数，多写一次必须拦截
    assert!(validate_restored_patch_text(&compiled.spans, "　你好\\SE[1] 多余\\SE[1]").is_err());
}

#[test]
fn remask_translated_text_roundtrips_controls_wrappers_leading_space_and_bare_brackets() {
    // 1. 空 spans 转义裸 ⟪ / ⟫
    assert_eq!(
        remask_translated_text("普通文本", &[]),
        Some("普通文本".to_string())
    );
    assert_eq!(
        remask_translated_text("含⟪标签⟫文本", &[]),
        Some("含⟪lbr⟫标签⟪rbr⟫文本".to_string())
    );

    // 2. 内置控制符 + 嵌套 Wrapper + 重名 Opaque
    let rules = PlaceholderRules::parse_toml(
        r#"
version = 2

[[rule]]
pattern = '<msg>(?<text>.*?)</msg>'

[[rule]]
pattern = '\*(?<text>[^*\n]+)\*'

[[rule]]
pattern = '\A　'
"#,
    )
    .unwrap();
    let unit = make_unit(
        "body",
        UnitRole::Body,
        "　<msg>*\\V[1]*と\\V[1]</msg>",
        json!({"kind": "rpgm_event_lines"}),
    );
    let compiled = compile_protected_spans(
        AdapterKind::RpgMaker,
        &unit,
        "rpgm:data/Map001.json",
        GroupKind::Dialogue,
        Some(&rules),
    )
    .unwrap();
    assert_eq!(compiled.masked_source, "⟪p1⟫⟪w1⟫⟪w2⟫⟪v1⟫⟪/w2⟫と⟪v2⟫⟪/w1⟫");

    let remasked = remask_translated_text("　<msg>*\\V[1]*与\\V[1]\n　续行</msg>", &compiled.spans)
        .expect("remask succeeds");
    assert_eq!(remasked, "⟪p1⟫⟪w1⟫⟪w2⟫⟪v1⟫⟪/w2⟫与⟪v2⟫\n　续行⟪/w1⟫");

    // 3. 缺失控制符或交叉嵌套时返回 None
    assert!(remask_translated_text("　<msg>*\\V[1]*</msg>", &compiled.spans).is_none());
    assert!(remask_translated_text("　<msg>*\\V[1]</msg>*\\V[1]", &compiled.spans).is_none());
}

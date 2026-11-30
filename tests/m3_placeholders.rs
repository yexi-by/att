use att::error::EXIT_VALIDATION_OR_CONFLICT;
use att::ir::{AdapterKind, EngineFlavor, GroupKind, IrUnit, ProtectedSpan, UnitRole, UnitStatus};
use att::kernel::placeholders::{
    PlaceholderRules, compile_protected_spans, compile_protected_spans_with_context,
    validate_and_restore_llm_text, validate_restored_patch_text,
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
        "你好⟪p1⟫ ⟪w1⟫生命值⟪c1⟫⟪v1⟫⟪c2⟫⟪lbr⟫x⟪rbr⟫⟪/w1⟫ ⟪c3⟫V[1]⟪nl⟫结束",
    )
    .expect("restore reordered valid tokens");
    assert_eq!(
        restored,
        "你好\\SE[1] <msg>生命值\\PX[5]\\V[12]\\!⟪x⟫</msg> \\\\V[1]\u{000C}结束"
    );
    validate_restored_patch_text(&compiled_mz.spans, &restored)
        .expect("restored LLM output must also pass patch validator");

    // MV does not treat \PX[5] as a built-in control code.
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

    // format_arity checks (Skills.message1: MV=1 vs MZ=2)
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

    // Jsonl adapter escapes bare ⟪ / ⟫ without running RPG Maker control rules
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

    // unit_ids selector requires matching unit_id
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

    // Crossed wrapper nesting
    let crossed = validate_and_restore_llm_text("", &spans, "⟪w1⟫a⟪w2⟫b⟪/w1⟫c⟪/w2⟫")
        .expect_err("crossed nesting");
    assert_eq!(crossed.error_code, "placeholder_mismatch");

    // Missing opaque token
    let missing =
        validate_and_restore_llm_text("", &spans, "⟪w1⟫⟪w2⟫⟪/w2⟫⟪/w1⟫").expect_err("missing v1");
    assert!(missing.missing_tokens.contains(&"⟪v1⟫".to_string()));

    // Extra / forged token
    let forged = validate_and_restore_llm_text("", &spans, "⟪w1⟫⟪w2⟫⟪v1⟫⟪v9⟫⟪/w2⟫⟪/w1⟫")
        .expect_err("forged v9");
    assert!(forged.extra_tokens.contains(&"⟪v9⟫".to_string()));

    // Unclosed ⟪ or stray ⟫ even when spans is empty
    let unclosed = validate_and_restore_llm_text("", &[], "hello ⟪v1 world").expect_err("unclosed");
    assert!(unclosed.extra_tokens.contains(&"⟪".to_string()));

    let stray = validate_and_restore_llm_text("", &[], "hello ⟫ world").expect_err("stray");
    assert!(stray.extra_tokens.contains(&"⟫".to_string()));
}

#[test]
fn validate_restored_patch_text_handles_wrapper_and_opaque_with_identical_literal() {
    // Symmetric wrapper `*...*` + non-overlapping opaque `*`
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

    // Asymmetric wrapper `<tag>...</tag>` + non-overlapping opaque `<tag>`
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

    // Combined with an extra wrapper to enforce nesting rejection alongside shared opaque literal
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

    // Opaque sharing the close delimiter `</tag>`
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

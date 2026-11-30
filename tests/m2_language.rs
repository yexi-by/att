use att::ir::ProtectedSpan;
use att::language::{
    AdmissionConfig, OPAQUE_BOUNDARY_CHAR, admit_source_text, admit_unit_source,
    extract_natural_text_from_masked, extract_natural_text_from_spans, normalize_bcp47,
    review_translation, review_unit_translation,
};

#[test]
fn bcp47_normalization_preserves_m1_and_tightens_invalid_forms() {
    assert_eq!(normalize_bcp47("ja").unwrap(), "ja");
    assert_eq!(normalize_bcp47("JA").unwrap(), "ja");
    assert_eq!(normalize_bcp47("EN-us").unwrap(), "en-US");
    assert_eq!(normalize_bcp47("zh-hans").unwrap(), "zh-Hans");
    assert_eq!(normalize_bcp47("zh-hant-tw").unwrap(), "zh-Hant-TW");
    assert_eq!(normalize_bcp47("sr-latn").unwrap(), "sr-Latn");
    assert_eq!(
        normalize_bcp47("ja-x-custom-FOO").unwrap(),
        "ja-x-custom-foo"
    );

    for invalid in [
        "",
        "   ",
        "en_US",
        "en--US",
        "-en",
        "en-",
        "und",
        "und-Latn",
        "en-x",
        "en-u",
        "en-a-b",
        "日本語",
        "a",
        "abcdefghi",
    ] {
        let err = normalize_bcp47(invalid).unwrap_err();
        assert_eq!(err.exit_code(), 2, "expected exit 2 for {invalid:?}");
    }
}

#[test]
fn admission_config_defaults_and_japanese_english_other_languages() {
    let cfg = AdmissionConfig::default();
    assert_eq!(cfg.minimum_word_count, 1);
    assert_eq!(cfg.minimum_letter_count, 2);
    assert!(cfg.ignored_terms.is_empty());

    // Japanese: kana, halfwidth katakana, kanji, U+3007, Ext-B
    assert!(admit_source_text("ja", "こんにちは", &cfg));
    assert!(admit_source_text("ja", "ｶﾀｶﾅ", &cfg));
    assert!(admit_source_text("ja", "勇者", &cfg));
    assert!(admit_source_text("ja", "〇", &cfg));
    assert!(admit_source_text("ja", "〆切", &cfg));
    assert!(admit_source_text("ja", "𠮷", &cfg));
    assert!(!admit_source_text("ja", "々々", &cfg));
    assert!(!admit_source_text("ja", "〆", &cfg));
    assert!(!admit_source_text("ja", "々〆", &cfg));
    assert!(!admit_source_text("ja", "ゝゞヽヾ〱〵", &cfg));
    assert!(!admit_source_text("ja", "・・ーーｰ゛゜ﾞﾟ", &cfg));
    assert!(!admit_source_text("ja", "   \n ", &cfg));

    // English: thresholds, ignored_terms, non-connectors
    assert!(admit_source_text("en", "Go", &cfg));
    assert!(!admit_source_text("en", "I", &cfg));
    let en_cfg = AdmissionConfig {
        minimum_word_count: 2,
        minimum_letter_count: 8,
        ignored_terms: vec!["Page Up".into(), "Menu".into()],
    };
    assert!(admit_source_text("en", "Magic Sword", &en_cfg));
    assert!(!admit_source_text("en", "Page Up", &en_cfg));
    assert!(admit_source_text("en", "Open Menus", &en_cfg));
    assert!(!admit_source_text("en", "Magic日本語Sword", &en_cfg));

    // Other languages: Unicode Letter check
    assert!(admit_source_text("ko", "계속", &cfg));
    assert!(admit_source_text("fr", "Continuer", &cfg));
    assert!(admit_source_text("ru", "Продолжить", &cfg));
    assert!(admit_source_text("ar", "متابعة", &cfg));
    assert!(!admit_source_text("fr", "Ⅰ Ⅷ Ⓐ 🎮 999", &cfg));
}

#[test]
fn opaque_boundaries_and_protected_spans_for_m3_and_m4_callers() {
    let en_two_words = AdmissionConfig {
        minimum_word_count: 2,
        minimum_letter_count: 8,
        ..Default::default()
    };

    // OpaqueBoundary via U+FFFC or ATT 2.0 masked tokens never merges adjacent English words
    assert!(!admit_source_text(
        "en",
        &format!("Magic{OPAQUE_BOUNDARY_CHAR}Sword"),
        &en_two_words
    ));
    assert!(!admit_source_text("en", "Magic⟪v1⟫Sword", &en_two_words));
    assert!(!admit_source_text(
        "ja",
        "⟪v1⟫⟪nl⟫⟪lbr⟫⟪rbr⟫",
        &AdmissionConfig::default()
    ));
    assert!(!admit_source_text(
        "ja",
        "⟪w1⟫   ⟪/w1⟫",
        &AdmissionConfig::default()
    ));
    assert!(admit_source_text(
        "ja",
        "⟪w1⟫こんにちは⟪/w1⟫",
        &AdmissionConfig::default()
    ));

    let masked_natural = extract_natural_text_from_masked("⟪w1⟫Hello World⟪/w1⟫⟪nl⟫");
    assert!(admit_source_text("en", &masked_natural, &en_two_words));

    // ProtectedSpan::Opaque + nested Wrapper on RPG Maker / JSONL units
    let rpgm_src = r"HPは\V[12]です";
    let rpgm_spans = vec![ProtectedSpan::Opaque {
        token: "⟪v1⟫".into(),
        original: r"\V[12]".into(),
        start_byte: 5,
        end_byte: 11,
    }];
    assert_eq!(
        extract_natural_text_from_spans(rpgm_src, &rpgm_spans),
        "HPは\u{FFFC}です"
    );
    assert!(admit_unit_source(
        "ja",
        rpgm_src,
        &rpgm_spans,
        &AdmissionConfig::default()
    ));

    let only_var_spans = vec![ProtectedSpan::Opaque {
        token: "⟪v1⟫".into(),
        original: r"\V[12]".into(),
        start_byte: 0,
        end_byte: 6,
    }];
    assert!(!admit_unit_source(
        "en",
        r"\V[12]",
        &only_var_spans,
        &AdmissionConfig::default()
    ));

    let wrapped_src = "<msg>*hi*</msg>";
    let wrapped_spans = vec![
        ProtectedSpan::Wrapper {
            open_token: "⟪w1⟫".into(),
            close_token: "⟪/w1⟫".into(),
            open_original: "<msg>".into(),
            close_original: "</msg>".into(),
            start_byte: 0,
            end_byte: 15,
        },
        ProtectedSpan::Wrapper {
            open_token: "⟪w2⟫".into(),
            close_token: "⟪/w2⟫".into(),
            open_original: "*".into(),
            close_original: "*".into(),
            start_byte: 5,
            end_byte: 9,
        },
    ];
    assert!(admit_unit_source(
        "en",
        wrapped_src,
        &wrapped_spans,
        &AdmissionConfig::default()
    ));

    let empty_wrapped = "<msg>   </msg>";
    let empty_wrapped_spans = vec![ProtectedSpan::Wrapper {
        open_token: "⟪w1⟫".into(),
        close_token: "⟪/w1⟫".into(),
        open_original: "<msg>".into(),
        close_original: "</msg>".into(),
        start_byte: 0,
        end_byte: 14,
    }];
    assert!(!admit_unit_source(
        "ja",
        empty_wrapped,
        &empty_wrapped_spans,
        &AdmissionConfig::default()
    ));

    // review_unit_translation strips span literals from both source and target so `\V[12]`
    // never triggers false `unexpected_script` due to `V`.
    assert_eq!(
        review_unit_translation(
            "ja",
            "zh-Hans",
            rpgm_src,
            r"HP为\V[12]",
            &rpgm_spans,
            &["HP".into()],
        ),
        Vec::<String>::new()
    );
    //Wait: notice "HP" was already in source (`"HPは..."`), so Latin was in `source_scripts`,
    // whereas with pure Japanese source + `\V[12]`, `V` in `\V[12]` MUST NOT trigger `unexpected_script`!
    let pure_ja = r"勇者は\V[12]を倒した";
    let pure_ja_spans = vec![ProtectedSpan::Opaque {
        token: "⟪v1⟫".into(),
        original: r"\V[12]".into(),
        start_byte: 9,
        end_byte: 15,
    }];
    assert_eq!(
        review_unit_translation(
            "ja",
            "zh-Hans",
            pure_ja,
            r"勇者打倒了\V[12]",
            &pure_ja_spans,
            &[],
        ),
        Vec::<String>::new()
    );
}

#[test]
fn review_translation_matrix_across_scripts_and_flags() {
    for (target, candidate, expect_missing) in [
        ("zh-Hans", "Continue", true),
        ("zh-Hant-TW", "Continue", true),
        ("zh-Hans", "Продолжить", true),
        ("zh-Hans", "こんにちは", true),
        ("zh-Hans", "继续 Continue", false),
        ("zh-Hans", "𠀀", false),
        ("zh-Hans", "123 … 🎮", false),
        ("zh-Hans", "Ⅰ Ⅷ", false),
        ("zh-Hans", "Ⓐ Ⓜ", false),
        ("en-US", "继续", true),
        ("en-US", "继续 Ⅰ", true),
        ("en-US", "继续 Ⓐ", true),
        ("fr", "Continuer", false),
        ("es", "Continuar", false),
        ("vi", "Tiếp tục", false),
        ("ja", "名前", false),
        ("ja", "カナ", false),
        ("ko", "계속", false),
        ("ru", "Продолжить", false),
        ("ar", "متابعة", false),
        ("sr-Latn", "Continue", false),
        ("sr-Cyrl", "Continue", true),
        ("zh-Latn", "Continue", false),
        ("de", "Continue", false),
        ("en-Brai", "Continue", false),
    ] {
        let flags = review_translation("en", target, "Continue", candidate, &[]);
        assert_eq!(
            flags.contains(&"target_script_missing".to_string()),
            expect_missing,
            "target={target}, candidate={candidate:?}, flags={flags:?}"
        );
    }

    // `ja` uses Exact matching for allowed_terms ("Page Up" does NOT exempt lowercase "page up")
    let ja_case = review_translation("ja", "zh-Hans", "テスト", "page up", &["Page Up".into()]);
    assert!(ja_case.contains(&"target_script_missing".to_string()));

    let ja_exact = review_translation("ja", "zh-Hans", "テスト", "Page Up", &["Page Up".into()]);
    assert!(!ja_exact.contains(&"target_script_missing".to_string()));
}

#[test]
fn ascii_insensitive_term_exclusion_handles_overlapping_boundary_rejections() {
    let cfg = AdmissionConfig {
        minimum_word_count: 1,
        minimum_letter_count: 2,
        ignored_terms: vec!["foo foo".into(), "xfoo".into()],
    };
    assert!(!admit_source_text("en", "xfoo foo foo", &cfg));

    assert_eq!(
        review_translation(
            "en",
            "zh-Hans",
            "xfoo foo foo",
            "中文 xfoo foo foo",
            &["foo foo".into()],
        ),
        Vec::<String>::new()
    );

    let cfg_ba = AdmissionConfig {
        minimum_word_count: 1,
        minimum_letter_count: 1,
        ignored_terms: vec!["a a".into()],
    };
    assert!(admit_source_text("en", "ba a a", &cfg_ba));

    let cfg_ba_all = AdmissionConfig {
        minimum_word_count: 1,
        minimum_letter_count: 1,
        ignored_terms: vec!["a a".into(), "ba".into()],
    };
    assert!(!admit_source_text("en", "ba a a", &cfg_ba_all));

    let cfg_utf8 = AdmissionConfig {
        minimum_word_count: 1,
        minimum_letter_count: 2,
        ignored_terms: vec!["éfoo bar".into(), "foo barx".into()],
    };
    assert!(!admit_source_text("en", "éfoo barx éfoo bar", &cfg_utf8));

    let cfg_utf8_partial = AdmissionConfig {
        minimum_word_count: 3,
        minimum_letter_count: 8,
        ignored_terms: vec!["éfoo bar".into()],
    };
    assert!(!admit_source_text(
        "en",
        "éfoo barx éfoo bar",
        &cfg_utf8_partial
    ));
}

#[test]
fn legacy_v1_boundary_semantics_preserved() {
    assert_eq!(
        review_translation("en", "zh-Hans", "Bob's sword", "Bob's 剑", &["Bob".into()]),
        Vec::<String>::new()
    );
    assert_eq!(
        review_translation("en", "zh-Hans", "Don't go", "Don't 走", &[]),
        vec!["source_residual".to_string()]
    );
    assert_eq!(
        review_translation("en", "zh-Hans", "Bob's sword", "Bob's 剑", &[]),
        vec!["source_residual".to_string()]
    );

    // Katakana-only source with Hiragana iteration marks in target emits unexpected_script
    assert_eq!(
        review_translation("ja", "zh-Hans", "テスト", "测试ゝゞ", &[]),
        vec!["unexpected_script".to_string()]
    );
}

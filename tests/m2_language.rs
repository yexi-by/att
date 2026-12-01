use att::ir::ProtectedSpan;
use att::language::{
    AdmissionConfig, OPAQUE_BOUNDARY_CHAR, admit_source_text, admit_unit_source,
    check_adjacent_overlap, check_terminology_mismatch, extract_natural_text_from_masked,
    extract_natural_text_from_spans, normalize_bcp47, review_translation, review_unit_translation,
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

    // 日语：假名、半角片假名、汉字、U+3007、CJK 扩展 B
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

    // 英语：词数与字母数阈值、ignored_terms、非连接符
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

    // 其他语言：Unicode Letter 判定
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

    // 通过 U+FFFC 或 ATT 2.0 掩码 token 引入的 OpaqueBoundary 不应合并相邻英文单词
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

    // RPG Maker / JSONL 单元中的 ProtectedSpan::Opaque 与嵌套 Wrapper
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

    // review_unit_translation 会同时从原文与译文中剥离受保护 span 字面量，避免 `\V[12]`
    // 中的 `V` 误触发 `unexpected_script`。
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
    // 注意上例原文（`"HPは..."`）本就含 "HP"，因此 `source_scripts` 已包含拉丁字母；
    // 下面验证纯日语原文搭配 `\V[12]` 时，`\V[12]` 中的 `V` 同样不会触发 `unexpected_script`。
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

    // `ja` 对 allowed_terms 采用精确匹配（"Page Up" 不会豁免小写的 "page up"）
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

    // 仅含片假名的原文若译文出现平假名叠字符号，应触发 unexpected_script
    assert_eq!(
        review_translation("ja", "zh-Hans", "テスト", "测试ゝゞ", &[]),
        vec!["unexpected_script".to_string()]
    );
}

#[test]
fn check_terminology_mismatch_uses_longest_non_overlapping_and_slash_alternatives() {
    let terms = vec![
        ("魔法".to_string(), "魔法".to_string()),
        ("黒魔法".to_string(), "黑魔术".to_string()),
        ("MP".to_string(), "魔力 / MP".to_string()),
        ("聖剣".to_string(), "圣剑／神圣之剑".to_string()),
        ("N".to_string(), "北".to_string()),
    ];

    // 最长不重叠匹配：命中「黒魔法」时不得因较短子串「魔法」产生误报
    assert!(!check_terminology_mismatch(
        "黒魔法を使う",
        "施放黑魔术",
        &[],
        &terms,
    ));
    assert!(check_terminology_mismatch(
        "黒魔法を使う",
        "施放暗术",
        &[],
        &terms,
    ));

    // 多译法 `/` 与 `／` 任一命中即通过
    assert!(!check_terminology_mismatch(
        "MPが足りない",
        "魔力不足",
        &[],
        &terms,
    ));
    assert!(!check_terminology_mismatch(
        "MPが足りない",
        "MP不足",
        &[],
        &terms,
    ));
    assert!(check_terminology_mismatch(
        "MPが足りない",
        "能量不足",
        &[],
        &terms,
    ));
    assert!(!check_terminology_mismatch(
        "聖剣を装備した",
        "装备了神圣之剑",
        &[],
        &terms,
    ));

    // ASCII 词界保护：`CAMP` 内部不误命中 `MP`
    assert!(!check_terminology_mismatch("CAMP", "营地", &[], &terms));

    // 受保护控制符会被剥离，`\N[1]` 中的 `N` 不误命中术语 `N -> 北`
    let spans = vec![ProtectedSpan::Opaque {
        token: "⟪n1⟫".into(),
        original: "\\N[1]".into(),
        start_byte: 0,
        end_byte: 5,
    }];
    assert!(!check_terminology_mismatch(
        "\\N[1]は聖剣を手に入れた",
        "\\N[1]获得了圣剑",
        &spans,
        &terms,
    ));
    assert!(check_terminology_mismatch(
        "\\N[1]は聖剣を手に入れた",
        "\\N[1]获得了铁剑",
        &spans,
        &terms,
    ));
}

#[test]
fn check_adjacent_overlap_detects_bleed_and_duplication_without_short_false_positives() {
    // 原文明显不同但译文完全照抄 -> 命中
    assert!(check_adjacent_overlap(
        "森の奥に古い神殿があるらしい。",
        "听说森林深处有一座古老的神殿。",
        "まずは村長に話を聞いてみよう。",
        "听说森林深处有一座古老的神殿！",
    ));

    // 原文明显不同但上一句吞并了下一句译文（串句）-> 命中
    assert!(check_adjacent_overlap(
        "ここは危険だから早く逃げよう。",
        "这里很危险我们快逃吧，别忘了带上钥匙。",
        "鍵を持っていくのを忘れるなよ。",
        "这里很危险我们快逃吧。",
    ));

    // 短句应答排除误报
    assert!(!check_adjacent_overlap(
        "わかりました。",
        "我知道了。",
        "承知しました。",
        "我知道了。",
    ));
    assert!(!check_adjacent_overlap("はい", "好的", "ええ", "好的"));

    // 原文高度相似的模板句不误报
    assert!(!check_adjacent_overlap(
        "赤のポーションを手に入れた！",
        "获得了红色药水！",
        "青のポーションを手に入れた！",
        "获得了蓝色药水！",
    ));

    // 正常相邻句不误报
    assert!(!check_adjacent_overlap(
        "ここは静かな村だな。",
        "这里真是个安静的村庄啊。",
        "ここで少し休んでいこう。",
        "我们就在这里稍微休息一下吧。",
    ));

    // 英文长句重复命中、短句不误报
    assert!(check_adjacent_overlap(
        "森の奥に古い神殿があるらしい。",
        "There is an ancient temple deep inside the forest.",
        "まずは村長に話を聞いてみよう。",
        "There is an ancient temple deep inside the forest.",
    ));
    assert!(!check_adjacent_overlap(
        "ありがとう",
        "Thank you",
        "感謝する",
        "Thank you",
    ));
}

#[test]
fn review_handles_blank_target_script_missing_and_non_ja_en_source_residuals() {
    // 空/纯空白译文必须报告 target_script_missing
    assert!(
        review_translation("ja", "zh-Hans", "説明", "", &[])
            .contains(&"target_script_missing".to_string())
    );
    assert!(
        review_translation("ja", "zh-Hans", "説明", "   \t\n　", &[])
            .contains(&"target_script_missing".to_string())
    );
    let spans = vec![ProtectedSpan::Opaque {
        token: "⟪v1⟫".into(),
        original: "\\V[1]".into(),
        start_byte: 4,
        end_byte: 9,
    }];
    assert!(
        review_unit_translation("ja", "zh-Hans", "HPは\\V[1]", "\\V[1]", &spans, &[])
            .contains(&"target_script_missing".to_string())
    );

    // 韩语 / 俄语 / 阿拉伯语 / 泰语 / 中文->英文 / 法语->中文 的源语脚本残留检测
    assert_eq!(
        review_translation("ko", "zh-Hans", "계속하시겠습니까?", "要계속吗？", &[]),
        vec!["source_residual".to_string()]
    );
    assert_eq!(
        review_translation("ko", "zh-Hans", "계속", "继续", &[]),
        Vec::<String>::new()
    );
    assert_eq!(
        review_translation("ko", "zh-Hans", "계속", "계속继续", &["계속".into()]),
        Vec::<String>::new()
    );
    assert_eq!(
        review_translation("ru", "zh-Hans", "Продолжить", "继续 Продолжить", &[]),
        vec!["source_residual".to_string()]
    );
    assert_eq!(
        review_translation("ar", "zh-Hans", "متابعة", "继续 متابعة", &[]),
        vec!["source_residual".to_string()]
    );
    assert_eq!(
        review_translation("th", "zh-Hans", "ดำเนินการ", "继续 ดำเนินการ", &[]),
        vec!["source_residual".to_string()]
    );
    assert_eq!(
        review_translation("zh-Hans", "en-US", "开始游戏", "Start 游戏", &[]),
        vec!["source_residual".to_string()]
    );
    // 同文字体系（繁中 -> 简中）不误报 source_residual
    assert_eq!(
        review_translation("zh-Hant", "zh-Hans", "開始遊戲", "开始游戏", &[]),
        Vec::<String>::new()
    );
    assert_eq!(
        review_translation(
            "fr",
            "zh-Hans",
            "Appuyez sur le bouton",
            "请按 sur le bouton",
            &[],
        ),
        vec!["source_residual".to_string()]
    );
}

use icu_properties::{
    CodePointMapData,
    props::{GeneralCategory, GeneralCategoryGroup, Script},
};

use super::admission::{extract_english_runs, is_japanese_kana_letter, reaches_word_threshold};
use super::bcp47::{ParsedLangTag, parse_lang_tag_lossy};
use super::terms::{
    NaturalSegment, TermComparison, find_excluded_ranges, is_in_ranges, split_natural_segments,
};

const MIN_EN_COPIED_WORDS: usize = 2;
const MIN_EN_COPIED_LETTERS: usize = 4;

/// Non-blocking post-translation language quality review.
/// Returns zero or more flags:
/// `source_residual`, `target_script_missing`, `unexpected_script`, `replacement_character`.
pub fn review_translation(
    source_lang: &str,
    target_lang: &str,
    source_natural: &str,
    target_natural: &str,
    allowed_terms: &[String],
) -> Vec<String> {
    let source_tag = parse_lang_tag_lossy(source_lang);
    let target_tag = parse_lang_tag_lossy(target_lang);
    let term_cmp = if source_tag.primary == "ja" {
        TermComparison::Exact
    } else {
        TermComparison::AsciiInsensitive
    };

    let mut flags = Vec::new();

    if has_source_residual(
        &source_tag,
        source_natural,
        target_natural,
        allowed_terms,
        term_cmp,
    ) {
        flags.push("source_residual".to_string());
    }

    let expected = expected_target_scripts(&target_tag);
    if let Some(expected_scripts) = expected
        && is_target_script_missing(target_natural, expected_scripts, allowed_terms, term_cmp)
    {
        flags.push("target_script_missing".to_string());
    }

    let (unexpected, replacement) = check_unexpected_and_replacement(
        expected,
        source_natural,
        target_natural,
        allowed_terms,
        term_cmp,
    );
    if unexpected {
        flags.push("unexpected_script".to_string());
    }
    if replacement {
        flags.push("replacement_character".to_string());
    }

    flags
}

fn has_source_residual(
    source_tag: &ParsedLangTag,
    source_natural: &str,
    target_natural: &str,
    allowed_terms: &[String],
    term_cmp: TermComparison,
) -> bool {
    match source_tag.primary.as_str() {
        "ja" => has_japanese_kana_residual(target_natural, allowed_terms, term_cmp),
        "en" => has_english_copied_residual(source_natural, target_natural, allowed_terms),
        _ => false,
    }
}

fn has_japanese_kana_residual(
    target_natural: &str,
    allowed_terms: &[String],
    term_cmp: TermComparison,
) -> bool {
    let scripts = CodePointMapData::<Script>::new();
    let categories = CodePointMapData::<GeneralCategory>::new();
    for seg in split_natural_segments(target_natural) {
        let NaturalSegment::Natural(text) = seg else {
            continue;
        };
        let excluded = find_excluded_ranges(text, allowed_terms, term_cmp);
        let mut range_idx = 0usize;
        for (offset, ch) in text.char_indices() {
            if is_in_ranges(offset, &excluded, &mut range_idx) {
                continue;
            }
            if is_japanese_kana_letter(ch, &scripts, &categories) {
                return true;
            }
        }
    }
    false
}

fn has_english_copied_residual(
    source_natural: &str,
    target_natural: &str,
    allowed_terms: &[String],
) -> bool {
    let source_runs: Vec<Vec<String>> = extract_english_runs(source_natural, allowed_terms)
        .into_iter()
        .map(|run| run.into_iter().map(|w| w.normalized).collect())
        .collect();
    if source_runs.is_empty() {
        return false;
    }

    let target_runs = extract_english_runs(target_natural, allowed_terms);
    for target_run in target_runs {
        if target_run.len() < MIN_EN_COPIED_WORDS {
            continue;
        }
        for start in 0..target_run.len() {
            for end in (start + MIN_EN_COPIED_WORDS)..=target_run.len() {
                let candidate = &target_run[start..end];
                if !reaches_word_threshold(candidate, MIN_EN_COPIED_WORDS, MIN_EN_COPIED_LETTERS) {
                    continue;
                }
                let matched = source_runs.iter().any(|src_run| {
                    src_run.windows(candidate.len()).any(|window| {
                        window
                            .iter()
                            .zip(candidate.iter())
                            .all(|(s, t)| s == &t.normalized)
                    })
                });
                if matched {
                    return true;
                }
            }
        }
    }
    false
}

fn expected_target_scripts(target: &ParsedLangTag) -> Option<&'static [Script]> {
    if let Some(script) = target.script.as_deref() {
        return match script {
            "Latn" => Some(&[Script::Latin]),
            "Hans" | "Hant" | "Hani" => Some(&[Script::Han]),
            "Jpan" => Some(&[Script::Han, Script::Hiragana, Script::Katakana]),
            "Kore" => Some(&[Script::Hangul, Script::Han]),
            "Hang" => Some(&[Script::Hangul]),
            "Arab" => Some(&[Script::Arabic]),
            "Cyrl" => Some(&[Script::Cyrillic]),
            _ => None,
        };
    }

    match target.primary.as_str() {
        "zh" => Some(&[Script::Han]),
        "ja" => Some(&[Script::Han, Script::Hiragana, Script::Katakana]),
        "ko" => Some(&[Script::Hangul, Script::Han]),
        "en" | "fr" | "es" | "vi" => Some(&[Script::Latin]),
        "ar" => Some(&[Script::Arabic]),
        "ru" => Some(&[Script::Cyrillic]),
        _ => None,
    }
}

fn is_target_script_missing(
    target_natural: &str,
    expected: &[Script],
    allowed_terms: &[String],
    term_cmp: TermComparison,
) -> bool {
    let scripts = CodePointMapData::<Script>::new();
    let categories = CodePointMapData::<GeneralCategory>::new();
    let mut has_other_letters = false;

    for seg in split_natural_segments(target_natural) {
        let NaturalSegment::Natural(text) = seg else {
            continue;
        };
        let excluded = find_excluded_ranges(text, allowed_terms, term_cmp);
        let mut range_idx = 0usize;
        for (offset, ch) in text.char_indices() {
            if is_in_ranges(offset, &excluded, &mut range_idx) {
                continue;
            }
            if !GeneralCategoryGroup::Letter.contains(categories.get(ch)) {
                continue;
            }
            let script = scripts.get(ch);
            if expected.contains(&script) {
                return false;
            }
            if script != Script::Common && script != Script::Inherited {
                has_other_letters = true;
            }
        }
    }

    has_other_letters
}

fn check_unexpected_and_replacement(
    expected: Option<&[Script]>,
    source_natural: &str,
    target_natural: &str,
    allowed_terms: &[String],
    term_cmp: TermComparison,
) -> (bool, bool) {
    let scripts = CodePointMapData::<Script>::new();
    let categories = CodePointMapData::<GeneralCategory>::new();

    let mut source_scripts: Vec<Script> = Vec::new();
    let mut source_has_replacement = false;
    for seg in split_natural_segments(source_natural) {
        let NaturalSegment::Natural(text) = seg else {
            continue;
        };
        for ch in text.chars() {
            if ch == '\u{FFFD}' {
                source_has_replacement = true;
            }
            if GeneralCategoryGroup::Letter.contains(categories.get(ch)) {
                let script = scripts.get(ch);
                if !source_scripts.contains(&script) {
                    source_scripts.push(script);
                }
            }
        }
    }

    let mut unexpected = false;
    let mut replacement = false;

    for seg in split_natural_segments(target_natural) {
        let NaturalSegment::Natural(text) = seg else {
            continue;
        };
        let excluded = find_excluded_ranges(text, allowed_terms, term_cmp);
        let mut range_idx = 0usize;
        for (offset, ch) in text.char_indices() {
            if is_in_ranges(offset, &excluded, &mut range_idx) {
                continue;
            }
            if ch == '\u{FFFD}' && !source_has_replacement {
                replacement = true;
            }
            if let Some(exp) = expected
                && GeneralCategoryGroup::Letter.contains(categories.get(ch))
            {
                let script = scripts.get(ch);
                if !exp.contains(&script)
                    && !source_scripts.contains(&script)
                    && script != Script::Common
                    && script != Script::Inherited
                {
                    unexpected = true;
                }
            }
        }
    }

    (unexpected, replacement)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ja_source_residual_checks_kana_only_and_exact_allowed_terms() {
        assert_eq!(
            review_translation("ja", "zh-Hans", "勇者", "勇者", &[]),
            Vec::<String>::new()
        );
        assert_eq!(
            review_translation("ja", "zh-Hans", "てすと", "测试です", &[]),
            vec!["source_residual"]
        );
        assert_eq!(
            review_translation("ja", "zh-Hans", "テスト", "测试です", &[]),
            vec!["source_residual", "unexpected_script"]
        );
        assert_eq!(
            review_translation("ja", "zh-Hans", "ゲーム", "・・ーーｰ中文", &[]),
            Vec::<String>::new()
        );
        assert_eq!(
            review_translation(
                "ja",
                "zh-Hans",
                "カタカナ名",
                "カタカナ名",
                &["カタカナ名".into()]
            ),
            Vec::<String>::new()
        );
    }

    #[test]
    fn en_source_residual_requires_copied_contiguous_run_and_respects_allowed_terms() {
        assert_eq!(
            review_translation(
                "en",
                "zh-Hans",
                "Press the red switch before opening",
                "请按下 red switch before opening",
                &[]
            ),
            vec!["source_residual"]
        );
        assert_eq!(
            review_translation(
                "en",
                "zh-Hans",
                "Press the red switch",
                "Alice 获得了 Good Ending",
                &[]
            ),
            Vec::<String>::new()
        );
        assert_eq!(
            review_translation(
                "en",
                "zh-Hans",
                "Press New Game button",
                "请按 new game 按钮",
                &["New Game".into()]
            ),
            Vec::<String>::new()
        );
        assert_eq!(
            review_translation(
                "en",
                "zh-Hans",
                "Press the red switch",
                "Press 已翻译 the 开关",
                &[]
            ),
            Vec::<String>::new()
        );
    }

    #[test]
    fn script_and_replacement_review_flags() {
        assert_eq!(
            review_translation("ja", "zh-Hans", "説明", "Continue", &[]),
            vec!["target_script_missing", "unexpected_script"]
        );
        assert_eq!(
            review_translation("ja", "zh-Hans", "説明", "中文한글", &[]),
            vec!["unexpected_script"]
        );
        assert_eq!(
            review_translation("ja", "zh-Hans", "Alt説明", "Alt说明", &[]),
            Vec::<String>::new()
        );
        assert_eq!(
            review_translation("ja", "zh-Hans", "説明", "说明\u{FFFD}", &[]),
            vec!["replacement_character"]
        );
        assert_eq!(
            review_translation("ja", "zh-Hans", "説明\u{FFFD}", "说明\u{FFFD}", &[]),
            Vec::<String>::new()
        );
        assert_eq!(
            review_translation("ja", "zh-Hans", "テスト", "テストContinue\u{FFFD}", &[]),
            vec![
                "source_residual",
                "target_script_missing",
                "unexpected_script",
                "replacement_character"
            ]
        );
        // Unknown target script or language should not emit false target_script_missing
        assert_eq!(
            review_translation("ja", "de", "テスト", "Weiter", &[]),
            Vec::<String>::new()
        );
        assert_eq!(
            review_translation("ja", "en-Brai", "テスト", "Continue", &[]),
            Vec::<String>::new()
        );
    }
}

use std::collections::BTreeMap;

use icu_properties::{
    CodePointMapData,
    props::{GeneralCategory, GeneralCategoryGroup, Script},
};

use crate::ir::ProtectedSpan;

use super::admission::{extract_english_runs, is_japanese_kana_letter, reaches_word_threshold};
use super::bcp47::{ParsedLangTag, parse_lang_tag_lossy};
use super::terms::{
    NaturalSegment, TermComparison, extract_natural_text_from_spans,
    extract_target_natural_from_spans, find_excluded_ranges,
    find_longest_non_overlapping_term_hits, is_in_ranges, split_natural_segments,
    target_natural_contains_any_alternative,
};

const MIN_EN_COPIED_WORDS: usize = 2;
const MIN_EN_COPIED_LETTERS: usize = 4;

/// 译后非阻塞语言质量审校。
/// 返回零个或多个审校标记：
/// `source_residual`、`target_script_missing`、`unexpected_script`、`replacement_character`。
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
    let expected = expected_target_scripts(&target_tag);

    let mut flags = Vec::new();

    if has_source_residual(
        &source_tag,
        &target_tag,
        expected,
        source_natural,
        target_natural,
        allowed_terms,
        term_cmp,
    ) {
        flags.push("source_residual".to_string());
    }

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

/// 按最长不重叠匹配检测原文命中 `term.source` 时译文是否缺失对应 `term.target`。
/// 支持多译法以 `/`（或全角 `／`）分隔，任一候选命中即视为通过。
/// 检测到术语不一致返回 `true`，否则返回 `false`。
pub fn check_terminology_mismatch(
    source_text: &str,
    translated_text: &str,
    spans: &[ProtectedSpan],
    terms: &[(String, String)],
) -> bool {
    if terms.is_empty() || source_text.is_empty() {
        return false;
    }

    // 归并相同术语原文的多条译法，支持 `/` 或 `／` 拆分为多译法候选
    struct TermGroup {
        source: String,
        alternatives: Vec<String>,
    }

    let mut key_to_idx: BTreeMap<String, usize> = BTreeMap::new();
    let mut grouped: Vec<TermGroup> = Vec::new();

    for (raw_src, raw_tgt) in terms {
        let src = raw_src.trim();
        let tgt = raw_tgt.trim();
        if src.is_empty() || tgt.is_empty() {
            continue;
        }
        let alts: Vec<String> = tgt
            .split(['/', '／'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .collect();
        if alts.is_empty() {
            continue;
        }
        let key = if src.is_ascii() {
            src.to_ascii_lowercase()
        } else {
            src.to_string()
        };
        if let Some(&idx) = key_to_idx.get(&key) {
            for alt in alts {
                if !grouped[idx].alternatives.contains(&alt) {
                    grouped[idx].alternatives.push(alt);
                }
            }
        } else {
            let idx = grouped.len();
            key_to_idx.insert(key, idx);
            grouped.push(TermGroup {
                source: src.to_string(),
                alternatives: alts,
            });
        }
    }

    if grouped.is_empty() {
        return false;
    }

    let source_natural = extract_natural_text_from_spans(source_text, spans);
    let target_natural = extract_target_natural_from_spans(translated_text, spans);
    let source_keys: Vec<&str> = grouped.iter().map(|g| g.source.as_str()).collect();

    let mut matched_term_indices: Vec<usize> = Vec::new();
    for seg in split_natural_segments(&source_natural) {
        let NaturalSegment::Natural(text) = seg else {
            continue;
        };
        for term_idx in find_longest_non_overlapping_term_hits(text, &source_keys) {
            if !matched_term_indices.contains(&term_idx) {
                matched_term_indices.push(term_idx);
            }
        }
    }

    for term_idx in matched_term_indices {
        if !target_natural_contains_any_alternative(
            &target_natural,
            &grouped[term_idx].alternatives,
        ) {
            return true;
        }
    }

    false
}

/// 检测原文明显不同的相邻两条译文之间是否存在串句或照抄（排除短句误报）。
/// 命中串句/照抄风险返回 `true`，否则返回 `false`。
pub fn check_adjacent_overlap(
    prev_source: &str,
    prev_target: &str,
    curr_source: &str,
    curr_target: &str,
) -> bool {
    let scripts = CodePointMapData::<Script>::new();
    let prev_src = normalize_chars_for_overlap(prev_source);
    let curr_src = normalize_chars_for_overlap(curr_source);
    let prev_tgt = normalize_chars_for_overlap(prev_target);
    let curr_tgt = normalize_chars_for_overlap(curr_target);

    let prev_tgt_has_cjk = has_cjk_chars(&prev_tgt, &scripts);
    let curr_tgt_has_cjk = has_cjk_chars(&curr_tgt, &scripts);
    let min_tgt_threshold = if prev_tgt_has_cjk || curr_tgt_has_cjk {
        6usize
    } else {
        12usize
    };
    if prev_tgt.len() < min_tgt_threshold || curr_tgt.len() < min_tgt_threshold {
        return false;
    }

    let src_has_cjk = has_cjk_chars(&prev_src, &scripts) || has_cjk_chars(&curr_src, &scripts);
    let min_src_threshold = if src_has_cjk { 4usize } else { 8usize };
    if prev_src.len() < min_src_threshold || curr_src.len() < min_src_threshold {
        return false;
    }

    // 原文相同或高度相似时不视为“原文明显不同”
    if prev_src == curr_src {
        return false;
    }
    let (src_dice, src_containment) = bigram_similarity(&prev_src, &curr_src);
    if src_dice >= 0.45 || src_containment >= 0.65 {
        return false;
    }

    // 原文明显不同时检测译文完全重复、高相似度或子句吞并串句
    if prev_tgt == curr_tgt {
        return true;
    }
    let (tgt_dice, tgt_containment) = bigram_similarity(&prev_tgt, &curr_tgt);
    if tgt_dice >= 0.75 {
        return true;
    }
    let containment_min_len = if prev_tgt_has_cjk || curr_tgt_has_cjk {
        8usize
    } else {
        16usize
    };
    tgt_containment >= 0.85 && prev_tgt.len().min(curr_tgt.len()) >= containment_min_len
}

fn normalize_chars_for_overlap(text: &str) -> Vec<char> {
    let mut out = Vec::new();
    for seg in split_natural_segments(text) {
        let NaturalSegment::Natural(s) = seg else {
            continue;
        };
        for ch in s.chars() {
            if ch.is_alphanumeric() {
                for lc in ch.to_lowercase() {
                    out.push(lc);
                }
            }
        }
    }
    out
}

fn has_cjk_chars(
    chars: &[char],
    scripts: &icu_properties::CodePointMapDataBorrowed<'static, Script>,
) -> bool {
    chars.iter().any(|&ch| {
        matches!(
            scripts.get(ch),
            Script::Han | Script::Hiragana | Script::Katakana | Script::Hangul
        )
    })
}

fn bigram_similarity(a: &[char], b: &[char]) -> (f64, f64) {
    if a.len() < 2 || b.len() < 2 {
        return (0.0, 0.0);
    }
    let total_a = a.len() - 1;
    let total_b = b.len() - 1;
    let mut counts_a: BTreeMap<(char, char), usize> = BTreeMap::new();
    for pair in a.windows(2) {
        *counts_a.entry((pair[0], pair[1])).or_insert(0) += 1;
    }
    let mut intersection = 0usize;
    for pair in b.windows(2) {
        if let Some(cnt) = counts_a.get_mut(&(pair[0], pair[1]))
            && *cnt > 0
        {
            *cnt -= 1;
            intersection += 1;
        }
    }
    let dice = (2.0 * intersection as f64) / ((total_a + total_b) as f64);
    let containment = (intersection as f64) / (total_a.min(total_b) as f64);
    (dice, containment)
}

fn has_source_residual(
    source_tag: &ParsedLangTag,
    target_tag: &ParsedLangTag,
    expected_target: Option<&[Script]>,
    source_natural: &str,
    target_natural: &str,
    allowed_terms: &[String],
    term_cmp: TermComparison,
) -> bool {
    match source_tag.primary.as_str() {
        "ja" => has_japanese_kana_residual(target_natural, allowed_terms, term_cmp),
        "en" => has_english_copied_residual(source_natural, target_natural, allowed_terms),
        _ => {
            if let Some(src_script) = distinctive_source_script(source_tag) {
                if target_tag.primary != source_tag.primary
                    && !expected_target.is_some_and(|exp| exp.contains(&src_script))
                {
                    return has_script_letter_residual(
                        target_natural,
                        src_script,
                        allowed_terms,
                        term_cmp,
                    );
                }
                return false;
            }
            if matches!(
                source_tag.primary.as_str(),
                "fr" | "es" | "de" | "pt" | "it" | "vi"
            ) && !expected_target.is_some_and(|exp| exp.contains(&Script::Latin))
            {
                return has_english_copied_residual(source_natural, target_natural, allowed_terms);
            }
            false
        }
    }
}

fn distinctive_source_script(source_tag: &ParsedLangTag) -> Option<Script> {
    if let Some(script) = source_tag.script.as_deref() {
        return match script {
            "Hang" | "Kore" => Some(Script::Hangul),
            "Cyrl" => Some(Script::Cyrillic),
            "Arab" => Some(Script::Arabic),
            "Thai" => Some(Script::Thai),
            "Grek" => Some(Script::Greek),
            "Hebr" => Some(Script::Hebrew),
            "Deva" => Some(Script::Devanagari),
            "Hans" | "Hant" | "Hani" => Some(Script::Han),
            _ => None,
        };
    }

    match source_tag.primary.as_str() {
        "ko" => Some(Script::Hangul),
        "ru" | "uk" | "bg" | "be" | "mk" | "sr" => Some(Script::Cyrillic),
        "ar" | "fa" | "ur" => Some(Script::Arabic),
        "th" => Some(Script::Thai),
        "el" => Some(Script::Greek),
        "he" | "iw" => Some(Script::Hebrew),
        "hi" => Some(Script::Devanagari),
        "zh" => Some(Script::Han),
        _ => None,
    }
}

fn has_script_letter_residual(
    target_natural: &str,
    source_script: Script,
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
            if scripts.get(ch) == source_script
                && GeneralCategoryGroup::Letter.contains(categories.get(ch))
            {
                return true;
            }
        }
    }
    false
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
    let mut has_any_non_ws = false;
    let mut has_other_letters = false;

    for seg in split_natural_segments(target_natural) {
        let NaturalSegment::Natural(text) = seg else {
            continue;
        };
        if !text.trim().is_empty() {
            has_any_non_ws = true;
        }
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

    if !has_any_non_ws {
        return true;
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
        // 未知的目标文字体系或语言不应误报 target_script_missing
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

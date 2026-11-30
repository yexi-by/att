use icu_properties::{
    CodePointMapData,
    props::{GeneralCategory, GeneralCategoryGroup, Script},
};

use super::bcp47::parse_lang_tag_lossy;
use super::terms::{
    NaturalSegment, TermComparison, find_excluded_ranges, is_in_ranges, split_natural_segments,
};

#[derive(Debug, Clone)]
pub struct AdmissionConfig {
    pub minimum_word_count: usize,
    pub minimum_letter_count: usize,
    pub ignored_terms: Vec<String>,
}

impl Default for AdmissionConfig {
    fn default() -> Self {
        Self {
            minimum_word_count: 1,
            minimum_letter_count: 2,
            ignored_terms: Vec::new(),
        }
    }
}

/// Determine whether a unit's natural text should be admitted for translation (`pending`)
/// rather than marked `skipped`.
pub fn admit_source_text(source_lang: &str, natural_text: &str, cfg: &AdmissionConfig) -> bool {
    let segments = split_natural_segments(natural_text);
    let has_non_whitespace = segments.iter().any(|seg| match seg {
        NaturalSegment::Natural(s) => !s.trim().is_empty(),
        NaturalSegment::OpaqueBoundary => false,
    });
    if !has_non_whitespace {
        return false;
    }

    let parsed = parse_lang_tag_lossy(source_lang);
    match parsed.primary.as_str() {
        "ja" => admit_japanese(&segments, &cfg.ignored_terms),
        "en" => admit_english(
            &segments,
            cfg.minimum_word_count.max(1),
            cfg.minimum_letter_count.max(1),
            &cfg.ignored_terms,
        ),
        _ => admit_other_language(&segments, &cfg.ignored_terms),
    }
}

pub(crate) fn is_japanese_excluded_mark(ch: char) -> bool {
    matches!(
        ch,
        '々' | '〆'
            | 'ゝ'
            | 'ゞ'
            | 'ヽ'
            | 'ヾ'
            | 'ー'
            | 'ｰ'
            | '\u{3031}'..='\u{3035}'
            | '\u{3099}'..='\u{309C}'
            | '\u{FF9E}'
            | '\u{FF9F}'
    )
}

pub(crate) fn is_japanese_kana_letter(
    ch: char,
    scripts: &icu_properties::CodePointMapDataBorrowed<'static, Script>,
    categories: &icu_properties::CodePointMapDataBorrowed<'static, GeneralCategory>,
) -> bool {
    if is_japanese_excluded_mark(ch) {
        return false;
    }
    let script = scripts.get(ch);
    matches!(script, Script::Hiragana | Script::Katakana)
        && GeneralCategoryGroup::Letter.contains(categories.get(ch))
}

pub(crate) fn is_japanese_source_character(
    ch: char,
    scripts: &icu_properties::CodePointMapDataBorrowed<'static, Script>,
    categories: &icu_properties::CodePointMapDataBorrowed<'static, GeneralCategory>,
) -> bool {
    if is_japanese_excluded_mark(ch) {
        return false;
    }
    if ch == '\u{3007}' {
        return true;
    }
    let script = scripts.get(ch);
    matches!(script, Script::Hiragana | Script::Katakana | Script::Han)
        && GeneralCategoryGroup::Letter.contains(categories.get(ch))
}

fn admit_japanese(segments: &[NaturalSegment<'_>], ignored_terms: &[String]) -> bool {
    let scripts = CodePointMapData::<Script>::new();
    let categories = CodePointMapData::<GeneralCategory>::new();

    for seg in segments {
        let NaturalSegment::Natural(text) = seg else {
            continue;
        };
        let excluded = find_excluded_ranges(text, ignored_terms, TermComparison::Exact);
        let mut range_idx = 0usize;
        for (offset, ch) in text.char_indices() {
            if is_in_ranges(offset, &excluded, &mut range_idx) {
                continue;
            }
            if is_japanese_source_character(ch, &scripts, &categories) {
                return true;
            }
        }
    }
    false
}

#[derive(Debug, Clone)]
pub(crate) struct EnglishWord {
    pub normalized: String,
    pub start: usize,
    pub end: usize,
}

pub(crate) fn extract_english_runs(text: &str, excluded_terms: &[String]) -> Vec<Vec<EnglishWord>> {
    let mut runs = Vec::new();
    for seg in split_natural_segments(text) {
        let NaturalSegment::Natural(segment_text) = seg else {
            continue;
        };
        runs.extend(extract_english_runs_in_segment(
            segment_text,
            excluded_terms,
        ));
    }
    runs
}

pub(crate) fn extract_english_runs_in_segment(
    text: &str,
    excluded_terms: &[String],
) -> Vec<Vec<EnglishWord>> {
    let excluded_ranges =
        find_excluded_ranges(text, excluded_terms, TermComparison::AsciiInsensitive);
    let words = collect_ascii_words(text);

    let mut runs = Vec::new();
    let mut current: Vec<EnglishWord> = Vec::new();
    let mut previous_end: Option<usize> = None;

    for word in words {
        let excluded = excluded_ranges
            .iter()
            .any(|&(start, end)| word.start < end && start < word.end);

        let disconnected = if let Some(prev_end) = previous_end {
            let connectors_only = text[prev_end..word.start]
                .chars()
                .all(|c| c.is_whitespace() || c.is_ascii_punctuation());
            let excluded_between = excluded_ranges
                .iter()
                .any(|&(start, end)| prev_end < end && start < word.start);
            !connectors_only || excluded_between
        } else {
            false
        };

        if (excluded || disconnected) && !current.is_empty() {
            runs.push(std::mem::take(&mut current));
        }

        if excluded {
            previous_end = None;
            continue;
        }

        previous_end = Some(word.end);
        current.push(word);
    }

    if !current.is_empty() {
        runs.push(current);
    }
    runs
}

fn collect_ascii_words(text: &str) -> Vec<EnglishWord> {
    let mut words = Vec::new();
    let mut start: Option<usize> = None;
    for (idx, ch) in text.char_indices() {
        if ch.is_ascii_alphabetic() {
            start.get_or_insert(idx);
        } else if let Some(word_start) = start.take() {
            words.push(EnglishWord {
                normalized: text[word_start..idx].to_ascii_lowercase(),
                start: word_start,
                end: idx,
            });
        }
    }
    if let Some(word_start) = start {
        words.push(EnglishWord {
            normalized: text[word_start..].to_ascii_lowercase(),
            start: word_start,
            end: text.len(),
        });
    }
    words
}

pub(crate) fn reaches_word_threshold(
    words: &[EnglishWord],
    min_words: usize,
    min_letters: usize,
) -> bool {
    if words.len() < min_words {
        return false;
    }
    let letters: usize = words.iter().map(|w| w.normalized.len()).sum();
    letters >= min_letters
}

fn admit_english(
    segments: &[NaturalSegment<'_>],
    min_words: usize,
    min_letters: usize,
    ignored_terms: &[String],
) -> bool {
    for seg in segments {
        let NaturalSegment::Natural(text) = seg else {
            continue;
        };
        for run in extract_english_runs_in_segment(text, ignored_terms) {
            if reaches_word_threshold(&run, min_words, min_letters) {
                return true;
            }
        }
    }
    false
}

fn admit_other_language(segments: &[NaturalSegment<'_>], ignored_terms: &[String]) -> bool {
    let categories = CodePointMapData::<GeneralCategory>::new();
    for seg in segments {
        let NaturalSegment::Natural(text) = seg else {
            continue;
        };
        let excluded = find_excluded_ranges(text, ignored_terms, TermComparison::AsciiInsensitive);
        let mut range_idx = 0usize;
        for (offset, ch) in text.char_indices() {
            if is_in_ranges(offset, &excluded, &mut range_idx) {
                continue;
            }
            if GeneralCategoryGroup::Letter.contains(categories.get(ch)) {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn japanese_admission_handles_kana_kanji_and_excludes_marks() {
        let cfg = AdmissionConfig::default();
        assert!(admit_source_text("ja", "あ", &cfg));
        assert!(admit_source_text("ja", "ア", &cfg));
        assert!(admit_source_text("ja", "ｱ", &cfg));
        assert!(admit_source_text("ja", "剣", &cfg));
        assert!(admit_source_text("ja", "〇", &cfg));
        assert!(admit_source_text("ja", "〆切", &cfg));
        assert!(admit_source_text("ja", "𠮷", &cfg));
        assert!(admit_source_text("ja", "  123 あ！ ", &cfg));

        for non_source in [
            "",
            "   \n\t ",
            "12345",
            "！？…（）",
            "々",
            "々々",
            "〆",
            "々〆",
            "ゝ",
            "ゞ",
            "ヽ",
            "ヾ",
            "〱",
            "〵",
            "ー",
            "ｰ",
            "・・ーーｰ",
            "゛゜ﾞﾟ",
            "⟪v1⟫",
            "\u{FFFC}",
        ] {
            assert!(
                !admit_source_text("ja", non_source, &cfg),
                "unexpectedly admitted: {non_source:?}"
            );
        }
    }

    #[test]
    fn english_admission_respects_thresholds_boundaries_and_ignored_terms() {
        let def = AdmissionConfig::default();
        assert!(admit_source_text("en", "Go", &def));
        assert!(!admit_source_text("en", "I", &def));
        assert!(!admit_source_text(
            "en",
            "Magic\u{FFFC}Sword",
            &AdmissionConfig {
                minimum_word_count: 2,
                minimum_letter_count: 8,
                ..Default::default()
            }
        ));
        assert!(!admit_source_text(
            "en",
            "Magic⟪v1⟫Sword",
            &AdmissionConfig {
                minimum_word_count: 2,
                minimum_letter_count: 8,
                ..Default::default()
            }
        ));

        let ignored_cfg = AdmissionConfig {
            minimum_word_count: 2,
            minimum_letter_count: 4,
            ignored_terms: vec!["HP".into(), "Menu".into()],
        };
        assert!(!admit_source_text("en", "Low HP potion", &ignored_cfg));
        assert!(admit_source_text("en", "Open Menus", &ignored_cfg));

        assert!(!admit_source_text(
            "en",
            "Magic日本語Sword",
            &AdmissionConfig {
                minimum_word_count: 2,
                minimum_letter_count: 4,
                ..Default::default()
            }
        ));

        let zero_clamped = AdmissionConfig {
            minimum_word_count: 0,
            minimum_letter_count: 0,
            ignored_terms: vec![],
        };
        assert!(!admit_source_text("en", "   ", &zero_clamped));
        assert!(!admit_source_text("en", "123!", &zero_clamped));
    }

    #[test]
    fn other_languages_check_unicode_letters() {
        let cfg = AdmissionConfig::default();
        assert!(admit_source_text("ko", "계속", &cfg));
        assert!(admit_source_text("fr", "Continuer", &cfg));
        assert!(admit_source_text("ru", "Продолжить", &cfg));
        assert!(admit_source_text("ar", "متابعة", &cfg));
        assert!(!admit_source_text("ko", "Ⅰ Ⅷ Ⓐ 🎮 123", &cfg));
    }
}

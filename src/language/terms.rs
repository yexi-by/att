use std::collections::BTreeMap;

use crate::ir::ProtectedSpan;

pub const OPAQUE_BOUNDARY_CHAR: char = '\u{FFFC}';

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TermComparison {
    Exact,
    AsciiInsensitive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NaturalSegment<'a> {
    Natural(&'a str),
    OpaqueBoundary,
}

/// 结合基于原文索引的 `ProtectedSpan` 从原文中提取自然语言文本，
/// 将不透明片段与包裹标签的起止定界符替换为 `'\u{FFFC}'`（`OpaqueBoundary`）。
/// 包裹标签内部文本保留为自然语言文本（同时保留嵌套与重叠保护）。
pub fn extract_natural_text_from_spans(source_text: &str, spans: &[ProtectedSpan]) -> String {
    if spans.is_empty() {
        return source_text.to_string();
    }

    let mut protected_ranges: Vec<(usize, usize)> = Vec::new();
    for span in spans {
        match span {
            ProtectedSpan::Opaque {
                start_byte,
                end_byte,
                ..
            } => {
                if *start_byte < *end_byte
                    && *end_byte <= source_text.len()
                    && source_text.is_char_boundary(*start_byte)
                    && source_text.is_char_boundary(*end_byte)
                {
                    protected_ranges.push((*start_byte, *end_byte));
                }
            }
            ProtectedSpan::Wrapper {
                open_original,
                close_original,
                start_byte,
                end_byte,
                ..
            } => {
                let open_end = start_byte.saturating_add(open_original.len());
                let close_start = end_byte.saturating_sub(close_original.len());
                if *start_byte <= open_end
                    && open_end <= close_start
                    && close_start <= *end_byte
                    && *end_byte <= source_text.len()
                    && source_text.is_char_boundary(*start_byte)
                    && source_text.is_char_boundary(open_end)
                    && source_text.is_char_boundary(close_start)
                    && source_text.is_char_boundary(*end_byte)
                {
                    if *start_byte < open_end {
                        protected_ranges.push((*start_byte, open_end));
                    }
                    if close_start < *end_byte {
                        protected_ranges.push((close_start, *end_byte));
                    }
                }
            }
        }
    }

    replace_ranges_with_boundary(source_text, protected_ranges)
}

/// 利用源单元声明的受保护片段字面量多重集，从翻译/还原后的目标文本中
/// 提取自然语言文本。
pub(crate) fn extract_target_natural_from_spans(
    target_text: &str,
    spans: &[ProtectedSpan],
) -> String {
    if spans.is_empty() {
        return target_text.to_string();
    }

    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for span in spans {
        match span {
            ProtectedSpan::Opaque { original, .. } => {
                if !original.is_empty() {
                    *counts.entry(original.as_str()).or_insert(0) += 1;
                }
            }
            ProtectedSpan::Wrapper {
                open_original,
                close_original,
                ..
            } => {
                if !open_original.is_empty() {
                    *counts.entry(open_original.as_str()).or_insert(0) += 1;
                }
                if !close_original.is_empty() {
                    *counts.entry(close_original.as_str()).or_insert(0) += 1;
                }
            }
        }
    }

    let mut literals: Vec<(&str, usize)> = counts.into_iter().collect();
    literals.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| b.0.cmp(a.0)));

    let mut occupied: Vec<(usize, usize)> = Vec::new();
    for (literal, max_count) in literals {
        let mut cursor = 0usize;
        let mut matched = 0usize;
        while matched < max_count && cursor + literal.len() <= target_text.len() {
            let Some(rel) = target_text[cursor..].find(literal) else {
                break;
            };
            let start = cursor + rel;
            let end = start + literal.len();
            if let Some(&(_, occ_end)) = occupied.iter().find(|&&(os, oe)| start < oe && end > os) {
                cursor = occ_end;
            } else {
                occupied.push((start, end));
                matched += 1;
                cursor = end;
            }
        }
    }

    replace_ranges_with_boundary(target_text, occupied)
}

/// 从 ATT 2.0 掩码字符串（`⟪vN⟫`、`⟪nN⟫`、`⟪cN⟫`、`⟪pN⟫`、`⟪wN⟫`、`⟪/wN⟫`、
/// `⟪nl⟫`、`⟪lbr⟫`、`⟪rbr⟫`）中提取自然语言文本，将占位符标记替换为 `'\u{FFFC}'`。
pub fn extract_natural_text_from_masked(masked_text: &str) -> String {
    let mut out = String::with_capacity(masked_text.len());
    let mut i = 0usize;
    while i < masked_text.len() {
        if let Some(len) = match_masked_token(&masked_text[i..]) {
            out.push(OPAQUE_BOUNDARY_CHAR);
            i += len;
        } else {
            let ch = masked_text[i..].chars().next().expect("non-empty");
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

/// 将自然语言文本按 `'\u{FFFC}'` 或 ATT 2.0 掩码标记切分为若干片段。
pub(crate) fn split_natural_segments(text: &str) -> Vec<NaturalSegment<'_>> {
    let mut segments = Vec::new();
    let mut natural_start = 0usize;
    let mut i = 0usize;

    while i < text.len() {
        let rest = &text[i..];
        if rest.starts_with(OPAQUE_BOUNDARY_CHAR) {
            if natural_start < i {
                segments.push(NaturalSegment::Natural(&text[natural_start..i]));
            }
            segments.push(NaturalSegment::OpaqueBoundary);
            i += OPAQUE_BOUNDARY_CHAR.len_utf8();
            natural_start = i;
            continue;
        }
        if let Some(token_len) = match_masked_token(rest) {
            if natural_start < i {
                segments.push(NaturalSegment::Natural(&text[natural_start..i]));
            }
            segments.push(NaturalSegment::OpaqueBoundary);
            i += token_len;
            natural_start = i;
            continue;
        }
        let ch = rest.chars().next().expect("non-empty");
        i += ch.len_utf8();
    }

    if natural_start < text.len() {
        segments.push(NaturalSegment::Natural(&text[natural_start..]));
    }

    segments
}

/// 匹配 `s` 开头的 ATT 2.0 掩码标记：
/// `⟪vN⟫`、`⟪nN⟫`、`⟪cN⟫`、`⟪pN⟫`、`⟪wN⟫`、`⟪/wN⟫`、`⟪nl⟫`、`⟪lbr⟫`、`⟪rbr⟫`（`N` = `[1-9][0-9]*`）。
pub(crate) fn match_masked_token(s: &str) -> Option<usize> {
    const OPEN: &str = "⟪";
    const CLOSE: &str = "⟫";
    let rest = s.strip_prefix(OPEN)?;
    for fixed in ["nl", "lbr", "rbr"] {
        if let Some(after) = rest.strip_prefix(fixed)
            && after.starts_with(CLOSE)
        {
            return Some(OPEN.len() + fixed.len() + CLOSE.len());
        }
    }

    let (prefix_len, digits_and_close) = if let Some(after) = rest.strip_prefix("/w") {
        (2usize, after)
    } else if let Some(first) = rest.as_bytes().first().copied()
        && matches!(first, b'v' | b'n' | b'c' | b'p' | b'w')
    {
        (1usize, &rest[1..])
    } else {
        return None;
    };

    let bytes = digits_and_close.as_bytes();
    let first_digit = *bytes.first()?;
    if !matches!(first_digit, b'1'..=b'9') {
        return None;
    }
    let mut num_len = 1usize;
    while num_len < bytes.len() && bytes[num_len].is_ascii_digit() {
        num_len += 1;
    }
    if digits_and_close[num_len..].starts_with(CLOSE) {
        Some(OPEN.len() + prefix_len + num_len + CLOSE.len())
    } else {
        None
    }
}

fn replace_ranges_with_boundary(text: &str, ranges: Vec<(usize, usize)>) -> String {
    let merged = merge_ranges(ranges);
    if merged.is_empty() {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0usize;
    for (start, end) in merged {
        if cursor < start {
            out.push_str(&text[cursor..start]);
        }
        out.push(OPAQUE_BOUNDARY_CHAR);
        cursor = end;
    }
    if cursor < text.len() {
        out.push_str(&text[cursor..]);
    }
    out
}

pub(crate) fn merge_ranges(mut ranges: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    if ranges.is_empty() {
        return ranges;
    }
    ranges.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
    for (start, end) in ranges {
        if let Some((_, prev_end)) = merged.last_mut()
            && start <= *prev_end
        {
            *prev_end = (*prev_end).max(end);
        } else {
            merged.push((start, end));
        }
    }
    merged
}

pub(crate) fn find_excluded_ranges(
    text: &str,
    terms: &[String],
    comparison: TermComparison,
) -> Vec<(usize, usize)> {
    if terms.is_empty() || text.is_empty() {
        return Vec::new();
    }

    match comparison {
        TermComparison::Exact => {
            let mut ranges = Vec::new();
            for term in terms {
                if term.trim().is_empty() {
                    continue;
                }
                let mut cursor = 0usize;
                while cursor + term.len() <= text.len() {
                    let Some(rel) = text[cursor..].find(term.as_str()) else {
                        break;
                    };
                    let start = cursor + rel;
                    let end = start + term.len();
                    ranges.push((start, end));
                    cursor = end;
                }
            }
            merge_ranges(ranges)
        }
        TermComparison::AsciiInsensitive => {
            let normalized = text.to_ascii_lowercase();
            let mut ranges = Vec::new();
            for term in terms {
                if term.trim().is_empty() {
                    continue;
                }
                let needle = term.to_ascii_lowercase();
                let mut cursor = 0usize;
                while cursor + needle.len() <= normalized.len() {
                    let Some(rel) = normalized[cursor..].find(needle.as_str()) else {
                        break;
                    };
                    let start = cursor + rel;
                    let end = start + needle.len();
                    let starts_at_boundary = !needle
                        .chars()
                        .next()
                        .is_some_and(|c| c.is_ascii_alphabetic())
                        || normalized[..start]
                            .chars()
                            .next_back()
                            .is_none_or(|c| !c.is_ascii_alphabetic());
                    let ends_at_boundary = !needle
                        .chars()
                        .next_back()
                        .is_some_and(|c| c.is_ascii_alphabetic())
                        || normalized[end..]
                            .chars()
                            .next()
                            .is_none_or(|c| !c.is_ascii_alphabetic());
                    if starts_at_boundary && ends_at_boundary {
                        ranges.push((start, end));
                        cursor = end;
                    } else {
                        let step = normalized[start..].chars().next().map_or(1, char::len_utf8);
                        cursor = start + step;
                    }
                }
            }
            merge_ranges(ranges)
        }
    }
}

pub(crate) fn is_in_ranges(offset: usize, ranges: &[(usize, usize)], idx: &mut usize) -> bool {
    while ranges.get(*idx).is_some_and(|(_, end)| *end <= offset) {
        *idx += 1;
    }
    ranges
        .get(*idx)
        .is_some_and(|(start, end)| *start <= offset && offset < *end)
}

/// 在单段自然文本中按 ASCII 字母词界条件查找术语的所有出现字节区间。
/// 纯 ASCII 术语忽略大小写，含非 ASCII 字符的术语采用精确匹配；
/// 若术语首/尾字符为 ASCII 字母，则在对应边界要求相邻字符非 ASCII 字母。
pub(crate) fn find_term_match_ranges(text: &str, term: &str) -> Vec<(usize, usize)> {
    if text.is_empty() || term.is_empty() {
        return Vec::new();
    }
    let starts_ascii_alpha = term.chars().next().is_some_and(|c| c.is_ascii_alphabetic());
    let ends_ascii_alpha = term
        .chars()
        .next_back()
        .is_some_and(|c| c.is_ascii_alphabetic());

    let mut ranges = Vec::new();
    if term.is_ascii() {
        let normalized = text.to_ascii_lowercase();
        let needle = term.to_ascii_lowercase();
        let mut cursor = 0usize;
        while cursor + needle.len() <= normalized.len() {
            let Some(rel) = normalized[cursor..].find(needle.as_str()) else {
                break;
            };
            let start = cursor + rel;
            let end = start + needle.len();
            let start_ok = !starts_ascii_alpha
                || normalized[..start]
                    .chars()
                    .next_back()
                    .is_none_or(|c| !c.is_ascii_alphabetic());
            let end_ok = !ends_ascii_alpha
                || normalized[end..]
                    .chars()
                    .next()
                    .is_none_or(|c| !c.is_ascii_alphabetic());
            if start_ok && end_ok {
                ranges.push((start, end));
                cursor = end;
            } else {
                let step = normalized[start..].chars().next().map_or(1, char::len_utf8);
                cursor = start + step;
            }
        }
    } else {
        let mut cursor = 0usize;
        while cursor + term.len() <= text.len() {
            let Some(rel) = text[cursor..].find(term) else {
                break;
            };
            let start = cursor + rel;
            let end = start + term.len();
            let start_ok = !starts_ascii_alpha
                || text[..start]
                    .chars()
                    .next_back()
                    .is_none_or(|c| !c.is_ascii_alphabetic());
            let end_ok = !ends_ascii_alpha
                || text[end..]
                    .chars()
                    .next()
                    .is_none_or(|c| !c.is_ascii_alphabetic());
            if start_ok && end_ok {
                ranges.push((start, end));
                cursor = end;
            } else {
                let step = text[start..].chars().next().map_or(1, char::len_utf8);
                cursor = start + step;
            }
        }
    }
    ranges
}

/// 在单段自然文本中对一组术语原文执行最长不重叠匹配，返回命中的术语索引列表（按首次出现去重）。
pub(crate) fn find_longest_non_overlapping_term_hits(text: &str, sources: &[&str]) -> Vec<usize> {
    if text.is_empty() || sources.is_empty() {
        return Vec::new();
    }

    let mut candidates: Vec<(usize, usize, usize)> = Vec::new(); // (start, end, term_idx)
    for (term_idx, &src) in sources.iter().enumerate() {
        for (start, end) in find_term_match_ranges(text, src) {
            candidates.push((start, end, term_idx));
        }
    }

    if candidates.is_empty() {
        return Vec::new();
    }

    // 最长优先、同长度按起始位置升序
    candidates.sort_by(|a, b| {
        (b.1 - b.0)
            .cmp(&(a.1 - a.0))
            .then_with(|| a.0.cmp(&b.0))
            .then_with(|| a.2.cmp(&b.2))
    });

    let mut occupied: Vec<(usize, usize)> = Vec::new();
    let mut hits: Vec<usize> = Vec::new();
    for (start, end, term_idx) in candidates {
        if occupied.iter().any(|&(os, oe)| start < oe && end > os) {
            continue;
        }
        occupied.push((start, end));
        if !hits.contains(&term_idx) {
            hits.push(term_idx);
        }
    }
    hits
}

/// 检查剥离受保护段后的目标自然文本中是否命中任意一个术语候选译法。
pub(crate) fn target_natural_contains_any_alternative(
    target_natural: &str,
    alternatives: &[String],
) -> bool {
    for seg in split_natural_segments(target_natural) {
        let NaturalSegment::Natural(text) = seg else {
            continue;
        };
        for alt in alternatives {
            if !find_term_match_ranges(text, alt).is_empty() {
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
    fn extracts_nested_wrappers_and_opaque_spans_cleanly() {
        let src = "*a<msg>*b*</msg>*";
        let spans = vec![
            ProtectedSpan::Wrapper {
                open_token: "⟪w1⟫".into(),
                close_token: "⟪/w1⟫".into(),
                open_original: "*".into(),
                close_original: "*".into(),
                start_byte: 0,
                end_byte: src.len(),
            },
            ProtectedSpan::Wrapper {
                open_token: "⟪w2⟫".into(),
                close_token: "⟪/w2⟫".into(),
                open_original: "<msg>".into(),
                close_original: "</msg>".into(),
                start_byte: 2,
                end_byte: 16,
            },
            ProtectedSpan::Wrapper {
                open_token: "⟪w3⟫".into(),
                close_token: "⟪/w3⟫".into(),
                open_original: "*".into(),
                close_original: "*".into(),
                start_byte: 7,
                end_byte: 10,
            },
        ];
        assert_eq!(
            extract_natural_text_from_spans(src, &spans),
            "\u{FFFC}a\u{FFFC}b\u{FFFC}"
        );
    }

    #[test]
    fn masked_tokens_split_segments_strictly() {
        let masked = "Magic⟪v1⟫Sword⟪nl⟫⟪lbr⟫⟪rbr⟫⟪w1⟫Hi⟪/w1⟫";
        let natural = extract_natural_text_from_masked(masked);
        let segs = split_natural_segments(&natural);
        assert_eq!(
            segs,
            vec![
                NaturalSegment::Natural("Magic"),
                NaturalSegment::OpaqueBoundary,
                NaturalSegment::Natural("Sword"),
                NaturalSegment::OpaqueBoundary,
                NaturalSegment::OpaqueBoundary,
                NaturalSegment::OpaqueBoundary,
                NaturalSegment::OpaqueBoundary,
                NaturalSegment::Natural("Hi"),
                NaturalSegment::OpaqueBoundary,
            ]
        );
        assert!(match_masked_token("⟪v0⟫").is_none());
        assert!(match_masked_token("⟪foo⟫").is_none());
        assert!(match_masked_token("⟪/w12⟫").is_some());
    }

    #[test]
    fn find_excluded_ranges_ascii_insensitive_recovers_after_boundary_rejection() {
        assert_eq!(
            find_excluded_ranges(
                "xfoo foo foo",
                &["foo foo".into()],
                TermComparison::AsciiInsensitive
            ),
            vec![(5, 12)]
        );
        assert_eq!(
            find_excluded_ranges(
                "xfoo foo foo",
                &["foo foo".into(), "xfoo".into()],
                TermComparison::AsciiInsensitive
            ),
            vec![(0, 4), (5, 12)]
        );
        assert_eq!(
            find_excluded_ranges(
                "xfoo foo foo",
                &["xfoo foo".into(), "foo foo".into()],
                TermComparison::AsciiInsensitive
            ),
            vec![(0, 12)]
        );
        assert_eq!(
            find_excluded_ranges("ba a a", &["a a".into()], TermComparison::AsciiInsensitive),
            vec![(3, 6)]
        );
        assert_eq!(
            find_excluded_ranges(
                "éfoo barx éfoo bar",
                &["éfoo bar".into()],
                TermComparison::AsciiInsensitive
            ),
            vec![(11, 20)]
        );
    }
}

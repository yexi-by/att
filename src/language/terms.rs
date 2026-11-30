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

/// Extract natural text from source text and source-indexed `ProtectedSpan`s,
/// replacing opaque spans and wrapper open/close delimiters with `'\u{FFFC}'` (`OpaqueBoundary`).
/// Wrapper interior text remains natural text (preserving nested/overlapping protection).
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

/// Extract natural text from translated/restored target text using the multiset of
/// protected span literals declared on the source unit.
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

/// Extract natural text from an ATT 2.0 masked string (`⟪vN⟫`, `⟪nN⟫`, `⟪cN⟫`,
/// `⟪pN⟫`, `⟪wN⟫`, `⟪/wN⟫`, `⟪nl⟫`, `⟪lbr⟫`, `⟪rbr⟫`), replacing tokens with `'\u{FFFC}'`.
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

/// Split natural text into segments separated by `'\u{FFFC}'` or ATT 2.0 masked tokens.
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

/// Match an ATT 2.0 masked token at the start of `s`:
/// `⟪vN⟫`, `⟪nN⟫`, `⟪cN⟫`, `⟪pN⟫`, `⟪wN⟫`, `⟪/wN⟫`, `⟪nl⟫`, `⟪lbr⟫`, `⟪rbr⟫` (`N` = `[1-9][0-9]*`).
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

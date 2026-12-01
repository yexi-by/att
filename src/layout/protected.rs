use std::collections::BTreeMap;

use serde_json::Value;

use crate::ir::{ProtectedSpan, ResolvedUnit};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Segment<'a> {
    Natural(&'a str),
    Control(&'a str),
}

pub(crate) fn is_rpgm_unit(unit: &ResolvedUnit) -> bool {
    unit.scope_key.starts_with("rpgm:")
        || unit
            .locator_json
            .get("kind")
            .and_then(Value::as_str)
            .is_some_and(|k| k.starts_with("rpgm_"))
}

/// 按源文本中的 `ProtectedSpan` 字节区间切分自然文本与受保护控制段。
/// 当 `fallback_rpgm_scan == false`（即调用方已提供 `extract` 阶段按 `ConsumerProfile` + `EngineFlavor`
/// 落库的可信 `protected_spans`）时，绝不盲扫未声明的反斜杠/ESC/`0x0C` 控制码。
pub(crate) fn segment_source_text<'a>(
    text: &'a str,
    spans: &[ProtectedSpan],
    fallback_rpgm_scan: bool,
) -> Vec<Segment<'a>> {
    let mut protected: Vec<(usize, usize)> = Vec::new();
    for span in spans {
        match span {
            ProtectedSpan::Opaque {
                start_byte,
                end_byte,
                ..
            } => {
                if *start_byte < *end_byte
                    && *end_byte <= text.len()
                    && text.is_char_boundary(*start_byte)
                    && text.is_char_boundary(*end_byte)
                {
                    protected.push((*start_byte, *end_byte));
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
                    && *end_byte <= text.len()
                    && text.is_char_boundary(*start_byte)
                    && text.is_char_boundary(open_end)
                    && text.is_char_boundary(close_start)
                    && text.is_char_boundary(*end_byte)
                {
                    if *start_byte < open_end {
                        protected.push((*start_byte, open_end));
                    }
                    if close_start < *end_byte {
                        protected.push((close_start, *end_byte));
                    }
                }
            }
        }
    }

    let merged = merge_ranges(protected);
    scan_with_protected_ranges(text, &merged, fallback_rpgm_scan)
}

/// 按源单元声明的 `ProtectedSpan` 字面量配额切分目标译文。
/// 当 `fallback_rpgm_scan == false` 时仅信任 `spans`（及 ATT 掩码 token），不盲扫未声明的 RPG Maker 控制码。
pub(crate) fn segment_target_text<'a>(
    text: &'a str,
    spans: &[ProtectedSpan],
    fallback_rpgm_scan: bool,
) -> Vec<Segment<'a>> {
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
        while matched < max_count && cursor + literal.len() <= text.len() {
            let Some(rel) = text[cursor..].find(literal) else {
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

    let merged = merge_ranges(occupied);
    scan_with_protected_ranges(text, &merged, fallback_rpgm_scan)
}

fn scan_with_protected_ranges<'a>(
    text: &'a str,
    protected: &[(usize, usize)],
    fallback_rpgm_scan: bool,
) -> Vec<Segment<'a>> {
    let mut out = Vec::new();
    let mut cursor = 0usize;
    for &(start, end) in protected {
        if cursor < start {
            scan_builtin_controls(&text[cursor..start], fallback_rpgm_scan, &mut out);
        }
        out.push(Segment::Control(&text[start..end]));
        cursor = end;
    }
    if cursor < text.len() {
        scan_builtin_controls(&text[cursor..], fallback_rpgm_scan, &mut out);
    }
    out
}

fn scan_builtin_controls<'a>(slice: &'a str, fallback_rpgm_scan: bool, out: &mut Vec<Segment<'a>>) {
    let mut natural_start = 0usize;
    let mut i = 0usize;

    while i < slice.len() {
        let rest = &slice[i..];
        let control_len = match_att_short_token(rest).or_else(|| {
            fallback_rpgm_scan
                .then(|| match_rpgm_control(rest))
                .flatten()
        });

        if let Some(len) = control_len {
            if natural_start < i {
                out.push(Segment::Natural(&slice[natural_start..i]));
            }
            out.push(Segment::Control(&slice[i..i + len]));
            i += len;
            natural_start = i;
        } else {
            let ch = rest.chars().next().expect("non-empty");
            i += ch.len_utf8();
        }
    }

    if natural_start < slice.len() {
        out.push(Segment::Natural(&slice[natural_start..]));
    }
}

fn match_att_short_token(s: &str) -> Option<usize> {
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

fn match_rpgm_control(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let first = *bytes.first()?;
    if first == 0x0C {
        return Some(1);
    }
    if first != b'\\' && first != 0x1B {
        return None;
    }
    let rest = &bytes[1..];
    let second = *rest.first()?;

    // 转义反斜杠 / ESC 成对序列（`\\`、`\x1B\x1B` 或混合形式）
    if second == b'\\' || second == 0x1B {
        return Some(2);
    }

    // 变量/角色/队伍控制码：`[VvNnPp]\[[0-9]+\]`
    if matches!(second, b'V' | b'v' | b'N' | b'n' | b'P' | b'p')
        && let Some(bracket_len) = match_bracket_digits(&rest[1..])
    {
        return Some(1 + 1 + bracket_len);
    }

    // 双字母 MZ 控制码：`PX`、`PY`、`FS`（不区分大小写），后接 `[数字]` 或非 ASCII 字母
    if rest.len() >= 2 {
        let two = [rest[0].to_ascii_uppercase(), rest[1].to_ascii_uppercase()];
        if matches!(&two, b"PX" | b"PY" | b"FS") {
            let after = &rest[2..];
            if let Some(bracket_len) = match_bracket_digits(after) {
                return Some(1 + 2 + bracket_len);
            }
            if after.first().is_none_or(|b| !b.is_ascii_alphabetic()) {
                return Some(1 + 2);
            }
            return None;
        }
    }

    // 单字母控制码：`C`、`I`（不区分大小写），后接 `[数字]` 或非 ASCII 字母
    if matches!(second, b'C' | b'c' | b'I' | b'i') {
        let after = &rest[1..];
        if let Some(bracket_len) = match_bracket_digits(after) {
            return Some(1 + 1 + bracket_len);
        }
        if after.first().is_none_or(|b| !b.is_ascii_alphabetic()) {
            return Some(1 + 1);
        }
        return None;
    }

    // 单字符扩展/消息控制码：`G`、`g`、`{`、`}`、`$`、`.`、`|`、`!`、`>`、`<`、`^`
    if matches!(
        second,
        b'G' | b'g' | b'{' | b'}' | b'$' | b'.' | b'|' | b'!' | b'>' | b'<' | b'^'
    ) {
        return Some(2);
    }

    None
}

fn match_bracket_digits(bytes: &[u8]) -> Option<usize> {
    if bytes.first() != Some(&b'[') {
        return None;
    }
    let mut i = 1usize;
    let mut digits = 0usize;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        digits += 1;
        i += 1;
    }
    if digits > 0 && bytes.get(i) == Some(&b']') {
        Some(i + 1)
    } else {
        None
    }
}

fn merge_ranges(mut ranges: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    ranges.retain(|&(start, end)| start < end);
    if ranges.is_empty() {
        return ranges;
    }
    ranges.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
    for (start, end) in ranges {
        if let Some((_, prev_end)) = merged.last_mut()
            && start < *prev_end
        {
            *prev_end = (*prev_end).max(end);
        } else {
            merged.push((start, end));
        }
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_abutting_protected_spans_separate_while_merging_overlaps() {
        assert_eq!(
            merge_ranges(vec![(0, 5), (3, 8), (8, 12)]),
            vec![(0, 8), (8, 12)]
        );

        let src = "「和<tag><ruby>X</ruby></tag>\\V[1]」";
        let tag_start = src.find("<tag>").unwrap();
        let tag_end = src.find("</tag>").unwrap() + "</tag>".len();
        let ruby_start = src.find("<ruby>").unwrap();
        let ruby_end = src.find("</ruby>").unwrap() + "</ruby>".len();
        let v_start = src.find("\\V[1]").unwrap();
        let spans = vec![
            ProtectedSpan::Wrapper {
                open_token: "⟪w1⟫".into(),
                close_token: "⟪/w1⟫".into(),
                open_original: "<tag>".into(),
                close_original: "</tag>".into(),
                start_byte: tag_start,
                end_byte: tag_end,
            },
            ProtectedSpan::Wrapper {
                open_token: "⟪w2⟫".into(),
                close_token: "⟪/w2⟫".into(),
                open_original: "<ruby>".into(),
                close_original: "</ruby>".into(),
                start_byte: ruby_start,
                end_byte: ruby_end,
            },
            ProtectedSpan::Opaque {
                token: "⟪v1⟫".into(),
                original: "\\V[1]".into(),
                start_byte: v_start,
                end_byte: v_start + "\\V[1]".len(),
            },
        ];

        let expected_src = vec![
            Segment::Natural("「和"),
            Segment::Control("<tag>"),
            Segment::Control("<ruby>"),
            Segment::Natural("X"),
            Segment::Control("</ruby>"),
            Segment::Control("</tag>"),
            Segment::Control("\\V[1]"),
            Segment::Natural("」"),
        ];
        assert_eq!(segment_source_text(src, &spans, true), expected_src);

        let tgt = "「和<tag><ruby>魔法</ruby></tag>\\V[1]」";
        let expected_tgt = vec![
            Segment::Natural("「和"),
            Segment::Control("<tag>"),
            Segment::Control("<ruby>"),
            Segment::Natural("魔法"),
            Segment::Control("</ruby>"),
            Segment::Control("</tag>"),
            Segment::Control("\\V[1]"),
            Segment::Natural("」"),
        ];
        assert_eq!(segment_target_text(tgt, &spans, true), expected_tgt);
    }

    #[test]
    fn recognizes_rpgm_controls_and_rejects_unknown_backslash_prefixes() {
        let segs = segment_target_text(
            r"\V[12]\C[1]\PX[5]\.\!\x0C\SE[2]\CENTER[1]\N<Alice>",
            &[],
            true,
        );
        assert_eq!(
            segs,
            vec![
                Segment::Control(r"\V[12]"),
                Segment::Control(r"\C[1]"),
                Segment::Control(r"\PX[5]"),
                Segment::Control(r"\."),
                Segment::Control(r"\!"),
                Segment::Natural(r"\x0C\SE[2]\CENTER[1]\N<Alice>"),
            ]
        );
        let ff = segment_target_text("A\x0CB", &[], true);
        assert_eq!(
            ff,
            vec![
                Segment::Natural("A"),
                Segment::Control("\x0C"),
                Segment::Natural("B"),
            ]
        );
    }

    #[test]
    fn trusted_spans_mode_skips_blind_rpgm_control_scanning() {
        let spans = vec![ProtectedSpan::Opaque {
            token: "⟪v1⟫".into(),
            original: r"\V[1]".into(),
            start_byte: 0,
            end_byte: 5,
        }];
        let segs = segment_target_text(r"\V[1]\PX[5]\C[1]A", &spans, false);
        assert_eq!(
            segs,
            vec![
                Segment::Control(r"\V[1]"),
                Segment::Natural(r"\PX[5]\C[1]A"),
            ]
        );
    }
}

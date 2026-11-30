use std::collections::BTreeSet;

use icu_properties::{CodePointMapData, props::Script};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use super::protected::{Segment, segment_target_text};
use crate::ir::ProtectedSpan;

const FULLWIDTH_INDENT: &str = "　";
const CONTINUATION_INDENT_CELLS: usize = 2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayoutOutcome {
    pub text: String,
    pub max_overflow_cells: Option<usize>,
    pub limit_cells: Option<usize>,
}

/// Apply wrapping and `U+3000` continuation indent across 11 paired delimiters.
/// Never truncates, deletes, or rewrites characters; emits overflow telemetry when an
/// unbreakable line still exceeds `max_fullwidth_chars * 2` CJK cells.
pub fn layout_text(
    text: &str,
    spans: &[ProtectedSpan],
    is_rpgm: bool,
    max_fullwidth_chars: Option<u32>,
    continuation_indent: bool,
) -> LayoutOutcome {
    let max_cells = max_fullwidth_chars.map(|w| (w as usize).saturating_mul(2));
    if max_cells.is_none() && !continuation_indent {
        return LayoutOutcome {
            text: text.to_string(),
            max_overflow_cells: None,
            limit_cells: None,
        };
    }

    let full_segments = segment_target_text(text, spans, is_rpgm);
    let hard_lines = split_segments_by_newline(&full_segments);

    let mut working_lines = Vec::new();
    let mut wrapping_stack: Vec<&'static str> = Vec::new();

    for hard_line in hard_lines {
        let tokens = scan_line_segments(&hard_line);
        let semantic_indent_required = continuation_indent
            && !wrapping_stack.is_empty()
            && continuation_indent_position(&tokens).is_some();
        let first_indent_cells = if semantic_indent_required {
            CONTINUATION_INDENT_CELLS
        } else {
            0
        };

        let wrapped = match max_cells {
            Some(limit) if line_width(&tokens) > limit.saturating_sub(first_indent_cells) => {
                wrap_line(
                    &tokens,
                    spans,
                    limit,
                    first_indent_cells,
                    &wrapping_stack,
                    continuation_indent,
                )
            }
            _ => vec![join_tokens(&tokens)],
        };

        for (index, line_str) in wrapped.into_iter().enumerate() {
            let segs = segment_target_text(&line_str, spans, is_rpgm);
            let line_tokens = scan_line_segments(&segs);
            update_wrapping_stack(&line_tokens, &mut wrapping_stack);
            working_lines.push(WorkingLine {
                text: line_str,
                automatically_generated_continuation: index > 0,
                semantic_indent_required: index == 0 && semantic_indent_required,
            });
        }
    }

    if continuation_indent {
        apply_continuation_indents(&mut working_lines, spans, is_rpgm);
    }

    let mut max_overflow_cells: Option<usize> = None;
    if let Some(limit) = max_cells {
        for line in &working_lines {
            let segs = segment_target_text(&line.text, spans, is_rpgm);
            let w = line_width(&scan_line_segments(&segs));
            if w > limit {
                max_overflow_cells = Some(max_overflow_cells.map_or(w, |cur| cur.max(w)));
            }
        }
    }

    let joined = working_lines
        .iter()
        .map(|l| l.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");

    LayoutOutcome {
        text: joined,
        max_overflow_cells,
        limit_cells: max_cells,
    }
}

struct WorkingLine {
    text: String,
    automatically_generated_continuation: bool,
    semantic_indent_required: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DisplayTokenKind {
    Control,
    Whitespace,
    NonBreakingWhitespace,
    Visible,
}

#[derive(Clone, Copy, Debug)]
struct DisplayToken<'a> {
    text: &'a str,
    kind: DisplayTokenKind,
    width_cells: usize,
}

fn split_segments_by_newline<'a>(segments: &[Segment<'a>]) -> Vec<Vec<Segment<'a>>> {
    let mut lines: Vec<Vec<Segment<'a>>> = vec![Vec::new()];
    for &seg in segments {
        match seg {
            Segment::Control(c) => {
                lines
                    .last_mut()
                    .expect("non-empty")
                    .push(Segment::Control(c));
            }
            Segment::Natural(s) => {
                let mut parts = s.split('\n');
                if let Some(first) = parts.next()
                    && !first.is_empty()
                {
                    lines
                        .last_mut()
                        .expect("non-empty")
                        .push(Segment::Natural(first));
                }
                for part in parts {
                    let mut next_line = Vec::new();
                    if !part.is_empty() {
                        next_line.push(Segment::Natural(part));
                    }
                    lines.push(next_line);
                }
            }
        }
    }
    lines
}

fn scan_line_segments<'a>(segments: &[Segment<'a>]) -> Vec<DisplayToken<'a>> {
    let mut tokens = Vec::new();
    for &seg in segments {
        match seg {
            Segment::Control(c) => {
                tokens.push(DisplayToken {
                    text: c,
                    kind: DisplayTokenKind::Control,
                    width_cells: 0,
                });
            }
            Segment::Natural(s) => {
                for grapheme in s.graphemes(true) {
                    if grapheme == "\t" || grapheme == "\u{2028}" || grapheme == "\u{2029}" {
                        let w = UnicodeWidthStr::width_cjk(grapheme);
                        tokens.push(DisplayToken {
                            text: grapheme,
                            kind: DisplayTokenKind::Whitespace,
                            width_cells: if grapheme == "\t" { w.max(1) } else { w },
                        });
                    } else if grapheme.chars().any(char::is_control) {
                        tokens.push(DisplayToken {
                            text: grapheme,
                            kind: DisplayTokenKind::Control,
                            width_cells: 0,
                        });
                    } else if grapheme.chars().all(char::is_whitespace) {
                        let kind = if grapheme
                            .chars()
                            .any(|c| matches!(c, '\u{00a0}' | '\u{202f}'))
                        {
                            DisplayTokenKind::NonBreakingWhitespace
                        } else {
                            DisplayTokenKind::Whitespace
                        };
                        tokens.push(DisplayToken {
                            text: grapheme,
                            kind,
                            width_cells: UnicodeWidthStr::width_cjk(grapheme),
                        });
                    } else {
                        tokens.push(DisplayToken {
                            text: grapheme,
                            kind: DisplayTokenKind::Visible,
                            width_cells: UnicodeWidthStr::width_cjk(grapheme),
                        });
                    }
                }
            }
        }
    }
    tokens
}

fn line_width(tokens: &[DisplayToken<'_>]) -> usize {
    tokens
        .iter()
        .fold(0usize, |acc, t| acc.saturating_add(t.width_cells))
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct BreakCandidate {
    head_end: usize,
    tail_start: usize,
    is_secondary: bool,
    after_control_penalty: usize,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct DpCost {
    overflow_excess_cells: usize,
    overflow_excess_sq: u128,
    secondary_breaks: usize,
    after_control_penalties: usize,
    overflow_lines: usize,
    total_lines: usize,
}

fn wrap_line(
    tokens: &[DisplayToken<'_>],
    spans: &[ProtectedSpan],
    max_cells: usize,
    first_indent_cells: usize,
    initial_stack: &[&'static str],
    reserve_continuation_indent: bool,
) -> Vec<String> {
    if tokens.is_empty() {
        return vec![String::new()];
    }

    let stack_nonempty_at = compute_stack_nonempty_positions(tokens, initial_stack);

    // Tier A: Primary safe breaks only, strict width <= limit and valid_output_range
    let primary_candidates = collect_primary_break_candidates(tokens);
    if let Some(lines) = solve_dp(
        tokens,
        &primary_candidates,
        max_cells,
        first_indent_cells,
        &stack_nonempty_at,
        reserve_continuation_indent,
        true,
    ) {
        return lines;
    }

    // Tier B + Tier C: Primary + Secondary soft breaks + graceful intact overflow
    let all_candidates = collect_all_break_candidates(tokens, &primary_candidates, spans);
    if let Some(lines) = solve_dp(
        tokens,
        &all_candidates,
        max_cells,
        first_indent_cells,
        &stack_nonempty_at,
        reserve_continuation_indent,
        false,
    ) {
        return lines;
    }

    // Absolute fallback if no valid_output_range break exists (e.g. solitary prohibited char)
    vec![join_tokens(tokens)]
}

fn solve_dp(
    tokens: &[DisplayToken<'_>],
    candidates: &[BreakCandidate],
    max_cells: usize,
    first_indent_cells: usize,
    stack_nonempty_at: &[bool],
    reserve_continuation_indent: bool,
    strict_limit: bool,
) -> Option<Vec<String>> {
    let mut prefix_width = Vec::with_capacity(tokens.len() + 1);
    prefix_width.push(0usize);
    for t in tokens {
        let prev = *prefix_width.last().expect("non-empty");
        prefix_width.push(prev.saturating_add(t.width_cells));
    }

    let mut first_visible_pos: Vec<Option<usize>> = vec![None; tokens.len() + 1];
    for i in (0..tokens.len()).rev() {
        first_visible_pos[i] = if tokens[i].kind == DisplayTokenKind::Visible {
            Some(i)
        } else {
            first_visible_pos[i + 1]
        };
    }

    let mut last_visible_pos: Vec<Option<usize>> = vec![None; tokens.len() + 1];
    for i in 0..tokens.len() {
        last_visible_pos[i + 1] = if tokens[i].kind == DisplayTokenKind::Visible {
            Some(i)
        } else {
            last_visible_pos[i]
        };
    }

    let valid_range = |start: usize, end: usize| -> bool {
        let Some(first_idx) = first_visible_pos[start] else {
            return false;
        };
        if first_idx >= end {
            return false;
        }
        let last_idx =
            last_visible_pos[end].expect("first_idx < end guarantees a visible token in range");
        let start_ok = start == 0 || !is_line_start_prohibited(tokens[first_idx].text);
        let end_ok = end == tokens.len() || !is_pair_opener(tokens[last_idx].text);
        start_ok && end_ok
    };

    let mut starts = Vec::with_capacity(candidates.len() + 1);
    starts.push(0);
    starts.extend(candidates.iter().map(|c| c.tail_start));
    starts.sort_unstable();
    starts.dedup();

    #[derive(Clone, Copy)]
    struct Decision {
        cost: DpCost,
        next: Option<BreakCandidate>,
    }

    let mut decisions: Vec<Option<Decision>> = vec![None; tokens.len() + 1];

    for &start in starts.iter().rev() {
        let indent_cells = if start == 0 {
            first_indent_cells
        } else if reserve_continuation_indent && stack_nonempty_at[start] {
            CONTINUATION_INDENT_CELLS
        } else {
            0
        };
        let limit = max_cells.saturating_sub(indent_cells);

        let mut best: Option<Decision> = None;

        // Option 1: emit start..tokens.len() as final line
        let rem_width = prefix_width[tokens.len()].saturating_sub(prefix_width[start]);
        let rem_valid = if strict_limit {
            rem_width <= limit && valid_range(start, tokens.len())
        } else {
            valid_range(start, tokens.len()) || start == 0
        };
        if rem_valid {
            let rem_excess = rem_width.saturating_sub(limit);
            let rem_excess_sq = (rem_excess as u128).saturating_mul(rem_excess as u128);
            best = Some(Decision {
                cost: DpCost {
                    overflow_excess_cells: rem_excess,
                    overflow_excess_sq: rem_excess_sq,
                    secondary_breaks: 0,
                    after_control_penalties: 0,
                    overflow_lines: usize::from(rem_width > limit),
                    total_lines: 1,
                },
                next: None,
            });
        }

        // Option 2: break at candidate (iterate in reverse so equal-cost ties prefer fuller earlier lines)
        let lo = candidates.partition_point(|c| c.head_end <= start);
        let hi = if strict_limit {
            lo + candidates[lo..].partition_point(|c| {
                prefix_width[c.head_end].saturating_sub(prefix_width[start]) <= limit
            })
        } else {
            candidates.len()
        };

        for &cand in candidates[lo..hi].iter().rev() {
            let head_width = prefix_width[cand.head_end].saturating_sub(prefix_width[start]);
            if !valid_range(start, cand.head_end) {
                continue;
            }
            let Some(tail_dec) = decisions[cand.tail_start] else {
                continue;
            };
            let head_excess = head_width.saturating_sub(limit);
            let head_excess_sq = (head_excess as u128).saturating_mul(head_excess as u128);
            let cand_cost = DpCost {
                overflow_excess_cells: head_excess
                    .saturating_add(tail_dec.cost.overflow_excess_cells),
                overflow_excess_sq: head_excess_sq.saturating_add(tail_dec.cost.overflow_excess_sq),
                secondary_breaks: usize::from(cand.is_secondary)
                    .saturating_add(tail_dec.cost.secondary_breaks),
                after_control_penalties: cand
                    .after_control_penalty
                    .saturating_add(tail_dec.cost.after_control_penalties),
                overflow_lines: usize::from(head_width > limit)
                    .saturating_add(tail_dec.cost.overflow_lines),
                total_lines: 1usize.saturating_add(tail_dec.cost.total_lines),
            };
            if best.is_none_or(|b| cand_cost < b.cost) {
                best = Some(Decision {
                    cost: cand_cost,
                    next: Some(cand),
                });
            }
        }

        decisions[start] = best;
    }

    let mut output = Vec::new();
    let mut start = 0usize;
    loop {
        let dec = decisions.get(start).copied().flatten()?;
        match dec.next {
            None => {
                output.push(join_tokens(&tokens[start..]));
                break;
            }
            Some(cand) => {
                output.push(join_tokens(&tokens[start..cand.head_end]));
                start = cand.tail_start;
            }
        }
    }
    Some(output)
}

fn compute_stack_nonempty_positions(
    tokens: &[DisplayToken<'_>],
    initial_stack: &[&'static str],
) -> Vec<bool> {
    let mut stack = initial_stack.to_vec();
    let mut nonempty = Vec::with_capacity(tokens.len() + 1);
    nonempty.push(!stack.is_empty());
    for token in tokens {
        if token.kind == DisplayTokenKind::Visible {
            if stack.last().is_some_and(|&closer| closer == token.text) {
                let _ = stack.pop();
            } else if let Some(closer) = pair_closer(token.text) {
                stack.push(closer);
            }
        }
        nonempty.push(!stack.is_empty());
    }
    nonempty
}

fn collect_primary_break_candidates(tokens: &[DisplayToken<'_>]) -> Vec<BreakCandidate> {
    let mut candidates = BTreeSet::new();
    let mut index = 0usize;
    while index < tokens.len() {
        if tokens[index].kind == DisplayTokenKind::Whitespace {
            let end = whitespace_run_end(tokens, index);
            if index > 0 && end < tokens.len() {
                candidates.insert(BreakCandidate {
                    head_end: index,
                    tail_start: end,
                    is_secondary: false,
                    after_control_penalty: 0,
                });
            }
            index = end;
            continue;
        }
        if is_break_punctuation(tokens, index) {
            let mut head_end = index + 1;
            while head_end < tokens.len() && is_pair_closer(tokens[head_end].text) {
                head_end += 1;
            }
            let tail_start = whitespace_run_end(tokens, head_end);
            if tail_start < tokens.len() {
                candidates.insert(BreakCandidate {
                    head_end,
                    tail_start,
                    is_secondary: false,
                    after_control_penalty: 0,
                });
            }
        }
        index += 1;
    }
    candidates.into_iter().collect()
}

fn collect_unambiguous_wrapper_closers(spans: &[ProtectedSpan]) -> BTreeSet<&str> {
    let mut open_originals = BTreeSet::new();
    for span in spans {
        if let ProtectedSpan::Wrapper { open_original, .. } = span
            && !open_original.is_empty()
        {
            open_originals.insert(open_original.as_str());
        }
    }
    let mut closers = BTreeSet::new();
    for span in spans {
        if let ProtectedSpan::Wrapper {
            open_original,
            close_original,
            ..
        } = span
            && !close_original.is_empty()
            && close_original != open_original
            && !open_originals.contains(close_original.as_str())
        {
            closers.insert(close_original.as_str());
        }
    }
    closers
}

fn control_run_contains_closer(
    tokens: &[DisplayToken<'_>],
    start: usize,
    wrapper_closers: &BTreeSet<&str>,
) -> bool {
    tokens[start..]
        .iter()
        .take_while(|t| t.kind == DisplayTokenKind::Control)
        .any(|t| wrapper_closers.contains(t.text))
}

fn collect_all_break_candidates(
    tokens: &[DisplayToken<'_>],
    primary: &[BreakCandidate],
    spans: &[ProtectedSpan],
) -> Vec<BreakCandidate> {
    let mut set: BTreeSet<BreakCandidate> = primary.iter().copied().collect();
    let mut is_primary_self = vec![false; tokens.len() + 1];
    for cand in primary {
        if cand.head_end == cand.tail_start && cand.head_end < is_primary_self.len() {
            is_primary_self[cand.head_end] = true;
        }
    }
    let scripts = CodePointMapData::<Script>::new();
    let wrapper_closers = collect_unambiguous_wrapper_closers(spans);

    for pos in 1..tokens.len() {
        if is_primary_self[pos] {
            continue;
        }

        let prev = tokens[pos - 1];
        let curr = tokens[pos];

        let at_control_boundary = (prev.kind == DisplayTokenKind::Control
            && curr.kind == DisplayTokenKind::Visible)
            || (prev.kind == DisplayTokenKind::Visible && curr.kind == DisplayTokenKind::Control);

        let at_cjk_ascii_boundary = prev.kind == DisplayTokenKind::Visible
            && curr.kind == DisplayTokenKind::Visible
            && ((is_cjk_grapheme(prev.text, &scripts) && is_ascii_alnum_grapheme(curr.text))
                || (is_ascii_alnum_grapheme(prev.text) && is_cjk_grapheme(curr.text, &scripts)));

        if at_control_boundary || at_cjk_ascii_boundary {
            let penalty = if at_control_boundary {
                if prev.kind == DisplayTokenKind::Control {
                    usize::from(!wrapper_closers.contains(prev.text))
                } else if control_run_contains_closer(tokens, pos, &wrapper_closers) {
                    1
                } else {
                    0
                }
            } else {
                0
            };
            set.insert(BreakCandidate {
                head_end: pos,
                tail_start: pos,
                is_secondary: true,
                after_control_penalty: penalty,
            });
        }
    }

    set.into_iter().collect()
}

fn is_cjk_grapheme(
    grapheme: &str,
    scripts: &icu_properties::CodePointMapDataBorrowed<'static, Script>,
) -> bool {
    let mut chars = grapheme.chars();
    let Some(ch) = chars.next() else {
        return false;
    };
    matches!(
        scripts.get(ch),
        Script::Han | Script::Hiragana | Script::Katakana | Script::Hangul
    )
}

fn is_ascii_alnum_grapheme(grapheme: &str) -> bool {
    grapheme.len() == 1 && grapheme.as_bytes()[0].is_ascii_alphanumeric()
}

fn whitespace_run_end(tokens: &[DisplayToken<'_>], start: usize) -> usize {
    let mut end = start;
    while end < tokens.len() && tokens[end].kind == DisplayTokenKind::Whitespace {
        end += 1;
    }
    end
}

fn is_break_punctuation(tokens: &[DisplayToken<'_>], index: usize) -> bool {
    let text = tokens[index].text;
    if matches!(text, "，" | "。" | "！" | "？" | "；" | "：" | "、" | "…") {
        return true;
    }
    matches!(text, "," | "." | "!" | "?" | ";" | ":")
        && tokens.get(index + 1).is_none_or(|next| {
            next.kind == DisplayTokenKind::Whitespace || is_pair_closer(next.text)
        })
}

fn is_line_start_prohibited(text: &str) -> bool {
    is_pair_closer(text)
        || matches!(
            text,
            "，" | "。"
                | "！"
                | "？"
                | "；"
                | "："
                | "、"
                | "…"
                | ","
                | "."
                | "!"
                | "?"
                | ";"
                | ":"
        )
}

fn is_pair_opener(text: &str) -> bool {
    pair_closer(text).is_some()
}

fn is_pair_closer(text: &str) -> bool {
    matches!(
        text,
        ")" | "」" | "』" | "”" | "）" | "】" | "》" | "〉" | "〕" | "］" | "｝"
    )
}

fn join_tokens(tokens: &[DisplayToken<'_>]) -> String {
    let cap: usize = tokens.iter().map(|t| t.text.len()).sum();
    let mut out = String::with_capacity(cap);
    for t in tokens {
        out.push_str(t.text);
    }
    out
}

fn apply_continuation_indents(lines: &mut [WorkingLine], spans: &[ProtectedSpan], is_rpgm: bool) {
    let mut wrapping_stack = Vec::new();
    for line in lines {
        let segs = segment_target_text(&line.text, spans, is_rpgm);
        let tokens = scan_line_segments(&segs);
        let insert_at = if (line.automatically_generated_continuation
            || line.semantic_indent_required)
            && !wrapping_stack.is_empty()
        {
            continuation_indent_position(&tokens)
        } else {
            None
        };
        if let Some(pos) = insert_at {
            line.text.insert_str(pos, FULLWIDTH_INDENT);
            let updated_segs = segment_target_text(&line.text, spans, is_rpgm);
            let updated_tokens = scan_line_segments(&updated_segs);
            update_wrapping_stack(&updated_tokens, &mut wrapping_stack);
        } else {
            update_wrapping_stack(&tokens, &mut wrapping_stack);
        }
    }
}

fn continuation_indent_position(tokens: &[DisplayToken<'_>]) -> Option<usize> {
    let mut insert_at = 0usize;
    let mut first_non_control = 0usize;
    while first_non_control < tokens.len()
        && tokens[first_non_control].kind == DisplayTokenKind::Control
    {
        insert_at += tokens[first_non_control].text.len();
        first_non_control += 1;
    }
    tokens
        .get(first_non_control)
        .is_some_and(|t| t.kind == DisplayTokenKind::Visible)
        .then_some(insert_at)
}

fn update_wrapping_stack(tokens: &[DisplayToken<'_>], stack: &mut Vec<&'static str>) {
    for token in tokens
        .iter()
        .filter(|t| t.kind == DisplayTokenKind::Visible)
    {
        if stack.last().is_some_and(|&closer| closer == token.text) {
            let _ = stack.pop();
            continue;
        }
        if let Some(closer) = pair_closer(token.text) {
            stack.push(closer);
        }
    }
}

fn pair_closer(opener: &str) -> Option<&'static str> {
    match opener {
        "(" => Some(")"),
        "「" => Some("」"),
        "『" => Some("』"),
        "“" => Some("”"),
        "（" => Some("）"),
        "【" => Some("】"),
        "《" => Some("》"),
        "〈" => Some("〉"),
        "〔" => Some("〕"),
        "［" => Some("］"),
        "｛" => Some("｝"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wraps_at_punctuation_and_indents_all_11_pairs() {
        let out = layout_text("「甲乙，丙丁」", &[], false, Some(4), true);
        assert_eq!(out.text, "「甲乙，\n　丙丁」");
        assert_eq!(out.max_overflow_cells, None);

        // Leading ellipsis at start=0 must not block safe break after comma
        let ellipsis_out = layout_text("……甲，乙丙", &[], false, Some(4), false);
        assert_eq!(ellipsis_out.text, "……甲，\n乙丙");
        assert_eq!(ellipsis_out.max_overflow_cells, None);

        for (open, close) in [
            ("(", ")"),
            ("「", "」"),
            ("『", "』"),
            ("“", "”"),
            ("（", "）"),
            ("【", "】"),
            ("《", "》"),
            ("〈", "〉"),
            ("〔", "〕"),
            ("［", "］"),
            ("｛", "｝"),
        ] {
            let src = format!("{open}甲\n乙{close}");
            let expected = format!("{open}甲\n　乙{close}");
            assert_eq!(layout_text(&src, &[], false, None, true).text, expected);
        }
    }

    #[test]
    fn treats_placeholders_and_rpgm_controls_as_zero_width() {
        let out = layout_text("「甲\n\\C[1]\\V[12]⟪v1⟫乙」", &[], true, Some(4), true);
        assert_eq!(out.text, "「甲\n\\C[1]\\V[12]⟪v1⟫　乙」");
        assert_eq!(out.max_overflow_cells, None);

        // Unknown backslash `\SE[2]` remains visible width when not covered by ProtectedSpan
        let unknown = layout_text("「甲\n\\SE[2]乙」", &[], true, None, true);
        assert_eq!(unknown.text, "「甲\n　\\SE[2]乙」");
    }

    #[test]
    fn skips_duplicate_leading_whitespace_and_respects_disabled_indent() {
        for ws in [" ", "　", "\u{00a0}"] {
            let text = format!("「甲\n{ws}乙」");
            assert_eq!(layout_text(&text, &[], false, None, true).text, text);
        }
        assert_eq!(
            layout_text("「甲\n乙」", &[], false, None, false).text,
            "「甲\n乙」"
        );
    }

    #[test]
    fn graceful_overflow_degradation_never_truncates() {
        // Tier B: CJK / ASCII boundary
        let cjk_ascii = layout_text("请打开ConfigMenu设置", &[], false, Some(6), false);
        assert_eq!(cjk_ascii.text, "请打开\nConfigMenu\n设置");
        assert_eq!(cjk_ascii.max_overflow_cells, None);

        // Tier B: Control boundary
        let ctrl = layout_text("前半段\\C[1]后半段", &[], true, Some(4), false);
        assert_eq!(ctrl.text, "前半段\n\\C[1]后半段");
        assert_eq!(ctrl.max_overflow_cells, None);

        // Tier C: Unbreakable long URL isolated intact with overflow telemetry
        let url_text = "请查看 https://example.com/very/long/url/without/breaks 说明";
        let overflow = layout_text(url_text, &[], false, Some(10), false);
        assert_eq!(
            overflow.text,
            "请查看\nhttps://example.com/very/long/url/without/breaks\n说明"
        );
        assert_eq!(overflow.max_overflow_cells, Some(48));
        assert_eq!(overflow.limit_cells, Some(20));
    }

    #[test]
    fn wraps_dense_long_line_over_5000_graphemes_with_unbreakable_tail() {
        let tail = "a".repeat(50);
        let input = format!("{}{tail}", "甲，".repeat(3000));
        let out = layout_text(&input, &[], false, Some(20), false);
        assert_eq!(out.limit_cells, Some(40));
        assert_eq!(out.max_overflow_cells, Some(50));
        assert_eq!(out.text.replace('\n', ""), input);
        assert!(out.text.ends_with(&format!("\n{tail}")));
    }

    #[test]
    fn wraps_multi_clause_overflow_with_and_without_u3000() {
        let with_indent = layout_text(
            "「这是一段很长的对话，需要自动换行处理。」",
            &[],
            false,
            Some(8),
            true,
        );
        assert_eq!(
            with_indent.text,
            "「这是一段很长的对话，\n　需要自动换行处理。」"
        );
        assert_eq!(with_indent.max_overflow_cells, Some(22));
        assert_eq!(with_indent.limit_cells, Some(16));

        let without_indent = layout_text(
            "「这是一段很长的对话，需要自动换行处理。」",
            &[],
            false,
            Some(8),
            false,
        );
        assert_eq!(
            without_indent.text,
            "「这是一段很长的对话，\n需要自动换行处理。」"
        );
        assert_eq!(without_indent.max_overflow_cells, Some(22));
        assert_eq!(without_indent.limit_cells, Some(16));

        let plain = layout_text(
            "第一句很长的话，第二句继续接上。",
            &[],
            false,
            Some(6),
            true,
        );
        assert_eq!(plain.text, "第一句很长的话，\n第二句继续接上。");
        assert_eq!(plain.max_overflow_cells, Some(16));
        assert_eq!(plain.limit_cells, Some(12));
    }

    #[test]
    fn isolates_oversized_ascii_token_at_cjk_ascii_and_control_boundaries() {
        let out = layout_text("请打开这里LongAsciiToken在这里", &[], false, Some(6), false);
        assert_eq!(out.text, "请打开这里\nLongAsciiToken\n在这里");
        assert_eq!(out.max_overflow_cells, Some(14));
        assert_eq!(out.limit_cells, Some(12));

        let with_ctrl = layout_text("请打开\\C[1]LongAsciiToken", &[], true, Some(6), false);
        assert_eq!(with_ctrl.text, "请打开\n\\C[1]LongAsciiToken");
        assert_eq!(with_ctrl.max_overflow_cells, Some(14));
    }

    #[test]
    fn prefers_breaking_after_asymmetric_wrapper_close_and_keeps_symmetric_control_rule() {
        let text = "「\\V[1]和<tag>魔法</tag>的非常长的说明文字在这里需要自动换行。」";
        let v_start = text.find("\\V[1]").unwrap();
        let tag_start = text.find("<tag>").unwrap();
        let tag_end = text.find("</tag>").unwrap() + "</tag>".len();
        let spans = vec![
            ProtectedSpan::Opaque {
                token: "⟪v1⟫".into(),
                original: "\\V[1]".into(),
                start_byte: v_start,
                end_byte: v_start + "\\V[1]".len(),
            },
            ProtectedSpan::Wrapper {
                open_token: "⟪w1⟫".into(),
                close_token: "⟪/w1⟫".into(),
                open_original: "<tag>".into(),
                close_original: "</tag>".into(),
                start_byte: tag_start,
                end_byte: tag_end,
            },
        ];

        let out = layout_text(text, &spans, true, Some(12), true);
        let lines: Vec<&str> = out.text.lines().collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0], "「\\V[1]和<tag>魔法</tag>");
        assert!(lines[1].starts_with('　'));
        assert_eq!(lines[1], "　的非常长的说明文字在这里需要自动换行。」");

        // Symmetric delimiter (`open_original == close_original`) is NOT treated as an unambiguous closer
        let sym_text = "「*魔法*的非常长的说明文字在这里需要自动换行。」";
        let sym_start = sym_text.find('*').unwrap();
        let sym_end = sym_text.rfind('*').unwrap() + 1;
        let sym_spans = vec![ProtectedSpan::Wrapper {
            open_token: "⟪w1⟫".into(),
            close_token: "⟪/w1⟫".into(),
            open_original: "*".into(),
            close_original: "*".into(),
            start_byte: sym_start,
            end_byte: sym_end,
        }];
        let sym_out = layout_text(sym_text, &sym_spans, false, Some(12), true);
        let sym_lines: Vec<&str> = sym_out.text.lines().collect();
        assert_eq!(sym_lines.len(), 2);
        assert_eq!(sym_lines[0], "「*魔法");
        assert_eq!(sym_lines[1], "*　的非常长的说明文字在这里需要自动换行。」");
    }

    #[test]
    fn keeps_nested_and_opaque_adjacent_asymmetric_wrapper_closers_on_line_1() {
        // Nested asymmetric wrappers: </ruby></tag> must stay on line 1 with penalty 0
        let nested = "「和<tag><ruby>魔法</ruby></tag>的非常长的说明文字在这里需要自动换行。」";
        let tag_start = nested.find("<tag>").unwrap();
        let tag_end = nested.find("</tag>").unwrap() + "</tag>".len();
        let ruby_start = nested.find("<ruby>").unwrap();
        let ruby_end = nested.find("</ruby>").unwrap() + "</ruby>".len();
        let nested_spans = vec![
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
        ];
        let nested_out = layout_text(nested, &nested_spans, false, Some(12), true);
        let nested_lines: Vec<&str> = nested_out.text.lines().collect();
        assert_eq!(
            nested_lines,
            vec![
                "「和<tag><ruby>魔法</ruby></tag>",
                "　的非常长的说明文字在这里需要自动换行。」",
            ]
        );

        // Asymmetric closer immediately preceding opaque token \V[1]
        let adj_opaque = "「和<tag>魔法</tag>\\V[1]的非常长的说明文字在这里需要自动换行。」";
        let adj_tag_start = adj_opaque.find("<tag>").unwrap();
        let adj_tag_end = adj_opaque.find("</tag>").unwrap() + "</tag>".len();
        let adj_v_start = adj_opaque.find("\\V[1]").unwrap();
        let adj_spans = vec![
            ProtectedSpan::Wrapper {
                open_token: "⟪w1⟫".into(),
                close_token: "⟪/w1⟫".into(),
                open_original: "<tag>".into(),
                close_original: "</tag>".into(),
                start_byte: adj_tag_start,
                end_byte: adj_tag_end,
            },
            ProtectedSpan::Opaque {
                token: "⟪v1⟫".into(),
                original: "\\V[1]".into(),
                start_byte: adj_v_start,
                end_byte: adj_v_start + "\\V[1]".len(),
            },
        ];
        let adj_out = layout_text(adj_opaque, &adj_spans, false, Some(12), true);
        let adj_lines: Vec<&str> = adj_out.text.lines().collect();
        assert_eq!(
            adj_lines,
            vec![
                "「和<tag>魔法</tag>\\V[1]",
                "　的非常长的说明文字在这里需要自动换行。」",
            ]
        );

        // Opaque/RPGM control immediately preceding asymmetric wrapper (\C[1]<tag>...</tag>)
        let lead_ctrl = "「和\\C[1]<tag>魔法</tag>的非常长的说明文字在这里需要自动换行。」";
        let lead_c_start = lead_ctrl.find("\\C[1]").unwrap();
        let lead_tag_start = lead_ctrl.find("<tag>").unwrap();
        let lead_tag_end = lead_ctrl.find("</tag>").unwrap() + "</tag>".len();
        let lead_spans = vec![
            ProtectedSpan::Opaque {
                token: "⟪c1⟫".into(),
                original: "\\C[1]".into(),
                start_byte: lead_c_start,
                end_byte: lead_c_start + "\\C[1]".len(),
            },
            ProtectedSpan::Wrapper {
                open_token: "⟪w1⟫".into(),
                close_token: "⟪/w1⟫".into(),
                open_original: "<tag>".into(),
                close_original: "</tag>".into(),
                start_byte: lead_tag_start,
                end_byte: lead_tag_end,
            },
        ];
        let lead_out = layout_text(lead_ctrl, &lead_spans, true, Some(12), true);
        let lead_lines: Vec<&str> = lead_out.text.lines().collect();
        assert_eq!(
            lead_lines,
            vec![
                "「和\\C[1]<tag>魔法</tag>",
                "　的非常长的说明文字在这里需要自动换行。」",
            ]
        );

        // Control preceding closer AND opaque following closer (<tag>魔法\C[1]</tag>\V[1])
        let inner_ctrl = "「和<tag>魔法\\C[1]</tag>\\V[1]的非常长的说明文字在这里需要自动换行。」";
        let ic_tag_start = inner_ctrl.find("<tag>").unwrap();
        let ic_tag_end = inner_ctrl.find("</tag>").unwrap() + "</tag>".len();
        let ic_c_start = inner_ctrl.find("\\C[1]").unwrap();
        let ic_v_start = inner_ctrl.find("\\V[1]").unwrap();
        let ic_spans = vec![
            ProtectedSpan::Wrapper {
                open_token: "⟪w1⟫".into(),
                close_token: "⟪/w1⟫".into(),
                open_original: "<tag>".into(),
                close_original: "</tag>".into(),
                start_byte: ic_tag_start,
                end_byte: ic_tag_end,
            },
            ProtectedSpan::Opaque {
                token: "⟪c1⟫".into(),
                original: "\\C[1]".into(),
                start_byte: ic_c_start,
                end_byte: ic_c_start + "\\C[1]".len(),
            },
            ProtectedSpan::Opaque {
                token: "⟪v1⟫".into(),
                original: "\\V[1]".into(),
                start_byte: ic_v_start,
                end_byte: ic_v_start + "\\V[1]".len(),
            },
        ];
        let ic_out = layout_text(inner_ctrl, &ic_spans, true, Some(12), true);
        let ic_lines: Vec<&str> = ic_out.text.lines().collect();
        assert_eq!(
            ic_lines,
            vec![
                "「和<tag>魔法\\C[1]</tag>\\V[1]",
                "　的非常长的说明文字在这里需要自动换行。」",
            ]
        );
    }

    #[test]
    fn balances_peak_overflow_using_excess_squared_and_handles_width_1_with_indent() {
        let narrow = layout_text("「甲，乙」", &[], false, Some(1), true);
        assert_eq!(narrow.text, "「甲，\n　乙」");
        assert_eq!(narrow.max_overflow_cells, Some(6));
        assert_eq!(narrow.limit_cells, Some(2));

        // All candidate splits tie on linear overflow_excess_cells (16), while
        // overflow_excess_sq (88 < 136 < 256) uniquely selects the balanced 3-line split.
        let balanced = layout_text("「甲乙丙，丁，戊己」", &[], false, Some(1), true);
        assert_eq!(balanced.text, "「甲乙丙，\n　丁，\n　戊己」");
        assert_eq!(balanced.max_overflow_cells, Some(10));
        assert_eq!(balanced.limit_cells, Some(2));
    }
}

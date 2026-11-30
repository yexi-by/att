use icu_properties::props::{
    BidiMirroringGlyph, BidiPairedBracketType, GeneralCategory, GeneralCategoryGroup,
    QuotationMark, WordBreak,
};
use icu_properties::{
    CodePointMapData, CodePointMapDataBorrowed, CodePointSetData, CodePointSetDataBorrowed,
};
use unicode_normalization::UnicodeNormalization;

use super::protected::{Segment, segment_source_text, segment_target_text};
use crate::ir::ProtectedSpan;

const MAX_LCS_MATRIX_CELLS: usize = 4_000_000;

/// Idempotent punctuation & paired-delimiter repair guided by source text.
/// Preserves valid localized punctuation and never mutates placeholders or control codes.
pub fn repair_symbols(
    source_text: &str,
    translated_text: &str,
    spans: &[ProtectedSpan],
    is_rpgm: bool,
) -> String {
    let source_segments = segment_source_text(source_text, spans, is_rpgm);
    let target_segments = segment_target_text(translated_text, spans, is_rpgm);

    let classifier = SymbolClassifier::new();
    let source_symbols = collect_symbols(&source_segments, &classifier);
    let target_symbols = collect_symbols(&target_segments, &classifier);
    if source_symbols.opaque_boundaries != target_symbols.opaque_boundaries {
        return translated_text.to_string();
    }

    let Some(first) = build_plan(&source_symbols.occurrences, &target_symbols.occurrences) else {
        return translated_text.to_string();
    };
    if first.is_empty() {
        return translated_text.to_string();
    }

    let repaired_segments_owned = apply_replacements(&target_segments, &first);
    let repaired_segments: Vec<Segment<'_>> = repaired_segments_owned
        .iter()
        .map(|seg| match seg {
            OwnedSegment::Natural(s) => Segment::Natural(s.as_str()),
            OwnedSegment::Control(s) => Segment::Control(s.as_str()),
        })
        .collect();

    if !repair_preserves_text_shape(&target_segments, &repaired_segments, &classifier) {
        return translated_text.to_string();
    }

    // Verify idempotency
    let repaired_symbols = collect_symbols(&repaired_segments, &classifier);
    let Some(second) = build_plan(&source_symbols.occurrences, &repaired_symbols.occurrences)
    else {
        return translated_text.to_string();
    };
    if !second.is_empty() {
        return translated_text.to_string();
    }

    let mut out = String::with_capacity(translated_text.len());
    for seg in repaired_segments {
        match seg {
            Segment::Natural(s) | Segment::Control(s) => out.push_str(s),
        }
    }
    out
}

#[derive(Clone, Debug)]
struct CharacterReplacement {
    segment_index: usize,
    byte_offset: usize,
    old_char: char,
    new_char: char,
}

enum OwnedSegment {
    Natural(String),
    Control(String),
}

fn apply_replacements(
    segments: &[Segment<'_>],
    replacements: &[CharacterReplacement],
) -> Vec<OwnedSegment> {
    let mut out = Vec::with_capacity(segments.len());
    let mut rep_idx = 0usize;

    for (seg_idx, seg) in segments.iter().enumerate() {
        match seg {
            Segment::Control(s) => {
                out.push(OwnedSegment::Control((*s).to_string()));
            }
            Segment::Natural(s) => {
                let mut buf = String::with_capacity(s.len());
                let mut cursor = 0usize;
                while rep_idx < replacements.len() && replacements[rep_idx].segment_index == seg_idx
                {
                    let rep = &replacements[rep_idx];
                    if rep.byte_offset >= cursor && rep.byte_offset < s.len() {
                        buf.push_str(&s[cursor..rep.byte_offset]);
                        buf.push(rep.new_char);
                        cursor = rep.byte_offset + rep.old_char.len_utf8();
                    }
                    rep_idx += 1;
                }
                buf.push_str(&s[cursor..]);
                out.push(OwnedSegment::Natural(buf));
            }
        }
    }
    out
}

fn repair_preserves_text_shape(
    original: &[Segment<'_>],
    repaired: &[Segment<'_>],
    classifier: &SymbolClassifier,
) -> bool {
    if original.len() != repaired.len() {
        return false;
    }
    for (orig_seg, rep_seg) in original.iter().zip(repaired.iter()) {
        match (orig_seg, rep_seg) {
            (Segment::Control(a), Segment::Control(b)) => {
                if a != b {
                    return false;
                }
            }
            (Segment::Natural(orig), Segment::Natural(rep)) => {
                let mut orig_chars = orig.chars().peekable();
                let mut rep_chars = rep.chars().peekable();
                let mut orig_prev = None;
                let mut rep_prev = None;
                loop {
                    match (orig_chars.next(), rep_chars.next()) {
                        (Some(before), Some(after)) => {
                            if before != after {
                                let orig_next = orig_chars.peek().copied();
                                let rep_next = rep_chars.peek().copied();
                                if classifier.classify(before, orig_prev, orig_next).is_none()
                                    || classifier.classify(after, rep_prev, rep_next).is_none()
                                {
                                    return false;
                                }
                            }
                            orig_prev = Some(before);
                            rep_prev = Some(after);
                        }
                        (None, None) => break,
                        _ => return false,
                    }
                }
            }
            _ => return false,
        }
    }
    true
}

struct CollectedSymbols {
    occurrences: Vec<SymbolOccurrence>,
    opaque_boundaries: usize,
}

fn collect_symbols(segments: &[Segment<'_>], classifier: &SymbolClassifier) -> CollectedSymbols {
    let mut occurrences = Vec::new();
    let mut region = 0usize;

    for (segment_index, seg) in segments.iter().enumerate() {
        match seg {
            Segment::Control(_) => {
                region += 1;
            }
            Segment::Natural(text) => {
                let mut chars = text.char_indices().peekable();
                let mut prev = None;
                while let Some((byte_offset, ch)) = chars.next() {
                    let next = chars.peek().map(|&(_, c)| c);
                    if let Some(classification) = classifier.classify(ch, prev, next) {
                        occurrences.push(SymbolOccurrence {
                            segment_index,
                            region,
                            byte_offset,
                            character: ch,
                            family: classification.family,
                            structure: classification.structure,
                            structural_role: None,
                            structural_pair: None,
                            well_formed_pair: false,
                        });
                    }
                    prev = Some(ch);
                }
            }
        }
    }

    assign_structural_topology(&mut occurrences);
    CollectedSymbols {
        occurrences,
        opaque_boundaries: region,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct SymbolOccurrence {
    segment_index: usize,
    region: usize,
    byte_offset: usize,
    character: char,
    family: SymbolFamily,
    structure: Option<StructuralDescriptor>,
    structural_role: Option<StructuralRole>,
    structural_pair: Option<usize>,
    well_formed_pair: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct SymbolClassification {
    family: SymbolFamily,
    structure: Option<StructuralDescriptor>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SymbolFamily {
    Quote,
    Bracket,
    WordApostrophe,
    Comma,
    Period,
    Colon,
    Semicolon,
    QuestionMark,
    ExclamationMark,
    Ellipsis,
    Dash,
    ForwardSlash,
    Backslash,
    Exact(char),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct StructuralDescriptor {
    kind: StructuralKind,
    raw_role: RawStructuralRole,
    bracket_pair: Option<BracketPair>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum StructuralKind {
    Quote,
    Bracket,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RawStructuralRole {
    Open,
    Close,
    Flexible,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum StructuralRole {
    Open,
    Close,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct BracketPair {
    opening: char,
    closing: char,
}

struct SymbolClassifier {
    categories: CodePointMapDataBorrowed<'static, GeneralCategory>,
    quotation_marks: CodePointSetDataBorrowed<'static>,
    bidi_mirroring: CodePointMapDataBorrowed<'static, BidiMirroringGlyph>,
    word_breaks: CodePointMapDataBorrowed<'static, WordBreak>,
}

impl SymbolClassifier {
    fn new() -> Self {
        Self {
            categories: CodePointMapData::new(),
            quotation_marks: CodePointSetData::new::<QuotationMark>(),
            bidi_mirroring: CodePointMapData::new(),
            word_breaks: CodePointMapData::new(),
        }
    }

    fn classify(
        &self,
        ch: char,
        previous: Option<char>,
        next: Option<char>,
    ) -> Option<SymbolClassification> {
        let category = self.categories.get(ch);
        let compat_ascii = compatibility_ascii_punctuation(ch);
        let normalized = compat_ascii.unwrap_or(ch);
        let is_candidate = ch.is_ascii_punctuation()
            || GeneralCategoryGroup::Punctuation.contains(category)
            || compat_ascii.is_some();
        if !is_candidate {
            return None;
        }

        if is_word_apostrophe(ch, compat_ascii, previous, next, &self.word_breaks) {
            return Some(SymbolClassification {
                family: SymbolFamily::WordApostrophe,
                structure: None,
            });
        }

        let quotation_char = if self.quotation_marks.contains(ch) {
            Some(ch)
        } else if normalized != ch && self.quotation_marks.contains(normalized) {
            Some(normalized)
        } else {
            None
        };
        if let Some(qchar) = quotation_char {
            return Some(SymbolClassification {
                family: SymbolFamily::Quote,
                structure: Some(StructuralDescriptor {
                    kind: StructuralKind::Quote,
                    raw_role: quote_role(self.categories.get(qchar)),
                    bracket_pair: None,
                }),
            });
        }

        if let Some((role, pair)) = self.classify_bracket(ch, normalized) {
            return Some(SymbolClassification {
                family: SymbolFamily::Bracket,
                structure: Some(StructuralDescriptor {
                    kind: StructuralKind::Bracket,
                    raw_role: role,
                    bracket_pair: Some(pair),
                }),
            });
        }

        let family = match normalized {
            ',' => SymbolFamily::Comma,
            '.' => SymbolFamily::Period,
            ':' => SymbolFamily::Colon,
            ';' => SymbolFamily::Semicolon,
            '?' => SymbolFamily::QuestionMark,
            '!' => SymbolFamily::ExclamationMark,
            '-' => SymbolFamily::Dash,
            '/' => SymbolFamily::ForwardSlash,
            '\\' => SymbolFamily::Backslash,
            _ if is_comma(ch) => SymbolFamily::Comma,
            _ if is_period(ch) => SymbolFamily::Period,
            _ if is_colon(ch) => SymbolFamily::Colon,
            _ if is_semicolon(ch) => SymbolFamily::Semicolon,
            _ if is_question_mark(ch) => SymbolFamily::QuestionMark,
            _ if is_exclamation_mark(ch) => SymbolFamily::ExclamationMark,
            _ if is_ellipsis(ch) => SymbolFamily::Ellipsis,
            _ if category == GeneralCategory::DashPunctuation => SymbolFamily::Dash,
            _ => SymbolFamily::Exact(normalized),
        };
        Some(SymbolClassification {
            family,
            structure: None,
        })
    }

    fn classify_bracket(
        &self,
        ch: char,
        normalized: char,
    ) -> Option<(RawStructuralRole, BracketPair)> {
        for (idx, bracket_char) in [ch, normalized].into_iter().enumerate() {
            if idx == 1 && normalized == ch {
                continue;
            }
            let bidi = self.bidi_mirroring.get(bracket_char);
            let role = match bidi.paired_bracket_type {
                BidiPairedBracketType::Open => RawStructuralRole::Open,
                BidiPairedBracketType::Close => RawStructuralRole::Close,
                _ => continue,
            };
            let Some(paired) = bidi.mirroring_glyph else {
                continue;
            };
            let canon_ch = compatibility_ascii_punctuation(bracket_char).unwrap_or(bracket_char);
            let canon_paired = compatibility_ascii_punctuation(paired).unwrap_or(paired);
            let pair = match role {
                RawStructuralRole::Open => BracketPair {
                    opening: canon_ch,
                    closing: canon_paired,
                },
                RawStructuralRole::Close => BracketPair {
                    opening: canon_paired,
                    closing: canon_ch,
                },
                RawStructuralRole::Flexible => unreachable!(),
            };
            return Some((role, pair));
        }
        None
    }
}

fn compatibility_ascii_punctuation(ch: char) -> Option<char> {
    let mut encoded = [0u8; 4];
    let mut norm = ch.encode_utf8(&mut encoded).nfkc();
    let first = norm.next()?;
    if norm.next().is_none() && first.is_ascii_punctuation() {
        Some(first)
    } else {
        None
    }
}

fn is_word_apostrophe(
    ch: char,
    compat_ascii: Option<char>,
    prev: Option<char>,
    next: Option<char>,
    word_breaks: &CodePointMapDataBorrowed<'static, WordBreak>,
) -> bool {
    (compat_ascii == Some('\'') || matches!(ch, '\'' | '\u{2019}' | '\u{02bc}'))
        && prev.is_some_and(|c| is_apostrophe_word_letter(word_breaks.get(c)))
        && next.is_some_and(|c| is_apostrophe_word_letter(word_breaks.get(c)))
}

fn is_apostrophe_word_letter(wb: WordBreak) -> bool {
    matches!(wb, WordBreak::ALetter | WordBreak::HebrewLetter)
}

fn quote_role(category: GeneralCategory) -> RawStructuralRole {
    match category {
        GeneralCategory::InitialPunctuation | GeneralCategory::OpenPunctuation => {
            RawStructuralRole::Open
        }
        GeneralCategory::FinalPunctuation | GeneralCategory::ClosePunctuation => {
            RawStructuralRole::Close
        }
        _ => RawStructuralRole::Flexible,
    }
}

fn is_comma(ch: char) -> bool {
    matches!(
        ch,
        '\u{055d}'
            | '\u{060c}'
            | '\u{07f8}'
            | '\u{1363}'
            | '\u{1802}'
            | '\u{1808}'
            | '\u{2e32}'
            | '\u{2e34}'
            | '\u{2e41}'
            | '\u{2e4c}'
            | '\u{3001}'
            | '\u{a4fe}'
            | '\u{a60d}'
            | '\u{a6f5}'
            | '\u{fe10}'
            | '\u{fe11}'
            | '\u{ff64}'
            | '\u{1144d}'
            | '\u{16e97}'
            | '\u{1da87}'
    )
}

fn is_period(ch: char) -> bool {
    matches!(
        ch,
        '\u{0589}'
            | '\u{06d4}'
            | '\u{0701}'
            | '\u{0702}'
            | '\u{1362}'
            | '\u{166e}'
            | '\u{1803}'
            | '\u{1809}'
            | '\u{2cf9}'
            | '\u{2cfe}'
            | '\u{2e3c}'
            | '\u{3002}'
            | '\u{a4ff}'
            | '\u{a60e}'
            | '\u{a6f3}'
            | '\u{fe12}'
            | '\u{ff61}'
            | '\u{16af5}'
            | '\u{16e98}'
            | '\u{1bc9f}'
            | '\u{1da88}'
    )
}

fn is_colon(ch: char) -> bool {
    matches!(
        ch,
        '\u{0703}'
            | '\u{0704}'
            | '\u{0705}'
            | '\u{0706}'
            | '\u{0707}'
            | '\u{0708}'
            | '\u{0709}'
            | '\u{1365}'
            | '\u{1366}'
            | '\u{1804}'
            | '\u{a6f4}'
            | '\u{fe13}'
            | '\u{fe55}'
            | '\u{12471}'
            | '\u{12472}'
            | '\u{1da8a}'
    )
}

fn is_semicolon(ch: char) -> bool {
    matches!(
        ch,
        '\u{061b}'
            | '\u{1364}'
            | '\u{204f}'
            | '\u{2e35}'
            | '\u{a6f6}'
            | '\u{fe14}'
            | '\u{fe54}'
            | '\u{1da89}'
    )
}

fn is_question_mark(ch: char) -> bool {
    matches!(
        ch,
        '\u{00bf}'
            | '\u{055e}'
            | '\u{061f}'
            | '\u{1367}'
            | '\u{1945}'
            | '\u{2cfa}'
            | '\u{2cfb}'
            | '\u{2e2e}'
            | '\u{2e54}'
            | '\u{a60f}'
            | '\u{a6f7}'
            | '\u{fe16}'
            | '\u{fe56}'
            | '\u{11143}'
            | '\u{1e95f}'
    )
}

fn is_exclamation_mark(ch: char) -> bool {
    matches!(
        ch,
        '\u{00a1}'
            | '\u{055c}'
            | '\u{07f9}'
            | '\u{1944}'
            | '\u{2e53}'
            | '\u{fe15}'
            | '\u{fe57}'
            | '\u{1e95e}'
    )
}

fn is_ellipsis(ch: char) -> bool {
    matches!(ch, '\u{1801}' | '\u{2026}' | '\u{fe19}')
}

#[derive(Clone, Copy)]
struct StructuralStackEntry {
    kind: StructuralKind,
    bracket_pair: Option<BracketPair>,
    symmetric_quote: Option<char>,
    occurrence_index: usize,
}

fn assign_structural_topology(occurrences: &mut [SymbolOccurrence]) {
    let mut stack = Vec::<StructuralStackEntry>::new();
    let mut next_pair_index = 0usize;
    let mut closed_pairs = Vec::<(usize, usize, StructuralKind)>::new();

    for idx in 0..occurrences.len() {
        let occ = occurrences[idx];
        let Some(structure) = occ.structure else {
            continue;
        };
        let role = match (structure.kind, structure.raw_role) {
            (StructuralKind::Quote, RawStructuralRole::Open) => StructuralRole::Open,
            (StructuralKind::Quote, RawStructuralRole::Close) => {
                if let Some(opened) = stack.pop_if(|e| e.kind == StructuralKind::Quote) {
                    assign_structural_pair(
                        occurrences,
                        opened.occurrence_index,
                        idx,
                        &mut next_pair_index,
                    );
                    closed_pairs.push((opened.occurrence_index, idx, StructuralKind::Quote));
                }
                StructuralRole::Close
            }
            (StructuralKind::Quote, RawStructuralRole::Flexible) => {
                if let Some(opened) = stack.pop_if(|e| {
                    e.kind == StructuralKind::Quote && e.symmetric_quote == Some(occ.character)
                }) {
                    assign_structural_pair(
                        occurrences,
                        opened.occurrence_index,
                        idx,
                        &mut next_pair_index,
                    );
                    closed_pairs.push((opened.occurrence_index, idx, StructuralKind::Quote));
                    StructuralRole::Close
                } else {
                    StructuralRole::Open
                }
            }
            (StructuralKind::Bracket, RawStructuralRole::Open) => StructuralRole::Open,
            (StructuralKind::Bracket, RawStructuralRole::Close) => {
                if let Some(opened) = stack.pop_if(|e| {
                    e.kind == StructuralKind::Bracket && e.bracket_pair == structure.bracket_pair
                }) {
                    assign_structural_pair(
                        occurrences,
                        opened.occurrence_index,
                        idx,
                        &mut next_pair_index,
                    );
                    closed_pairs.push((opened.occurrence_index, idx, StructuralKind::Bracket));
                }
                StructuralRole::Close
            }
            (StructuralKind::Bracket, RawStructuralRole::Flexible) => continue,
        };

        occurrences[idx].structural_role = Some(role);
        if role == StructuralRole::Open {
            stack.push(StructuralStackEntry {
                kind: structure.kind,
                bracket_pair: structure.bracket_pair,
                symmetric_quote: (structure.kind == StructuralKind::Quote
                    && structure.raw_role == RawStructuralRole::Flexible)
                    .then_some(occ.character),
                occurrence_index: idx,
            });
        }
    }

    // Invariant A: post-order validation — a pair remains well-formed only if every
    // same-kind occurrence strictly inside it is also well-formed.
    for (open_idx, close_idx, kind) in closed_pairs {
        if !occurrences[open_idx].well_formed_pair {
            continue;
        }
        let encloses_ill_formed_same_kind = occurrences[open_idx + 1..close_idx]
            .iter()
            .any(|occ| occ.structure.is_some_and(|s| s.kind == kind) && !occ.well_formed_pair);
        if encloses_ill_formed_same_kind {
            occurrences[open_idx].well_formed_pair = false;
            occurrences[close_idx].well_formed_pair = false;
        }
    }
}

fn assign_structural_pair(
    occurrences: &mut [SymbolOccurrence],
    open_index: usize,
    close_index: usize,
    next_pair_index: &mut usize,
) {
    let well_formed = delimiters_form_pair(occurrences[open_index], occurrences[close_index]);
    let pair_index = *next_pair_index;
    *next_pair_index += 1;
    occurrences[open_index].structural_pair = Some(pair_index);
    occurrences[close_index].structural_pair = Some(pair_index);
    occurrences[open_index].well_formed_pair = well_formed;
    occurrences[close_index].well_formed_pair = well_formed;
}

fn delimiters_form_pair(opening: SymbolOccurrence, closing: SymbolOccurrence) -> bool {
    let (Some(open), Some(close)) = (opening.structure, closing.structure) else {
        return false;
    };
    if open.kind != close.kind {
        return false;
    }
    match open.kind {
        StructuralKind::Bracket => {
            open.raw_role == RawStructuralRole::Open
                && close.raw_role == RawStructuralRole::Close
                && open.bracket_pair == close.bracket_pair
        }
        StructuralKind::Quote => {
            let open_ch =
                compatibility_ascii_punctuation(opening.character).unwrap_or(opening.character);
            let close_ch =
                compatibility_ascii_punctuation(closing.character).unwrap_or(closing.character);
            (open.raw_role == RawStructuralRole::Flexible
                && close.raw_role == RawStructuralRole::Flexible
                && open_ch == close_ch)
                || matches!(
                    (open_ch, close_ch),
                    ('“', '”')
                        | ('‘', '’')
                        | ('「', '」')
                        | ('『', '』')
                        | ('«', '»')
                        | ('‹', '›')
                        | ('〝', '〞' | '〟')
                )
        }
    }
}

fn build_plan(
    source_symbols: &[SymbolOccurrence],
    target_symbols: &[SymbolOccurrence],
) -> Option<Vec<CharacterReplacement>> {
    let forced = forced_matches(source_symbols, target_symbols)?;
    let confirmed = structurally_confirmed_matches(source_symbols, target_symbols, forced);

    let mut replacements = Vec::new();
    for (src_idx, tgt_idx) in confirmed {
        let src = source_symbols[src_idx];
        let tgt = target_symbols[tgt_idx];
        if src.character != tgt.character
            && matches!(
                src.family,
                SymbolFamily::Quote
                    | SymbolFamily::Bracket
                    | SymbolFamily::ForwardSlash
                    | SymbolFamily::Backslash
                    | SymbolFamily::Exact(_)
            )
        {
            if replacements
                .last()
                .is_some_and(|prev: &CharacterReplacement| {
                    (prev.segment_index, prev.byte_offset) >= (tgt.segment_index, tgt.byte_offset)
                })
            {
                return None;
            }
            replacements.push(CharacterReplacement {
                segment_index: tgt.segment_index,
                byte_offset: tgt.byte_offset,
                old_char: tgt.character,
                new_char: src.character,
            });
        }
    }
    Some(replacements)
}

fn symbols_are_compatible(source: &SymbolOccurrence, target: &SymbolOccurrence) -> bool {
    if source.region != target.region || source.family != target.family {
        return false;
    }
    match source.family {
        SymbolFamily::Quote | SymbolFamily::Bracket => source.well_formed_pair,
        _ => true,
    }
}

#[derive(Clone, Copy, Default)]
struct StructuralPairEndpoints {
    open: Option<usize>,
    close: Option<usize>,
}

struct DisjointSet {
    parent: Vec<usize>,
}

impl DisjointSet {
    fn new(len: usize) -> Self {
        Self {
            parent: (0..len).collect(),
        }
    }

    fn find(&mut self, mut x: usize) -> usize {
        while self.parent[x] != x {
            self.parent[x] = self.parent[self.parent[x]];
            x = self.parent[x];
        }
        x
    }

    fn union(&mut self, a: usize, b: usize) {
        let ra = self.find(a);
        let rb = self.find(b);
        if ra != rb {
            self.parent[rb] = ra;
        }
    }
}

fn compute_role_only_pairs(
    target: &[SymbolOccurrence],
) -> (Vec<Option<usize>>, Vec<(usize, usize)>) {
    let mut role_pair_of = vec![None; target.len()];
    let mut role_pairs = Vec::new();
    let mut stack = Vec::<StructuralStackEntry>::new();

    for (idx, occ) in target.iter().enumerate() {
        let Some(structure) = occ.structure else {
            continue;
        };
        let push_open = match (structure.kind, structure.raw_role) {
            (StructuralKind::Quote, RawStructuralRole::Open) => true,
            (StructuralKind::Quote, RawStructuralRole::Close) => {
                if let Some(opened) = stack.pop_if(|e| e.kind == StructuralKind::Quote) {
                    let pair_id = role_pairs.len();
                    role_pairs.push((opened.occurrence_index, idx));
                    role_pair_of[opened.occurrence_index] = Some(pair_id);
                    role_pair_of[idx] = Some(pair_id);
                }
                false
            }
            (StructuralKind::Quote, RawStructuralRole::Flexible) => {
                if let Some(opened) = stack.pop_if(|e| {
                    e.kind == StructuralKind::Quote && e.symmetric_quote == Some(occ.character)
                }) {
                    let pair_id = role_pairs.len();
                    role_pairs.push((opened.occurrence_index, idx));
                    role_pair_of[opened.occurrence_index] = Some(pair_id);
                    role_pair_of[idx] = Some(pair_id);
                    false
                } else {
                    true
                }
            }
            (StructuralKind::Bracket, RawStructuralRole::Open) => true,
            (StructuralKind::Bracket, RawStructuralRole::Close) => {
                if let Some(opened) = stack.pop_if(|e| e.kind == StructuralKind::Bracket) {
                    let pair_id = role_pairs.len();
                    role_pairs.push((opened.occurrence_index, idx));
                    role_pair_of[opened.occurrence_index] = Some(pair_id);
                    role_pair_of[idx] = Some(pair_id);
                }
                false
            }
            (StructuralKind::Bracket, RawStructuralRole::Flexible) => false,
        };
        if push_open {
            stack.push(StructuralStackEntry {
                kind: structure.kind,
                bracket_pair: structure.bracket_pair,
                symmetric_quote: (structure.kind == StructuralKind::Quote
                    && structure.raw_role == RawStructuralRole::Flexible)
                    .then_some(occ.character),
                occurrence_index: idx,
            });
        }
    }

    (role_pair_of, role_pairs)
}

fn pairs_cross(a: usize, b: usize, c: usize, d: usize) -> bool {
    (a < c && c < b && b < d) || (c < a && a < d && d < b)
}

fn structurally_confirmed_matches(
    source: &[SymbolOccurrence],
    target: &[SymbolOccurrence],
    forced: Vec<(usize, usize)>,
) -> Vec<(usize, usize)> {
    let mut source_to_target = vec![None; source.len()];
    for &(src_idx, tgt_idx) in &forced {
        source_to_target[src_idx] = Some(tgt_idx);
    }

    let pair_count = source
        .iter()
        .filter_map(|o| o.structural_pair)
        .max()
        .map_or(0, |m| m + 1);
    let mut pairs = vec![StructuralPairEndpoints::default(); pair_count];
    for (src_idx, occ) in source.iter().enumerate() {
        if let (Some(pair_idx), Some(role)) = (occ.structural_pair, occ.structural_role) {
            match role {
                StructuralRole::Open => pairs[pair_idx].open = Some(src_idx),
                StructuralRole::Close => pairs[pair_idx].close = Some(src_idx),
            }
        }
    }

    let target_pair_count = target
        .iter()
        .filter_map(|o| o.structural_pair)
        .max()
        .map_or(0, |m| m + 1);
    let mut target_pairs = vec![StructuralPairEndpoints::default(); target_pair_count];
    for (tgt_idx, occ) in target.iter().enumerate() {
        if let (Some(pair_idx), Some(role)) = (occ.structural_pair, occ.structural_role) {
            match role {
                StructuralRole::Open => target_pairs[pair_idx].open = Some(tgt_idx),
                StructuralRole::Close => target_pairs[pair_idx].close = Some(tgt_idx),
            }
        }
    }
    let well_formed_target_pairs: Vec<(usize, usize)> = target_pairs
        .into_iter()
        .filter_map(|ep| {
            let (open, close) = (ep.open?, ep.close?);
            (target[open].well_formed_pair && target[close].well_formed_pair)
                .then_some((open, close))
        })
        .collect();

    let (role_pair_of, role_pairs) = compute_role_only_pairs(target);

    let mut candidate_projected: Vec<Option<(usize, usize)>> = vec![None; pair_count];
    for (pair_idx, ep) in pairs.iter().enumerate() {
        let (Some(src_open), Some(src_close)) = (ep.open, ep.close) else {
            continue;
        };
        let (Some(tgt_open), Some(tgt_close)) =
            (source_to_target[src_open], source_to_target[src_close])
        else {
            continue;
        };
        if tgt_open >= tgt_close {
            continue;
        }
        if target[tgt_open].well_formed_pair || target[tgt_close].well_formed_pair {
            continue;
        }
        if well_formed_target_pairs
            .iter()
            .any(|&(a, b)| pairs_cross(a, b, tgt_open, tgt_close))
        {
            continue;
        }
        candidate_projected[pair_idx] = Some((tgt_open, tgt_close));
    }

    let mut dsu = DisjointSet::new(target.len());
    for &(a, b) in &role_pairs {
        if !target[a].well_formed_pair && !target[b].well_formed_pair {
            dsu.union(a, b);
        }
    }
    for &(tgt_open, tgt_close) in candidate_projected.iter().flatten() {
        dsu.union(tgt_open, tgt_close);
    }

    let mut component_has_unpaired = vec![false; target.len()];
    for (tgt_idx, rp) in role_pair_of.iter().enumerate() {
        if target[tgt_idx].structure.is_some() && rp.is_none() {
            let root = dsu.find(tgt_idx);
            component_has_unpaired[root] = true;
        }
    }

    let mut confirmed_pairs = vec![false; pair_count];
    for (pair_idx, proj) in candidate_projected.into_iter().enumerate() {
        let Some((tgt_open, tgt_close)) = proj else {
            continue;
        };
        let root = dsu.find(tgt_open);
        if component_has_unpaired[root] {
            confirmed_pairs[pair_idx] = true;
        } else {
            confirmed_pairs[pair_idx] = role_pair_of[tgt_open].is_some()
                && role_pair_of[tgt_open] == role_pair_of[tgt_close];
        }
    }

    forced
        .into_iter()
        .filter(|&(src_idx, _)| {
            source[src_idx]
                .structural_pair
                .is_none_or(|pair_idx| confirmed_pairs[pair_idx])
        })
        .collect()
}

fn forced_matches(
    source: &[SymbolOccurrence],
    target: &[SymbolOccurrence],
) -> Option<Vec<(usize, usize)>> {
    let rows = source.len().checked_add(1)?;
    let cols = target.len().checked_add(1)?;
    let cells = rows.checked_mul(cols)?;
    if cells > MAX_LCS_MATRIX_CELLS {
        return None;
    }

    let mut prefix = vec![0usize; cells];
    let mut suffix = vec![0usize; cells];

    for r in 0..source.len() {
        for c in 0..target.len() {
            let above = prefix[r * cols + (c + 1)];
            let left = prefix[(r + 1) * cols + c];
            let mut best = above.max(left);
            if symbols_are_compatible(&source[r], &target[c]) {
                best = best.max(prefix[r * cols + c] + 1);
            }
            prefix[(r + 1) * cols + (c + 1)] = best;
        }
    }

    for r in (0..source.len()).rev() {
        for c in (0..target.len()).rev() {
            let below = suffix[(r + 1) * cols + c];
            let right = suffix[r * cols + (c + 1)];
            let mut best = below.max(right);
            if symbols_are_compatible(&source[r], &target[c]) {
                best = best.max(suffix[(r + 1) * cols + (c + 1)] + 1);
            }
            suffix[r * cols + c] = best;
        }
    }

    let optimum = prefix[source.len() * cols + target.len()];
    let mut counts = vec![0usize; optimum];
    let mut unique: Vec<Option<(usize, usize)>> = vec![None; optimum];

    for r in 0..source.len() {
        for c in 0..target.len() {
            if !symbols_are_compatible(&source[r], &target[c]) {
                continue;
            }
            let pre_len = prefix[r * cols + c];
            let suf_len = suffix[(r + 1) * cols + (c + 1)];
            if pre_len + 1 + suf_len != optimum {
                continue;
            }
            counts[pre_len] += 1;
            unique[pre_len] = if counts[pre_len] == 1 {
                Some((r, c))
            } else {
                None
            };
        }
    }

    let mut forced = Vec::with_capacity(optimum);
    for (count, cand) in counts.into_iter().zip(unique) {
        if count == 1 {
            forced.push(cand?);
        }
    }
    Some(forced)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_localized_punctuation_and_balanced_quotes() {
        assert_eq!(
            repair_symbols(
                "\"Report to the Guardian...\"",
                "“向守卫报告……”",
                &[],
                false,
            ),
            "“向守卫报告……”"
        );
        assert_eq!(
            repair_symbols(
                "「これは『例』です」、（説明）。",
                "“这是‘例子’”，（说明）。",
                &[],
                false,
            ),
            "“这是‘例子’”，（说明）。"
        );
        assert_eq!(
            repair_symbols("Ready?!", "准备？！", &[], false),
            "准备？！"
        );
        assert_eq!(
            repair_symbols("Don't stop.", "Don’t 停止。", &[], false),
            "Don’t 停止。"
        );
    }

    #[test]
    fn repairs_broken_quotes_brackets_and_compatibility_glyphs_idempotently() {
        assert_eq!(
            repair_symbols("「Hello」", "「你好“", &[], false),
            "「你好」"
        );
        assert_eq!(
            repair_symbols("「Hello」", "”你好“", &[], false),
            "「你好」"
        );
        assert_eq!(repair_symbols("(Hello)", "(你好】", &[], false), "(你好)");
        assert_eq!(repair_symbols("(Hello)", "）你好（", &[], false), "(你好)");
        assert_eq!(
            repair_symbols("A+B=C/2\\X", "甲＋乙＝丙／2＼X", &[], false),
            "甲+乙=丙/2\\X"
        );

        let once = repair_symbols("(A), [B]=1!", "（甲】、【乙】＝1！", &[], false);
        assert_eq!(once, "(甲)、【乙】=1！");
        assert_eq!(repair_symbols("(A), [B]=1!", &once, &[], false), once);
    }

    #[test]
    fn preserves_opaque_spans_and_repairs_inside_wrappers() {
        let src = "<msg>「Hello」</msg>";
        let spans = vec![ProtectedSpan::Wrapper {
            open_token: "⟪w1⟫".into(),
            close_token: "⟪/w1⟫".into(),
            open_original: "<msg>".into(),
            close_original: "</msg>".into(),
            start_byte: 0,
            end_byte: src.len(),
        }];
        assert_eq!(
            repair_symbols(src, "<msg>「你好“</msg>", &spans, false),
            "<msg>「你好」</msg>"
        );

        assert_eq!(
            repair_symbols(r"「Hello \V[1]」", r"“你好 \V[1]「", &[], true,),
            r"「你好 \V[1]」"
        );
    }

    #[test]
    fn repairs_nested_broken_quotes_brackets_and_preserves_idempotency() {
        for (src, tgt, expected) in [
            ("「『Hello』」", "「『你好“」", "「『你好』」"),
            ("((Hello))", "((你好】)", "((你好))"),
            ("([Hello])", "((你好】)", "([你好])"),
            ("「『Hello』」", "「“你好』」", "「『你好』」"),
            ("((Hello))", "【(你好))", "((你好))"),
            ("((Hello))", "(【你好))", "((你好))"),
            ("(((Hello)))", "(((你好】))", "(((你好)))"),
            ("「『“Hello”』」", "「『“你好“』」", "「『“你好”』」"),
            ("「A」「『B』」", "“甲”“『乙“」", "“甲”「『乙』」"),
            ("「A(B)C」", "「甲(乙】」", "「甲(乙)」"),
            ("「A」「B」", "”甲”「乙“", "「甲」「乙」"),
            ("「A」(B)", "「甲(乙】」", "「甲(乙)」"),
        ] {
            let repaired = repair_symbols(src, tgt, &[], false);
            assert_eq!(repaired, expected, "src={src:?}, tgt={tgt:?}");
            assert_eq!(
                repair_symbols(src, &repaired, &[], false),
                repaired,
                "idempotency failed for src={src:?}, tgt={tgt:?}"
            );
        }
    }

    #[test]
    fn preserves_topology_across_balanced_nested_and_sibling_delimiters() {
        for (src, tgt, expected) in [
            (
                "「This is 『nested』」, now.",
                "“这是”“同级”、现在。",
                "“这是”“同级”、现在。",
            ),
            (
                "「First」「Second」, now.",
                "“第一‘第二’”、现在。",
                "“第一‘第二’”、现在。",
            ),
            ("「First」「Second」", "“第一「第二”」", "“第一「第二”」"),
            ("(A) (B)", "((你好】)", "((你好】)"),
            (
                "「First」「Second」「Third」",
                "“第一「第二”」「第三“",
                "“第一「第二”」「第三」",
            ),
            (
                "「これは『勇者』だ」",
                "\"This is \"the hero\".\"",
                "\"This is \"the hero\".\"",
            ),
            (
                "([Nested]), now.",
                "（同级）（括号）、现在。",
                "（同级）（括号）、现在。",
            ),
            (
                "(First)(Second), now.",
                "（外层【内层】）、现在。",
                "（外层【内层】）、现在。",
            ),
        ] {
            let repaired = repair_symbols(src, tgt, &[], false);
            assert_eq!(repaired, expected, "src={src:?}, tgt={tgt:?}");
            assert_eq!(
                repair_symbols(src, &repaired, &[], false),
                repaired,
                "idempotency failed for src={src:?}, tgt={tgt:?}"
            );
        }
    }

    #[test]
    fn lcs_matrix_cell_limit_falls_back_safely_without_mutation() {
        let src = "=".repeat(2001);
        let tgt = "＝".repeat(2001);
        let repaired = repair_symbols(&src, &tgt, &[], false);
        assert_eq!(repaired, tgt);
    }
}

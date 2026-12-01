mod admission;
mod bcp47;
mod review;
mod terms;

pub use admission::{AdmissionConfig, admit_source_text};
pub use bcp47::normalize_bcp47;
pub use review::{check_adjacent_overlap, check_terminology_mismatch, review_translation};
pub use terms::{
    OPAQUE_BOUNDARY_CHAR, extract_natural_text_from_masked, extract_natural_text_from_spans,
};

use crate::ir::ProtectedSpan;
use terms::extract_target_natural_from_spans;

/// 在调用 `admit_source_text` 前，将已声明的 `ProtectedSpan` 剥离为
/// `OpaqueBoundary` 标记，再对单元原文执行翻译准入判定。
pub fn admit_unit_source(
    source_lang: &str,
    source_text: &str,
    spans: &[ProtectedSpan],
    cfg: &AdmissionConfig,
) -> bool {
    let natural = extract_natural_text_from_spans(source_text, spans);
    admit_source_text(source_lang, &natural, cfg)
}

/// 在调用 `review_translation` 前，将 `source_text` 与 `target_text` 中已声明的
/// `ProtectedSpan` 剥离为 `OpaqueBoundary` 标记，再对单元还原译文执行质量审校。
pub fn review_unit_translation(
    source_lang: &str,
    target_lang: &str,
    source_text: &str,
    target_text: &str,
    spans: &[ProtectedSpan],
    allowed_terms: &[String],
) -> Vec<String> {
    let source_natural = extract_natural_text_from_spans(source_text, spans);
    let target_natural = extract_target_natural_from_spans(target_text, spans);
    review_translation(
        source_lang,
        target_lang,
        &source_natural,
        &target_natural,
        allowed_terms,
    )
}

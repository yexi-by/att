mod admission;
mod bcp47;
mod review;
mod terms;

pub use admission::{AdmissionConfig, admit_source_text};
pub use bcp47::normalize_bcp47;
pub use review::review_translation;
pub use terms::{
    OPAQUE_BOUNDARY_CHAR, extract_natural_text_from_masked, extract_natural_text_from_spans,
};

use crate::ir::ProtectedSpan;
use terms::extract_target_natural_from_spans;

/// Admit a unit's source text by stripping declared `ProtectedSpan`s into `OpaqueBoundary`
/// markers before running `admit_source_text`.
pub fn admit_unit_source(
    source_lang: &str,
    source_text: &str,
    spans: &[ProtectedSpan],
    cfg: &AdmissionConfig,
) -> bool {
    let natural = extract_natural_text_from_spans(source_text, spans);
    admit_source_text(source_lang, &natural, cfg)
}

/// Review a unit's restored target translation by stripping declared `ProtectedSpan`s
/// from both `source_text` and `target_text` into `OpaqueBoundary` markers before running
/// `review_translation`.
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

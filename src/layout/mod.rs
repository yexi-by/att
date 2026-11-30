mod protected;
mod rules;
mod symbol_repair;
mod text_layout;

use std::collections::HashMap;

use serde::Serialize;

use crate::error::AttResult;
use crate::ir::{ProtectedSpan, ResolvedUnit, UnitStatus};

use protected::is_rpgm_unit;
pub use rules::{LayoutDefaults, LayoutRule, LayoutRules};
pub use symbol_repair::repair_symbols;
pub use text_layout::{LayoutOutcome, layout_text};

#[derive(Debug, Clone)]
pub struct WriteBackUnit {
    pub resolved: ResolvedUnit,
    pub output_text: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct LayoutWarning {
    pub unit_id: i64,
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct LayoutOptions {
    pub repair_punctuation: bool,
    pub continuation_indent: bool,
    pub force_disable_symbol_repair: bool,
    pub force_disable_continuation_indent: bool,
}

pub fn apply_write_back_layout(
    units: &mut [WriteBackUnit],
    rules: Option<&LayoutRules>,
    repair_punctuation: bool,
    continuation_indent: bool,
) -> AttResult<Vec<LayoutWarning>> {
    apply_write_back_layout_with_spans(
        units,
        None,
        rules,
        LayoutOptions {
            repair_punctuation,
            continuation_indent,
            force_disable_symbol_repair: false,
            force_disable_continuation_indent: false,
        },
    )
}

pub fn apply_write_back_layout_with_spans(
    units: &mut [WriteBackUnit],
    spans_by_unit: Option<&HashMap<i64, Vec<ProtectedSpan>>>,
    rules: Option<&LayoutRules>,
    options: LayoutOptions,
) -> AttResult<Vec<LayoutWarning>> {
    let mut warnings = Vec::new();

    for unit in units {
        let matched_rule = match rules {
            Some(r) => r.match_unit(&unit.resolved)?,
            None => None,
        };

        if !matches!(
            unit.resolved.status,
            UnitStatus::Translated | UnitStatus::Patched
        ) {
            continue;
        }

        let spans: &[ProtectedSpan] = spans_by_unit
            .and_then(|map| map.get(&unit.resolved.unit_id))
            .map_or(&[], Vec::as_slice);
        let is_rpgm = is_rpgm_unit(&unit.resolved);

        // `symbol_repair` runs ONLY on `UnitStatus::Translated` (never `Patched`).
        if unit.resolved.status == UnitStatus::Translated {
            let effective_repair = if options.force_disable_symbol_repair {
                false
            } else {
                matched_rule
                    .and_then(|r| r.repair_punctuation)
                    .or_else(|| rules.and_then(|rs| rs.defaults.repair_punctuation))
                    .unwrap_or(options.repair_punctuation)
            };
            if effective_repair {
                unit.output_text = repair_symbols(
                    &unit.resolved.source_text,
                    &unit.output_text,
                    spans,
                    is_rpgm,
                );
            }
        }

        let effective_indent = if options.force_disable_continuation_indent {
            false
        } else {
            matched_rule
                .and_then(|r| r.continuation_indent)
                .or_else(|| rules.and_then(|rs| rs.defaults.continuation_indent))
                .unwrap_or(options.continuation_indent)
        };
        let max_fullwidth_chars = matched_rule.map(|r| r.max_fullwidth_chars);

        let outcome = layout_text(
            &unit.output_text,
            spans,
            is_rpgm,
            max_fullwidth_chars,
            effective_indent,
        );
        unit.output_text = outcome.text;

        if let (Some(actual_cells), Some(limit_cells)) =
            (outcome.max_overflow_cells, outcome.limit_cells)
        {
            warnings.push(LayoutWarning {
                unit_id: unit.resolved.unit_id,
                code: "layout_overflow".to_string(),
                message: format!(
                    "unit {} line width {} CJK cells exceeds limit {} cells",
                    unit.resolved.unit_id, actual_cells, limit_cells
                ),
            });
        }
    }

    Ok(warnings)
}

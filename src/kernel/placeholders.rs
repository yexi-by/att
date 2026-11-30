use std::cmp::Reverse;
use std::collections::{BTreeMap, HashSet};

use pcre2::bytes::{Regex as Pcre2Regex, RegexBuilder as Pcre2RegexBuilder};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{AttError, AttResult};
use crate::ir::{AdapterKind, EngineFlavor, GroupKind, IrUnit, ProtectedSpan, UnitRole};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RuleCaptureKind {
    Opaque,
    Wrapper,
}

#[derive(Debug, Clone)]
struct CompiledCustomPattern {
    regex: Pcre2Regex,
    kind: RuleCaptureKind,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlaceholderRule {
    pub pattern: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scopes: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kinds: Option<Vec<GroupKind>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub roles: Option<Vec<UnitRole>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit_keys: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit_ids: Option<Vec<i64>>,
    #[serde(skip)]
    compiled: Option<CompiledCustomPattern>,
}

impl PartialEq for PlaceholderRule {
    fn eq(&self, other: &Self) -> bool {
        self.pattern == other.pattern
            && self.scopes == other.scopes
            && self.kinds == other.kinds
            && self.roles == other.roles
            && self.unit_keys == other.unit_keys
            && self.unit_ids == other.unit_ids
    }
}

impl Eq for PlaceholderRule {}

impl PlaceholderRule {
    fn compile_pattern(&self, rule_num: usize) -> AttResult<CompiledCustomPattern> {
        if self.pattern.trim().is_empty() {
            return Err(AttError::validation(
                "invalid_placeholder_rules",
                format!("placeholder rule #{rule_num} `pattern` cannot be empty"),
            ));
        }

        let regex = Pcre2RegexBuilder::new()
            .utf(true)
            .ucp(true)
            .build(&self.pattern)
            .map_err(|err| {
                AttError::validation(
                    "invalid_placeholder_rules",
                    format!("placeholder rule #{rule_num} invalid PCRE2 regex: {err}"),
                )
            })?;

        let named: Vec<&str> = regex
            .capture_names()
            .iter()
            .flatten()
            .map(String::as_str)
            .collect();

        let kind = if named.is_empty() {
            RuleCaptureKind::Opaque
        } else if named.len() == 1 && named[0] == "text" {
            RuleCaptureKind::Wrapper
        } else {
            return Err(AttError::validation(
                "invalid_placeholder_rules",
                format!(
                    "placeholder rule #{rule_num} may only declare zero named captures or a single `(?<text>...)` capture, got {named:?}"
                ),
            ));
        };

        Ok(CompiledCustomPattern { regex, kind })
    }

    fn matches(
        &self,
        scope_key: &str,
        kind: GroupKind,
        unit: &IrUnit,
        unit_id: Option<i64>,
    ) -> bool {
        if let Some(scopes) = &self.scopes
            && !scopes.iter().any(|s| s == scope_key)
        {
            return false;
        }
        if let Some(kinds) = &self.kinds
            && !kinds.contains(&kind)
        {
            return false;
        }
        if let Some(roles) = &self.roles
            && !roles.contains(&unit.role)
        {
            return false;
        }
        if let Some(unit_keys) = &self.unit_keys
            && !unit_keys.iter().any(|k| k == &unit.unit_key)
        {
            return false;
        }
        if let Some(unit_ids) = &self.unit_ids {
            let Some(uid) = unit_id else {
                return false;
            };
            if !unit_ids.contains(&uid) {
                return false;
            }
        }
        true
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlaceholderRules {
    pub version: u32,
    pub rule: Vec<PlaceholderRule>,
}

impl PartialEq for PlaceholderRules {
    fn eq(&self, other: &Self) -> bool {
        self.version == other.version && self.rule == other.rule
    }
}

impl Eq for PlaceholderRules {}

impl Default for PlaceholderRules {
    fn default() -> Self {
        Self {
            version: 2,
            rule: Vec::new(),
        }
    }
}

impl PlaceholderRules {
    pub fn parse_toml_bytes(bytes: &[u8]) -> AttResult<Self> {
        if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
            return Err(AttError::validation(
                "utf8_bom_forbidden",
                "placeholders.toml cannot start with UTF-8 BOM",
            ));
        }
        let s = std::str::from_utf8(bytes).map_err(|err| {
            AttError::validation(
                "invalid_placeholder_rules",
                format!("placeholders.toml must be valid UTF-8: {err}"),
            )
        })?;
        Self::parse_toml(s)
    }

    pub fn parse_toml(toml_str: &str) -> AttResult<Self> {
        if toml_str.starts_with('\u{FEFF}') {
            return Err(AttError::validation(
                "utf8_bom_forbidden",
                "placeholders.toml cannot start with UTF-8 BOM",
            ));
        }
        if toml_str.trim().is_empty() {
            return Err(AttError::validation(
                "invalid_placeholder_rules",
                "placeholders.toml cannot be empty",
            ));
        }

        let mut rules: Self = toml::from_str(toml_str).map_err(|err| {
            AttError::validation(
                "invalid_placeholder_rules",
                format!("failed to parse placeholders.toml: {err}"),
            )
        })?;
        rules.compile_and_validate()?;
        Ok(rules)
    }

    pub fn to_json_value(&self) -> AttResult<Value> {
        Ok(serde_json::to_value(self)?)
    }

    pub fn from_json_value(value: &Value) -> AttResult<Self> {
        let mut rules: Self = serde_json::from_value(value.clone()).map_err(|err| {
            AttError::validation(
                "invalid_placeholder_rules",
                format!("failed to deserialize placeholder_rules JSON: {err}"),
            )
        })?;
        rules.compile_and_validate()?;
        Ok(rules)
    }

    pub fn compile_and_validate(&mut self) -> AttResult<()> {
        if self.version != 2 {
            return Err(AttError::validation(
                "invalid_placeholder_rules",
                format!(
                    "placeholders.toml `version` must be 2, got {}",
                    self.version
                ),
            ));
        }

        for (idx, rule) in self.rule.iter_mut().enumerate() {
            let rule_num = idx + 1;
            validate_string_selector(rule.scopes.as_deref(), rule_num, "scopes")?;
            validate_enum_selector(rule.kinds.as_deref(), rule_num, "kinds")?;
            validate_enum_selector(rule.roles.as_deref(), rule_num, "roles")?;
            validate_string_selector(rule.unit_keys.as_deref(), rule_num, "unit_keys")?;
            validate_id_selector(rule.unit_ids.as_deref(), rule_num, "unit_ids")?;
            let compiled = rule.compile_pattern(rule_num)?;
            rule.compiled = Some(compiled);
        }

        Ok(())
    }
}

fn validate_string_selector(
    values: Option<&[String]>,
    rule_num: usize,
    field: &str,
) -> AttResult<()> {
    let Some(values) = values else {
        return Ok(());
    };
    if values.is_empty() {
        return Err(AttError::validation(
            "invalid_placeholder_rules",
            format!("placeholder rule #{rule_num} selector `{field}` cannot be empty"),
        ));
    }
    let mut seen = HashSet::with_capacity(values.len());
    for val in values {
        if val.trim().is_empty() {
            return Err(AttError::validation(
                "invalid_placeholder_rules",
                format!("placeholder rule #{rule_num} selector `{field}` contains blank value"),
            ));
        }
        if !seen.insert(val.as_str()) {
            return Err(AttError::validation(
                "invalid_placeholder_rules",
                format!(
                    "placeholder rule #{rule_num} selector `{field}` contains duplicate `{val}`"
                ),
            ));
        }
    }
    Ok(())
}

fn validate_enum_selector<T: Eq + std::hash::Hash + std::fmt::Display>(
    values: Option<&[T]>,
    rule_num: usize,
    field: &str,
) -> AttResult<()> {
    let Some(values) = values else {
        return Ok(());
    };
    if values.is_empty() {
        return Err(AttError::validation(
            "invalid_placeholder_rules",
            format!("placeholder rule #{rule_num} selector `{field}` cannot be empty"),
        ));
    }
    let mut seen = HashSet::with_capacity(values.len());
    for val in values {
        if !seen.insert(val) {
            return Err(AttError::validation(
                "invalid_placeholder_rules",
                format!(
                    "placeholder rule #{rule_num} selector `{field}` contains duplicate `{val}`"
                ),
            ));
        }
    }
    Ok(())
}

fn validate_id_selector(values: Option<&[i64]>, rule_num: usize, field: &str) -> AttResult<()> {
    let Some(values) = values else {
        return Ok(());
    };
    if values.is_empty() {
        return Err(AttError::validation(
            "invalid_placeholder_rules",
            format!("placeholder rule #{rule_num} selector `{field}` cannot be empty"),
        ));
    }
    let mut seen = HashSet::with_capacity(values.len());
    for &id in values {
        if id <= 0 {
            return Err(AttError::validation(
                "invalid_placeholder_rules",
                format!(
                    "placeholder rule #{rule_num} selector `{field}` requires positive IDs, got {id}"
                ),
            ));
        }
        if !seen.insert(id) {
            return Err(AttError::validation(
                "invalid_placeholder_rules",
                format!(
                    "placeholder rule #{rule_num} selector `{field}` contains duplicate ID {id}"
                ),
            ));
        }
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct CompiledProtection {
    pub masked_source: String,
    pub spans: Vec<ProtectedSpan>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlaceholderMismatch {
    pub error_code: String,
    pub message: String,
    pub missing_tokens: Vec<String>,
    pub extra_tokens: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SpanCategory {
    V,
    N,
    C,
    P,
    Nl,
    Lbr,
    Rbr,
}

#[derive(Debug, Clone)]
enum RawSpan {
    Opaque {
        start: usize,
        end: usize,
        category: SpanCategory,
    },
    Wrapper {
        start: usize,
        end: usize,
        open_end: usize,
        close_start: usize,
    },
}

impl RawSpan {
    fn start(&self) -> usize {
        match self {
            Self::Opaque { start, .. } | Self::Wrapper { start, .. } => *start,
        }
    }

    fn end(&self) -> usize {
        match self {
            Self::Opaque { end, .. } | Self::Wrapper { end, .. } => *end,
        }
    }
}

pub fn compile_protected_spans(
    adapter: AdapterKind,
    unit: &IrUnit,
    scope_key: &str,
    kind: GroupKind,
    custom_rules: Option<&PlaceholderRules>,
) -> AttResult<CompiledProtection> {
    compile_protected_spans_with_context(adapter, unit, scope_key, kind, custom_rules, None, None)
}

pub fn compile_protected_spans_with_context(
    adapter: AdapterKind,
    unit: &IrUnit,
    scope_key: &str,
    kind: GroupKind,
    custom_rules: Option<&PlaceholderRules>,
    unit_id: Option<i64>,
    engine_flavor: Option<EngineFlavor>,
) -> AttResult<CompiledProtection> {
    let src = unit.source_text.as_str();
    let mut raw_spans: Vec<RawSpan> = Vec::new();
    let mut custom_occupied: Vec<(usize, usize)> = Vec::new();

    // Stage 1: Custom placeholder rules (`placeholders.toml` v2)
    if let Some(rules) = custom_rules {
        let mut custom_matches: Vec<RawSpan> = Vec::new();
        for (idx, rule) in rules.rule.iter().enumerate() {
            if !rule.matches(scope_key, kind, unit, unit_id) {
                continue;
            }
            let compiled = match &rule.compiled {
                Some(c) => std::borrow::Cow::Borrowed(c),
                None => std::borrow::Cow::Owned(rule.compile_pattern(idx + 1)?),
            };
            let rule_num = idx + 1;
            for cap_res in compiled.regex.captures_iter(src.as_bytes()) {
                let caps = cap_res.map_err(|err| {
                    AttError::validation(
                        "placeholder_match_failed",
                        format!("placeholder rule #{rule_num} regex match error: {err}"),
                    )
                })?;
                let Some(m0) = caps.get(0) else {
                    continue;
                };
                let start = m0.start();
                let end = m0.end();
                if start == end {
                    return Err(AttError::validation(
                        "empty_placeholder_match",
                        format!(
                            "placeholder rule #{rule_num} produced empty match at byte {start} on unit `{}`",
                            unit.unit_key
                        ),
                    ));
                }
                if !src.is_char_boundary(start) || !src.is_char_boundary(end) {
                    return Err(AttError::validation(
                        "invalid_placeholder_boundary",
                        format!(
                            "placeholder rule #{rule_num} matched non-UTF-8 boundary [{start}, {end}) on unit `{}`",
                            unit.unit_key
                        ),
                    ));
                }

                match compiled.kind {
                    RuleCaptureKind::Opaque => {
                        custom_matches.push(RawSpan::Opaque {
                            start,
                            end,
                            category: SpanCategory::P,
                        });
                    }
                    RuleCaptureKind::Wrapper => {
                        let Some(mt) = caps.name("text") else {
                            return Err(AttError::validation(
                                "missing_wrapper_capture",
                                format!(
                                    "wrapper placeholder rule #{rule_num} matched without capturing `text` on unit `{}`",
                                    unit.unit_key
                                ),
                            ));
                        };
                        let open_end = mt.start();
                        let close_start = mt.end();
                        if !src.is_char_boundary(open_end)
                            || !src.is_char_boundary(close_start)
                            || open_end < start
                            || close_start > end
                            || open_end > close_start
                        {
                            return Err(AttError::validation(
                                "invalid_placeholder_boundary",
                                format!(
                                    "wrapper placeholder rule #{rule_num} `text` capture has invalid boundaries on unit `{}`",
                                    unit.unit_key
                                ),
                            ));
                        }
                        if open_end == start || close_start == end {
                            return Err(AttError::validation(
                                "empty_wrapper_delimiter",
                                format!(
                                    "wrapper placeholder rule #{rule_num} produced an empty open/close delimiter on unit `{}`",
                                    unit.unit_key
                                ),
                            ));
                        }
                        custom_matches.push(RawSpan::Wrapper {
                            start,
                            end,
                            open_end,
                            close_start,
                        });
                    }
                }
            }
        }

        validate_custom_matches_non_overlapping(&custom_matches, &unit.unit_key)?;
        for m in &custom_matches {
            match m {
                RawSpan::Opaque { start, end, .. } => custom_occupied.push((*start, *end)),
                RawSpan::Wrapper {
                    start,
                    end,
                    open_end,
                    close_start,
                } => {
                    custom_occupied.push((*start, *open_end));
                    custom_occupied.push((*close_start, *end));
                }
            }
        }
        raw_spans.extend(custom_matches);
    }

    // Stage 2: Built-in RPG Maker controls
    let mut stage12_occupied = custom_occupied;
    if adapter == AdapterKind::RpgMaker {
        let contract = resolve_rpgm_contract(unit, kind, engine_flavor);
        let uncovered = compute_uncovered_slices(src.len(), &stage12_occupied);
        for (slice_start, slice_end) in uncovered {
            let mut found = scan_rpgm_builtin_slice(
                &src[slice_start..slice_end],
                slice_start,
                contract,
                engine_flavor,
            );
            for span in &found {
                stage12_occupied.push((span.start(), span.end()));
            }
            raw_spans.append(&mut found);
        }
    }

    // Stage 3: Literal `⟪` / `⟫` escaping on all uncovered slices
    let uncovered_after_2 = compute_uncovered_slices(src.len(), &stage12_occupied);
    for (slice_start, slice_end) in uncovered_after_2 {
        let slice = &src[slice_start..slice_end];
        for (rel_idx, ch) in slice.char_indices() {
            if ch == '⟪' {
                let start = slice_start + rel_idx;
                raw_spans.push(RawSpan::Opaque {
                    start,
                    end: start + ch.len_utf8(),
                    category: SpanCategory::Lbr,
                });
            } else if ch == '⟫' {
                let start = slice_start + rel_idx;
                raw_spans.push(RawSpan::Opaque {
                    start,
                    end: start + ch.len_utf8(),
                    category: SpanCategory::Rbr,
                });
            }
        }
    }

    // Stage 4: Deterministic left-to-right token assignment
    raw_spans.sort_by_key(|s| (s.start(), Reverse(s.end())));

    let mut v_idx = 0usize;
    let mut n_idx = 0usize;
    let mut c_idx = 0usize;
    let mut p_idx = 0usize;
    let mut w_idx = 0usize;

    let mut spans = Vec::with_capacity(raw_spans.len());
    for raw in raw_spans {
        match raw {
            RawSpan::Opaque {
                start,
                end,
                category,
            } => {
                let token = match category {
                    SpanCategory::V => {
                        v_idx += 1;
                        format!("⟪v{v_idx}⟫")
                    }
                    SpanCategory::N => {
                        n_idx += 1;
                        format!("⟪n{n_idx}⟫")
                    }
                    SpanCategory::C => {
                        c_idx += 1;
                        format!("⟪c{c_idx}⟫")
                    }
                    SpanCategory::P => {
                        p_idx += 1;
                        format!("⟪p{p_idx}⟫")
                    }
                    SpanCategory::Nl => "⟪nl⟫".to_string(),
                    SpanCategory::Lbr => "⟪lbr⟫".to_string(),
                    SpanCategory::Rbr => "⟪rbr⟫".to_string(),
                };
                spans.push(ProtectedSpan::Opaque {
                    token,
                    original: src[start..end].to_string(),
                    start_byte: start,
                    end_byte: end,
                });
            }
            RawSpan::Wrapper {
                start,
                end,
                open_end,
                close_start,
            } => {
                w_idx += 1;
                spans.push(ProtectedSpan::Wrapper {
                    open_token: format!("⟪w{w_idx}⟫"),
                    close_token: format!("⟪/w{w_idx}⟫"),
                    open_original: src[start..open_end].to_string(),
                    close_original: src[close_start..end].to_string(),
                    start_byte: start,
                    end_byte: end,
                });
            }
        }
    }

    // Stage 5: Materialize masked_source
    let masked_source = apply_protected_spans(src, &spans)?;
    Ok(CompiledProtection {
        masked_source,
        spans,
    })
}

fn validate_custom_matches_non_overlapping(matches: &[RawSpan], unit_key: &str) -> AttResult<()> {
    for i in 0..matches.len() {
        for j in (i + 1)..matches.len() {
            let a = &matches[i];
            let b = &matches[j];
            let valid = match (a, b) {
                (
                    RawSpan::Opaque {
                        start: as_,
                        end: ae,
                        ..
                    },
                    RawSpan::Opaque {
                        start: bs, end: be, ..
                    },
                ) => *ae <= *bs || *be <= *as_,
                (
                    RawSpan::Wrapper {
                        start: ws,
                        end: we,
                        open_end: woe,
                        close_start: wcs,
                    },
                    RawSpan::Opaque {
                        start: os, end: oe, ..
                    },
                )
                | (
                    RawSpan::Opaque {
                        start: os, end: oe, ..
                    },
                    RawSpan::Wrapper {
                        start: ws,
                        end: we,
                        open_end: woe,
                        close_start: wcs,
                    },
                ) => *oe <= *ws || *we <= *os || (*woe <= *os && *oe <= *wcs),
                (
                    RawSpan::Wrapper {
                        start: as_,
                        end: ae,
                        open_end: aoe,
                        close_start: acs,
                    },
                    RawSpan::Wrapper {
                        start: bs,
                        end: be,
                        open_end: boe,
                        close_start: bcs,
                    },
                ) => {
                    *ae <= *bs
                        || *be <= *as_
                        || (*aoe <= *bs && *be <= *acs)
                        || (*boe <= *as_ && *ae <= *bcs)
                }
            };
            if !valid {
                return Err(AttError::validation(
                    "overlapping_placeholder_spans",
                    format!(
                        "custom placeholder matches overlap or cross on unit `{unit_key}` ([{}, {}) vs [{}, {}))",
                        a.start(),
                        a.end(),
                        b.start(),
                        b.end()
                    ),
                ));
            }
        }
    }
    Ok(())
}

fn compute_uncovered_slices(total_len: usize, occupied: &[(usize, usize)]) -> Vec<(usize, usize)> {
    if total_len == 0 {
        return Vec::new();
    }
    if occupied.is_empty() {
        return vec![(0, total_len)];
    }

    let mut ranges = occupied.to_vec();
    ranges.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
    for (start, end) in ranges {
        if start >= end {
            continue;
        }
        if let Some((_, prev_end)) = merged.last_mut()
            && start <= *prev_end
        {
            *prev_end = (*prev_end).max(end);
        } else {
            merged.push((start, end));
        }
    }

    let mut uncovered = Vec::new();
    let mut cursor = 0usize;
    for (start, end) in merged {
        if cursor < start {
            uncovered.push((cursor, start));
        }
        cursor = cursor.max(end);
    }
    if cursor < total_len {
        uncovered.push((cursor, total_len));
    }
    uncovered
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConsumerProfile {
    Plain,
    Extended,
    Message,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ControlContract {
    consumer: ConsumerProfile,
    format_arity: Option<usize>,
}

fn resolve_rpgm_contract(
    unit: &IrUnit,
    group_kind: GroupKind,
    engine_flavor: Option<EngineFlavor>,
) -> ControlContract {
    let loc_kind = unit.locator_json.get("kind").and_then(Value::as_str);
    match loc_kind {
        Some("rpgm_db") => {
            let file = unit
                .locator_json
                .get("file")
                .and_then(Value::as_str)
                .unwrap_or("");
            let field = unit
                .locator_json
                .get("field")
                .and_then(Value::as_str)
                .unwrap_or("");
            database_control_contract(engine_flavor, file, field)
        }
        Some("rpgm_system") => {
            let ptr = unit
                .locator_json
                .get("json_pointer")
                .and_then(Value::as_str)
                .unwrap_or("");
            system_control_contract(ptr)
        }
        Some("rpgm_event_lines") => {
            if unit.role == UnitRole::Speaker {
                let consumer = if engine_flavor == Some(EngineFlavor::Mv) {
                    ConsumerProfile::Plain
                } else {
                    ConsumerProfile::Extended
                };
                ControlContract {
                    consumer,
                    format_arity: None,
                }
            } else if group_kind == GroupKind::Scrolling {
                ControlContract {
                    consumer: ConsumerProfile::Extended,
                    format_arity: None,
                }
            } else {
                ControlContract {
                    consumer: ConsumerProfile::Message,
                    format_arity: None,
                }
            }
        }
        Some("rpgm_event_choice") => ControlContract {
            consumer: ConsumerProfile::Extended,
            format_arity: None,
        },
        Some("rpgm_event_single") => {
            let consumer = match unit.role {
                UnitRole::Name => ConsumerProfile::Message,
                UnitRole::Profile => ConsumerProfile::Extended,
                _ => ConsumerProfile::Plain,
            };
            ControlContract {
                consumer,
                format_arity: None,
            }
        }
        Some("rpgm_map_display") => ControlContract {
            consumer: ConsumerProfile::Plain,
            format_arity: None,
        },
        _ => {
            let consumer = match unit.locator_json.get("consumer").and_then(Value::as_str) {
                Some("plain_text") => ConsumerProfile::Plain,
                Some("extended_text") => ConsumerProfile::Extended,
                Some("message_text") | None => ConsumerProfile::Message,
                Some(_) => ConsumerProfile::Message,
            };
            let format_arity = unit
                .locator_json
                .get("format_arity")
                .and_then(Value::as_u64)
                .map(|n| n as usize);
            ControlContract {
                consumer,
                format_arity,
            }
        }
    }
}

fn database_control_contract(
    engine_flavor: Option<EngineFlavor>,
    file: &str,
    field: &str,
) -> ControlContract {
    let is_mv = engine_flavor == Some(EngineFlavor::Mv);
    if file == "Skills.json" && matches!(field, "message1" | "message2") {
        return ControlContract {
            consumer: ConsumerProfile::Extended,
            format_arity: Some(if is_mv { 1 } else { 2 }),
        };
    }
    if file == "States.json" && matches!(field, "message1" | "message2" | "message3" | "message4") {
        let consumer = if matches!(field, "message1" | "message4") {
            ConsumerProfile::Message
        } else {
            ConsumerProfile::Extended
        };
        return ControlContract {
            consumer,
            format_arity: if is_mv { None } else { Some(1) },
        };
    }
    if field == "name"
        && matches!(
            file,
            "Actors.json"
                | "Enemies.json"
                | "Skills.json"
                | "Items.json"
                | "Weapons.json"
                | "Armors.json"
        )
    {
        return ControlContract {
            consumer: ConsumerProfile::Message,
            format_arity: None,
        };
    }
    if (file == "Actors.json" && field == "profile")
        || (field == "description"
            && matches!(
                file,
                "Skills.json" | "Items.json" | "Weapons.json" | "Armors.json"
            ))
    {
        return ControlContract {
            consumer: ConsumerProfile::Extended,
            format_arity: None,
        };
    }
    ControlContract {
        consumer: ConsumerProfile::Plain,
        format_arity: None,
    }
}

fn system_control_contract(json_pointer: &str) -> ControlContract {
    let mut parts = json_pointer.split('/').skip(1);
    let Some(first) = parts.next() else {
        return ControlContract {
            consumer: ConsumerProfile::Plain,
            format_arity: None,
        };
    };
    let Some(second) = parts.next() else {
        return ControlContract {
            consumer: ConsumerProfile::Plain,
            format_arity: None,
        };
    };
    let Some(third) = parts.next() else {
        return ControlContract {
            consumer: ConsumerProfile::Plain,
            format_arity: None,
        };
    };
    if parts.next().is_some() || first != "terms" {
        return ControlContract {
            consumer: ConsumerProfile::Plain,
            format_arity: None,
        };
    }

    match second {
        "basic" => match third.parse::<usize>() {
            Ok(0 | 8) => ControlContract {
                consumer: ConsumerProfile::Message,
                format_arity: None,
            },
            Ok(2 | 4 | 6) => ControlContract {
                consumer: ConsumerProfile::Extended,
                format_arity: None,
            },
            _ => ControlContract {
                consumer: ConsumerProfile::Plain,
                format_arity: None,
            },
        },
        "params" => {
            if third.parse::<usize>().is_ok() {
                ControlContract {
                    consumer: ConsumerProfile::Extended,
                    format_arity: None,
                }
            } else {
                ControlContract {
                    consumer: ConsumerProfile::Plain,
                    format_arity: None,
                }
            }
        }
        "messages" => {
            let arity = system_message_arity(third);
            let consumer = if is_system_message_key(third) {
                ConsumerProfile::Message
            } else if is_system_extended_key(third, arity) {
                ConsumerProfile::Extended
            } else {
                ConsumerProfile::Plain
            };
            ControlContract {
                consumer,
                format_arity: arity,
            }
        }
        _ => ControlContract {
            consumer: ConsumerProfile::Plain,
            format_arity: None,
        },
    }
}

fn system_message_arity(key: &str) -> Option<usize> {
    match key {
        "expTotal" | "expNext" | "partyName" | "emerge" | "preemptive" | "surprise"
        | "escapeStart" | "victory" | "defeat" | "obtainGold" | "obtainItem" | "obtainSkill"
        | "actorNoDamage" | "actorNoHit" | "enemyNoDamage" | "enemyNoHit" | "evasion"
        | "magicEvasion" | "magicReflection" | "counterAttack" | "actionFailure" => Some(1),
        "obtainExp" | "useItem" | "actorDamage" | "enemyDamage" | "substitute" | "buffAdd"
        | "debuffAdd" | "buffRemove" => Some(2),
        "levelUp" | "actorRecovery" | "actorGain" | "actorLoss" | "actorDrain"
        | "enemyRecovery" | "enemyGain" | "enemyLoss" | "enemyDrain" => Some(3),
        _ => None,
    }
}

fn is_system_message_key(key: &str) -> bool {
    matches!(
        key,
        "emerge"
            | "partyName"
            | "preemptive"
            | "surprise"
            | "victory"
            | "defeat"
            | "escapeStart"
            | "escapeFailure"
            | "obtainExp"
            | "obtainGold"
            | "obtainItem"
            | "levelUp"
            | "obtainSkill"
    )
}

fn is_system_extended_key(key: &str, arity: Option<usize>) -> bool {
    matches!(
        key,
        "saveMessage" | "loadMessage" | "criticalToEnemy" | "criticalToActor"
    ) || (arity.is_some()
        && !is_system_message_key(key)
        && !matches!(key, "expTotal" | "expNext" | "partyName"))
}

fn scan_rpgm_builtin_slice(
    slice: &str,
    base_offset: usize,
    contract: ControlContract,
    engine_flavor: Option<EngineFlavor>,
) -> Vec<RawSpan> {
    let bytes = slice.as_bytes();
    let allow_mz_codes = engine_flavor != Some(EngineFlavor::Mv);
    let mut out = Vec::new();
    let mut i = 0usize;

    while i < bytes.len() {
        let b = bytes[i];

        if b == 0x0C {
            out.push(RawSpan::Opaque {
                start: base_offset + i,
                end: base_offset + i + 1,
                category: SpanCategory::Nl,
            });
            i += 1;
            continue;
        }

        if b == b'%'
            && let Some(arity) = contract.format_arity
            && let Some(end_rel) = match_format_arg_in_arity(&bytes[i..], arity)
        {
            out.push(RawSpan::Opaque {
                start: base_offset + i,
                end: base_offset + i + end_rel,
                category: SpanCategory::V,
            });
            i += end_rel;
            continue;
        }

        if contract.consumer != ConsumerProfile::Plain && (b == b'\\' || b == 0x1B) {
            if let Some(next_b) = bytes.get(i + 1).copied() {
                if next_b == b'\\' || next_b == 0x1B {
                    out.push(RawSpan::Opaque {
                        start: base_offset + i,
                        end: base_offset + i + 2,
                        category: SpanCategory::C,
                    });
                    i += 2;
                    continue;
                }

                if let Some((len, cat)) = match_rpgm_control_after_introducer(
                    &bytes[i + 1..],
                    contract.consumer,
                    allow_mz_codes,
                ) {
                    out.push(RawSpan::Opaque {
                        start: base_offset + i,
                        end: base_offset + i + 1 + len,
                        category: cat,
                    });
                    i += 1 + len;
                    continue;
                }
            }
            i += 1;
            continue;
        }

        let ch = slice[i..].chars().next().expect("non-empty UTF-8 slice");
        i += ch.len_utf8();
    }

    out
}

fn match_format_arg_in_arity(bytes: &[u8], arity: usize) -> Option<usize> {
    if bytes.first() != Some(&b'%') {
        return None;
    }
    let mut end = 1usize;
    while end < bytes.len() && bytes[end].is_ascii_digit() {
        end += 1;
    }
    if end == 1 {
        return None;
    }
    let digits = std::str::from_utf8(&bytes[1..end]).ok()?;
    let val = digits.parse::<usize>().ok()?;
    if val >= 1 && val <= arity {
        Some(end)
    } else {
        None
    }
}

fn match_rpgm_control_after_introducer(
    rest: &[u8],
    consumer: ConsumerProfile,
    allow_mz_codes: bool,
) -> Option<(usize, SpanCategory)> {
    let first = *rest.first()?;

    if matches!(first, b'V' | b'v')
        && let Some(blen) = match_bracket_digits(&rest[1..])
    {
        return Some((1 + blen, SpanCategory::V));
    }

    if matches!(first, b'N' | b'n' | b'P' | b'p')
        && let Some(blen) = match_bracket_digits(&rest[1..])
    {
        return Some((1 + blen, SpanCategory::N));
    }

    if allow_mz_codes && rest.len() >= 2 {
        let two = [rest[0].to_ascii_uppercase(), rest[1].to_ascii_uppercase()];
        if matches!(&two, b"PX" | b"PY" | b"FS") {
            let after = &rest[2..];
            if let Some(blen) = match_bracket_digits(after) {
                return Some((2 + blen, SpanCategory::C));
            }
            if after.first().is_none_or(|b| !b.is_ascii_alphabetic()) {
                return Some((2, SpanCategory::C));
            }
            return None;
        }
    }

    if matches!(first, b'C' | b'c' | b'I' | b'i') {
        let after = &rest[1..];
        if let Some(blen) = match_bracket_digits(after) {
            return Some((1 + blen, SpanCategory::C));
        }
        if after.first().is_none_or(|b| !b.is_ascii_alphabetic()) {
            return Some((1, SpanCategory::C));
        }
        return None;
    }

    if matches!(first, b'G' | b'g' | b'{' | b'}') {
        return Some((1, SpanCategory::V));
    }

    if consumer == ConsumerProfile::Message
        && matches!(first, b'$' | b'.' | b'|' | b'!' | b'>' | b'<' | b'^')
    {
        return Some((1, SpanCategory::C));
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

pub fn apply_protected_spans(source_text: &str, spans: &[ProtectedSpan]) -> AttResult<String> {
    if spans.is_empty() {
        return Ok(source_text.to_string());
    }

    let mut replacements: Vec<(usize, usize, &str)> = Vec::with_capacity(spans.len() * 2);
    for span in spans {
        match span {
            ProtectedSpan::Opaque {
                token,
                start_byte,
                end_byte,
                ..
            } => {
                if *start_byte >= *end_byte
                    || *end_byte > source_text.len()
                    || !source_text.is_char_boundary(*start_byte)
                    || !source_text.is_char_boundary(*end_byte)
                {
                    return Err(AttError::validation(
                        "invalid_protected_span",
                        format!("invalid opaque span byte range [{start_byte}, {end_byte})"),
                    ));
                }
                replacements.push((*start_byte, *end_byte, token.as_str()));
            }
            ProtectedSpan::Wrapper {
                open_token,
                close_token,
                open_original,
                close_original,
                start_byte,
                end_byte,
            } => {
                let open_end = start_byte.saturating_add(open_original.len());
                let close_start = end_byte.saturating_sub(close_original.len());
                if open_original.is_empty()
                    || close_original.is_empty()
                    || *end_byte > source_text.len()
                    || *start_byte >= open_end
                    || open_end > close_start
                    || close_start >= *end_byte
                    || !source_text.is_char_boundary(*start_byte)
                    || !source_text.is_char_boundary(open_end)
                    || !source_text.is_char_boundary(close_start)
                    || !source_text.is_char_boundary(*end_byte)
                {
                    return Err(AttError::validation(
                        "invalid_protected_span",
                        format!("invalid wrapper span byte range [{start_byte}, {end_byte})"),
                    ));
                }
                replacements.push((*start_byte, open_end, open_token.as_str()));
                replacements.push((close_start, *end_byte, close_token.as_str()));
            }
        }
    }

    replacements.sort_by_key(|&(start, end, _)| (start, end));
    for pair in replacements.windows(2) {
        if pair[0].1 > pair[1].0 {
            return Err(AttError::validation(
                "overlapping_protected_spans",
                "protected span replacement pieces overlap",
            ));
        }
    }

    let mut out = String::with_capacity(source_text.len());
    let mut cursor = 0usize;
    for (start, end, token) in replacements {
        if cursor < start {
            out.push_str(&source_text[cursor..start]);
        }
        out.push_str(token);
        cursor = end;
    }
    if cursor < source_text.len() {
        out.push_str(&source_text[cursor..]);
    }
    Ok(out)
}

pub fn validate_and_restore_llm_text(
    _masked_source: &str,
    spans: &[ProtectedSpan],
    llm_output: &str,
) -> Result<String, PlaceholderMismatch> {
    let mut expected_opaque: BTreeMap<&str, (usize, &str)> = BTreeMap::new();
    let mut wrappers_by_open: BTreeMap<&str, (usize, &str)> = BTreeMap::new();
    let mut wrappers_by_close: BTreeMap<&str, (usize, &str)> = BTreeMap::new();
    let mut wrapper_names: Vec<(&str, &str)> = Vec::new();

    for span in spans {
        match span {
            ProtectedSpan::Opaque {
                token, original, ..
            } => {
                if let Some((cnt, prev_orig)) = expected_opaque.get_mut(token.as_str()) {
                    if *prev_orig != original.as_str() {
                        return Err(PlaceholderMismatch {
                            error_code: "invalid_protected_span".to_string(),
                            message: format!(
                                "conflicting originals declared for opaque token `{token}`"
                            ),
                            missing_tokens: Vec::new(),
                            extra_tokens: Vec::new(),
                        });
                    }
                    *cnt += 1;
                } else {
                    expected_opaque.insert(token.as_str(), (1, original.as_str()));
                }
            }
            ProtectedSpan::Wrapper {
                open_token,
                close_token,
                open_original,
                close_original,
                ..
            } => {
                let idx = wrapper_names.len();
                if wrappers_by_open
                    .insert(open_token.as_str(), (idx, open_original.as_str()))
                    .is_some()
                    || wrappers_by_close
                        .insert(close_token.as_str(), (idx, close_original.as_str()))
                        .is_some()
                {
                    return Err(PlaceholderMismatch {
                        error_code: "invalid_protected_span".to_string(),
                        message: format!(
                            "duplicate wrapper token `{open_token}`/`{close_token}` declared"
                        ),
                        missing_tokens: Vec::new(),
                        extra_tokens: Vec::new(),
                    });
                }
                wrapper_names.push((open_token.as_str(), close_token.as_str()));
            }
        }
    }

    let mut actual_opaque: BTreeMap<&str, usize> = BTreeMap::new();
    let mut open_counts = vec![0usize; wrapper_names.len()];
    let mut close_counts = vec![0usize; wrapper_names.len()];
    let mut stack: Vec<usize> = Vec::new();
    let mut missing_tokens: Vec<String> = Vec::new();
    let mut extra_tokens: Vec<String> = Vec::new();
    let mut nesting_err: Option<String> = None;
    let mut restored = String::with_capacity(llm_output.len());

    let mut i = 0usize;
    while i < llm_output.len() {
        let rest = &llm_output[i..];
        let next_open = rest.find('⟪');
        let next_close = rest.find('⟫');

        match (next_open, next_close) {
            (None, None) => {
                restored.push_str(rest);
                break;
            }
            (None, Some(c_rel)) => {
                restored.push_str(&rest[..c_rel]);
                extra_tokens.push("⟫".to_string());
                if nesting_err.is_none() {
                    nesting_err = Some("stray `⟫` delimiter in LLM output".to_string());
                }
                i += c_rel + '⟫'.len_utf8();
            }
            (Some(o_rel), Some(c_rel)) if c_rel < o_rel => {
                restored.push_str(&rest[..c_rel]);
                extra_tokens.push("⟫".to_string());
                if nesting_err.is_none() {
                    nesting_err = Some("stray `⟫` delimiter in LLM output".to_string());
                }
                i += c_rel + '⟫'.len_utf8();
            }
            (Some(o_rel), _) => {
                restored.push_str(&rest[..o_rel]);
                let token_start = i + o_rel;
                let after_open = &llm_output[token_start + '⟪'.len_utf8()..];
                let inner_open = after_open.find('⟪');
                let inner_close = after_open.find('⟫');
                match (inner_open, inner_close) {
                    (Some(io), Some(ic)) if io < ic => {
                        extra_tokens.push("⟪".to_string());
                        if nesting_err.is_none() {
                            nesting_err = Some("unclosed `⟪` delimiter in LLM output".to_string());
                        }
                        i = token_start + '⟪'.len_utf8();
                    }
                    (_, None) => {
                        extra_tokens.push("⟪".to_string());
                        if nesting_err.is_none() {
                            nesting_err = Some("unclosed `⟪` delimiter in LLM output".to_string());
                        }
                        i = token_start + '⟪'.len_utf8();
                    }
                    (_, Some(ic)) => {
                        let token_end = token_start + '⟪'.len_utf8() + ic + '⟫'.len_utf8();
                        let tok = &llm_output[token_start..token_end];
                        if let Some(&(_, original)) = expected_opaque.get(tok) {
                            *actual_opaque.entry(tok).or_insert(0) += 1;
                            restored.push_str(original);
                        } else if let Some(&(w_idx, open_orig)) = wrappers_by_open.get(tok) {
                            open_counts[w_idx] += 1;
                            stack.push(w_idx);
                            restored.push_str(open_orig);
                        } else if let Some(&(w_idx, close_orig)) = wrappers_by_close.get(tok) {
                            close_counts[w_idx] += 1;
                            match stack.pop() {
                                Some(top) if top == w_idx => {}
                                Some(top) => {
                                    if nesting_err.is_none() {
                                        let (_, exp_close) = wrapper_names[top];
                                        nesting_err = Some(format!(
                                            "crossed wrapper nesting: expected `{exp_close}`, found `{tok}`"
                                        ));
                                    }
                                }
                                None => {
                                    if nesting_err.is_none() {
                                        nesting_err = Some(format!(
                                            "unmatched closing wrapper `{tok}` in LLM output"
                                        ));
                                    }
                                }
                            }
                            restored.push_str(close_orig);
                        } else {
                            extra_tokens.push(tok.to_string());
                        }
                        i = token_end;
                    }
                }
            }
        }
    }

    for (tok, (exp_cnt, _)) in expected_opaque {
        let act_cnt = actual_opaque.get(tok).copied().unwrap_or(0);
        for _ in act_cnt..exp_cnt {
            missing_tokens.push(tok.to_string());
        }
        for _ in exp_cnt..act_cnt {
            extra_tokens.push(tok.to_string());
        }
    }

    for (w_idx, (open_tok, close_tok)) in wrapper_names.iter().enumerate() {
        let oc = open_counts[w_idx];
        let cc = close_counts[w_idx];
        if oc == 0 {
            missing_tokens.push((*open_tok).to_string());
        } else if oc > 1 {
            for _ in 1..oc {
                extra_tokens.push((*open_tok).to_string());
            }
        }
        if cc == 0 {
            missing_tokens.push((*close_tok).to_string());
        } else if cc > 1 {
            for _ in 1..cc {
                extra_tokens.push((*close_tok).to_string());
            }
        }
    }

    if nesting_err.is_none() && !stack.is_empty() {
        let top = stack[stack.len() - 1];
        let (open_tok, _) = wrapper_names[top];
        nesting_err = Some(format!("unclosed wrapper `{open_tok}` in LLM output"));
    }

    if !missing_tokens.is_empty() || !extra_tokens.is_empty() || nesting_err.is_some() {
        let mut parts = Vec::new();
        if !missing_tokens.is_empty() {
            parts.push(format!("missing tokens: {}", missing_tokens.join(", ")));
        }
        if !extra_tokens.is_empty() {
            parts.push(format!(
                "unexpected/extra tokens: {}",
                extra_tokens.join(", ")
            ));
        }
        if let Some(ne) = nesting_err {
            parts.push(ne);
        }
        return Err(PlaceholderMismatch {
            error_code: "placeholder_mismatch".to_string(),
            message: parts.join("; "),
            missing_tokens,
            extra_tokens,
        });
    }

    Ok(restored)
}

/// Validate that a manually patched restored text preserves all declared opaque
/// spans (by exact non-overlapping multiset count) and well-nested wrapper pairs.
pub fn validate_restored_patch_text(
    spans: &[ProtectedSpan],
    restored_text: &str,
) -> Result<(), String> {
    if spans.is_empty() {
        return Ok(());
    }

    let mut expected_opaque: BTreeMap<&str, usize> = BTreeMap::new();
    let mut distinct_pairs: Vec<(&str, &str)> = Vec::new();
    let mut expected_pair_counts: Vec<usize> = Vec::new();

    for span in spans {
        match span {
            ProtectedSpan::Opaque { original, .. } => {
                *expected_opaque.entry(original.as_str()).or_insert(0) += 1;
            }
            ProtectedSpan::Wrapper {
                open_original,
                close_original,
                ..
            } => {
                let open = open_original.as_str();
                let close = close_original.as_str();
                if open.is_empty() || close.is_empty() {
                    return Err("wrapper span open/close delimiter cannot be empty".to_string());
                }
                if let Some(idx) = distinct_pairs
                    .iter()
                    .position(|&(o, c)| o == open && c == close)
                {
                    expected_pair_counts[idx] += 1;
                } else {
                    distinct_pairs.push((open, close));
                    expected_pair_counts.push(1);
                }
            }
        }
    }

    let mut delim_indices: BTreeMap<&str, usize> = BTreeMap::new();
    let mut wrapper_delims: Vec<WrapperDelimSpec<'_>> = Vec::new();

    for (pair_idx, &(open, close)) in distinct_pairs.iter().enumerate() {
        let count = expected_pair_counts[pair_idx];
        if open == close {
            let delim_idx = get_or_insert_delim(&mut delim_indices, &mut wrapper_delims, open);
            wrapper_delims[delim_idx].expected_total += count * 2;
            wrapper_delims[delim_idx]
                .roles
                .push(WrapperRole::Symmetric(pair_idx));
        } else {
            let open_idx = get_or_insert_delim(&mut delim_indices, &mut wrapper_delims, open);
            wrapper_delims[open_idx].expected_total += count;
            wrapper_delims[open_idx]
                .roles
                .push(WrapperRole::Open(pair_idx));

            let close_idx = get_or_insert_delim(&mut delim_indices, &mut wrapper_delims, close);
            wrapper_delims[close_idx].expected_total += count;
            wrapper_delims[close_idx]
                .roles
                .push(WrapperRole::Close(pair_idx));
        }
    }

    let mut pure_opaque: Vec<(&str, usize)> = Vec::new();
    for (original, expected_count) in expected_opaque {
        if original.is_empty() {
            continue;
        }
        if let Some(&delim_idx) = delim_indices.get(original) {
            wrapper_delims[delim_idx].opaque_expected += expected_count;
        } else {
            pure_opaque.push((original, expected_count));
        }
    }

    #[derive(Clone, Copy)]
    enum ScanTokenKind {
        Wrapper(usize),
        Opaque,
    }

    struct ScanToken<'a> {
        literal: &'a str,
        expected_count: usize,
        kind: ScanTokenKind,
    }

    let mut scan_tokens: Vec<ScanToken<'_>> =
        Vec::with_capacity(wrapper_delims.len() + pure_opaque.len());
    for (delim_idx, spec) in wrapper_delims.iter().enumerate() {
        scan_tokens.push(ScanToken {
            literal: spec.delim,
            expected_count: spec.expected_total + spec.opaque_expected,
            kind: ScanTokenKind::Wrapper(delim_idx),
        });
    }
    for (original, expected_count) in pure_opaque {
        scan_tokens.push(ScanToken {
            literal: original,
            expected_count,
            kind: ScanTokenKind::Opaque,
        });
    }

    scan_tokens.sort_by(|a, b| {
        b.literal
            .len()
            .cmp(&a.literal.len())
            .then_with(|| {
                matches!(b.kind, ScanTokenKind::Wrapper(_))
                    .cmp(&matches!(a.kind, ScanTokenKind::Wrapper(_)))
            })
            .then_with(|| b.literal.cmp(a.literal))
    });

    let mut occupied: Vec<(usize, usize)> = Vec::new();
    let mut wrapper_events: Vec<(usize, usize, usize)> = Vec::new();

    for token in scan_tokens {
        let mut cursor = 0usize;
        let mut matched_ranges: Vec<(usize, usize)> = Vec::new();

        while cursor + token.literal.len() <= restored_text.len() {
            let Some(rel_pos) = restored_text[cursor..].find(token.literal) else {
                break;
            };
            let start = cursor + rel_pos;
            let end = start + token.literal.len();
            if let Some(&(_, occ_end)) = occupied.iter().find(|&&(os, oe)| start < oe && end > os) {
                cursor = occ_end;
            } else {
                matched_ranges.push((start, end));
                cursor = end;
            }
        }

        let actual_count = matched_ranges.len();
        if actual_count != token.expected_count {
            return match token.kind {
                ScanTokenKind::Wrapper(delim_idx)
                    if wrapper_delims[delim_idx].opaque_expected > 0 =>
                {
                    Err(format!(
                        "protected literal `{}` expected {} occurrence(s) ({} wrapper, {} opaque), found {actual_count}",
                        token.literal,
                        token.expected_count,
                        wrapper_delims[delim_idx].expected_total,
                        wrapper_delims[delim_idx].opaque_expected,
                    ))
                }
                ScanTokenKind::Wrapper(_) => Err(format!(
                    "wrapper delimiter `{}` expected {} occurrence(s), found {actual_count}",
                    token.literal, token.expected_count
                )),
                ScanTokenKind::Opaque => Err(format!(
                    "opaque protected span `{}` expected {} occurrence(s), found {actual_count}",
                    token.literal, token.expected_count
                )),
            };
        }

        for (start, end) in matched_ranges {
            occupied.push((start, end));
            if let ScanTokenKind::Wrapper(delim_idx) = token.kind {
                wrapper_events.push((start, end, delim_idx));
            }
        }
    }

    if !distinct_pairs.is_empty() {
        wrapper_events.sort_by_key(|&(start, end, _)| (start, end));
        for pair in wrapper_events.windows(2) {
            if pair[0].1 > pair[1].0 {
                return Err("overlapping wrapper delimiters detected in patched text".to_string());
            }
        }
        validate_wrapper_nesting(
            &wrapper_events,
            &wrapper_delims,
            &distinct_pairs,
            &expected_pair_counts,
        )?;
    }

    Ok(())
}

#[derive(Clone, Copy)]
enum WrapperRole {
    Open(usize),
    Close(usize),
    Symmetric(usize),
}

struct WrapperDelimSpec<'a> {
    delim: &'a str,
    expected_total: usize,
    opaque_expected: usize,
    roles: Vec<WrapperRole>,
}

fn get_or_insert_delim<'a>(
    delim_indices: &mut BTreeMap<&'a str, usize>,
    wrapper_delims: &mut Vec<WrapperDelimSpec<'a>>,
    delim: &'a str,
) -> usize {
    if let Some(&idx) = delim_indices.get(delim) {
        idx
    } else {
        let idx = wrapper_delims.len();
        delim_indices.insert(delim, idx);
        wrapper_delims.push(WrapperDelimSpec {
            delim,
            expected_total: 0,
            opaque_expected: 0,
            roles: Vec::new(),
        });
        idx
    }
}

fn validate_wrapper_nesting(
    events: &[(usize, usize, usize)],
    wrapper_delims: &[WrapperDelimSpec<'_>],
    distinct_pairs: &[(&str, &str)],
    expected_pair_counts: &[usize],
) -> Result<(), String> {
    #[derive(Clone, Copy)]
    enum Transition {
        Pop(usize),
        Push(usize),
        SkipOpaque(usize),
    }

    type FailedStateKey = (usize, Vec<usize>, Vec<usize>, Vec<usize>);

    struct SearchCtx<'a> {
        events: &'a [(usize, usize, usize)],
        wrapper_delims: &'a [WrapperDelimSpec<'a>],
        distinct_pairs: &'a [(&'a str, &'a str)],
        expected_pair_counts: &'a [usize],
        failed_states: HashSet<FailedStateKey>,
        best_error: Option<(usize, String)>,
        steps: usize,
    }

    impl<'a> SearchCtx<'a> {
        fn record_error(&mut self, pos: usize, msg: String) {
            let replace = match &self.best_error {
                None => true,
                Some((best_pos, _)) => pos > *best_pos,
            };
            if replace {
                self.best_error = Some((pos, msg));
            }
        }

        fn solve(
            &mut self,
            mut pos: usize,
            stack: &mut Vec<usize>,
            remaining_opens: &mut Vec<usize>,
            matched_counts: &mut Vec<usize>,
            remaining_opaque: &mut Vec<usize>,
        ) -> bool {
            let mut undo: Vec<Transition> = Vec::new();

            let result = loop {
                self.steps += 1;
                if self.steps > 200_000 {
                    self.record_error(
                        pos,
                        "wrapper nesting validation exceeded backtracking limit".to_string(),
                    );
                    break false;
                }

                if pos == self.events.len() {
                    if let Some(&unclosed) = stack.last() {
                        let (open, _) = self.distinct_pairs[unclosed];
                        self.record_error(
                            pos,
                            format!("unclosed wrapper `{open}` in patched text"),
                        );
                        break false;
                    }
                    let mut counts_ok = true;
                    for (idx, &actual) in matched_counts.iter().enumerate() {
                        let expected = self.expected_pair_counts[idx];
                        if actual != expected {
                            let (open, close) = self.distinct_pairs[idx];
                            self.record_error(
                                pos,
                                format!(
                                    "wrapper `{open}...{close}` expected {expected} pair(s), found {actual}"
                                ),
                            );
                            counts_ok = false;
                            break;
                        }
                    }
                    if !counts_ok {
                        break false;
                    }
                    if let Some((delim_idx, &rem)) =
                        remaining_opaque.iter().enumerate().find(|&(_, &c)| c > 0)
                    {
                        self.record_error(
                            pos,
                            format!(
                                "opaque protected span `{}` missing {rem} occurrence(s)",
                                self.wrapper_delims[delim_idx].delim
                            ),
                        );
                        break false;
                    }
                    break true;
                }

                let (_, _, delim_idx) = self.events[pos];
                let spec = &self.wrapper_delims[delim_idx];

                let mut transitions: Vec<Transition> = Vec::new();
                if let Some(&top) = stack.last() {
                    let can_close_top = spec.roles.iter().any(|role| {
                        matches!(
                            role,
                            WrapperRole::Close(p) | WrapperRole::Symmetric(p) if *p == top
                        )
                    });
                    if can_close_top && matched_counts[top] < self.expected_pair_counts[top] {
                        transitions.push(Transition::Pop(top));
                    }
                }

                for &role in &spec.roles {
                    match role {
                        WrapperRole::Open(p) => {
                            if remaining_opens[p] > 0 {
                                transitions.push(Transition::Push(p));
                            }
                        }
                        WrapperRole::Symmetric(p) => {
                            if stack.last() != Some(&p) && remaining_opens[p] > 0 {
                                transitions.push(Transition::Push(p));
                            }
                        }
                        WrapperRole::Close(_) => {}
                    }
                }

                if remaining_opaque[delim_idx] > 0 {
                    transitions.push(Transition::SkipOpaque(delim_idx));
                }

                if transitions.is_empty() {
                    if let Some(&top) = stack.last() {
                        let (exp_open, _) = self.distinct_pairs[top];
                        self.record_error(
                            pos,
                            format!(
                                "mismatched wrapper nesting: expected closing for `{exp_open}`, found `{}`",
                                spec.delim
                            ),
                        );
                    } else if spec
                        .roles
                        .iter()
                        .any(|r| matches!(r, WrapperRole::Close(_)))
                    {
                        self.record_error(
                            pos,
                            format!("unmatched closing wrapper `{}` in patched text", spec.delim),
                        );
                    } else {
                        self.record_error(
                            pos,
                            format!("unexpected delimiter `{}` in patched text", spec.delim),
                        );
                    }
                    break false;
                }

                if transitions.len() == 1 {
                    match transitions[0] {
                        Transition::Pop(top) => {
                            stack.pop();
                            matched_counts[top] += 1;
                            undo.push(Transition::Pop(top));
                        }
                        Transition::Push(p) => {
                            remaining_opens[p] -= 1;
                            stack.push(p);
                            undo.push(Transition::Push(p));
                        }
                        Transition::SkipOpaque(d) => {
                            remaining_opaque[d] -= 1;
                            undo.push(Transition::SkipOpaque(d));
                        }
                    }
                    pos += 1;
                    continue;
                }

                let state_key = (
                    pos,
                    stack.clone(),
                    remaining_opens.clone(),
                    remaining_opaque.clone(),
                );
                if self.failed_states.contains(&state_key) {
                    break false;
                }

                let mut solved = false;
                for tr in transitions {
                    match tr {
                        Transition::Pop(top) => {
                            stack.pop();
                            matched_counts[top] += 1;
                            if self.solve(
                                pos + 1,
                                stack,
                                remaining_opens,
                                matched_counts,
                                remaining_opaque,
                            ) {
                                solved = true;
                                break;
                            }
                            matched_counts[top] -= 1;
                            stack.push(top);
                        }
                        Transition::Push(p) => {
                            remaining_opens[p] -= 1;
                            stack.push(p);
                            if self.solve(
                                pos + 1,
                                stack,
                                remaining_opens,
                                matched_counts,
                                remaining_opaque,
                            ) {
                                solved = true;
                                break;
                            }
                            stack.pop();
                            remaining_opens[p] += 1;
                        }
                        Transition::SkipOpaque(d) => {
                            remaining_opaque[d] -= 1;
                            if self.solve(
                                pos + 1,
                                stack,
                                remaining_opens,
                                matched_counts,
                                remaining_opaque,
                            ) {
                                solved = true;
                                break;
                            }
                            remaining_opaque[d] += 1;
                        }
                    }
                }

                if !solved {
                    self.failed_states.insert(state_key);
                }
                break solved;
            };

            if !result {
                for tr in undo.into_iter().rev() {
                    match tr {
                        Transition::Pop(top) => {
                            matched_counts[top] -= 1;
                            stack.push(top);
                        }
                        Transition::Push(p) => {
                            stack.pop();
                            remaining_opens[p] += 1;
                        }
                        Transition::SkipOpaque(d) => {
                            remaining_opaque[d] += 1;
                        }
                    }
                }
            }

            result
        }
    }

    let mut ctx = SearchCtx {
        events,
        wrapper_delims,
        distinct_pairs,
        expected_pair_counts,
        failed_states: HashSet::new(),
        best_error: None,
        steps: 0,
    };

    let mut stack = Vec::new();
    let mut remaining_opens = expected_pair_counts.to_vec();
    let mut matched_counts = vec![0usize; distinct_pairs.len()];
    let mut remaining_opaque: Vec<usize> =
        wrapper_delims.iter().map(|s| s.opaque_expected).collect();

    if ctx.solve(
        0,
        &mut stack,
        &mut remaining_opens,
        &mut matched_counts,
        &mut remaining_opaque,
    ) {
        Ok(())
    } else {
        Err(ctx
            .best_error
            .map(|(_, msg)| msg)
            .unwrap_or_else(|| "mismatched wrapper nesting in patched text".to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::EXIT_VALIDATION_OR_CONFLICT;

    #[test]
    fn placeholder_rules_rejects_utf8_bom_with_exit_2() {
        let with_bom = "\u{FEFF}version = 2\nrule = []\n";
        let err_str = PlaceholderRules::parse_toml(with_bom).unwrap_err();
        assert_eq!(err_str.exit_code(), EXIT_VALIDATION_OR_CONFLICT);

        let err_bytes = PlaceholderRules::parse_toml_bytes(with_bom.as_bytes()).unwrap_err();
        assert_eq!(err_bytes.exit_code(), EXIT_VALIDATION_OR_CONFLICT);
    }
}

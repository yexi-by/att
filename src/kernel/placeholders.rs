use std::cmp::Reverse;
use std::collections::{BTreeMap, HashSet, VecDeque};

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

    // 阶段 1：自定义占位符规则（`placeholders.toml` v2）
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

    // 阶段 2：内置 RPG Maker 控制码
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

    // 阶段 3：对所有未覆盖切片中的字面量 `⟪` / `⟫` 进行转义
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

    // 阶段 4：按从左到右的确定性顺序分配占位符标记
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

    // 阶段 5：生成掩码文本 masked_source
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
    resolve_rpgm_contract_from_parts(&unit.locator_json, unit.role, group_kind, engine_flavor)
}

fn resolve_rpgm_contract_from_parts(
    locator_json: &Value,
    role: UnitRole,
    group_kind: GroupKind,
    engine_flavor: Option<EngineFlavor>,
) -> ControlContract {
    let loc_kind = locator_json.get("kind").and_then(Value::as_str);
    match loc_kind {
        Some("rpgm_db") => {
            let file = locator_json
                .get("file")
                .and_then(Value::as_str)
                .unwrap_or("");
            let field = locator_json
                .get("field")
                .and_then(Value::as_str)
                .unwrap_or("");
            database_control_contract(engine_flavor, file, field)
        }
        Some("rpgm_system") => {
            let ptr = locator_json
                .get("json_pointer")
                .and_then(Value::as_str)
                .unwrap_or("");
            system_control_contract(ptr)
        }
        Some("rpgm_event_lines") => {
            if role == UnitRole::Speaker {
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
            let consumer = match role {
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
            let consumer = match locator_json.get("consumer").and_then(Value::as_str) {
                Some("plain_text") => ConsumerProfile::Plain,
                Some("extended_text") => ConsumerProfile::Extended,
                Some("message_text") | None => ConsumerProfile::Message,
                Some(_) => ConsumerProfile::Message,
            };
            let format_arity = locator_json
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

        if contract.consumer == ConsumerProfile::Message && b == 0x0C {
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

/// 校验译文必须满足的硬不变量：
/// 1. 非空原文（豁免含 `U+000C` 换页符的特例）不得产出空字符串或纯空白译文；
/// 2. 译文不得包含 `\r`、`\0` 或 UTF-8 BOM（`\u{FEFF}`）；
/// 3. 单行结构角色（`Speaker`/`Choice`/`Name`/`Title`/`Label`）在原文不含 `\n` 时，译文不得包含 `\n`。
pub fn validate_translation_invariants(
    source_text: &str,
    translated_text: &str,
    role: UnitRole,
) -> Result<(), String> {
    if translated_text.contains('\r') {
        return Err("译文包含非法回车符 `\\r`（CR）".to_string());
    }
    if translated_text.contains('\0') {
        return Err("译文包含非法空字节 `\\0`（NUL）".to_string());
    }
    if translated_text.contains('\u{FEFF}') {
        return Err("译文包含非法 UTF-8 BOM（`\\u{FEFF}`）".to_string());
    }

    let source_has_content = !source_text.trim().is_empty();
    let exempt_form_feed = source_text.contains('\u{000C}') && translated_text.contains('\u{000C}');
    if source_has_content && translated_text.trim().is_empty() && !exempt_form_feed {
        return Err("非空原文产出空字符串或纯空白译文".to_string());
    }

    let is_single_line_role = matches!(
        role,
        UnitRole::Speaker | UnitRole::Choice | UnitRole::Name | UnitRole::Title | UnitRole::Label
    );
    if is_single_line_role && !source_text.contains('\n') && translated_text.contains('\n') {
        return Err(format!(
            "单行结构角色 `{role}` 的原文不含换行符，译文禁止包含 `\\n`"
        ));
    }

    Ok(())
}

#[derive(Debug, Clone, Copy)]
enum BuiltinRescanPolicy {
    None,
    RpgMaker {
        contract: ControlContract,
        engine_flavor: Option<EngineFlavor>,
    },
}

fn is_format_arg_literal(original: &str) -> bool {
    let bytes = original.as_bytes();
    bytes.len() >= 2 && bytes[0] == b'%' && bytes[1..].iter().all(u8::is_ascii_digit)
}

fn is_ordered_rpgm_builtin_opaque(token: &str, original: &str) -> bool {
    if is_format_arg_literal(original) {
        return false;
    }
    if token == "⟪nl⟫" {
        return original == "\u{000C}";
    }
    let is_builtin_token =
        token.starts_with("⟪v") || token.starts_with("⟪n") || token.starts_with("⟪c");
    is_builtin_token && matches!(original.as_bytes().first(), Some(b'\\' | 0x1B))
}

fn masked_slice_has_natural_text(masked_slice: &str) -> bool {
    let mut i = 0usize;
    while i < masked_slice.len() {
        let rest = &masked_slice[i..];
        if let Some(o_rel) = rest.find('⟪') {
            if rest[..o_rel].chars().any(|ch| !ch.is_whitespace()) {
                return true;
            }
            let after_open = &rest[o_rel + '⟪'.len_utf8()..];
            if let Some(c_rel) = after_open.find('⟫') {
                i += o_rel + '⟪'.len_utf8() + c_rel + '⟫'.len_utf8();
            } else {
                // 未闭合的 `⟪` 当作文本处理
                return true;
            }
        } else {
            return rest.chars().any(|ch| !ch.is_whitespace());
        }
    }
    false
}

fn extract_masked_wrapper_inners<'a>(
    masked_source: &'a str,
    wrappers_by_open: &BTreeMap<&str, (usize, &str)>,
    wrappers_by_close: &BTreeMap<&str, (usize, &str)>,
    wrapper_count: usize,
) -> Vec<Option<&'a str>> {
    let mut open_ends: Vec<Option<usize>> = vec![None; wrapper_count];
    let mut inners: Vec<Option<&'a str>> = vec![None; wrapper_count];
    let mut stack: Vec<usize> = Vec::new();
    let mut i = 0usize;

    while i < masked_source.len() {
        let rest = &masked_source[i..];
        let Some(o_rel) = rest.find('⟪') else {
            break;
        };
        let token_start = i + o_rel;
        let after_open = &masked_source[token_start + '⟪'.len_utf8()..];
        let Some(c_rel) = after_open.find('⟫') else {
            break;
        };
        let token_end = token_start + '⟪'.len_utf8() + c_rel + '⟫'.len_utf8();
        let tok = &masked_source[token_start..token_end];
        if let Some(&(w_idx, _)) = wrappers_by_open.get(tok) {
            if open_ends[w_idx].is_none() {
                open_ends[w_idx] = Some(token_end);
            }
            stack.push(w_idx);
        } else if let Some(&(w_idx, _)) = wrappers_by_close.get(tok)
            && stack.last() == Some(&w_idx)
        {
            stack.pop();
            if let Some(inner_start) = open_ends[w_idx]
                && inners[w_idx].is_none()
            {
                inners[w_idx] = Some(&masked_source[inner_start..token_start]);
            }
        }
        i = token_end;
    }

    inners
}

fn collect_uncovered_masked_slices(masked_source: &str) -> Vec<&str> {
    let mut slices = Vec::new();
    let mut i = 0usize;
    while i < masked_source.len() {
        let rest = &masked_source[i..];
        if let Some(o_rel) = rest.find('⟪') {
            if o_rel > 0 {
                slices.push(&rest[..o_rel]);
            }
            let after_open = &rest[o_rel + '⟪'.len_utf8()..];
            if let Some(c_rel) = after_open.find('⟫') {
                i += o_rel + '⟪'.len_utf8() + c_rel + '⟫'.len_utf8();
            } else {
                slices.push(&rest[o_rel..]);
                break;
            }
        } else {
            if !rest.is_empty() {
                slices.push(rest);
            }
            break;
        }
    }
    slices
}

fn format_control_for_diagnostic(raw: &str) -> String {
    if raw == "\u{000C}" {
        "\\u{000C}".to_string()
    } else {
        raw.to_string()
    }
}

fn count_rpgm_builtins_in_slices(
    slices: &[&str],
    contract: ControlContract,
    engine_flavor: Option<EngineFlavor>,
) -> BTreeMap<String, usize> {
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for &slice in slices {
        if slice.is_empty() {
            continue;
        }
        for raw in scan_rpgm_builtin_slice(slice, 0, contract, engine_flavor) {
            let lit = &slice[raw.start()..raw.end()];
            *counts.entry(lit.to_string()).or_insert(0) += 1;
        }
    }
    counts
}

fn find_fabricated_rpgm_controls(
    baseline: &BTreeMap<String, usize>,
    actual: &BTreeMap<String, usize>,
) -> Vec<String> {
    let mut fabricated = Vec::new();
    for (lit, &act_cnt) in actual {
        let base_cnt = baseline.get(lit).copied().unwrap_or(0);
        for _ in base_cnt..act_cnt {
            fabricated.push(format_control_for_diagnostic(lit));
        }
    }
    fabricated
}

pub fn validate_and_restore_llm_text(
    masked_source: &str,
    spans: &[ProtectedSpan],
    llm_output: &str,
) -> Result<String, PlaceholderMismatch> {
    validate_and_restore_llm_text_impl(
        masked_source,
        spans,
        llm_output,
        BuiltinRescanPolicy::RpgMaker {
            contract: ControlContract {
                consumer: ConsumerProfile::Message,
                format_arity: None,
            },
            engine_flavor: None,
        },
    )
}

/// 结合单元适配器与 RPG Maker 消费契约，校验并还原 LLM 译文，
/// 同时拦截凭空新增的内置控制符、控制符顺序反转及 Wrapper 空壳移位。
#[allow(clippy::too_many_arguments)]
pub fn validate_and_restore_llm_text_for_unit(
    adapter: AdapterKind,
    engine_flavor: Option<EngineFlavor>,
    group_kind: Option<GroupKind>,
    role: UnitRole,
    locator_json: Option<&Value>,
    masked_source: &str,
    spans: &[ProtectedSpan],
    llm_output: &str,
) -> Result<String, PlaceholderMismatch> {
    let policy = match adapter {
        AdapterKind::Jsonl => BuiltinRescanPolicy::None,
        AdapterKind::RpgMaker => {
            let contract = match (locator_json, group_kind) {
                (Some(loc), Some(kind)) => {
                    resolve_rpgm_contract_from_parts(loc, role, kind, engine_flavor)
                }
                _ => ControlContract {
                    consumer: ConsumerProfile::Message,
                    format_arity: None,
                },
            };
            BuiltinRescanPolicy::RpgMaker {
                contract,
                engine_flavor,
            }
        }
    };
    validate_and_restore_llm_text_impl(masked_source, spans, llm_output, policy)
}

fn validate_and_restore_llm_text_impl(
    masked_source: &str,
    spans: &[ProtectedSpan],
    llm_output: &str,
    rescan_policy: BuiltinRescanPolicy,
) -> Result<String, PlaceholderMismatch> {
    let mut expected_opaque: BTreeMap<&str, (usize, &str)> = BTreeMap::new();
    let mut wrappers_by_open: BTreeMap<&str, (usize, &str)> = BTreeMap::new();
    let mut wrappers_by_close: BTreeMap<&str, (usize, &str)> = BTreeMap::new();
    let mut wrapper_names: Vec<(&str, &str)> = Vec::new();
    let mut ordered_spans: Vec<(usize, &str, &str)> = Vec::new();

    for span in spans {
        match span {
            ProtectedSpan::Opaque {
                token,
                original,
                start_byte,
                ..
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
                if is_ordered_rpgm_builtin_opaque(token, original) {
                    ordered_spans.push((*start_byte, token.as_str(), original.as_str()));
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

    ordered_spans.sort_by_key(|&(start_byte, _, _)| start_byte);
    let ordered_token_set: HashSet<&str> = ordered_spans.iter().map(|&(_, tok, _)| tok).collect();

    let mut actual_opaque: BTreeMap<&str, usize> = BTreeMap::new();
    let mut actual_ordered: Vec<(&str, &str)> = Vec::with_capacity(ordered_spans.len());
    let mut open_counts = vec![0usize; wrapper_names.len()];
    let mut close_counts = vec![0usize; wrapper_names.len()];
    let mut wrapper_open_ends: Vec<Option<usize>> = vec![None; wrapper_names.len()];
    let mut wrapper_inner_slices: Vec<Option<&str>> = vec![None; wrapper_names.len()];
    let mut stack: Vec<usize> = Vec::new();
    let mut missing_tokens: Vec<String> = Vec::new();
    let mut extra_tokens: Vec<String> = Vec::new();
    let mut nesting_err: Option<String> = None;
    let mut restored = String::with_capacity(llm_output.len());
    let mut restored_protected_ranges: Vec<(usize, usize)> = Vec::new();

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
                            if ordered_token_set.contains(tok) {
                                actual_ordered.push((tok, original));
                            }
                            let start = restored.len();
                            restored.push_str(original);
                            let end = restored.len();
                            if start < end {
                                restored_protected_ranges.push((start, end));
                            }
                        } else if let Some(&(w_idx, open_orig)) = wrappers_by_open.get(tok) {
                            open_counts[w_idx] += 1;
                            if open_counts[w_idx] == 1 {
                                wrapper_open_ends[w_idx] = Some(token_end);
                            }
                            stack.push(w_idx);
                            let start = restored.len();
                            restored.push_str(open_orig);
                            let end = restored.len();
                            if start < end {
                                restored_protected_ranges.push((start, end));
                            }
                        } else if let Some(&(w_idx, close_orig)) = wrappers_by_close.get(tok) {
                            close_counts[w_idx] += 1;
                            match stack.pop() {
                                Some(top) if top == w_idx => {
                                    if close_counts[w_idx] == 1
                                        && let Some(inner_start) = wrapper_open_ends[w_idx]
                                    {
                                        wrapper_inner_slices[w_idx] =
                                            Some(&llm_output[inner_start..token_start]);
                                    }
                                }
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
                            let start = restored.len();
                            restored.push_str(close_orig);
                            let end = restored.len();
                            if start < end {
                                restored_protected_ranges.push((start, end));
                            }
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

    // 校验 RPG Maker 内置 Opaque 控制符相对顺序（豁免 %N 格式参数）
    let expected_originals: Vec<&str> = ordered_spans.iter().map(|&(_, _, orig)| orig).collect();
    let actual_originals: Vec<&str> = actual_ordered.iter().map(|&(_, orig)| orig).collect();
    if expected_originals != actual_originals {
        let exp_tokens: Vec<&str> = ordered_spans.iter().map(|&(_, tok, _)| tok).collect();
        let act_tokens: Vec<&str> = actual_ordered.iter().map(|&(tok, _)| tok).collect();
        return Err(PlaceholderMismatch {
            error_code: "placeholder_mismatch".to_string(),
            message: format!(
                "RPG Maker builtin control code relative order changed: expected [{}], got [{}]",
                exp_tokens.join(", "),
                act_tokens.join(", "),
            ),
            missing_tokens: Vec::new(),
            extra_tokens: Vec::new(),
        });
    }

    // 校验 Wrapper 内部内容形状（防止内容移出留下空壳，或向原文空壳填入正文）
    if !wrapper_names.is_empty() && !masked_source.is_empty() {
        let src_inners = extract_masked_wrapper_inners(
            masked_source,
            &wrappers_by_open,
            &wrappers_by_close,
            wrapper_names.len(),
        );
        for (w_idx, (open_tok, close_tok)) in wrapper_names.iter().enumerate() {
            if let (Some(src_inner), Some(out_inner)) =
                (src_inners[w_idx], wrapper_inner_slices[w_idx])
            {
                let src_non_empty = !src_inner.trim().is_empty();
                let out_non_empty = !out_inner.trim().is_empty();
                let src_has_natural = masked_slice_has_natural_text(src_inner);
                let out_has_natural = masked_slice_has_natural_text(out_inner);

                if src_has_natural && !out_has_natural {
                    return Err(PlaceholderMismatch {
                        error_code: "placeholder_mismatch".to_string(),
                        message: format!(
                            "wrapper `{open_tok}...{close_tok}` had non-empty natural text in source but was emptied in LLM output"
                        ),
                        missing_tokens: Vec::new(),
                        extra_tokens: Vec::new(),
                    });
                }
                if !src_non_empty && out_non_empty {
                    return Err(PlaceholderMismatch {
                        error_code: "placeholder_mismatch".to_string(),
                        message: format!(
                            "wrapper `{open_tok}...{close_tok}` was empty in source but received content in LLM output"
                        ),
                        missing_tokens: Vec::new(),
                        extra_tokens: Vec::new(),
                    });
                }
                if src_non_empty && !out_non_empty {
                    return Err(PlaceholderMismatch {
                        error_code: "placeholder_mismatch".to_string(),
                        message: format!(
                            "wrapper `{open_tok}...{close_tok}` was non-empty in source but became an empty shell in LLM output"
                        ),
                        missing_tokens: Vec::new(),
                        extra_tokens: Vec::new(),
                    });
                }
            }
        }
    }

    // 还原后重扫未受保护切片，拦截凭空新增的 RPG Maker 内置控制符
    if let BuiltinRescanPolicy::RpgMaker {
        contract,
        engine_flavor,
    } = rescan_policy
    {
        let src_uncovered = collect_uncovered_masked_slices(masked_source);
        let baseline = count_rpgm_builtins_in_slices(&src_uncovered, contract, engine_flavor);

        let restored_uncovered_ranges =
            compute_uncovered_slices(restored.len(), &restored_protected_ranges);
        let restored_uncovered: Vec<&str> = restored_uncovered_ranges
            .iter()
            .map(|&(s, e)| &restored[s..e])
            .collect();
        let actual = count_rpgm_builtins_in_slices(&restored_uncovered, contract, engine_flavor);

        let fabricated = find_fabricated_rpgm_controls(&baseline, &actual);
        if !fabricated.is_empty() {
            return Err(PlaceholderMismatch {
                error_code: "placeholder_mismatch".to_string(),
                message: format!(
                    "LLM output introduced unexpected RPG Maker builtin control code(s): {}",
                    fabricated.join(", ")
                ),
                missing_tokens: Vec::new(),
                extra_tokens: fabricated,
            });
        }
    }

    Ok(restored)
}

fn is_explicit_control_char(ch: char) -> bool {
    ch.is_control()
        || matches!(
            ch,
            '\\' | '%'
                | '<'
                | '>'
                | '{'
                | '}'
                | '['
                | ']'
                | '$'
                | '@'
                | '#'
                | '|'
                | '^'
                | '~'
                | '`'
                | '*'
                | '_'
                | '='
                | '&'
                | '⟪'
                | '⟫'
        )
}

fn is_relaxed_whitespace_or_punct_custom_opaque(token: &str, original: &str) -> bool {
    if !token.starts_with("⟪p") || original.is_empty() {
        return false;
    }
    original
        .chars()
        .all(|ch| ch == '\t' || (!ch.is_alphanumeric() && !is_explicit_control_char(ch)))
}

struct MatchedRestoredSpans<'a> {
    occupied: Vec<(usize, usize)>,
    replacements: Vec<(usize, usize, &'a str)>,
}

/// 校验手动修补后的还原文本是否完整保留所有已声明的不透明片段及合法嵌套的包裹标签对。
/// 对纯空白/普通标点类的自定义 `Opaque`（如 `\A　`）采用 `>= expected_count` 且位置保留策略，
/// 对内置控制符与含明确控制符号的自定义规则维持严格计数校验。
pub fn validate_restored_patch_text(
    spans: &[ProtectedSpan],
    restored_text: &str,
) -> Result<(), String> {
    if spans.is_empty() {
        return Ok(());
    }
    let _ = match_and_validate_restored_spans(spans, restored_text, None)?;
    Ok(())
}

/// 结合单元适配器与 RPG Maker 契约校验修补后的还原文本：
/// 在 `validate_restored_patch_text` 基础上，额外重扫未受保护切片以拦截凭空新增的内置控制符。
#[allow(clippy::too_many_arguments)]
pub fn validate_restored_patch_text_for_unit(
    adapter: AdapterKind,
    engine_flavor: Option<EngineFlavor>,
    group_kind: Option<GroupKind>,
    role: UnitRole,
    locator_json: Option<&Value>,
    source_text: &str,
    spans: &[ProtectedSpan],
    restored_text: &str,
) -> Result<(), String> {
    let matched = if spans.is_empty() {
        MatchedRestoredSpans {
            occupied: Vec::new(),
            replacements: Vec::new(),
        }
    } else {
        match_and_validate_restored_spans(spans, restored_text, Some(source_text.len()))?
    };

    if adapter == AdapterKind::RpgMaker {
        let contract = match (locator_json, group_kind) {
            (Some(loc), Some(kind)) => {
                resolve_rpgm_contract_from_parts(loc, role, kind, engine_flavor)
            }
            _ => ControlContract {
                consumer: ConsumerProfile::Message,
                format_arity: None,
            },
        };

        let mut source_occupied: Vec<(usize, usize)> = Vec::new();
        for span in spans {
            match span {
                ProtectedSpan::Opaque {
                    start_byte,
                    end_byte,
                    ..
                } => {
                    if *start_byte < *end_byte && *end_byte <= source_text.len() {
                        source_occupied.push((*start_byte, *end_byte));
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
                    if *start_byte < open_end && open_end <= source_text.len() {
                        source_occupied.push((*start_byte, open_end));
                    }
                    if close_start < *end_byte && *end_byte <= source_text.len() {
                        source_occupied.push((close_start, *end_byte));
                    }
                }
            }
        }
        let src_uncovered_ranges = compute_uncovered_slices(source_text.len(), &source_occupied);
        let src_uncovered: Vec<&str> = src_uncovered_ranges
            .iter()
            .map(|&(s, e)| &source_text[s..e])
            .collect();
        let baseline = count_rpgm_builtins_in_slices(&src_uncovered, contract, engine_flavor);

        let tgt_uncovered_ranges = compute_uncovered_slices(restored_text.len(), &matched.occupied);
        let tgt_uncovered: Vec<&str> = tgt_uncovered_ranges
            .iter()
            .map(|&(s, e)| &restored_text[s..e])
            .collect();
        let actual = count_rpgm_builtins_in_slices(&tgt_uncovered, contract, engine_flavor);

        let fabricated = find_fabricated_rpgm_controls(&baseline, &actual);
        if !fabricated.is_empty() {
            return Err(format!(
                "patched text introduced unexpected RPG Maker builtin control code(s): {}",
                fabricated.join(", ")
            ));
        }
    }

    Ok(())
}

fn escape_bare_placeholder_brackets(text: &str) -> String {
    if !text.contains('⟪') && !text.contains('⟫') {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len() + 16);
    for ch in text.chars() {
        match ch {
            '⟪' => out.push_str("⟪lbr⟫"),
            '⟫' => out.push_str("⟪rbr⟫"),
            _ => out.push(ch),
        }
    }
    out
}

/// 将已还原的译文按 `ProtectedSpan` 重新映射回 ATT 2.0 掩码占位符空间（`⟪...⟫`），
/// 并将未覆盖区域中的字面 `⟪`/`⟫` 转义为 `⟪lbr⟫`/`⟪rbr⟫`。
/// 若译文无法与 `spans` 安全一一对应（如缺失占位符或包裹标签嵌套非法），返回 `None`。
pub fn remask_translated_text(translated: &str, spans: &[ProtectedSpan]) -> Option<String> {
    if spans.is_empty() {
        return Some(escape_bare_placeholder_brackets(translated));
    }
    let mut matched = match_and_validate_restored_spans(spans, translated, None).ok()?;
    matched
        .replacements
        .sort_by_key(|&(start, end, _)| (start, end));
    for pair in matched.replacements.windows(2) {
        if pair[0].1 > pair[1].0 {
            return None;
        }
    }

    let mut out = String::with_capacity(translated.len());
    let mut cursor = 0usize;
    for (start, end, token) in matched.replacements {
        if cursor < start {
            out.push_str(&escape_bare_placeholder_brackets(
                &translated[cursor..start],
            ));
        }
        out.push_str(token);
        cursor = end;
    }
    if cursor < translated.len() {
        out.push_str(&escape_bare_placeholder_brackets(&translated[cursor..]));
    }
    Some(out)
}

fn match_and_validate_restored_spans<'a>(
    spans: &'a [ProtectedSpan],
    restored_text: &str,
    source_len: Option<usize>,
) -> Result<MatchedRestoredSpans<'a>, String> {
    struct OpaqueGroup<'a> {
        entries: Vec<(usize, usize, &'a str)>, // (start_byte, end_byte, token)
        all_relaxed: bool,
    }

    let mut expected_opaque: BTreeMap<&'a str, OpaqueGroup<'a>> = BTreeMap::new();
    let mut distinct_pairs: Vec<(&'a str, &'a str)> = Vec::new();
    let mut expected_pair_counts: Vec<usize> = Vec::new();
    let mut pair_token_entries: Vec<Vec<(usize, &'a str, &'a str)>> = Vec::new();

    for span in spans {
        match span {
            ProtectedSpan::Opaque {
                token,
                original,
                start_byte,
                end_byte,
            } => {
                let relaxed = is_relaxed_whitespace_or_punct_custom_opaque(token, original);
                let grp = expected_opaque
                    .entry(original.as_str())
                    .or_insert_with(|| OpaqueGroup {
                        entries: Vec::new(),
                        all_relaxed: true,
                    });
                grp.entries.push((*start_byte, *end_byte, token.as_str()));
                grp.all_relaxed &= relaxed;
            }
            ProtectedSpan::Wrapper {
                open_token,
                close_token,
                open_original,
                close_original,
                start_byte,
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
                    pair_token_entries[idx].push((
                        *start_byte,
                        open_token.as_str(),
                        close_token.as_str(),
                    ));
                } else {
                    distinct_pairs.push((open, close));
                    expected_pair_counts.push(1);
                    pair_token_entries.push(vec![(
                        *start_byte,
                        open_token.as_str(),
                        close_token.as_str(),
                    )]);
                }
            }
        }
    }

    for entries in &mut pair_token_entries {
        entries.sort_by_key(|&(start_byte, _, _)| start_byte);
    }

    let mut delim_indices: BTreeMap<&'a str, usize> = BTreeMap::new();
    let mut wrapper_delims: Vec<WrapperDelimSpec<'a>> = Vec::new();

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

    let mut opaque_tokens_by_delim: Vec<VecDeque<&'a str>> =
        vec![VecDeque::new(); wrapper_delims.len()];
    let mut pure_opaque: Vec<(&'a str, OpaqueGroup<'a>)> = Vec::new();

    for (original, mut grp) in expected_opaque {
        if original.is_empty() {
            continue;
        }
        grp.entries.sort_by_key(|&(start_byte, _, _)| start_byte);
        if let Some(&delim_idx) = delim_indices.get(original) {
            wrapper_delims[delim_idx].opaque_expected += grp.entries.len();
            for (_, _, tok) in grp.entries {
                opaque_tokens_by_delim[delim_idx].push_back(tok);
            }
        } else {
            pure_opaque.push((original, grp));
        }
    }

    enum ScanTokenKind<'a> {
        Wrapper(usize),
        Opaque {
            tokens: Vec<&'a str>,
            relaxed: bool,
            require_start: bool,
            require_end: bool,
        },
    }

    struct ScanToken<'a> {
        literal: &'a str,
        expected_count: usize,
        kind: ScanTokenKind<'a>,
    }

    impl ScanToken<'_> {
        fn is_relaxed(&self) -> bool {
            matches!(self.kind, ScanTokenKind::Opaque { relaxed: true, .. })
        }
    }

    let mut scan_tokens: Vec<ScanToken<'a>> =
        Vec::with_capacity(wrapper_delims.len() + pure_opaque.len());
    for (delim_idx, spec) in wrapper_delims.iter().enumerate() {
        scan_tokens.push(ScanToken {
            literal: spec.delim,
            expected_count: spec.expected_total + spec.opaque_expected,
            kind: ScanTokenKind::Wrapper(delim_idx),
        });
    }
    for (original, grp) in pure_opaque {
        let require_start = grp.all_relaxed && grp.entries.iter().any(|&(s, _, _)| s == 0);
        let require_end = grp.all_relaxed
            && source_len.is_some_and(|slen| grp.entries.iter().any(|&(_, e, _)| e == slen));
        let tokens: Vec<&'a str> = grp.entries.iter().map(|&(_, _, tok)| tok).collect();
        scan_tokens.push(ScanToken {
            literal: original,
            expected_count: tokens.len(),
            kind: ScanTokenKind::Opaque {
                tokens,
                relaxed: grp.all_relaxed,
                require_start,
                require_end,
            },
        });
    }

    scan_tokens.sort_by(|a, b| {
        a.is_relaxed()
            .cmp(&b.is_relaxed())
            .then_with(|| b.literal.len().cmp(&a.literal.len()))
            .then_with(|| {
                matches!(b.kind, ScanTokenKind::Wrapper(_))
                    .cmp(&matches!(a.kind, ScanTokenKind::Wrapper(_)))
            })
            .then_with(|| b.literal.cmp(a.literal))
    });

    let mut occupied: Vec<(usize, usize)> = Vec::new();
    let mut wrapper_events: Vec<(usize, usize, usize)> = Vec::new();
    let mut replacements: Vec<(usize, usize, &'a str)> = Vec::new();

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
        match token.kind {
            ScanTokenKind::Opaque {
                tokens,
                relaxed: true,
                require_start,
                require_end,
            } => {
                if actual_count < token.expected_count {
                    return Err(format!(
                        "opaque protected span `{}` expected at least {} occurrence(s), found {actual_count}",
                        token.literal, token.expected_count
                    ));
                }
                if require_start && !matched_ranges.iter().any(|&(s, _)| s == 0) {
                    return Err(format!(
                        "position-sensitive opaque protected span `{}` must be preserved at text start",
                        token.literal
                    ));
                }
                if require_end
                    && !matched_ranges
                        .iter()
                        .any(|&(_, e)| e == restored_text.len())
                {
                    return Err(format!(
                        "position-sensitive opaque protected span `{}` must be preserved at text end",
                        token.literal
                    ));
                }

                // 优先选中首/尾位置锚定的匹配项，补齐至 expected_count 个
                let mut selected_indices: Vec<usize> = Vec::with_capacity(token.expected_count);
                if require_start && let Some(idx) = matched_ranges.iter().position(|&(s, _)| s == 0)
                {
                    selected_indices.push(idx);
                }
                if require_end
                    && selected_indices.len() < token.expected_count
                    && let Some(idx) = matched_ranges
                        .iter()
                        .rposition(|&(_, e)| e == restored_text.len())
                    && !selected_indices.contains(&idx)
                {
                    selected_indices.push(idx);
                }
                for idx in 0..matched_ranges.len() {
                    if selected_indices.len() >= token.expected_count {
                        break;
                    }
                    if !selected_indices.contains(&idx) {
                        selected_indices.push(idx);
                    }
                }
                selected_indices.sort_unstable();

                for (tok, idx) in tokens.into_iter().zip(selected_indices) {
                    let (start, end) = matched_ranges[idx];
                    occupied.push((start, end));
                    replacements.push((start, end, tok));
                }
            }
            ScanTokenKind::Opaque {
                tokens,
                relaxed: false,
                ..
            } => {
                if actual_count != token.expected_count {
                    return Err(format!(
                        "opaque protected span `{}` expected {} occurrence(s), found {actual_count}",
                        token.literal, token.expected_count
                    ));
                }
                for (tok, (start, end)) in tokens.into_iter().zip(matched_ranges) {
                    occupied.push((start, end));
                    replacements.push((start, end, tok));
                }
            }
            ScanTokenKind::Wrapper(delim_idx) => {
                if actual_count != token.expected_count {
                    return if wrapper_delims[delim_idx].opaque_expected > 0 {
                        Err(format!(
                            "protected literal `{}` expected {} occurrence(s) ({} wrapper, {} opaque), found {actual_count}",
                            token.literal,
                            token.expected_count,
                            wrapper_delims[delim_idx].expected_total,
                            wrapper_delims[delim_idx].opaque_expected,
                        ))
                    } else {
                        Err(format!(
                            "wrapper delimiter `{}` expected {} occurrence(s), found {actual_count}",
                            token.literal, token.expected_count
                        ))
                    };
                }
                for (start, end) in matched_ranges {
                    occupied.push((start, end));
                    wrapper_events.push((start, end, delim_idx));
                }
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
        let chosen = validate_wrapper_nesting(
            &wrapper_events,
            &wrapper_delims,
            &distinct_pairs,
            &expected_pair_counts,
        )?;

        let mut pair_queues: Vec<VecDeque<(&'a str, &'a str)>> = pair_token_entries
            .into_iter()
            .map(|entries| {
                entries
                    .into_iter()
                    .map(|(_, open_tok, close_tok)| (open_tok, close_tok))
                    .collect()
            })
            .collect();
        let mut close_stack: Vec<&'a str> = Vec::new();
        for (&(start, end, _), transition) in wrapper_events.iter().zip(chosen) {
            match transition {
                WrapperTransition::Push(pair_idx) => {
                    let (open_tok, close_tok) = pair_queues[pair_idx]
                        .pop_front()
                        .ok_or_else(|| "wrapper token queue exhausted".to_string())?;
                    replacements.push((start, end, open_tok));
                    close_stack.push(close_tok);
                }
                WrapperTransition::Pop(_) => {
                    let close_tok = close_stack
                        .pop()
                        .ok_or_else(|| "wrapper close stack underflow".to_string())?;
                    replacements.push((start, end, close_tok));
                }
                WrapperTransition::SkipOpaque(delim_idx) => {
                    let tok = opaque_tokens_by_delim[delim_idx]
                        .pop_front()
                        .ok_or_else(|| "opaque token queue exhausted".to_string())?;
                    replacements.push((start, end, tok));
                }
            }
        }
    }

    Ok(MatchedRestoredSpans {
        occupied,
        replacements,
    })
}

#[derive(Clone, Copy)]
enum WrapperRole {
    Open(usize),
    Close(usize),
    Symmetric(usize),
}

#[derive(Clone, Copy)]
enum WrapperTransition {
    Pop(usize),
    Push(usize),
    SkipOpaque(usize),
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
) -> Result<Vec<WrapperTransition>, String> {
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
            chosen: &mut Vec<WrapperTransition>,
        ) -> bool {
            let mut undo: Vec<WrapperTransition> = Vec::new();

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

                let mut transitions: Vec<WrapperTransition> = Vec::new();
                if let Some(&top) = stack.last() {
                    let can_close_top = spec.roles.iter().any(|role| {
                        matches!(
                            role,
                            WrapperRole::Close(p) | WrapperRole::Symmetric(p) if *p == top
                        )
                    });
                    if can_close_top && matched_counts[top] < self.expected_pair_counts[top] {
                        transitions.push(WrapperTransition::Pop(top));
                    }
                }

                for &role in &spec.roles {
                    match role {
                        WrapperRole::Open(p) => {
                            if remaining_opens[p] > 0 {
                                transitions.push(WrapperTransition::Push(p));
                            }
                        }
                        WrapperRole::Symmetric(p) => {
                            if stack.last() != Some(&p) && remaining_opens[p] > 0 {
                                transitions.push(WrapperTransition::Push(p));
                            }
                        }
                        WrapperRole::Close(_) => {}
                    }
                }

                if remaining_opaque[delim_idx] > 0 {
                    transitions.push(WrapperTransition::SkipOpaque(delim_idx));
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
                    let tr = transitions[0];
                    match tr {
                        WrapperTransition::Pop(top) => {
                            stack.pop();
                            matched_counts[top] += 1;
                        }
                        WrapperTransition::Push(p) => {
                            remaining_opens[p] -= 1;
                            stack.push(p);
                        }
                        WrapperTransition::SkipOpaque(d) => {
                            remaining_opaque[d] -= 1;
                        }
                    }
                    undo.push(tr);
                    chosen.push(tr);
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
                    chosen.push(tr);
                    match tr {
                        WrapperTransition::Pop(top) => {
                            stack.pop();
                            matched_counts[top] += 1;
                            if self.solve(
                                pos + 1,
                                stack,
                                remaining_opens,
                                matched_counts,
                                remaining_opaque,
                                chosen,
                            ) {
                                solved = true;
                                break;
                            }
                            matched_counts[top] -= 1;
                            stack.push(top);
                        }
                        WrapperTransition::Push(p) => {
                            remaining_opens[p] -= 1;
                            stack.push(p);
                            if self.solve(
                                pos + 1,
                                stack,
                                remaining_opens,
                                matched_counts,
                                remaining_opaque,
                                chosen,
                            ) {
                                solved = true;
                                break;
                            }
                            stack.pop();
                            remaining_opens[p] += 1;
                        }
                        WrapperTransition::SkipOpaque(d) => {
                            remaining_opaque[d] -= 1;
                            if self.solve(
                                pos + 1,
                                stack,
                                remaining_opens,
                                matched_counts,
                                remaining_opaque,
                                chosen,
                            ) {
                                solved = true;
                                break;
                            }
                            remaining_opaque[d] += 1;
                        }
                    }
                    chosen.pop();
                }

                if !solved {
                    self.failed_states.insert(state_key);
                }
                break solved;
            };

            if !result {
                for tr in undo.into_iter().rev() {
                    chosen.pop();
                    match tr {
                        WrapperTransition::Pop(top) => {
                            matched_counts[top] -= 1;
                            stack.push(top);
                        }
                        WrapperTransition::Push(p) => {
                            stack.pop();
                            remaining_opens[p] += 1;
                        }
                        WrapperTransition::SkipOpaque(d) => {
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
    let mut chosen = Vec::with_capacity(events.len());

    if ctx.solve(
        0,
        &mut stack,
        &mut remaining_opens,
        &mut matched_counts,
        &mut remaining_opaque,
        &mut chosen,
    ) {
        Ok(chosen)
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

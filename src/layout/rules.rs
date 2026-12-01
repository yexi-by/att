use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{AttError, AttResult};
use crate::ir::{GroupKind, ResolvedUnit, UnitRole};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LayoutDefaults {
    pub repair_punctuation: Option<bool>,
    pub continuation_indent: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LayoutRule {
    pub max_fullwidth_chars: u32,
    pub repair_punctuation: Option<bool>,
    pub continuation_indent: Option<bool>,
    pub scopes: Option<Vec<String>>,
    pub source_files: Option<Vec<String>>,
    pub kinds: Option<Vec<GroupKind>>,
    pub exclude_kinds: Option<Vec<GroupKind>>,
    pub roles: Option<Vec<UnitRole>>,
    pub group_keys: Option<Vec<String>>,
    pub unit_keys: Option<Vec<String>>,
    pub unit_ids: Option<Vec<i64>>,
    pub exclude_unit_ids: Option<Vec<i64>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LayoutRules {
    pub version: u32,
    #[serde(default)]
    pub defaults: LayoutDefaults,
    pub rule: Vec<LayoutRule>,
}

impl Default for LayoutRules {
    fn default() -> Self {
        Self {
            version: 2,
            defaults: LayoutDefaults::default(),
            rule: Vec::new(),
        }
    }
}

impl LayoutRules {
    pub fn parse_toml_bytes(bytes: &[u8]) -> AttResult<Self> {
        if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
            return Err(AttError::validation(
                "utf8_bom_forbidden",
                "layout-rules.toml cannot start with UTF-8 BOM",
            ));
        }
        let s = std::str::from_utf8(bytes).map_err(|err| {
            AttError::validation(
                "invalid_layout_rules",
                format!("layout-rules.toml must be valid UTF-8: {err}"),
            )
        })?;
        Self::parse_toml(s)
    }

    pub fn parse_toml(toml_str: &str) -> AttResult<Self> {
        if toml_str.starts_with('\u{FEFF}') {
            return Err(AttError::validation(
                "utf8_bom_forbidden",
                "layout-rules.toml cannot start with UTF-8 BOM",
            ));
        }
        if toml_str.trim().is_empty() {
            return Err(AttError::validation(
                "invalid_layout_rules",
                "layout-rules.toml cannot be empty",
            ));
        }

        let rules: Self = toml::from_str(toml_str).map_err(|err| {
            AttError::validation(
                "invalid_layout_rules",
                format!("failed to parse layout-rules.toml: {err}"),
            )
        })?;
        rules.validate_schema()?;
        Ok(rules)
    }

    pub fn to_json_value(&self) -> AttResult<Value> {
        Ok(serde_json::to_value(self)?)
    }

    pub fn from_json_value(value: &Value) -> AttResult<Self> {
        let rules: Self = serde_json::from_value(value.clone()).map_err(|err| {
            AttError::validation(
                "invalid_layout_rules",
                format!("failed to deserialize layout_rules JSON: {err}"),
            )
        })?;
        rules.validate_schema()?;
        Ok(rules)
    }

    pub fn validate_schema(&self) -> AttResult<()> {
        if self.version != 2 {
            return Err(AttError::validation(
                "invalid_layout_rules",
                format!(
                    "layout-rules.toml `version` must be 2, got {}",
                    self.version
                ),
            ));
        }

        for (idx, rule) in self.rule.iter().enumerate() {
            let rule_num = idx + 1;
            if rule.max_fullwidth_chars == 0 {
                return Err(AttError::validation(
                    "invalid_layout_rules",
                    format!("layout rule #{rule_num} requires `max_fullwidth_chars > 0`"),
                ));
            }

            let has_selector = rule.scopes.is_some()
                || rule.source_files.is_some()
                || rule.kinds.is_some()
                || rule.exclude_kinds.is_some()
                || rule.roles.is_some()
                || rule.group_keys.is_some()
                || rule.unit_keys.is_some()
                || rule.unit_ids.is_some()
                || rule.exclude_unit_ids.is_some();

            if !has_selector {
                return Err(AttError::validation(
                    "invalid_layout_rules",
                    format!("layout rule #{rule_num} must specify at least one selector"),
                ));
            }

            validate_string_selector(rule.scopes.as_deref(), rule_num, "scopes")?;
            validate_string_selector(rule.source_files.as_deref(), rule_num, "source_files")?;
            validate_enum_selector(rule.kinds.as_deref(), rule_num, "kinds")?;
            validate_enum_selector(rule.exclude_kinds.as_deref(), rule_num, "exclude_kinds")?;
            validate_enum_selector(rule.roles.as_deref(), rule_num, "roles")?;
            validate_string_selector(rule.group_keys.as_deref(), rule_num, "group_keys")?;
            validate_string_selector(rule.unit_keys.as_deref(), rule_num, "unit_keys")?;
            validate_id_selector(rule.unit_ids.as_deref(), rule_num, "unit_ids")?;
            validate_id_selector(
                rule.exclude_unit_ids.as_deref(),
                rule_num,
                "exclude_unit_ids",
            )?;

            if let Some(roles) = &rule.roles
                && let Some(bad) = roles
                    .iter()
                    .find(|r| matches!(r, UnitRole::Speaker | UnitRole::Choice))
            {
                return Err(AttError::validation(
                    "invalid_layout_rules",
                    format!(
                        "layout rule #{rule_num} cannot target prohibited role `{bad}` in `roles`"
                    ),
                ));
            }
        }

        Ok(())
    }

    pub fn validate_against_units(&self, units: &[ResolvedUnit]) -> AttResult<()> {
        if self.rule.is_empty() {
            return Ok(());
        }

        let mut hit_counts = vec![0usize; self.rule.len()];
        for unit in units {
            let mut matched_indices = Vec::new();
            for (idx, rule) in self.rule.iter().enumerate() {
                if rule.matches(unit) {
                    matched_indices.push(idx);
                }
            }
            if matched_indices.len() > 1 {
                let rule_nums: Vec<String> = matched_indices
                    .iter()
                    .map(|idx| format!("#{}", idx + 1))
                    .collect();
                return Err(AttError::validation(
                    "overlapping_layout_rules",
                    format!(
                        "unit {} (`{}`) matched multiple layout rules ({})",
                        unit.unit_id,
                        unit.unit_key,
                        rule_nums.join(", ")
                    ),
                ));
            }
            if let Some(&idx) = matched_indices.first() {
                hit_counts[idx] += 1;
                ensure_unit_layout_allowed(unit, idx + 1)?;
            }
        }

        for (idx, &hits) in hit_counts.iter().enumerate() {
            if hits == 0 {
                return Err(AttError::validation(
                    "unmatched_layout_rule",
                    format!("layout rule #{} matched 0 units", idx + 1),
                ));
            }
        }

        Ok(())
    }

    pub fn match_unit(&self, unit: &ResolvedUnit) -> AttResult<Option<&LayoutRule>> {
        let mut matched: Option<(usize, &LayoutRule)> = None;
        for (idx, rule) in self.rule.iter().enumerate() {
            if rule.matches(unit) {
                if let Some((prev_idx, _)) = matched {
                    return Err(AttError::validation(
                        "overlapping_layout_rules",
                        format!(
                            "unit {} (`{}`) matched multiple layout rules (#{}, #{})",
                            unit.unit_id,
                            unit.unit_key,
                            prev_idx + 1,
                            idx + 1
                        ),
                    ));
                }
                matched = Some((idx, rule));
            }
        }
        if let Some((idx, rule)) = matched {
            ensure_unit_layout_allowed(unit, idx + 1)?;
            Ok(Some(rule))
        } else {
            Ok(None)
        }
    }
}

impl LayoutRule {
    pub fn matches(&self, unit: &ResolvedUnit) -> bool {
        if let Some(scopes) = &self.scopes
            && !scopes.iter().any(|s| s == &unit.scope_key)
        {
            return false;
        }
        if let Some(files) = &self.source_files
            && !files.iter().any(|f| f == &unit.source_file)
        {
            return false;
        }
        if let Some(kinds) = &self.kinds
            && !kinds.contains(&unit.kind)
        {
            return false;
        }
        if let Some(roles) = &self.roles
            && !roles.contains(&unit.role)
        {
            return false;
        }
        if let Some(group_keys) = &self.group_keys
            && !group_keys.iter().any(|g| g == &unit.group_key)
        {
            return false;
        }
        if let Some(unit_keys) = &self.unit_keys
            && !unit_keys.iter().any(|u| u == &unit.unit_key)
        {
            return false;
        }
        if let Some(unit_ids) = &self.unit_ids
            && !unit_ids.contains(&unit.unit_id)
        {
            return false;
        }
        if let Some(exclude_kinds) = &self.exclude_kinds
            && exclude_kinds.contains(&unit.kind)
        {
            return false;
        }
        if let Some(exclude_unit_ids) = &self.exclude_unit_ids
            && exclude_unit_ids.contains(&unit.unit_id)
        {
            return false;
        }
        true
    }
}

pub(crate) fn is_layout_prohibited_unit(unit: &ResolvedUnit) -> bool {
    if matches!(unit.role, UnitRole::Speaker | UnitRole::Choice) {
        return true;
    }
    let locator_kind = unit.locator_json.get("kind").and_then(Value::as_str);
    if locator_kind == Some("rpgm_event_choice") {
        return true;
    }
    locator_kind == Some("rpgm_rule") && is_partial_or_nested_rpgm_rule(&unit.locator_json)
}

fn ensure_unit_layout_allowed(unit: &ResolvedUnit, rule_num: usize) -> AttResult<()> {
    if matches!(unit.role, UnitRole::Speaker | UnitRole::Choice) {
        return Err(AttError::validation(
            "unsupported_layout_target",
            format!(
                "layout rule #{rule_num} matched prohibited role `{}` on unit {}",
                unit.role, unit.unit_id
            ),
        ));
    }

    let locator_kind = unit.locator_json.get("kind").and_then(Value::as_str);
    if locator_kind == Some("rpgm_event_choice") {
        return Err(AttError::validation(
            "unsupported_layout_target",
            format!(
                "layout rule #{rule_num} matched prohibited `rpgm_event_choice` on unit {}",
                unit.unit_id
            ),
        ));
    }

    if locator_kind == Some("rpgm_rule") && is_partial_or_nested_rpgm_rule(&unit.locator_json) {
        return Err(AttError::validation(
            "unsupported_layout_target",
            format!(
                "layout rule #{rule_num} matched nested or partial `rpgm_rule` slot on unit {}",
                unit.unit_id
            ),
        ));
    }

    Ok(())
}

fn is_partial_or_nested_rpgm_rule(locator: &Value) -> bool {
    if locator.get("decode_json").and_then(Value::as_bool) == Some(true) {
        return true;
    }
    if locator.get("partial_match").and_then(Value::as_bool) == Some(true) {
        return true;
    }
    if locator
        .get("resolved_steps")
        .and_then(Value::as_array)
        .is_some_and(|steps| {
            steps
                .iter()
                .any(|step| step.get("json_decoded").and_then(Value::as_bool) == Some(true))
        })
    {
        return true;
    }
    if locator
        .get("literal_prefix")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty())
    {
        return true;
    }
    if locator
        .get("literal_suffix")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty())
    {
        return true;
    }
    if let Some(span) = locator.get("match_span")
        && !span.is_null()
    {
        let start = span
            .as_array()
            .and_then(|arr| arr.first())
            .or_else(|| span.get("start"))
            .and_then(Value::as_u64);
        let end = span
            .as_array()
            .and_then(|arr| arr.get(1))
            .or_else(|| span.get("end"))
            .and_then(Value::as_u64);

        if start.is_some_and(|s| s > 0) {
            return true;
        }
        if let (Some(e), Some(terminal_len)) =
            (end, locator.get("terminal_len").and_then(Value::as_u64))
            && e < terminal_len
        {
            return true;
        }
    }
    false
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
            "invalid_layout_rules",
            format!("layout rule #{rule_num} selector `{field}` cannot be empty"),
        ));
    }
    let mut seen = HashSet::with_capacity(values.len());
    for val in values {
        if val.trim().is_empty() {
            return Err(AttError::validation(
                "invalid_layout_rules",
                format!("layout rule #{rule_num} selector `{field}` contains blank value"),
            ));
        }
        if !seen.insert(val.as_str()) {
            return Err(AttError::validation(
                "invalid_layout_rules",
                format!("layout rule #{rule_num} selector `{field}` contains duplicate `{val}`"),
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
            "invalid_layout_rules",
            format!("layout rule #{rule_num} selector `{field}` cannot be empty"),
        ));
    }
    let mut seen = HashSet::with_capacity(values.len());
    for val in values {
        if !seen.insert(val) {
            return Err(AttError::validation(
                "invalid_layout_rules",
                format!("layout rule #{rule_num} selector `{field}` contains duplicate `{val}`"),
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
            "invalid_layout_rules",
            format!("layout rule #{rule_num} selector `{field}` cannot be empty"),
        ));
    }
    let mut seen = HashSet::with_capacity(values.len());
    for &id in values {
        if id <= 0 {
            return Err(AttError::validation(
                "invalid_layout_rules",
                format!(
                    "layout rule #{rule_num} selector `{field}` requires positive IDs, got {id}"
                ),
            ));
        }
        if !seen.insert(id) {
            return Err(AttError::validation(
                "invalid_layout_rules",
                format!("layout rule #{rule_num} selector `{field}` contains duplicate ID {id}"),
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::UnitStatus;
    use serde_json::json;

    fn sample_unit(
        unit_id: i64,
        kind: GroupKind,
        role: UnitRole,
        source_file: &str,
        locator_json: Value,
    ) -> ResolvedUnit {
        ResolvedUnit {
            unit_id,
            scope_key: format!("rpgm:{source_file}"),
            source_file: source_file.to_string(),
            group_key: format!("g{unit_id}"),
            unit_key: format!("u{unit_id}"),
            kind,
            role,
            status: UnitStatus::Translated,
            source_text: "テスト".to_string(),
            final_text: "测试".to_string(),
            review_flags: Vec::new(),
            locator_json,
        }
    }

    #[test]
    fn parses_v2_rules_and_roundtrips_json() {
        let toml = r#"
version = 2

[defaults]
repair_punctuation = true
continuation_indent = false

[[rule]]
max_fullwidth_chars = 22
kinds = ['dialogue', 'scrolling']
roles = ['body']
exclude_unit_ids = [1042]

[[rule]]
max_fullwidth_chars = 18
unit_ids = [1042]
continuation_indent = true
"#;
        let parsed = LayoutRules::parse_toml(toml).unwrap();
        assert_eq!(parsed.version, 2);
        assert_eq!(parsed.defaults.repair_punctuation, Some(true));
        assert_eq!(parsed.defaults.continuation_indent, Some(false));
        assert_eq!(parsed.rule.len(), 2);

        let json = parsed.to_json_value().unwrap();
        assert_eq!(LayoutRules::from_json_value(&json).unwrap(), parsed);

        let empty = LayoutRules::parse_toml("version = 2\nrule = []\n").unwrap();
        assert!(empty.rule.is_empty());
    }

    #[test]
    fn rejects_invalid_and_legacy_layout_rules() {
        for bad in [
            "",
            "# only a comment\n",
            "\u{FEFF}version = 2\nrule = []\n",
            "rule = []\n",
            "version = 1\nrule = []\n",
            "version = 3\nrule = []\n",
            "version = 2\nrule = []\nunknown_key = true\n",
            "version = 2\n[[rule]]\nmax_fullwidth_chars = 0\nkinds = ['dialogue']\n",
            "version = 2\n[[rule]]\nmax_fullwidth_chars = 20\n",
            "version = 2\n[[rule]]\nmax_fullwidth_chars = 20\nkinds = []\n",
            "version = 2\n[[rule]]\nmax_fullwidth_chars = 20\nkinds = ['dialogue', 'dialogue']\n",
            "version = 2\n[[rule]]\nmax_fullwidth_chars = 20\nscopes = ['']\n",
            "version = 2\n[[rule]]\nmax_fullwidth_chars = 20\nunit_ids = [0]\n",
            "version = 2\n[[rule]]\nmax_fullwidth_chars = 20\nunit_ids = [1, 1]\n",
            "version = 2\n[[rule]]\nmax_fullwidth_chars = 20\nroles = ['speaker']\n",
            "version = 2\n[[rule]]\nmax_fullwidth_chars = 20\nroles = ['choice']\n",
            "version = 2\n[[rule]]\nmax_fullwidth_chars = 20\nowners = ['builtin']\n",
            "version = 2\n[[rule]]\nmax_fullwidth_chars = 20\nids = ['u1']\n",
            "version = 2\n[[rule]]\nmax_fullwidth_chars = 20\nfields = ['body']\n",
        ] {
            let err = LayoutRules::parse_toml(bad).unwrap_err();
            assert_eq!(err.exit_code(), 2, "bad={bad:?}");
        }

        let bom_err =
            LayoutRules::parse_toml_bytes(b"\xEF\xBB\xBFversion = 2\nrule = []\n").unwrap_err();
        assert_eq!(bom_err.exit_code(), 2);
    }

    #[test]
    fn validates_hits_overlap_and_prohibited_targets() {
        let rules = LayoutRules::parse_toml(
            r#"
version = 2
[[rule]]
max_fullwidth_chars = 20
kinds = ['dialogue', 'scrolling']
roles = ['body']
"#,
        )
        .unwrap();

        // 仅含 dialogue 的单元满足 kinds = ['dialogue', 'scrolling']
        let ok_unit = sample_unit(
            1,
            GroupKind::Dialogue,
            UnitRole::Body,
            "data/Map001.json",
            json!({"kind": "rpgm_event_lines"}),
        );
        assert!(
            rules
                .validate_against_units(std::slice::from_ref(&ok_unit))
                .is_ok()
        );

        // 未命中的规则应以退出码 2 失败
        let unmatched = sample_unit(
            2,
            GroupKind::Database,
            UnitRole::Description,
            "data/Items.json",
            json!({"kind": "rpgm_db"}),
        );
        assert_eq!(
            rules
                .validate_against_units(&[unmatched])
                .unwrap_err()
                .exit_code(),
            2
        );

        // 重叠的规则应以退出码 2 失败
        let overlap_rules = LayoutRules::parse_toml(
            r#"
version = 2
[[rule]]
max_fullwidth_chars = 20
kinds = ['dialogue']
[[rule]]
max_fullwidth_chars = 18
roles = ['body']
"#,
        )
        .unwrap();
        assert_eq!(
            overlap_rules
                .validate_against_units(std::slice::from_ref(&ok_unit))
                .unwrap_err()
                .exit_code(),
            2
        );

        // 禁止的目标：speaker、choice、rpgm_event_choice，以及嵌套/局部匹配的 rpgm_rule
        let catch_all = LayoutRules::parse_toml(
            "version = 2\n[[rule]]\nmax_fullwidth_chars = 20\nexclude_unit_ids = [999999]\n",
        )
        .unwrap();
        for bad_unit in [
            sample_unit(
                10,
                GroupKind::Dialogue,
                UnitRole::Speaker,
                "data/Map001.json",
                json!({"kind": "rpgm_event_lines"}),
            ),
            sample_unit(
                11,
                GroupKind::Choice,
                UnitRole::Choice,
                "data/Map001.json",
                json!({"kind": "rpgm_event_choice"}),
            ),
            sample_unit(
                12,
                GroupKind::Choice,
                UnitRole::Text,
                "data/Map001.json",
                json!({"kind": "rpgm_event_choice"}),
            ),
            sample_unit(
                13,
                GroupKind::Plugin,
                UnitRole::Text,
                "data/Plugin.json",
                json!({"kind": "rpgm_rule", "decode_json": true, "literal_prefix": "", "literal_suffix": ""}),
            ),
            sample_unit(
                14,
                GroupKind::Plugin,
                UnitRole::Text,
                "data/Plugin.json",
                json!({"kind": "rpgm_rule", "decode_json": false, "literal_prefix": "pre_", "literal_suffix": ""}),
            ),
            sample_unit(
                15,
                GroupKind::Plugin,
                UnitRole::Text,
                "data/Plugin.json",
                json!({"kind": "rpgm_rule", "decode_json": false, "match_span": [4, 10], "literal_prefix": "", "literal_suffix": ""}),
            ),
            sample_unit(
                16,
                GroupKind::Database,
                UnitRole::Text,
                "data/Extra.json",
                json!({"kind": "rpgm_rule", "decode_json": false, "match_span": [0, 42], "terminal_len": 72, "partial_match": true, "literal_prefix": "", "literal_suffix": ""}),
            ),
            sample_unit(
                17,
                GroupKind::Plugin,
                UnitRole::Text,
                "js/plugins.js",
                json!({"kind": "rpgm_rule", "decode_json": false, "match_span": [0, 10], "terminal_len": 25, "literal_prefix": "", "literal_suffix": ""}),
            ),
        ] {
            assert_eq!(
                catch_all
                    .validate_against_units(&[bad_unit])
                    .unwrap_err()
                    .exit_code(),
                2
            );
        }

        // 允许整串匹配的 rpgm_rule 槽位（含不含 terminal_len 的旧格式与新版整串范围）
        for good_rule_unit in [
            sample_unit(
                18,
                GroupKind::Plugin,
                UnitRole::Title,
                "data/QuestEntries.json",
                json!({"kind": "rpgm_rule", "decode_json": false, "match_span": null, "literal_prefix": "", "literal_suffix": ""}),
            ),
            sample_unit(
                19,
                GroupKind::Database,
                UnitRole::Title,
                "data/QuestEntries.json",
                json!({"kind": "rpgm_rule", "decode_json": false, "match_span": [0, 21], "terminal_len": 21, "partial_match": false, "literal_prefix": "", "literal_suffix": ""}),
            ),
            sample_unit(
                20,
                GroupKind::Database,
                UnitRole::Title,
                "data/QuestEntries.json",
                json!({"kind": "rpgm_rule", "decode_json": false, "match_span": [0, 21], "literal_prefix": "", "literal_suffix": ""}),
            ),
        ] {
            assert!(catch_all.validate_against_units(&[good_rule_unit]).is_ok());
        }

        // 即使存在 speaker/choice 单元，空的 rule=[] 也应通过校验
        let empty = LayoutRules::parse_toml("version = 2\nrule = []\n").unwrap();
        assert!(
            empty
                .validate_against_units(&[sample_unit(
                    17,
                    GroupKind::Dialogue,
                    UnitRole::Speaker,
                    "data/Map001.json",
                    json!({"kind": "rpgm_event_lines"}),
                )])
                .is_ok()
        );
    }

    #[test]
    fn rejects_invalid_json_mutations_with_validation_exit_2() {
        let invalid_payloads = [
            json!({"version": 1, "rule": []}),
            json!({"version": "2", "rule": []}),
            json!({"rule": []}),
            json!({"version": 2, "rule": [{"max_fullwidth_chars": 0, "kinds": ["dialogue"]}]}),
            json!({"version": 2, "rule": [{"max_fullwidth_chars": -1, "kinds": ["dialogue"]}]}),
            json!({"version": 2, "rule": [{"max_fullwidth_chars": 12.5, "kinds": ["dialogue"]}]}),
            json!({"version": 2, "rule": [], "unknown_root": true}),
            json!({"version": 2, "defaults": {"unknown_default": true}, "rule": []}),
            json!({"version": 2, "rule": [{"max_fullwidth_chars": 20, "kinds": ["dialogue"], "unknown_rule": 1}]}),
            json!({"version": 2, "defaults": null, "rule": []}),
            json!({"version": 2}),
            json!({"version": 2, "rule": null}),
            json!({"version": 2, "rule": [{"max_fullwidth_chars": 20, "kinds": []}]}),
            json!({"version": 2, "rule": [{"max_fullwidth_chars": 20, "scopes": ["  "]}]}),
            json!({"version": 2, "rule": [{"max_fullwidth_chars": 20, "unit_ids": [0]}]}),
            json!({"version": 2, "rule": [{"max_fullwidth_chars": 20, "unit_ids": [-5]}]}),
            json!({"version": 2, "rule": [{"max_fullwidth_chars": 20, "roles": ["speaker"]}]}),
            json!({"version": 2, "rule": [{"max_fullwidth_chars": 20, "roles": ["choice"]}]}),
            json!({"version": 2, "rule": [{"max_fullwidth_chars": 20, "kinds": ["bogus"]}]}),
            json!({"version": 2, "rule": [{"max_fullwidth_chars": 20}]}),
        ];

        for payload in invalid_payloads {
            let err = LayoutRules::from_json_value(&payload).unwrap_err();
            assert_eq!(err.exit_code(), 2, "payload={payload}");
        }
    }
}

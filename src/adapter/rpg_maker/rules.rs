use std::collections::BTreeMap;
use std::fmt::Write as _;

use pcre2::bytes::{Regex as Pcre2Regex, RegexBuilder as Pcre2RegexBuilder};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::adapter::AdapterWarning;
use crate::error::{AttError, AttResult};
use crate::ir::{EngineFlavor, GroupKind, UnitRole, sha256_hex};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MvDialogueRule {
    pub pattern: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MvDialogueRules {
    pub version: u32,
    pub rule: Vec<MvDialogueRule>,
}

impl Default for MvDialogueRules {
    fn default() -> Self {
        Self {
            version: 2,
            rule: Vec::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct CompiledMvDialogueRule {
    pub rule_index: usize,
    pub regex: Pcre2Regex,
}

impl MvDialogueRules {
    pub fn parse_toml_bytes(bytes: &[u8]) -> AttResult<Self> {
        let s = decode_strict_utf8_no_bom(bytes, "mv-dialogue.toml")?;
        Self::parse_toml(s)
    }

    pub fn parse_toml(toml_str: &str) -> AttResult<Self> {
        if toml_str.starts_with('\u{FEFF}') {
            return Err(AttError::validation(
                "invalid_dialogue_rules",
                "mv-dialogue.toml cannot start with UTF-8 BOM",
            ));
        }
        if toml_str.trim().is_empty() {
            return Err(AttError::validation(
                "invalid_dialogue_rules",
                "mv-dialogue.toml cannot be empty",
            ));
        }
        // 检查是否为仅含注释的文件
        if toml_str
            .lines()
            .all(|l| l.trim().is_empty() || l.trim_start().starts_with('#'))
        {
            return Err(AttError::validation(
                "invalid_dialogue_rules",
                "mv-dialogue.toml cannot contain only comments",
            ));
        }

        let parsed: Self = toml::from_str(toml_str).map_err(|err| {
            AttError::validation(
                "invalid_dialogue_rules",
                format!("failed to parse mv-dialogue.toml: {err}"),
            )
        })?;
        parsed.compile_rules()?;
        Ok(parsed)
    }

    pub fn to_json_value(&self) -> AttResult<Value> {
        Ok(serde_json::to_value(self)?)
    }

    pub fn from_json_value(value: &Value) -> AttResult<Self> {
        let parsed: Self = serde_json::from_value(value.clone()).map_err(|err| {
            AttError::validation(
                "invalid_dialogue_rules",
                format!("failed to deserialize mv_dialogue JSON: {err}"),
            )
        })?;
        parsed.compile_rules()?;
        Ok(parsed)
    }

    pub fn compile_rules(&self) -> AttResult<Vec<CompiledMvDialogueRule>> {
        if self.version != 2 {
            return Err(AttError::validation(
                "invalid_dialogue_rules",
                format!("mv-dialogue.toml `version` must be 2, got {}", self.version),
            ));
        }

        let mut compiled = Vec::with_capacity(self.rule.len());
        for (idx, r) in self.rule.iter().enumerate() {
            let num = idx + 1;
            if r.pattern.trim().is_empty() {
                return Err(AttError::validation(
                    "invalid_dialogue_rules",
                    format!("mv-dialogue rule #{num} `pattern` cannot be empty"),
                ));
            }
            let regex = Pcre2RegexBuilder::new()
                .utf(true)
                .ucp(true)
                .build(&r.pattern)
                .map_err(|err| {
                    AttError::validation(
                        "invalid_dialogue_rules",
                        format!("mv-dialogue rule #{num} invalid PCRE2 regex: {err}"),
                    )
                })?;

            let named: Vec<&str> = regex
                .capture_names()
                .iter()
                .flatten()
                .map(String::as_str)
                .collect();
            if named.len() != 1 || named[0] != "speaker" {
                return Err(AttError::validation(
                    "invalid_dialogue_rules",
                    format!(
                        "mv-dialogue rule #{num} must declare exactly one named capture `(?<speaker>...)`, got {named:?}"
                    ),
                ));
            }

            compiled.push(CompiledMvDialogueRule {
                rule_index: idx,
                regex,
            });
        }
        Ok(compiled)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RpgMakerAdapterConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mv_dialogue: Option<MvDialogueRules>,
}

impl RpgMakerAdapterConfig {
    pub fn parse_json(raw: &str) -> AttResult<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed == "{}" {
            return Ok(Self::default());
        }
        let cfg: Self = serde_json::from_str(trimmed).map_err(|err| {
            AttError::validation(
                "invalid_adapter_config",
                format!("invalid rpg_maker `adapter_config_json`: {err}"),
            )
        })?;
        if let Some(mv) = &cfg.mv_dialogue {
            mv.compile_rules()?;
        }
        Ok(cfg)
    }

    pub fn to_json_string(&self) -> AttResult<String> {
        Ok(serde_json::to_string(self)?)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtractRule {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parameter: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default)]
    pub decode_json: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pattern: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<GroupKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<UnitRole>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtractRules {
    pub version: u32,
    pub rule: Vec<ExtractRule>,
}

impl Default for ExtractRules {
    fn default() -> Self {
        Self {
            version: 2,
            rule: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathStep {
    Key(String),
    Index(usize),
    WildcardArray,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum PhysStep {
    Key(String),
    Index(usize),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedStep {
    #[serde(flatten)]
    pub step: PhysStep,
    pub json_decoded: bool,
}

#[derive(Debug, Clone)]
pub enum RuleSelector {
    File { file: String, is_map_glob: bool },
    Plugin { plugin: String },
    Code { code: i64, parameter: usize },
}

#[derive(Debug, Clone)]
pub struct CompiledExtractRule {
    pub rule_index: usize,
    pub selector: RuleSelector,
    pub steps: Vec<PathStep>,
    pub raw_path: String,
    pub decode_json: bool,
    pub raw_pattern: Option<String>,
    pub regex: Option<Pcre2Regex>,
    pub kind: GroupKind,
    pub role: UnitRole,
}

impl CompiledExtractRule {
    pub fn pattern_hash_suffix(&self) -> String {
        match &self.raw_pattern {
            Some(pat) => format!(":pat:{}", &sha256_hex(pat.as_bytes())[..12]),
            None => String::new(),
        }
    }

    pub fn selector_summary(&self) -> String {
        match &self.selector {
            RuleSelector::File { file, .. } => format!("file={file}, path={}", self.raw_path),
            RuleSelector::Plugin { plugin } => format!("plugin={plugin}, path={}", self.raw_path),
            RuleSelector::Code { code, parameter } => {
                if self.raw_path.is_empty() {
                    format!("code={code}, parameter={parameter}")
                } else {
                    format!("code={code}, parameter={parameter}, path={}", self.raw_path)
                }
            }
        }
    }
}

#[derive(Debug, Default)]
pub struct ExtractTelemetry {
    pub extract_rule_matches: Vec<usize>,
    pub mv_dialogue_hits: Vec<usize>,
    /// Per extract rule_index: (skipped_count, first_type_name, first_context_label)
    pub code_non_string_skips: BTreeMap<usize, (usize, &'static str, String)>,
    pub warnings: Vec<AdapterWarning>,
}

impl ExtractTelemetry {
    pub fn new(extract_rule_count: usize, mv_dialogue_rule_count: usize) -> Self {
        Self {
            extract_rule_matches: vec![0; extract_rule_count],
            mv_dialogue_hits: vec![0; mv_dialogue_rule_count],
            code_non_string_skips: BTreeMap::new(),
            warnings: Vec::new(),
        }
    }

    pub fn record_extract_rule_match(&mut self, rule_index: usize, count: usize) {
        if let Some(slot) = self.extract_rule_matches.get_mut(rule_index) {
            *slot += count;
        }
    }

    pub fn record_mv_dialogue_hit(&mut self, rule_index: usize) {
        if let Some(slot) = self.mv_dialogue_hits.get_mut(rule_index) {
            *slot += 1;
        }
    }

    pub fn record_code_non_string_skip(
        &mut self,
        rule_index: usize,
        type_name: &'static str,
        context_label: &str,
    ) {
        self.code_non_string_skips
            .entry(rule_index)
            .and_modify(|(cnt, _, _)| *cnt += 1)
            .or_insert_with(|| (1, type_name, context_label.to_string()));
    }

    pub fn push_warning(&mut self, code: impl Into<String>, message: impl Into<String>) {
        self.warnings.push(AdapterWarning::new(code, message));
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuleControlContract {
    pub consumer: &'static str,
    pub format_arity: Option<usize>,
}

impl RuleControlContract {
    pub const PLAIN: Self = Self {
        consumer: "plain_text",
        format_arity: None,
    };

    pub const EXTENDED: Self = Self {
        consumer: "extended_text",
        format_arity: None,
    };

    pub const MESSAGE: Self = Self {
        consumer: "message_text",
        format_arity: None,
    };
}

pub fn write_control_contract_to_locator(
    loc_map: &mut Map<String, Value>,
    contract: Option<RuleControlContract>,
) {
    if let Some(contract) = contract {
        loc_map.insert("consumer".to_string(), json!(contract.consumer));
        if let Some(arity) = contract.format_arity {
            loc_map.insert("format_arity".to_string(), json!(arity));
        }
    }
}

pub fn infer_event_rule_control_contract(
    code: i64,
    parameter: usize,
    resolved_steps: &[ResolvedStep],
    flavor: EngineFlavor,
) -> Option<RuleControlContract> {
    if resolved_steps.iter().any(|s| s.json_decoded) {
        return None;
    }

    if resolved_steps.is_empty() {
        return match (code, parameter) {
            (401, 0) => Some(RuleControlContract::MESSAGE),
            (405, 0) => Some(RuleControlContract::EXTENDED),
            (320, 1) => Some(RuleControlContract::MESSAGE),
            (324, 1) => Some(RuleControlContract::PLAIN),
            (325, 1) => Some(RuleControlContract::EXTENDED),
            (101, 4) => Some(if flavor == EngineFlavor::Mz {
                RuleControlContract::EXTENDED
            } else {
                RuleControlContract::PLAIN
            }),
            _ => None,
        };
    }

    if code == 102
        && parameter == 0
        && resolved_steps.len() == 1
        && matches!(resolved_steps[0].step, PhysStep::Index(_))
    {
        return Some(RuleControlContract::EXTENDED);
    }

    None
}

pub fn infer_file_rule_control_contract(
    source_file: &str,
    root: &Value,
    resolved_steps: &[ResolvedStep],
    flavor: EngineFlavor,
) -> Option<RuleControlContract> {
    if resolved_steps.iter().any(|s| s.json_decoded) {
        return None;
    }

    let basename = source_file.strip_prefix("data/").unwrap_or(source_file);
    let is_mv = flavor == EngineFlavor::Mv;

    // 1. 标准数组数据库文件（8 个 EXTRACTABLE_ARRAY_DB_FILES）：`[entry_idx].<field>`
    if super::database::EXTRACTABLE_ARRAY_DB_FILES.contains(&basename)
        && resolved_steps.len() == 2
        && matches!(resolved_steps[0].step, PhysStep::Index(_))
        && let PhysStep::Key(ref field) = resolved_steps[1].step
    {
        if basename == "Skills.json" && matches!(field.as_str(), "message1" | "message2") {
            return Some(RuleControlContract {
                consumer: "extended_text",
                format_arity: Some(if is_mv { 1 } else { 2 }),
            });
        }
        if basename == "States.json"
            && matches!(
                field.as_str(),
                "message1" | "message2" | "message3" | "message4"
            )
        {
            let consumer = if matches!(field.as_str(), "message1" | "message4") {
                "message_text"
            } else {
                "extended_text"
            };
            return Some(RuleControlContract {
                consumer,
                format_arity: if is_mv { None } else { Some(1) },
            });
        }
        if field == "name"
            && matches!(
                basename,
                "Actors.json"
                    | "Enemies.json"
                    | "Skills.json"
                    | "Items.json"
                    | "Weapons.json"
                    | "Armors.json"
            )
        {
            return Some(RuleControlContract::MESSAGE);
        }
        if (basename == "Actors.json" && field == "profile")
            || (field == "description"
                && matches!(
                    basename,
                    "Skills.json" | "Items.json" | "Weapons.json" | "Armors.json"
                ))
        {
            return Some(RuleControlContract::EXTENDED);
        }
        return Some(RuleControlContract::PLAIN);
    }

    // 2. System.json 标准字段（与 placeholders.rs 的 system_control_contract 保持一致）
    if basename == "System.json" && !resolved_steps.is_empty() {
        if resolved_steps.len() == 3
            && matches!(&resolved_steps[0].step, PhysStep::Key(k) if k == "terms")
            && let PhysStep::Key(ref section) = resolved_steps[1].step
        {
            match (section.as_str(), &resolved_steps[2].step) {
                ("basic", PhysStep::Index(0 | 8)) => return Some(RuleControlContract::MESSAGE),
                ("basic", PhysStep::Index(2 | 4 | 6)) => {
                    return Some(RuleControlContract::EXTENDED);
                }
                ("params", PhysStep::Index(_)) => return Some(RuleControlContract::EXTENDED),
                ("messages", PhysStep::Key(msg_key)) => {
                    let arity = system_message_arity(msg_key);
                    let consumer = if is_system_message_key(msg_key) {
                        "message_text"
                    } else if is_system_extended_key(msg_key, arity) {
                        "extended_text"
                    } else {
                        "plain_text"
                    };
                    return Some(RuleControlContract {
                        consumer,
                        format_arity: arity,
                    });
                }
                _ => return Some(RuleControlContract::PLAIN),
            }
        }
        return Some(RuleControlContract::PLAIN);
    }

    // 3. 事件列表指令（如非规范地图 Map000.json / CommonEvents / Troops）
    // 形态：`... , Key("list"), Index(cmd_idx), Key("parameters"), Index(param_idx), <tail...>`
    if resolved_steps.len() >= 4 {
        for idx in (0..=resolved_steps.len() - 4).rev() {
            if matches!(&resolved_steps[idx].step, PhysStep::Key(k) if k == "list")
                && matches!(resolved_steps[idx + 1].step, PhysStep::Index(_))
                && matches!(&resolved_steps[idx + 2].step, PhysStep::Key(k) if k == "parameters")
                && let PhysStep::Index(param_idx) = resolved_steps[idx + 3].step
                && let Some(cmd_val) = navigate_phys_steps(root, &resolved_steps[..=idx + 1])
                && let Some(code) = cmd_val.get("code").and_then(Value::as_i64)
            {
                return infer_event_rule_control_contract(
                    code,
                    param_idx,
                    &resolved_steps[idx + 4..],
                    flavor,
                );
            }
        }
    }

    // 4. 其余自定义 JSON（如 Quests.json）返回 None，沿用 placeholders.rs 默认内置控制符保护
    None
}

fn navigate_phys_steps<'a>(mut cur: &'a Value, steps: &[ResolvedStep]) -> Option<&'a Value> {
    for rs in steps {
        if rs.json_decoded {
            return None;
        }
        cur = match &rs.step {
            PhysStep::Key(k) => cur.as_object()?.get(k)?,
            PhysStep::Index(i) => cur.as_array()?.get(*i)?,
        };
    }
    Some(cur)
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

impl ExtractRules {
    pub fn parse_toml_bytes(bytes: &[u8]) -> AttResult<Self> {
        let s = decode_strict_utf8_no_bom(bytes, "extract-rules.toml")?;
        Self::parse_toml(s)
    }

    pub fn parse_toml(toml_str: &str) -> AttResult<Self> {
        if toml_str.starts_with('\u{FEFF}') {
            return Err(AttError::validation(
                "invalid_extract_rules",
                "extract-rules.toml cannot start with UTF-8 BOM",
            ));
        }
        if toml_str.trim().is_empty() {
            return Err(AttError::validation(
                "invalid_extract_rules",
                "extract-rules.toml cannot be empty",
            ));
        }
        if toml_str
            .lines()
            .all(|l| l.trim().is_empty() || l.trim_start().starts_with('#'))
        {
            return Err(AttError::validation(
                "invalid_extract_rules",
                "extract-rules.toml cannot contain only comments",
            ));
        }

        let parsed: Self = toml::from_str(toml_str).map_err(|err| {
            AttError::validation(
                "invalid_extract_rules",
                format!("failed to parse extract-rules.toml: {err}"),
            )
        })?;
        parsed.compile_rules()?;
        Ok(parsed)
    }

    pub fn to_json_value(&self) -> AttResult<Value> {
        Ok(serde_json::to_value(self)?)
    }

    pub fn from_json_value(value: &Value) -> AttResult<Self> {
        let parsed: Self = serde_json::from_value(value.clone()).map_err(|err| {
            AttError::validation(
                "invalid_extract_rules",
                format!("failed to deserialize extract_rules JSON: {err}"),
            )
        })?;
        parsed.compile_rules()?;
        Ok(parsed)
    }

    pub fn compile_rules(&self) -> AttResult<Vec<CompiledExtractRule>> {
        if self.version != 2 {
            return Err(AttError::validation(
                "invalid_extract_rules",
                format!(
                    "extract-rules.toml `version` must be 2, got {}",
                    self.version
                ),
            ));
        }

        let mut out = Vec::with_capacity(self.rule.len());
        for (idx, r) in self.rule.iter().enumerate() {
            let num = idx + 1;
            let has_file = r.file.is_some();
            let has_plugin = r.plugin.is_some();
            let has_code = r.code.is_some() || r.parameter.is_some();

            let selector_count =
                usize::from(has_file) + usize::from(has_plugin) + usize::from(has_code);
            if selector_count != 1 {
                return Err(AttError::validation(
                    "invalid_extract_rules",
                    format!(
                        "extract rule #{num} must specify exactly one selector of `file`, `plugin`, or `code`+`parameter`"
                    ),
                ));
            }

            let selector = if let Some(file) = &r.file {
                let is_map_glob = file == "Map*.json";
                if !is_map_glob {
                    validate_safe_data_filename(file, num)?;
                }
                RuleSelector::File {
                    file: file.clone(),
                    is_map_glob,
                }
            } else if let Some(plugin) = &r.plugin {
                if plugin.trim().is_empty() {
                    return Err(AttError::validation(
                        "invalid_extract_rules",
                        format!("extract rule #{num} `plugin` cannot be empty"),
                    ));
                }
                RuleSelector::Plugin {
                    plugin: plugin.clone(),
                }
            } else {
                let code = r.code.ok_or_else(|| {
                    AttError::validation(
                        "invalid_extract_rules",
                        format!("extract rule #{num} requires both `code` and `parameter`"),
                    )
                })?;
                let parameter = r.parameter.ok_or_else(|| {
                    AttError::validation(
                        "invalid_extract_rules",
                        format!("extract rule #{num} requires both `code` and `parameter`"),
                    )
                })?;
                if code < 0 {
                    return Err(AttError::validation(
                        "invalid_extract_rules",
                        format!("extract rule #{num} `code` must be >= 0, got {code}"),
                    ));
                }
                RuleSelector::Code { code, parameter }
            };

            let (steps, raw_path) = match (&selector, &r.path) {
                (RuleSelector::File { .. } | RuleSelector::Plugin { .. }, None) => {
                    return Err(AttError::validation(
                        "invalid_extract_rules",
                        format!("extract rule #{num} requires `path`"),
                    ));
                }
                (RuleSelector::Code { .. }, None) => (Vec::new(), String::new()),
                (_, Some(p)) => (parse_extract_path(p, num)?, p.clone()),
            };

            let regex = if let Some(pat) = &r.pattern {
                if pat.trim().is_empty() {
                    return Err(AttError::validation(
                        "invalid_extract_rules",
                        format!("extract rule #{num} `pattern` cannot be empty"),
                    ));
                }
                let re = Pcre2RegexBuilder::new()
                    .utf(true)
                    .ucp(true)
                    .build(pat)
                    .map_err(|err| {
                        AttError::validation(
                            "invalid_extract_rules",
                            format!("extract rule #{num} invalid PCRE2 regex: {err}"),
                        )
                    })?;
                let named: Vec<&str> = re
                    .capture_names()
                    .iter()
                    .flatten()
                    .map(String::as_str)
                    .collect();
                if named.len() != 1 || named[0] != "text" {
                    return Err(AttError::validation(
                        "invalid_extract_rules",
                        format!(
                            "extract rule #{num} `pattern` must declare exactly one named capture `(?<text>...)`, got {named:?}"
                        ),
                    ));
                }
                Some(re)
            } else {
                None
            };

            let default_kind = match &selector {
                RuleSelector::File { .. } => GroupKind::Database,
                RuleSelector::Plugin { .. } | RuleSelector::Code { .. } => GroupKind::Plugin,
            };
            let kind = r.kind.unwrap_or(default_kind);
            let role = r.role.unwrap_or(UnitRole::Text);

            out.push(CompiledExtractRule {
                rule_index: idx,
                selector,
                steps,
                raw_path,
                decode_json: r.decode_json,
                raw_pattern: r.pattern.clone(),
                regex,
                kind,
                role,
            });
        }

        Ok(out)
    }
}

pub fn decode_strict_utf8_no_bom<'a>(bytes: &'a [u8], label: &str) -> AttResult<&'a str> {
    let s = std::str::from_utf8(bytes).map_err(|err| {
        AttError::validation(
            "invalid_utf8",
            format!("`{label}` is not valid UTF-8: {err}"),
        )
    })?;
    if s.starts_with('\u{FEFF}') {
        return Err(AttError::validation(
            "utf8_bom_forbidden",
            format!("`{label}` contains forbidden UTF-8 BOM"),
        ));
    }
    Ok(s)
}

pub fn validate_safe_data_filename(file: &str, rule_num: usize) -> AttResult<()> {
    if file.trim().is_empty() || file != file.trim() {
        return Err(AttError::validation(
            "invalid_extract_rules",
            format!(
                "extract rule #{rule_num} `file` cannot be empty or have surrounding whitespace"
            ),
        ));
    }
    if file == "." || file == ".." || file.contains("..") {
        return Err(AttError::validation(
            "invalid_extract_rules",
            format!("extract rule #{rule_num} `file` contains invalid path traversal `{file}`"),
        ));
    }
    if file.chars().any(|c| {
        c.is_control()
            || matches!(
                c,
                '/' | '\\' | '\0' | '<' | '>' | ':' | '"' | '|' | '?' | '*'
            )
    }) {
        return Err(AttError::validation(
            "invalid_extract_rules",
            format!("extract rule #{rule_num} `file` contains forbidden characters: `{file}`"),
        ));
    }
    if !file.ends_with(".json") || file.len() <= 5 {
        return Err(AttError::validation(
            "invalid_extract_rules",
            format!(
                "extract rule #{rule_num} `file` must be a non-empty basename ending in lowercase `.json`, got `{file}`"
            ),
        ));
    }

    let stem = file.split('.').next().unwrap_or("").trim_end();
    if is_windows_reserved_device_name(stem) {
        return Err(AttError::validation(
            "invalid_extract_rules",
            format!("extract rule #{rule_num} `file` uses Windows reserved device name `{file}`"),
        ));
    }

    Ok(())
}

pub fn is_windows_reserved_device_name(stem: &str) -> bool {
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "CONIN$"
            | "CONOUT$"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

pub fn parse_extract_path(input: &str, rule_num: usize) -> AttResult<Vec<PathStep>> {
    if input.is_empty() {
        return Err(AttError::validation(
            "invalid_extract_rules",
            format!("extract rule #{rule_num} `path` cannot be empty"),
        ));
    }

    let bytes = input.as_bytes();
    let mut pos = 0usize;
    let mut steps = Vec::new();

    // 首段：裸键名（bare-key）或方括号步进（bracket-step）
    if bytes[pos] == b'[' {
        let (step, next_pos) = parse_bracket_step(input, pos, rule_num)?;
        steps.push(step);
        pos = next_pos;
    } else {
        let (key, next_pos) = parse_bare_key(input, pos, rule_num)?;
        steps.push(PathStep::Key(key));
        pos = next_pos;
    }

    // 后续段：`.` 接裸键名或方括号步进
    while pos < bytes.len() {
        if bytes[pos] == b'.' {
            pos += 1;
            if pos >= bytes.len() {
                return Err(AttError::validation(
                    "invalid_extract_rules",
                    format!("extract rule #{rule_num} `path` has trailing `.` in `{input}`"),
                ));
            }
            let (key, next_pos) = parse_bare_key(input, pos, rule_num)?;
            steps.push(PathStep::Key(key));
            pos = next_pos;
        } else if bytes[pos] == b'[' {
            let (step, next_pos) = parse_bracket_step(input, pos, rule_num)?;
            steps.push(step);
            pos = next_pos;
        } else {
            return Err(AttError::validation(
                "invalid_extract_rules",
                format!(
                    "extract rule #{rule_num} `path` unexpected token at byte {pos} in `{input}`"
                ),
            ));
        }
    }

    Ok(steps)
}

fn parse_bare_key(input: &str, start: usize, rule_num: usize) -> AttResult<(String, usize)> {
    let bytes = input.as_bytes();
    if start >= bytes.len() {
        return Err(AttError::validation(
            "invalid_extract_rules",
            format!("extract rule #{rule_num} `path` expected bare-key in `{input}`"),
        ));
    }
    let first = bytes[start];
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return Err(AttError::validation(
            "invalid_extract_rules",
            format!(
                "extract rule #{rule_num} `path` invalid bare-key start at byte {start} in `{input}`"
            ),
        ));
    }
    let mut end = start + 1;
    while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
        end += 1;
    }
    Ok((input[start..end].to_string(), end))
}

fn parse_bracket_step(input: &str, start: usize, rule_num: usize) -> AttResult<(PathStep, usize)> {
    let bytes = input.as_bytes();
    debug_assert_eq!(bytes[start], b'[');
    let mut pos = start + 1;
    if pos >= bytes.len() {
        return Err(AttError::validation(
            "invalid_extract_rules",
            format!("extract rule #{rule_num} `path` unclosed `[` in `{input}`"),
        ));
    }
    if bytes[pos] == b']' {
        return Ok((PathStep::WildcardArray, pos + 1));
    }
    if bytes[pos] == b'"' {
        // 解析 JSON 字符串词元（包含闭合引号）
        let mut esc = false;
        let mut end_quote = None;
        let mut idx = pos + 1;
        while idx < bytes.len() {
            let b = bytes[idx];
            if esc {
                esc = false;
            } else if b == b'\\' {
                esc = true;
            } else if b == b'"' {
                end_quote = Some(idx);
                break;
            }
            idx += 1;
        }
        let q_end = end_quote.ok_or_else(|| {
            AttError::validation(
                "invalid_extract_rules",
                format!("extract rule #{rule_num} `path` unclosed JSON string key in `{input}`"),
            )
        })?;
        let json_str_token = &input[pos..=q_end];
        let key: String = serde_json::from_str(json_str_token).map_err(|err| {
            AttError::validation(
                "invalid_extract_rules",
                format!(
                    "extract rule #{rule_num} `path` invalid JSON string key `{json_str_token}`: {err}"
                ),
            )
        })?;
        let close = q_end + 1;
        if close >= bytes.len() || bytes[close] != b']' {
            return Err(AttError::validation(
                "invalid_extract_rules",
                format!(
                    "extract rule #{rule_num} `path` expected `]` after string key in `{input}`"
                ),
            ));
        }
        return Ok((PathStep::Key(key), close + 1));
    }

    if bytes[pos].is_ascii_digit() {
        let num_start = pos;
        while pos < bytes.len() && bytes[pos].is_ascii_digit() {
            pos += 1;
        }
        if pos >= bytes.len() || bytes[pos] != b']' {
            return Err(AttError::validation(
                "invalid_extract_rules",
                format!("extract rule #{rule_num} `path` expected `]` after index in `{input}`"),
            ));
        }
        let idx: usize = input[num_start..pos].parse().map_err(|err| {
            AttError::validation(
                "invalid_extract_rules",
                format!("extract rule #{rule_num} `path` invalid array index: {err}"),
            )
        })?;
        return Ok((PathStep::Index(idx), pos + 1));
    }

    Err(AttError::validation(
        "invalid_extract_rules",
        format!(
            "extract rule #{rule_num} `path` invalid bracket step at byte {start} in `{input}`"
        ),
    ))
}

#[derive(Debug, Clone)]
pub struct EvaluatedTerminalMatch {
    pub phys_path: Vec<PhysStep>,
    pub resolved_steps: Vec<ResolvedStep>,
    pub extracted_text: String,
    pub match_span: Option<(usize, usize)>,
    pub literal_prefix: String,
    pub literal_suffix: String,
    pub terminal_len: usize,
    pub partial_match: bool,
}

pub fn evaluate_compiled_rule(
    rule: &CompiledExtractRule,
    root: &Value,
    phys_prefix: &[PhysStep],
    context_label: &str,
) -> AttResult<Vec<EvaluatedTerminalMatch>> {
    evaluate_compiled_rule_with_telemetry(rule, root, phys_prefix, context_label, None)
}

pub fn evaluate_compiled_rule_with_telemetry(
    rule: &CompiledExtractRule,
    root: &Value,
    phys_prefix: &[PhysStep],
    context_label: &str,
    telemetry: Option<&mut ExtractTelemetry>,
) -> AttResult<Vec<EvaluatedTerminalMatch>> {
    let allow_non_string = matches!(rule.selector, RuleSelector::Code { .. });
    let mut terminals: Vec<(Vec<PhysStep>, Vec<ResolvedStep>, String)> = Vec::new();
    let mut cur_phys = phys_prefix.to_vec();
    let mut cur_resolved = Vec::with_capacity(rule.steps.len());

    collect_rule_terminals(
        root,
        &rule.steps,
        0,
        &mut cur_phys,
        &mut cur_resolved,
        rule.rule_index,
        allow_non_string,
        context_label,
        telemetry,
        &mut terminals,
    )?;

    let mut out = Vec::new();
    for (phys_path, resolved_steps, raw_terminal) in terminals {
        let terminal_text = if rule.decode_json {
            let decoded: Value = serde_json::from_str(&raw_terminal).map_err(|err| {
                AttError::validation(
                    "invalid_decode_json",
                    format!(
                        "extract rule #{} (`{context_label}`) `decode_json = true` failed to parse terminal string as JSON: {err}",
                        rule.rule_index + 1
                    ),
                )
            })?;
            match decoded {
                Value::String(s) => s,
                other => {
                    return Err(AttError::validation(
                        "invalid_decode_json",
                        format!(
                            "extract rule #{} (`{context_label}`) `decode_json = true` requires decoded JSON string, got {}",
                            rule.rule_index + 1,
                            json_type_name(&other)
                        ),
                    ));
                }
            }
        } else {
            raw_terminal
        };

        if let Some(regex) = &rule.regex {
            let mut prev_end = 0usize;
            for cap_res in regex.captures_iter(terminal_text.as_bytes()) {
                let caps = cap_res.map_err(|err| {
                    AttError::validation(
                        "extract_rule_regex_error",
                        format!(
                            "extract rule #{} (`{context_label}`) regex error: {err}",
                            rule.rule_index + 1
                        ),
                    )
                })?;
                let Some(m0) = caps.get(0) else {
                    continue;
                };
                let start = m0.start();
                let end = m0.end();
                if start == end
                    || !terminal_text.is_char_boundary(start)
                    || !terminal_text.is_char_boundary(end)
                {
                    return Err(AttError::validation(
                        "invalid_extract_match",
                        format!(
                            "extract rule #{} (`{context_label}`) produced empty or non-UTF-8 match [{start}, {end})",
                            rule.rule_index + 1
                        ),
                    ));
                }
                if start < prev_end {
                    return Err(AttError::validation(
                        "extract_rule_overlap",
                        format!(
                            "extract rule #{} (`{context_label}`) produced overlapping matches",
                            rule.rule_index + 1
                        ),
                    ));
                }
                prev_end = end;

                let mt = caps.name("text").ok_or_else(|| {
                    AttError::validation(
                        "missing_text_capture",
                        format!(
                            "extract rule #{} (`{context_label}`) matched without `(?<text>...)` capture",
                            rule.rule_index + 1
                        ),
                    )
                })?;
                let ts = mt.start();
                let te = mt.end();
                if !terminal_text.is_char_boundary(ts)
                    || !terminal_text.is_char_boundary(te)
                    || ts < start
                    || te > end
                    || ts > te
                {
                    return Err(AttError::validation(
                        "invalid_extract_match",
                        format!(
                            "extract rule #{} (`{context_label}`) `text` capture has invalid boundaries",
                            rule.rule_index + 1
                        ),
                    ));
                }
                let extracted = &terminal_text[ts..te];
                if extracted.trim().is_empty() {
                    continue;
                }
                let terminal_len = terminal_text.len();
                let partial_match = start > 0 || end < terminal_len || ts > start || te < end;
                out.push(EvaluatedTerminalMatch {
                    phys_path: phys_path.clone(),
                    resolved_steps: resolved_steps.clone(),
                    extracted_text: extracted.to_string(),
                    match_span: Some((start, end)),
                    literal_prefix: terminal_text[start..ts].to_string(),
                    literal_suffix: terminal_text[te..end].to_string(),
                    terminal_len,
                    partial_match,
                });
            }
        } else {
            if terminal_text.trim().is_empty() {
                continue;
            }
            let terminal_len = terminal_text.len();
            out.push(EvaluatedTerminalMatch {
                phys_path,
                resolved_steps,
                extracted_text: terminal_text,
                match_span: None,
                literal_prefix: String::new(),
                literal_suffix: String::new(),
                terminal_len,
                partial_match: false,
            });
        }
    }

    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn collect_rule_terminals(
    current: &Value,
    steps: &[PathStep],
    step_idx: usize,
    cur_phys: &mut Vec<PhysStep>,
    cur_resolved: &mut Vec<ResolvedStep>,
    rule_index: usize,
    allow_non_string: bool,
    context_label: &str,
    telemetry: Option<&mut ExtractTelemetry>,
    out: &mut Vec<(Vec<PhysStep>, Vec<ResolvedStep>, String)>,
) -> AttResult<()> {
    let rule_num = rule_index + 1;
    if step_idx == steps.len() {
        match current {
            Value::Null => return Ok(()),
            Value::String(s) => {
                out.push((cur_phys.clone(), cur_resolved.clone(), s.clone()));
                return Ok(());
            }
            other => {
                if allow_non_string {
                    if let Some(t) = telemetry {
                        t.record_code_non_string_skip(
                            rule_index,
                            json_type_name(other),
                            context_label,
                        );
                    }
                    return Ok(());
                }
                return Err(AttError::validation(
                    "invalid_rule_target_type",
                    format!(
                        "extract rule #{rule_num} (`{context_label}`) terminal target must be string or null, got {}",
                        json_type_name(other)
                    ),
                ));
            }
        }
    }

    if let Value::String(s) = current {
        if s.trim().is_empty() {
            return Ok(());
        }
        let decoded: Value = match serde_json::from_str(s) {
            Ok(v) => v,
            Err(err) => {
                if allow_non_string {
                    if let Some(t) = telemetry {
                        t.record_code_non_string_skip(rule_index, "non_json_string", context_label);
                    }
                    return Ok(());
                }
                return Err(AttError::validation(
                    "invalid_embedded_json",
                    format!(
                        "extract rule #{rule_num} (`{context_label}`) failed to JSON-decode intermediate string at step {}: {err}",
                        step_idx + 1
                    ),
                ));
            }
        };
        return descend_step(
            &decoded,
            true,
            steps,
            step_idx,
            cur_phys,
            cur_resolved,
            rule_index,
            allow_non_string,
            context_label,
            telemetry,
            out,
        );
    }

    descend_step(
        current,
        false,
        steps,
        step_idx,
        cur_phys,
        cur_resolved,
        rule_index,
        allow_non_string,
        context_label,
        telemetry,
        out,
    )
}

#[allow(clippy::too_many_arguments)]
fn descend_step(
    current: &Value,
    json_decoded: bool,
    steps: &[PathStep],
    step_idx: usize,
    cur_phys: &mut Vec<PhysStep>,
    cur_resolved: &mut Vec<ResolvedStep>,
    rule_index: usize,
    allow_non_string: bool,
    context_label: &str,
    mut telemetry: Option<&mut ExtractTelemetry>,
    out: &mut Vec<(Vec<PhysStep>, Vec<ResolvedStep>, String)>,
) -> AttResult<()> {
    match (&steps[step_idx], current) {
        (_, Value::Null) => Ok(()),
        (PathStep::Key(k), Value::Object(map)) => {
            if let Some(child) = map.get(k) {
                let p = PhysStep::Key(k.clone());
                cur_phys.push(p.clone());
                cur_resolved.push(ResolvedStep {
                    step: p,
                    json_decoded,
                });
                collect_rule_terminals(
                    child,
                    steps,
                    step_idx + 1,
                    cur_phys,
                    cur_resolved,
                    rule_index,
                    allow_non_string,
                    context_label,
                    telemetry,
                    out,
                )?;
                cur_resolved.pop();
                cur_phys.pop();
            }
            Ok(())
        }
        (PathStep::Index(i), Value::Array(arr)) => {
            if let Some(child) = arr.get(*i) {
                let p = PhysStep::Index(*i);
                cur_phys.push(p.clone());
                cur_resolved.push(ResolvedStep {
                    step: p,
                    json_decoded,
                });
                collect_rule_terminals(
                    child,
                    steps,
                    step_idx + 1,
                    cur_phys,
                    cur_resolved,
                    rule_index,
                    allow_non_string,
                    context_label,
                    telemetry,
                    out,
                )?;
                cur_resolved.pop();
                cur_phys.pop();
            }
            Ok(())
        }
        (PathStep::WildcardArray, Value::Array(arr)) => {
            for (i, child) in arr.iter().enumerate() {
                let p = PhysStep::Index(i);
                cur_phys.push(p.clone());
                cur_resolved.push(ResolvedStep {
                    step: p,
                    json_decoded,
                });
                collect_rule_terminals(
                    child,
                    steps,
                    step_idx + 1,
                    cur_phys,
                    cur_resolved,
                    rule_index,
                    allow_non_string,
                    context_label,
                    telemetry.as_deref_mut(),
                    out,
                )?;
                cur_resolved.pop();
                cur_phys.pop();
            }
            Ok(())
        }
        (_, other) => {
            if allow_non_string && let Some(t) = telemetry {
                t.record_code_non_string_skip(rule_index, json_type_name(other), context_label);
            }
            Ok(())
        }
    }
}

pub fn format_resolved_steps_id(steps: &[ResolvedStep]) -> String {
    if steps.is_empty() {
        return "root".to_string();
    }
    let mut s = String::new();
    for (idx, rs) in steps.iter().enumerate() {
        if idx > 0 {
            s.push('.');
        }
        match &rs.step {
            PhysStep::Index(i) => {
                let _ = write!(s, "i{i}");
            }
            PhysStep::Key(k) => {
                let _ = write!(s, "k{}:{k}", k.len());
            }
        }
    }
    s
}

#[derive(Debug, Clone)]
struct RecordedRuleSpan {
    phys_path: Vec<PhysStep>,
    decode_json: bool,
    match_span: Option<(usize, usize)>,
}

#[derive(Debug, Default)]
pub struct CollisionRegistry {
    builtin_paths: BTreeMap<String, Vec<Vec<PhysStep>>>,
    rule_spans: BTreeMap<String, Vec<RecordedRuleSpan>>,
}

impl CollisionRegistry {
    pub fn register_builtin(&mut self, source_file: &str, phys_path: Vec<PhysStep>) {
        self.builtin_paths
            .entry(source_file.to_string())
            .or_default()
            .push(phys_path);
    }

    pub fn register_rule_match(
        &mut self,
        source_file: &str,
        phys_path: &[PhysStep],
        decode_json: bool,
        match_span: Option<(usize, usize)>,
        rule_index: usize,
    ) -> AttResult<()> {
        if let Some(builtins) = self.builtin_paths.get(source_file) {
            for b in builtins {
                if paths_overlap(b, phys_path) {
                    return Err(AttError::validation(
                        "extract_rule_path_collision",
                        format!(
                            "extract rule #{} collides with built-in extraction path in `{source_file}`",
                            rule_index + 1
                        ),
                    ));
                }
            }
        }

        if let Some(existing) = self.rule_spans.get(source_file) {
            for prev in existing {
                if !paths_overlap(&prev.phys_path, phys_path) {
                    continue;
                }
                if prev.phys_path != phys_path {
                    return Err(AttError::validation(
                        "extract_rule_overlap",
                        format!(
                            "extract rule #{} overlaps ancestor/descendant rule path in `{source_file}`",
                            rule_index + 1
                        ),
                    ));
                }
                // 同一物理路径仅在 decode_json 一致且 match_span 互不重叠时允许共存
                let disjoint = match (prev.decode_json, decode_json, prev.match_span, match_span) {
                    (p_dec, dec, Some((s1, e1)), Some((s2, e2))) if p_dec == dec => {
                        e1 <= s2 || e2 <= s1
                    }
                    _ => false,
                };
                if !disjoint {
                    return Err(AttError::validation(
                        "extract_rule_overlap",
                        format!(
                            "extract rule #{} overlaps an existing rule match on the same path in `{source_file}`",
                            rule_index + 1
                        ),
                    ));
                }
            }
        }

        self.rule_spans
            .entry(source_file.to_string())
            .or_default()
            .push(RecordedRuleSpan {
                phys_path: phys_path.to_vec(),
                decode_json,
                match_span,
            });
        Ok(())
    }
}

fn paths_overlap(a: &[PhysStep], b: &[PhysStep]) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

#[derive(Debug, Clone)]
pub struct RuleWriteBackMutation {
    pub resolved_steps: Vec<ResolvedStep>,
    pub decode_json: bool,
    pub match_span: Option<(usize, usize)>,
    pub literal_prefix: String,
    pub literal_suffix: String,
    pub source_text: String,
    pub final_text: String,
}

pub fn apply_rule_mutations_to_value(
    root: &mut Value,
    mutations: &[RuleWriteBackMutation],
    context_label: &str,
) -> AttResult<()> {
    // 按具体物理路径（resolved_steps）分组
    let mut grouped: BTreeMap<Vec<PhysStep>, Vec<&RuleWriteBackMutation>> = BTreeMap::new();
    for m in mutations {
        let key: Vec<PhysStep> = m.resolved_steps.iter().map(|rs| rs.step.clone()).collect();
        grouped.entry(key).or_default().push(m);
    }

    for (_key, mut group) in grouped {
        let steps = &group[0].resolved_steps;
        let decode_json = group[0].decode_json;
        if group.iter().any(|m| m.decode_json != decode_json) {
            return Err(AttError::validation(
                "write_back_source_mismatch",
                format!(
                    "conflicting `decode_json` settings on same rule path in `{context_label}`"
                ),
            ));
        }
        if group.iter().any(|m| m.match_span.is_none()) {
            if group.len() != 1 {
                return Err(AttError::validation(
                    "write_back_source_mismatch",
                    format!(
                        "multiple conflicting rule mutations on whole terminal in `{context_label}`"
                    ),
                ));
            }
            let m = group[0];
            mutate_value_at_steps(root, steps, 0, context_label, &|raw| {
                let current_text = if decode_json {
                    decode_terminal_json_string(raw, context_label)?
                } else {
                    raw.to_string()
                };
                if current_text != m.source_text {
                    return Err(AttError::validation(
                        "write_back_source_mismatch",
                        format!(
                            "source text mismatch on rule target in `{context_label}`: source file changed since `att extract`; re-run `att extract`"
                        ),
                    ));
                }
                if decode_json {
                    Ok(serde_json::to_string(&Value::String(m.final_text.clone()))?)
                } else {
                    Ok(m.final_text.clone())
                }
            })?;
        } else {
            group.sort_by_key(|m| m.match_span.unwrap_or((0, 0)));
            mutate_value_at_steps(root, steps, 0, context_label, &|raw| {
                let mut text = if decode_json {
                    decode_terminal_json_string(raw, context_label)?
                } else {
                    raw.to_string()
                };

                // 先完整核验所有 span 边界、无重叠与原文匹配，再倒序替换
                let mut prev_end = 0usize;
                for m in &group {
                    let (start, end) = m.match_span.expect("checked Some");
                    if start > end
                        || end > text.len()
                        || !text.is_char_boundary(start)
                        || !text.is_char_boundary(end)
                    {
                        return Err(AttError::validation(
                            "write_back_source_mismatch",
                            format!(
                                "match_span [{start}, {end}) out of bounds in `{context_label}` (current len={}); re-run `att extract`",
                                text.len()
                            ),
                        ));
                    }
                    if start < prev_end {
                        return Err(AttError::validation(
                            "write_back_source_mismatch",
                            format!("overlapping rule match_spans in `{context_label}`"),
                        ));
                    }
                    prev_end = end;
                    let expected_span =
                        format!("{}{}{}", m.literal_prefix, m.source_text, m.literal_suffix);
                    if text[start..end] != expected_span {
                        return Err(AttError::validation(
                            "write_back_source_mismatch",
                            format!(
                                "source span mismatch at [{start}, {end}) in `{context_label}`: source file changed since `att extract`; re-run `att extract`"
                            ),
                        ));
                    }
                }

                for m in group.iter().rev() {
                    let (start, end) = m.match_span.expect("checked Some");
                    let repl = format!("{}{}{}", m.literal_prefix, m.final_text, m.literal_suffix);
                    text.replace_range(start..end, &repl);
                }

                if decode_json {
                    Ok(serde_json::to_string(&Value::String(text))?)
                } else {
                    Ok(text)
                }
            })?;
        }
    }

    Ok(())
}

fn decode_terminal_json_string(raw: &str, context_label: &str) -> AttResult<String> {
    let decoded: Value = serde_json::from_str(raw).map_err(|err| {
        AttError::validation(
            "write_back_source_mismatch",
            format!("failed to decode JSON string in `{context_label}`: {err}"),
        )
    })?;
    match decoded {
        Value::String(s) => Ok(s),
        other => Err(AttError::validation(
            "write_back_source_mismatch",
            format!(
                "decoded JSON value in `{context_label}` is not string (got {})",
                json_type_name(&other)
            ),
        )),
    }
}

fn mutate_value_at_steps(
    current: &mut Value,
    steps: &[ResolvedStep],
    idx: usize,
    context_label: &str,
    updater: &dyn Fn(&str) -> AttResult<String>,
) -> AttResult<()> {
    if idx == steps.len() {
        let s = current.as_str().ok_or_else(|| {
            AttError::validation(
                "write_back_source_mismatch",
                format!("expected string at terminal path in `{context_label}`"),
            )
        })?;
        let updated = updater(s)?;
        *current = Value::String(updated);
        return Ok(());
    }

    let step = &steps[idx];
    if step.json_decoded {
        let raw_str = current.as_str().ok_or_else(|| {
            AttError::validation(
                "write_back_source_mismatch",
                format!("expected JSON-encoded string in `{context_label}`"),
            )
        })?;
        let mut inner: Value = serde_json::from_str(raw_str).map_err(|err| {
            AttError::validation(
                "write_back_source_mismatch",
                format!("failed to parse JSON-encoded string in `{context_label}`: {err}"),
            )
        })?;
        mutate_step_child(&mut inner, &step.step, steps, idx, context_label, updater)?;
        *current = Value::String(serde_json::to_string(&inner)?);
        return Ok(());
    }

    mutate_step_child(current, &step.step, steps, idx, context_label, updater)
}

fn mutate_step_child(
    current: &mut Value,
    phys: &PhysStep,
    steps: &[ResolvedStep],
    idx: usize,
    context_label: &str,
    updater: &dyn Fn(&str) -> AttResult<String>,
) -> AttResult<()> {
    match phys {
        PhysStep::Key(k) => {
            let obj = current.as_object_mut().ok_or_else(|| {
                AttError::validation(
                    "write_back_source_mismatch",
                    format!("expected JSON object for key `{k}` in `{context_label}`"),
                )
            })?;
            let child = obj.get_mut(k).ok_or_else(|| {
                AttError::validation(
                    "write_back_source_mismatch",
                    format!("missing JSON object key `{k}` in `{context_label}`"),
                )
            })?;
            mutate_value_at_steps(child, steps, idx + 1, context_label, updater)
        }
        PhysStep::Index(i) => {
            let arr = current.as_array_mut().ok_or_else(|| {
                AttError::validation(
                    "write_back_source_mismatch",
                    format!("expected JSON array for index {i} in `{context_label}`"),
                )
            })?;
            let child = arr.get_mut(*i).ok_or_else(|| {
                AttError::validation(
                    "write_back_source_mismatch",
                    format!("array index {i} out of bounds in `{context_label}`"),
                )
            })?;
            mutate_value_at_steps(child, steps, idx + 1, context_label, updater)
        }
    }
}

fn json_type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

pub fn exact_data_file_path(
    data_dir: &std::path::Path,
    filename: &str,
) -> AttResult<Option<std::path::PathBuf>> {
    let entries = std::fs::read_dir(data_dir)?;
    let lower_target = filename.to_ascii_lowercase();
    for entry in entries {
        let entry = entry?;
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str() else {
            continue;
        };
        if name == filename {
            let path = entry.path();
            if path.is_file() {
                return Ok(Some(path));
            }
            return Err(AttError::validation(
                "invalid_rpgm_file",
                format!("`data/{filename}` is not a regular file"),
            ));
        }
        if name.to_ascii_lowercase() == lower_target {
            return Err(AttError::validation(
                "filename_case_mismatch",
                format!(
                    "expected exact filename `data/{filename}`, but found `data/{name}` on disk"
                ),
            ));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn infer_file_rule_control_contract_matches_standard_db_and_system_specs() {
        let dummy = json!([]);
        let steps = |field: &str| {
            vec![
                ResolvedStep {
                    step: PhysStep::Index(1),
                    json_decoded: false,
                },
                ResolvedStep {
                    step: PhysStep::Key(field.to_string()),
                    json_decoded: false,
                },
            ]
        };

        assert_eq!(
            infer_file_rule_control_contract(
                "data/Skills.json",
                &dummy,
                &steps("message1"),
                EngineFlavor::Mv
            ),
            Some(RuleControlContract {
                consumer: "extended_text",
                format_arity: Some(1),
            })
        );
        assert_eq!(
            infer_file_rule_control_contract(
                "data/Skills.json",
                &dummy,
                &steps("message1"),
                EngineFlavor::Mz
            ),
            Some(RuleControlContract {
                consumer: "extended_text",
                format_arity: Some(2),
            })
        );
        assert_eq!(
            infer_file_rule_control_contract(
                "data/States.json",
                &dummy,
                &steps("message1"),
                EngineFlavor::Mv
            ),
            Some(RuleControlContract {
                consumer: "message_text",
                format_arity: None,
            })
        );
        assert_eq!(
            infer_file_rule_control_contract(
                "data/States.json",
                &dummy,
                &steps("message1"),
                EngineFlavor::Mz
            ),
            Some(RuleControlContract {
                consumer: "message_text",
                format_arity: Some(1),
            })
        );
        assert_eq!(
            infer_file_rule_control_contract(
                "data/Actors.json",
                &dummy,
                &steps("name"),
                EngineFlavor::Mz
            ),
            Some(RuleControlContract::MESSAGE)
        );
        assert_eq!(
            infer_file_rule_control_contract(
                "data/Actors.json",
                &dummy,
                &steps("profile"),
                EngineFlavor::Mz
            ),
            Some(RuleControlContract::EXTENDED)
        );
        assert_eq!(
            infer_file_rule_control_contract(
                "data/Actors.json",
                &dummy,
                &steps("note"),
                EngineFlavor::Mz
            ),
            Some(RuleControlContract::PLAIN)
        );
        assert_eq!(
            infer_file_rule_control_contract(
                "data/Classes.json",
                &dummy,
                &steps("name"),
                EngineFlavor::Mz
            ),
            Some(RuleControlContract::PLAIN)
        );
        assert_eq!(
            infer_file_rule_control_contract(
                "data/System.json",
                &json!({}),
                &[ResolvedStep {
                    step: PhysStep::Key("gameTitle".to_string()),
                    json_decoded: false,
                }],
                EngineFlavor::Mz
            ),
            Some(RuleControlContract::PLAIN)
        );
        // 自定义数据文件不写死 plain_text，交由 placeholders.rs 默认内置保护
        assert_eq!(
            infer_file_rule_control_contract(
                "data/Quests.json",
                &dummy,
                &steps("description"),
                EngineFlavor::Mz
            ),
            None
        );

        let sys_msg_steps = vec![
            ResolvedStep {
                step: PhysStep::Key("terms".to_string()),
                json_decoded: false,
            },
            ResolvedStep {
                step: PhysStep::Key("messages".to_string()),
                json_decoded: false,
            },
            ResolvedStep {
                step: PhysStep::Key("useItem".to_string()),
                json_decoded: false,
            },
        ];
        assert_eq!(
            infer_file_rule_control_contract(
                "data/System.json",
                &json!({}),
                &sys_msg_steps,
                EngineFlavor::Mz
            ),
            Some(RuleControlContract {
                consumer: "extended_text",
                format_arity: Some(2),
            })
        );
    }

    #[test]
    fn infer_event_rule_control_contract_covers_standard_event_codes() {
        assert_eq!(
            infer_event_rule_control_contract(401, 0, &[], EngineFlavor::Mz),
            Some(RuleControlContract::MESSAGE)
        );
        assert_eq!(
            infer_event_rule_control_contract(405, 0, &[], EngineFlavor::Mz),
            Some(RuleControlContract::EXTENDED)
        );
        assert_eq!(
            infer_event_rule_control_contract(320, 1, &[], EngineFlavor::Mz),
            Some(RuleControlContract::MESSAGE)
        );
        assert_eq!(
            infer_event_rule_control_contract(324, 1, &[], EngineFlavor::Mz),
            Some(RuleControlContract::PLAIN)
        );
        assert_eq!(
            infer_event_rule_control_contract(325, 1, &[], EngineFlavor::Mz),
            Some(RuleControlContract::EXTENDED)
        );
        assert_eq!(
            infer_event_rule_control_contract(101, 4, &[], EngineFlavor::Mz),
            Some(RuleControlContract::EXTENDED)
        );
        assert_eq!(
            infer_event_rule_control_contract(101, 4, &[], EngineFlavor::Mv),
            Some(RuleControlContract::PLAIN)
        );
        let choice_step = vec![ResolvedStep {
            step: PhysStep::Index(0),
            json_decoded: false,
        }];
        assert_eq!(
            infer_event_rule_control_contract(102, 0, &choice_step, EngineFlavor::Mz),
            Some(RuleControlContract::EXTENDED)
        );
        // 非标准插件指令（如 356/357）返回 None，保留 placeholders.rs 默认内置保护
        assert_eq!(
            infer_event_rule_control_contract(356, 0, &[], EngineFlavor::Mv),
            None
        );
        assert_eq!(
            infer_event_rule_control_contract(357, 3, &[], EngineFlavor::Mz),
            None
        );
    }
}

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use icu_properties::{
    CodePointMapData,
    props::{GeneralCategoryGroup, Script},
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::db::Database;
use crate::error::{AttError, AttResult};
use crate::ir::{GroupKind, ResourceKind, UnitRole};
use crate::kernel::batch::TaskBlock;
use crate::language::normalize_bcp47;

const PROMPT_SYSTEM_MD: &str = include_str!("../../prompts/translation/system.md");
const PROMPT_THINKING_MD: &str = include_str!("../../prompts/translation/thinking.md");
const PROMPT_EXAMPLE_PLAIN_MD: &str = include_str!("../../prompts/translation/examples/plain.md");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CharacterGender {
    Female,
    Male,
    Nonbinary,
    Other,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CharacterRelationship {
    pub target_id: String,
    pub relation: String,
    pub address_as: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CharacterCard {
    pub id: String,
    pub source_names: Vec<String>,
    pub zh_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gender: Option<CharacterGender>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_person: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speech_style: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub personality: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relationships: Option<Vec<CharacterRelationship>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nsfw_register_notes: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CharacterCardsFile {
    pub version: u32,
    pub characters: Vec<CharacterCard>,
}

impl Default for CharacterCardsFile {
    fn default() -> Self {
        Self {
            version: 1,
            characters: Vec::new(),
        }
    }
}

impl CharacterCardsFile {
    pub fn parse_and_validate(raw: &str) -> AttResult<Self> {
        if raw.trim().is_empty() {
            return Err(AttError::validation(
                "invalid_character_cards",
                "character-cards.json cannot be empty",
            ));
        }
        let mut parsed: Self = serde_json::from_str(raw).map_err(|err| {
            AttError::validation(
                "invalid_character_cards",
                format!("failed to parse character-cards.json: {err}"),
            )
        })?;
        parsed.validate_and_sort()?;
        Ok(parsed)
    }

    pub fn from_json_value(value: &Value) -> AttResult<Self> {
        let mut parsed: Self = serde_json::from_value(value.clone()).map_err(|err| {
            AttError::validation(
                "invalid_character_cards",
                format!("failed to deserialize character_cards JSON: {err}"),
            )
        })?;
        parsed.validate_and_sort()?;
        Ok(parsed)
    }

    pub fn validate_and_sort(&mut self) -> AttResult<()> {
        if self.version != 1 {
            return Err(AttError::validation(
                "invalid_character_cards",
                format!(
                    "character-cards.json `version` must be 1, got {}",
                    self.version
                ),
            ));
        }
        let mut seen_ids = HashSet::with_capacity(self.characters.len());
        for (idx, card) in self.characters.iter().enumerate() {
            let num = idx + 1;
            if card.id.trim().is_empty() {
                return Err(AttError::validation(
                    "invalid_character_cards",
                    format!("character card #{num} has empty `id`"),
                ));
            }
            if !seen_ids.insert(card.id.clone()) {
                return Err(AttError::validation(
                    "invalid_character_cards",
                    format!("duplicate character card `id`: `{}`", card.id),
                ));
            }
            if card.zh_name.trim().is_empty() {
                return Err(AttError::validation(
                    "invalid_character_cards",
                    format!("character card `{}` has empty `zh_name`", card.id),
                ));
            }
            if card.source_names.is_empty() {
                return Err(AttError::validation(
                    "invalid_character_cards",
                    format!(
                        "character card `{}` must declare at least one entry in `source_names`",
                        card.id
                    ),
                ));
            }
            if card.source_names.iter().any(|s| s.trim().is_empty()) {
                return Err(AttError::validation(
                    "invalid_character_cards",
                    format!(
                        "character card `{}` contains blank entry in `source_names`",
                        card.id
                    ),
                ));
            }
        }
        self.characters.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TermEntry {
    pub source: String,
    pub target: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TermsFile {
    pub version: u32,
    pub terms: Vec<TermEntry>,
}

impl Default for TermsFile {
    fn default() -> Self {
        Self {
            version: 1,
            terms: Vec::new(),
        }
    }
}

impl TermsFile {
    pub fn parse_and_validate(raw: &str) -> AttResult<Self> {
        if raw.trim().is_empty() {
            return Err(AttError::validation(
                "invalid_terms",
                "terms.json cannot be empty",
            ));
        }
        let mut parsed: Self = serde_json::from_str(raw).map_err(|err| {
            AttError::validation(
                "invalid_terms",
                format!("failed to parse terms.json: {err}"),
            )
        })?;
        parsed.validate_and_sort()?;
        Ok(parsed)
    }

    pub fn from_json_value(value: &Value) -> AttResult<Self> {
        let mut parsed: Self = serde_json::from_value(value.clone()).map_err(|err| {
            AttError::validation(
                "invalid_terms",
                format!("failed to deserialize terms JSON: {err}"),
            )
        })?;
        parsed.validate_and_sort()?;
        Ok(parsed)
    }

    pub fn validate_and_sort(&mut self) -> AttResult<()> {
        if self.version != 1 {
            return Err(AttError::validation(
                "invalid_terms",
                format!("terms.json `version` must be 1, got {}", self.version),
            ));
        }
        for (idx, term) in self.terms.iter().enumerate() {
            let num = idx + 1;
            if term.source.trim().is_empty() {
                return Err(AttError::validation(
                    "invalid_terms",
                    format!("term #{num} has empty `source`"),
                ));
            }
            if term.target.trim().is_empty() {
                return Err(AttError::validation(
                    "invalid_terms",
                    format!("term #{num} (`{}`) has empty `target`", term.source),
                ));
            }
        }
        self.terms
            .sort_by(|a, b| (&a.source, &a.target, &a.note).cmp(&(&b.source, &b.target, &b.note)));
        Ok(())
    }
}

pub fn load_or_update_translation_resources(
    db: &mut Database,
    project_id: i64,
    terms_path: Option<&Path>,
    cards_path: Option<&Path>,
) -> AttResult<(TermsFile, CharacterCardsFile)> {
    let terms = match terms_path {
        Some(path) => {
            let raw = std::fs::read_to_string(path).map_err(|err| {
                AttError::fatal(
                    "terms_read_failed",
                    format!("failed to read terms file `{}`: {err}", path.display()),
                )
            })?;
            let parsed = TermsFile::parse_and_validate(&raw)?;
            let val = canonicalize_json_value(serde_json::to_value(&parsed)?);
            db.upsert_resource(project_id, ResourceKind::Terms, &val)?;
            parsed
        }
        None => match db.get_resource(project_id, ResourceKind::Terms)? {
            Some(res) => TermsFile::from_json_value(&res.content_json)?,
            None => TermsFile::default(),
        },
    };

    let cards = match cards_path {
        Some(path) => {
            let raw = std::fs::read_to_string(path).map_err(|err| {
                AttError::fatal(
                    "cards_read_failed",
                    format!(
                        "failed to read character cards file `{}`: {err}",
                        path.display()
                    ),
                )
            })?;
            let parsed = CharacterCardsFile::parse_and_validate(&raw)?;
            let val = canonicalize_json_value(serde_json::to_value(&parsed)?);
            db.upsert_resource(project_id, ResourceKind::CharacterCards, &val)?;
            parsed
        }
        None => match db.get_resource(project_id, ResourceKind::CharacterCards)? {
            Some(res) => CharacterCardsFile::from_json_value(&res.content_json)?,
            None => CharacterCardsFile::default(),
        },
    };

    Ok((terms, cards))
}

/// Extract `allowed_terms` for `language::review_unit_translation`, keeping only target
/// strings that contain at least one letter outside the target language's primary script.
/// Pure target-script entries (e.g. pure Han for `zh-Hans`) are excluded so they still
/// count toward target script presence in mixed expressions like `"爱丽丝 Go"`.
pub fn build_allowed_terms(
    target_lang: &str,
    terms: &TermsFile,
    cards: &CharacterCardsFile,
) -> Vec<String> {
    let expected_scripts = expected_target_scripts_for_lang(target_lang);
    let scripts = CodePointMapData::<Script>::new();
    let categories = CodePointMapData::<GeneralCategory>::new();

    let mut seen: HashSet<String> = HashSet::new();
    let mut allowed: Vec<String> = Vec::new();

    let mut maybe_push = |candidate: &str| {
        let trimmed = candidate.trim();
        if trimmed.is_empty() {
            return;
        }
        let has_non_target_letter = match expected_scripts {
            Some(exp) => trimmed.chars().any(|ch| {
                if !GeneralCategoryGroup::Letter.contains(categories.get(ch)) {
                    return false;
                }
                let sc = scripts.get(ch);
                !exp.contains(&sc) && sc != Script::Common && sc != Script::Inherited
            }),
            None => true,
        };
        if has_non_target_letter && seen.insert(trimmed.to_string()) {
            allowed.push(trimmed.to_string());
        }
    };

    for term in &terms.terms {
        maybe_push(&term.target);
    }
    for card in &cards.characters {
        maybe_push(&card.zh_name);
    }

    allowed
}

use icu_properties::props::GeneralCategory;

fn expected_target_scripts_for_lang(target_lang: &str) -> Option<&'static [Script]> {
    let normalized = normalize_bcp47(target_lang).ok()?;
    let parts: Vec<&str> = normalized.split('-').collect();
    let primary = parts.first().copied().unwrap_or("");
    let script = parts
        .iter()
        .skip(1)
        .find(|p| p.len() == 4 && p.chars().all(|c| c.is_ascii_alphabetic()))
        .copied();

    if let Some(sc) = script {
        return match sc {
            "Latn" => Some(&[Script::Latin]),
            "Hans" | "Hant" | "Hani" => Some(&[Script::Han]),
            "Jpan" => Some(&[Script::Han, Script::Hiragana, Script::Katakana]),
            "Kore" => Some(&[Script::Hangul, Script::Han]),
            "Hang" => Some(&[Script::Hangul]),
            "Arab" => Some(&[Script::Arabic]),
            "Cyrl" => Some(&[Script::Cyrillic]),
            _ => None,
        };
    }

    match primary {
        "zh" => Some(&[Script::Han]),
        "ja" => Some(&[Script::Han, Script::Hiragana, Script::Katakana]),
        "ko" => Some(&[Script::Hangul, Script::Han]),
        "en" | "fr" | "es" | "vi" => Some(&[Script::Latin]),
        "ar" => Some(&[Script::Arabic]),
        "ru" => Some(&[Script::Cyrillic]),
        _ => None,
    }
}

pub fn canonicalize_json_value(value: Value) -> Value {
    match value {
        Value::Array(items) => {
            Value::Array(items.into_iter().map(canonicalize_json_value).collect())
        }
        Value::Object(map) => {
            let sorted: BTreeMap<String, Value> = map
                .into_iter()
                .map(|(k, v)| (k, canonicalize_json_value(v)))
                .collect();
            let mut out = Map::new();
            for (k, v) in sorted {
                out.insert(k, v);
            }
            Value::Object(out)
        }
        other => other,
    }
}

pub fn att_translation_batch_schema() -> Value {
    canonicalize_json_value(json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["think", "items"],
        "properties": {
            "think": { "type": "string" },
            "items": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["unit_id", "translation"],
                    "properties": {
                        "unit_id": { "type": "integer" },
                        "translation": { "type": "string" }
                    }
                }
            }
        }
    }))
}

#[derive(Debug, Clone)]
pub struct StaticPromptPrefix {
    pub standard_prefix: String,
    pub standard_cache_key: String,
    pub prompt_only_prefix: String,
    pub prompt_only_cache_key: String,
}

impl StaticPromptPrefix {
    pub fn build(
        project_id: i64,
        source_lang: &str,
        target_lang: &str,
        cards: &CharacterCardsFile,
        terms: &TermsFile,
    ) -> AttResult<Self> {
        let standard_prefix =
            build_static_prefix_string(source_lang, target_lang, cards, terms, false)?;
        let standard_cache_key = compute_prompt_cache_key(project_id, &standard_prefix);

        let prompt_only_prefix =
            build_static_prefix_string(source_lang, target_lang, cards, terms, true)?;
        let prompt_only_cache_key = compute_prompt_cache_key(project_id, &prompt_only_prefix);

        Ok(Self {
            standard_prefix,
            standard_cache_key,
            prompt_only_prefix,
            prompt_only_cache_key,
        })
    }

    pub fn for_schema_hint(&self, include_schema_hint: bool) -> (&str, &str) {
        if include_schema_hint {
            (&self.prompt_only_prefix, &self.prompt_only_cache_key)
        } else {
            (&self.standard_prefix, &self.standard_cache_key)
        }
    }
}

pub fn build_static_prefix_string(
    source_lang: &str,
    target_lang: &str,
    cards: &CharacterCardsFile,
    terms: &TermsFile,
    include_fallback_schema_hint: bool,
) -> AttResult<String> {
    let mut sorted_cards = cards.clone();
    sorted_cards.characters.sort_by(|a, b| a.id.cmp(&b.id));

    let mut sorted_terms = terms.clone();
    sorted_terms
        .terms
        .sort_by(|a, b| (&a.source, &a.target, &a.note).cmp(&(&b.source, &b.target, &b.note)));

    let system_norm = PROMPT_SYSTEM_MD
        .replace("\r\n", "\n")
        .replace("{{source_language}}", source_lang)
        .replace("{{target_language}}", target_lang);
    let thinking_norm = PROMPT_THINKING_MD.replace("\r\n", "\n");
    let example_norm = PROMPT_EXAMPLE_PLAIN_MD.replace("\r\n", "\n");

    let cards_val = canonicalize_json_value(serde_json::to_value(&sorted_cards)?);
    let cards_json = serde_json::to_string(&cards_val)?;

    let terms_val = canonicalize_json_value(serde_json::to_value(&sorted_terms)?);
    let terms_json = serde_json::to_string(&terms_val)?;

    let mut out = String::new();
    out.push_str(system_norm.trim_end());
    out.push_str("\n\n");
    out.push_str(thinking_norm.trim_end());
    out.push_str("\n\n");
    out.push_str(example_norm.trim_end());
    out.push_str("\n\n## Character Cards (JSON)\n");
    out.push_str(&cards_json);
    out.push_str("\n\n## Terminology Glossary (JSON)\n");
    out.push_str(&terms_json);

    if include_fallback_schema_hint {
        let schema_json = serde_json::to_string(&att_translation_batch_schema())?;
        out.push_str("\n\n## Output JSON Schema\n");
        out.push_str(&schema_json);
    }

    Ok(out)
}

pub fn compute_prompt_cache_key(project_id: i64, static_prefix: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(project_id.to_string().as_bytes());
    hasher.update(b":");
    hasher.update(static_prefix.as_bytes());
    let digest = hasher.finalize();
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(digest.len() * 2);
    for &b in digest.as_slice() {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

#[derive(Debug, Clone, Serialize)]
pub struct PromptUserPayload {
    pub scope_key: String,
    pub title: String,
    pub previous_context: Vec<PromptContextGroup>,
    pub target_groups: Vec<PromptTargetGroup>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PromptContextGroup {
    pub group_key: String,
    pub kind: GroupKind,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub context_note: String,
    pub units: Vec<PromptUnit>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PromptTargetGroup {
    pub group_key: String,
    pub kind: GroupKind,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub context_note: String,
    pub units: Vec<PromptUnit>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PromptUnit {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unit_id: Option<i64>,
    pub role: UnitRole,
    pub source_text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub translated_text: Option<String>,
}

pub fn build_user_message(block: &TaskBlock, diagnostic: Option<&str>) -> AttResult<String> {
    let previous_context: Vec<PromptContextGroup> = block
        .previous_context
        .iter()
        .map(|cg| PromptContextGroup {
            group_key: cg.group_key.clone(),
            kind: cg.kind,
            context_note: cg.context_note.clone(),
            units: cg
                .units
                .iter()
                .map(|cu| PromptUnit {
                    unit_id: None,
                    role: cu.role,
                    source_text: cu.source.clone(),
                    translated_text: cu.translation.clone(),
                })
                .collect(),
        })
        .collect();

    let target_groups: Vec<PromptTargetGroup> = block
        .target_groups
        .iter()
        .map(|tg| PromptTargetGroup {
            group_key: tg.group_key.clone(),
            kind: tg.kind,
            context_note: tg.context_note.clone(),
            units: tg
                .units
                .iter()
                .map(|tu| PromptUnit {
                    unit_id: if tu.is_target { Some(tu.unit_id) } else { None },
                    role: tu.role,
                    source_text: tu.masked_source.clone(),
                    translated_text: if tu.is_target {
                        None
                    } else {
                        tu.translated_text.clone()
                    },
                })
                .collect(),
        })
        .collect();

    let payload = PromptUserPayload {
        scope_key: block.scope_key.clone(),
        title: block.scope_title.clone(),
        previous_context,
        target_groups,
    };

    let mut msg = serde_json::to_string(&payload)?;
    if let Some(diag) = diagnostic
        && !diag.trim().is_empty()
    {
        msg.push_str("\n\n## Diagnostic Feedback (Fix Required)\n");
        msg.push_str(diag.trim());
    }
    Ok(msg)
}

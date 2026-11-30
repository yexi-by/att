use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::error::{AttError, AttResult};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum AdapterKind {
    #[value(name = "rpg_maker")]
    RpgMaker,
    #[value(name = "jsonl")]
    Jsonl,
}

impl AdapterKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::RpgMaker => "rpg_maker",
            Self::Jsonl => "jsonl",
        }
    }
}

impl fmt::Display for AdapterKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for AdapterKind {
    type Err = AttError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "rpg_maker" => Ok(Self::RpgMaker),
            "jsonl" => Ok(Self::Jsonl),
            _ => Err(AttError::validation(
                "invalid_adapter",
                format!("unsupported adapter `{s}`; expected `rpg_maker` or `jsonl`"),
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum EngineFlavor {
    Mv,
    Mz,
}

impl EngineFlavor {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Mv => "mv",
            Self::Mz => "mz",
        }
    }
}

impl fmt::Display for EngineFlavor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for EngineFlavor {
    type Err = AttError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "mv" => Ok(Self::Mv),
            "mz" => Ok(Self::Mz),
            _ => Err(AttError::validation(
                "invalid_flavor",
                format!("unsupported engine flavor `{s}`; expected `mv` or `mz`"),
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum GroupKind {
    Dialogue,
    Narration,
    Choice,
    Scrolling,
    Ui,
    Database,
    System,
    Plugin,
    Script,
    Other,
}

impl GroupKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dialogue => "dialogue",
            Self::Narration => "narration",
            Self::Choice => "choice",
            Self::Scrolling => "scrolling",
            Self::Ui => "ui",
            Self::Database => "database",
            Self::System => "system",
            Self::Plugin => "plugin",
            Self::Script => "script",
            Self::Other => "other",
        }
    }
}

impl fmt::Display for GroupKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for GroupKind {
    type Err = AttError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "dialogue" => Ok(Self::Dialogue),
            "narration" => Ok(Self::Narration),
            "choice" => Ok(Self::Choice),
            "scrolling" => Ok(Self::Scrolling),
            "ui" => Ok(Self::Ui),
            "database" => Ok(Self::Database),
            "system" => Ok(Self::System),
            "plugin" => Ok(Self::Plugin),
            "script" => Ok(Self::Script),
            "other" => Ok(Self::Other),
            _ => Err(AttError::validation(
                "invalid_group_kind",
                format!("unsupported group kind `{s}`"),
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum UnitRole {
    Speaker,
    Body,
    Choice,
    Prompt,
    Title,
    Name,
    Nickname,
    Profile,
    Description,
    Message,
    Term,
    Label,
    Text,
}

impl UnitRole {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Speaker => "speaker",
            Self::Body => "body",
            Self::Choice => "choice",
            Self::Prompt => "prompt",
            Self::Title => "title",
            Self::Name => "name",
            Self::Nickname => "nickname",
            Self::Profile => "profile",
            Self::Description => "description",
            Self::Message => "message",
            Self::Term => "term",
            Self::Label => "label",
            Self::Text => "text",
        }
    }
}

impl fmt::Display for UnitRole {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for UnitRole {
    type Err = AttError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "speaker" => Ok(Self::Speaker),
            "body" => Ok(Self::Body),
            "choice" => Ok(Self::Choice),
            "prompt" => Ok(Self::Prompt),
            "title" => Ok(Self::Title),
            "name" => Ok(Self::Name),
            "nickname" => Ok(Self::Nickname),
            "profile" => Ok(Self::Profile),
            "description" => Ok(Self::Description),
            "message" => Ok(Self::Message),
            "term" => Ok(Self::Term),
            "label" => Ok(Self::Label),
            "text" => Ok(Self::Text),
            _ => Err(AttError::validation(
                "invalid_unit_role",
                format!("unsupported unit role `{s}`"),
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum UnitStatus {
    Pending,
    Translated,
    Patched,
    Rejected,
    Skipped,
}

impl UnitStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Translated => "translated",
            Self::Patched => "patched",
            Self::Rejected => "rejected",
            Self::Skipped => "skipped",
        }
    }
}

impl fmt::Display for UnitStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for UnitStatus {
    type Err = AttError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "pending" => Ok(Self::Pending),
            "translated" => Ok(Self::Translated),
            "patched" => Ok(Self::Patched),
            "rejected" => Ok(Self::Rejected),
            "skipped" => Ok(Self::Skipped),
            _ => Err(AttError::validation(
                "invalid_status",
                format!("unsupported unit status `{s}`"),
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceKind {
    Terms,
    CharacterCards,
    ExtractRules,
    PlaceholderRules,
    LayoutRules,
    ScanReport,
}

impl ResourceKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Terms => "terms",
            Self::CharacterCards => "character_cards",
            Self::ExtractRules => "extract_rules",
            Self::PlaceholderRules => "placeholder_rules",
            Self::LayoutRules => "layout_rules",
            Self::ScanReport => "scan_report",
        }
    }
}

impl fmt::Display for ResourceKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ResourceKind {
    type Err = AttError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "terms" => Ok(Self::Terms),
            "character_cards" => Ok(Self::CharacterCards),
            "extract_rules" => Ok(Self::ExtractRules),
            "placeholder_rules" => Ok(Self::PlaceholderRules),
            "layout_rules" => Ok(Self::LayoutRules),
            "scan_report" => Ok(Self::ScanReport),
            _ => Err(AttError::validation(
                "invalid_resource_kind",
                format!("unsupported resource kind `{s}`"),
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunCommand {
    Init,
    Scan,
    Extract,
    Translate,
    Patch,
    #[serde(rename = "write-back")]
    WriteBack,
}

impl RunCommand {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Init => "init",
            Self::Scan => "scan",
            Self::Extract => "extract",
            Self::Translate => "translate",
            Self::Patch => "patch",
            Self::WriteBack => "write-back",
        }
    }
}

impl fmt::Display for RunCommand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for RunCommand {
    type Err = AttError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "init" => Ok(Self::Init),
            "scan" => Ok(Self::Scan),
            "extract" => Ok(Self::Extract),
            "translate" => Ok(Self::Translate),
            "patch" => Ok(Self::Patch),
            "write-back" => Ok(Self::WriteBack),
            _ => Err(AttError::validation(
                "invalid_run_command",
                format!("unsupported run command `{s}`"),
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Running,
    Completed,
    Partial,
    Cancelled,
    Failed,
}

impl RunStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Partial => "partial",
            Self::Cancelled => "cancelled",
            Self::Failed => "failed",
        }
    }
}

impl fmt::Display for RunStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for RunStatus {
    type Err = AttError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "running" => Ok(Self::Running),
            "completed" => Ok(Self::Completed),
            "partial" => Ok(Self::Partial),
            "cancelled" => Ok(Self::Cancelled),
            "failed" => Ok(Self::Failed),
            _ => Err(AttError::validation(
                "invalid_run_status",
                format!("unsupported run status `{s}`"),
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProtectedSpan {
    Opaque {
        token: String,
        original: String,
        start_byte: usize,
        end_byte: usize,
    },
    Wrapper {
        open_token: String,
        close_token: String,
        open_original: String,
        close_original: String,
        start_byte: usize,
        end_byte: usize,
    },
}

#[derive(Debug, Clone)]
pub struct IrScope {
    pub scope_key: String,
    pub scope_ordinal: u32,
    pub title: String,
    pub source_file: String,
    pub metadata_json: Value,
    pub groups: Vec<IrGroup>,
}

#[derive(Debug, Clone)]
pub struct IrGroup {
    pub group_key: String,
    pub group_ordinal: u32,
    pub kind: GroupKind,
    pub context_note: String,
    pub metadata_json: Value,
    pub units: Vec<IrUnit>,
}

#[derive(Debug, Clone)]
pub struct IrUnit {
    pub unit_key: String,
    pub unit_ordinal: u32,
    pub role: UnitRole,
    pub source_text: String,
    pub source_hash: String,
    pub locator_json: Value,
    pub protected_spans: Vec<ProtectedSpan>,
    pub initial_status: UnitStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredProject {
    pub project_id: i64,
    pub name: String,
    pub adapter: AdapterKind,
    pub engine_flavor: Option<EngineFlavor>,
    pub source_lang: String,
    pub target_lang: String,
    pub source_root: String,
    pub adapter_config_json: String,
    pub created_at: String,
    pub updated_at: String,
    pub last_write_back_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredResource {
    pub resource_id: i64,
    pub project_id: i64,
    pub resource_kind: ResourceKind,
    pub content_json: Value,
    pub content_hash: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredTranslationRun {
    pub run_id: i64,
    pub project_id: i64,
    pub command: RunCommand,
    pub profile_id: Option<String>,
    pub model_id: Option<String>,
    pub status: RunStatus,
    pub stats_json: Value,
    pub error_summary: Option<String>,
    pub started_at: String,
    pub finished_at: Option<String>,
}

#[derive(Debug, Clone)]
pub struct StoredScope {
    pub scope_id: i64,
    pub scope_key: String,
    pub scope_ordinal: u32,
    pub title: String,
    pub source_file: String,
    pub metadata_json: Value,
    pub groups: Vec<StoredGroup>,
}

#[derive(Debug, Clone)]
pub struct StoredGroup {
    pub group_id: i64,
    pub group_key: String,
    pub group_ordinal: u32,
    pub kind: GroupKind,
    pub context_note: String,
    pub metadata_json: Value,
    pub units: Vec<StoredUnit>,
}

#[derive(Debug, Clone)]
pub struct StoredUnit {
    pub unit_id: i64,
    pub group_id: i64,
    pub scope_key: String,
    pub source_file: String,
    pub scope_ordinal: u32,
    pub group_key: String,
    pub group_ordinal: u32,
    pub kind: GroupKind,
    pub unit_key: String,
    pub unit_ordinal: u32,
    pub role: UnitRole,
    pub source_text: String,
    pub source_hash: String,
    pub locator_json: Value,
    pub protected_spans: Vec<ProtectedSpan>,
    pub translated_text: Option<String>,
    pub status: UnitStatus,
    pub review_flags: Vec<String>,
    pub error_json: Option<Value>,
    pub retry_count: i64,
}

#[derive(Debug, Clone)]
pub struct ResolvedUnit {
    pub unit_id: i64,
    pub scope_key: String,
    pub source_file: String,
    pub group_key: String,
    pub unit_key: String,
    pub kind: GroupKind,
    pub role: UnitRole,
    pub status: UnitStatus,
    pub source_text: String,
    pub final_text: String,
    pub review_flags: Vec<String>,
    pub locator_json: Value,
}

/// Canonical SHA-256: `SHA256(unit_key + "\0" + role + "\0" + source_text)`.
pub fn compute_source_hash(unit_key: &str, role: UnitRole, source_text: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(unit_key.as_bytes());
    hasher.update(b"\0");
    hasher.update(role.as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update(source_text.as_bytes());
    hex_lower(&hasher.finalize())
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex_lower(&hasher.finalize())
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

pub fn now_rfc3339() -> AttResult<String> {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .map_err(|err| AttError::fatal("time_format_error", err.to_string()))
}

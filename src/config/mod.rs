use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{AttError, AttResult};

/// 原生思考强度档位（按底层协议自动映射为 `reasoning_effort` 或 `reasoning.effort`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
#[value(rename_all = "lowercase")]
pub enum ReasoningEffort {
    None,
    Minimal,
    Low,
    Medium,
    High,
    Xhigh,
}

impl ReasoningEffort {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Minimal => "minimal",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
        }
    }
}

impl fmt::Display for ReasoningEffort {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppConfig {
    #[serde(default)]
    pub translation: TranslationConfig,
    #[serde(default)]
    pub mine: MineConfig,
    #[serde(default)]
    pub write_back: WriteBackConfig,
    #[serde(default)]
    pub llm: LlmConfig,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MineConfig {
    #[serde(default)]
    pub default_profile: Option<String>,
    #[serde(default = "default_mine_chunk_chars")]
    pub target_chunk_characters: usize,
    #[serde(default)]
    pub reasoning_effort: Option<ReasoningEffort>,
}

impl Default for MineConfig {
    fn default() -> Self {
        Self {
            default_profile: None,
            target_chunk_characters: default_mine_chunk_chars(),
            reasoning_effort: None,
        }
    }
}

fn default_mine_chunk_chars() -> usize {
    24_000
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TranslationConfig {
    #[serde(default = "default_profile_name")]
    pub default_profile: String,
    #[serde(default = "default_target_task_chars")]
    pub target_task_user_message_characters: usize,
    #[serde(default = "default_sliding_window_groups")]
    pub sliding_window_groups: usize,
    #[serde(default = "default_tier1_max_retries")]
    pub tier1_max_retries: usize,
    #[serde(default)]
    pub reasoning_effort: Option<ReasoningEffort>,
}

impl Default for TranslationConfig {
    fn default() -> Self {
        Self {
            default_profile: default_profile_name(),
            target_task_user_message_characters: default_target_task_chars(),
            sliding_window_groups: default_sliding_window_groups(),
            tier1_max_retries: default_tier1_max_retries(),
            reasoning_effort: None,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WriteBackConfig {
    #[serde(default = "default_true")]
    pub repair_punctuation: bool,
    #[serde(default = "default_true")]
    pub complete_continuation_whitespace: bool,
}

impl Default for WriteBackConfig {
    fn default() -> Self {
        Self {
            repair_punctuation: true,
            complete_continuation_whitespace: true,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LlmConfig {
    #[serde(default)]
    pub profiles: BTreeMap<String, LlmProfileConfig>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LlmProtocol {
    ChatCompletions,
    Responses,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StructuredOutputsMode {
    #[default]
    Strict,
    RepairFallback,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LlmProfileConfig {
    pub protocol: LlmProtocol,
    pub url: String,
    #[serde(default)]
    pub api_key_env: Option<String>,
    #[serde(default)]
    pub api_key: Option<SecretString>,
    pub model: String,
    #[serde(default)]
    pub structured_outputs: StructuredOutputsMode,
    #[serde(default)]
    pub reasoning_effort: Option<ReasoningEffort>,
    #[serde(default = "default_max_concurrent")]
    pub max_concurrent_requests: usize,
    #[serde(default = "default_rpm_limit")]
    pub rpm_limit: u32,
    #[serde(default = "default_max_transport_retries")]
    pub max_transport_retries: usize,
    #[serde(default = "default_request_timeout_ms")]
    pub request_timeout_ms: u64,
    #[serde(default)]
    pub proxy: Option<String>,
    #[serde(default)]
    pub extra_headers: BTreeMap<String, String>,
    #[serde(default)]
    pub parameters: BTreeMap<String, Value>,
}

impl LlmProfileConfig {
    /// 返回应用指定思考强度覆写后的配置副本（若 `override_effort` 为 `None` 则保留自身配置）。
    pub fn with_reasoning_effort(&self, override_effort: Option<ReasoningEffort>) -> Self {
        let mut cloned = self.clone();
        if override_effort.is_some() {
            cloned.reasoning_effort = override_effort;
        }
        cloned
    }

    pub fn resolve_api_key(&self) -> AttResult<SecretString> {
        if let Some(env_name) = &self.api_key_env
            && let Ok(val) = std::env::var(env_name)
            && !val.trim().is_empty()
        {
            return Ok(SecretString::from(val));
        }
        if let Some(key) = &self.api_key
            && !key.expose_secret().trim().is_empty()
        {
            return Ok(key.clone());
        }
        if let Some(env_name) = &self.api_key_env {
            return Err(AttError::fatal(
                "missing_api_key",
                format!(
                    "environment variable `{env_name}` is unset or empty and no fallback `api_key` is configured"
                ),
            ));
        }
        Err(AttError::fatal(
            "missing_api_key",
            "neither `api_key_env` nor `api_key` is configured for this LLM profile",
        ))
    }
}

fn default_profile_name() -> String {
    "primary".to_string()
}

fn default_target_task_chars() -> usize {
    16_000
}

fn default_sliding_window_groups() -> usize {
    3
}

fn default_tier1_max_retries() -> usize {
    1
}

fn default_true() -> bool {
    true
}

fn default_max_concurrent() -> usize {
    16
}

fn default_rpm_limit() -> u32 {
    500
}

fn default_max_transport_retries() -> usize {
    5
}

fn default_request_timeout_ms() -> u64 {
    120_000
}

impl AppConfig {
    pub fn load(explicit: Option<&Path>, required: bool) -> AttResult<(Self, Option<PathBuf>)> {
        let candidate = match explicit {
            Some(path) => {
                if !path.is_file() {
                    return Err(AttError::fatal(
                        "config_not_found",
                        format!("config file does not exist: {}", path.display()),
                    ));
                }
                Some(path.to_path_buf())
            }
            None => discover_default_config_path(),
        };

        let Some(path) = candidate else {
            if required {
                return Err(AttError::fatal(
                    "config_not_found",
                    "no `att.toml` found in `./att.toml`, `~/.config/att/att.toml`, or next to `att` executable",
                ));
            }
            return Ok((Self::default(), None));
        };

        let raw = std::fs::read_to_string(&path).map_err(|err| {
            AttError::fatal(
                "config_read_failed",
                format!("failed to read config `{}`: {err}", path.display()),
            )
        })?;
        let cfg: AppConfig = toml::from_str(&raw).map_err(|err| {
            AttError::fatal(
                "invalid_config",
                format!("failed to parse `{}`: {err}", path.display()),
            )
        })?;
        cfg.validate()?;
        Ok((cfg, Some(path)))
    }

    pub fn validate(&self) -> AttResult<()> {
        if self.translation.target_task_user_message_characters == 0 {
            return Err(AttError::fatal(
                "invalid_config",
                "`translation.target_task_user_message_characters` must be > 0",
            ));
        }
        if self.mine.target_chunk_characters == 0 {
            return Err(AttError::fatal(
                "invalid_config",
                "`mine.target_chunk_characters` must be > 0",
            ));
        }
        for (id, profile) in &self.llm.profiles {
            if id.trim().is_empty() {
                return Err(AttError::fatal(
                    "invalid_config",
                    "LLM profile id cannot be empty",
                ));
            }
            if profile.model.trim().is_empty() {
                return Err(AttError::fatal(
                    "invalid_config",
                    format!("LLM profile `{id}` has empty `model`"),
                ));
            }
            let parsed_url = url::Url::parse(&profile.url).map_err(|_| {
                AttError::fatal(
                    "invalid_config",
                    format!("LLM profile `{id}` has invalid `url`: {}", profile.url),
                )
            })?;
            if !matches!(parsed_url.scheme(), "http" | "https") || parsed_url.host_str().is_none() {
                return Err(AttError::fatal(
                    "invalid_config",
                    format!(
                        "LLM profile `{id}` `url` must be an http/https URL with a host: {}",
                        profile.url
                    ),
                ));
            }
            if let Some(env_name) = &profile.api_key_env
                && env_name.trim().is_empty()
            {
                return Err(AttError::fatal(
                    "invalid_config",
                    format!("LLM profile `{id}` has blank `api_key_env`"),
                ));
            }
            if let Some(proxy_raw) = &profile.proxy {
                if proxy_raw.trim().is_empty() {
                    return Err(AttError::fatal(
                        "invalid_config",
                        format!("LLM profile `{id}` has blank `proxy`"),
                    ));
                }
                let parsed_proxy = url::Url::parse(proxy_raw).map_err(|_| {
                    AttError::fatal(
                        "invalid_config",
                        format!("LLM profile `{id}` has invalid `proxy` URL: {proxy_raw}"),
                    )
                })?;
                if !matches!(
                    parsed_proxy.scheme(),
                    "http" | "https" | "socks5" | "socks5h"
                ) || parsed_proxy.host_str().is_none()
                {
                    return Err(AttError::fatal(
                        "invalid_config",
                        format!(
                            "LLM profile `{id}` `proxy` must use http/https/socks5/socks5h with a host: {proxy_raw}"
                        ),
                    ));
                }
            }
            if profile.max_concurrent_requests == 0 {
                return Err(AttError::fatal(
                    "invalid_config",
                    format!("LLM profile `{id}` requires `max_concurrent_requests > 0`"),
                ));
            }
            if profile.rpm_limit == 0 {
                return Err(AttError::fatal(
                    "invalid_config",
                    format!("LLM profile `{id}` requires `rpm_limit > 0`"),
                ));
            }
            if profile.request_timeout_ms == 0 {
                return Err(AttError::fatal(
                    "invalid_config",
                    format!("LLM profile `{id}` requires `request_timeout_ms > 0`"),
                ));
            }
        }
        Ok(())
    }

    pub fn profile(&self, requested: Option<&str>) -> AttResult<(String, &LlmProfileConfig)> {
        let id = requested.unwrap_or(&self.translation.default_profile);
        let profile = self.llm.profiles.get(id).ok_or_else(|| {
            AttError::fatal(
                "profile_not_found",
                format!("LLM profile `{id}` not found in `att.toml`"),
            )
        })?;
        Ok((id.to_string(), profile))
    }

    /// 解析翻译任务生效的配置档副本：思考强度按 `CLI > [translation] > profile` 覆盖。
    pub fn resolve_translation_profile(
        &self,
        requested: Option<&str>,
        cli_effort: Option<ReasoningEffort>,
    ) -> AttResult<(String, LlmProfileConfig)> {
        let (id, base) = self.profile(requested)?;
        let effective = cli_effort.or(self.translation.reasoning_effort);
        Ok((id, base.with_reasoning_effort(effective)))
    }

    pub fn mine_profile(&self, requested: Option<&str>) -> AttResult<(String, &LlmProfileConfig)> {
        let id = requested
            .or(self.mine.default_profile.as_deref())
            .unwrap_or(&self.translation.default_profile);
        let profile = self.llm.profiles.get(id).ok_or_else(|| {
            AttError::fatal(
                "profile_not_found",
                format!("LLM profile `{id}` not found in `att.toml`"),
            )
        })?;
        Ok((id.to_string(), profile))
    }

    /// 解析术语/角色挖掘任务生效的配置档副本：思考强度按 `CLI > [mine] > profile` 覆盖。
    pub fn resolve_mine_profile(
        &self,
        requested: Option<&str>,
        cli_effort: Option<ReasoningEffort>,
    ) -> AttResult<(String, LlmProfileConfig)> {
        let (id, base) = self.mine_profile(requested)?;
        let effective = cli_effort.or(self.mine.reasoning_effort);
        Ok((id, base.with_reasoning_effort(effective)))
    }
}

fn discover_default_config_path() -> Option<PathBuf> {
    let cwd = PathBuf::from("att.toml");
    if cwd.is_file() {
        return Some(cwd);
    }
    if let Some(home) = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
    {
        let user_cfg = home.join(".config").join("att").join("att.toml");
        if user_cfg.is_file() {
            return Some(user_cfg);
        }
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let exe_cfg = dir.join("att.toml");
        if exe_cfg.is_file() {
            return Some(exe_cfg);
        }
    }
    None
}

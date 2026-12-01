pub mod client;
pub mod prompt;

use serde::Serialize;
use serde_json::json;
use tokio_util::sync::CancellationToken;

use crate::config::{LlmProfileConfig, ReasoningEffort};
use crate::error::{AttError, AttResult};
use crate::llm::client::LlmClient;

#[derive(Debug, Clone, Serialize)]
pub struct LlmCheckReport {
    pub profile: String,
    pub protocol: String,
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<ReasoningEffort>,
    pub ok: bool,
    pub detail: String,
}

pub async fn check_llm_capability(
    profile_name: &str,
    profile: &LlmProfileConfig,
) -> AttResult<LlmCheckReport> {
    let client = LlmClient::new(profile_name, profile)?;
    let cancel = CancellationToken::new();
    let protocol_str = match profile.protocol {
        crate::config::LlmProtocol::ChatCompletions => "chat_completions",
        crate::config::LlmProtocol::Responses => "responses",
    };

    match client.probe_capability(&cancel).await? {
        Ok(out) => {
            let effort_note = profile
                .reasoning_effort
                .map(|e| format!(", reasoning_effort={e}"))
                .unwrap_or_default();
            Ok(LlmCheckReport {
                profile: profile_name.to_string(),
                protocol: protocol_str.to_string(),
                model: client.model().to_string(),
                reasoning_effort: profile.reasoning_effort,
                ok: true,
                detail: format!(
                    "endpoint `{}` returned valid structured JSON (think={} chars, items={}{})",
                    client.endpoint_url(),
                    out.response.think.chars().count(),
                    out.response.items.len(),
                    effort_note,
                ),
            })
        }
        Err(failure) => Err(AttError::fatal_with_details(
            "llm_capability_check_failed",
            format!(
                "LLM capability probe failed for profile `{profile_name}` ({}): {}",
                failure.error_code, failure.message
            ),
            json!({
                "profile": profile_name,
                "protocol": protocol_str,
                "model": client.model(),
                "error_code": failure.error_code,
                "raw_excerpt": failure.raw_excerpt,
            }),
        )),
    }
}

use std::num::NonZeroU32;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use governor::{DefaultDirectRateLimiter, Quota, RateLimiter};
use reqwest::header::{
    AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue, RETRY_AFTER,
};
use secrecy::ExposeSecret;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::config::{LlmProfileConfig, LlmProtocol, StructuredOutputsMode};
use crate::error::{AttError, AttResult};
use crate::kernel::batch::TaskBlock;
use crate::llm::prompt::{
    StaticPromptPrefix, att_translation_batch_schema, build_user_message, compute_prompt_cache_key,
};

const DEFAULT_BASE_RETRY_DELAY_MS: u64 = 500;
const MAX_ERROR_BODY_EXCERPT: usize = 512;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LlmBatchResponse {
    pub think: String,
    pub items: Vec<LlmBatchItem>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LlmBatchItem {
    pub unit_id: i64,
    pub translation: String,
}

#[derive(Debug, Clone)]
pub struct LlmSemanticFailure {
    pub error_code: &'static str,
    pub message: String,
    pub raw_excerpt: String,
}

#[derive(Debug, Clone)]
pub struct LlmCallOutput {
    pub response: LlmBatchResponse,
    pub raw_text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SchemaMode {
    StrictJsonSchema,
    JsonObject,
    PromptOnly,
}

pub struct LlmClient {
    profile_name: String,
    model: String,
    profile: LlmProfileConfig,
    endpoint_url: String,
    http: reqwest::Client,
    rpm_limiter: Arc<DefaultDirectRateLimiter>,
    epoch: Instant,
    cooldown_until_ms: AtomicU64,
    jitter_state: AtomicU64,
    fallback_stage: AtomicU8, // 0 = JsonObject，1 = PromptOnly（用于 RepairFallback 模式）
    base_retry_delay_ms: u64,
}

impl LlmClient {
    pub fn new(profile_name: impl Into<String>, profile: &LlmProfileConfig) -> AttResult<Self> {
        let profile_name = profile_name.into();
        let model = profile.resolved_model(&profile_name)?.to_string();
        let api_key = profile.resolve_api_key()?;
        let endpoint_url = resolve_endpoint_url(&profile.url, profile.protocol);

        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));

        let auth_val = HeaderValue::from_str(&format!("Bearer {}", api_key.expose_secret()))
            .map_err(|_| {
                AttError::fatal(
                    "invalid_config",
                    format!(
                        "LLM profile `{profile_name}` API key contains invalid header characters"
                    ),
                )
            })?;
        headers.insert(AUTHORIZATION, auth_val);

        for (k, v) in &profile.extra_headers {
            let name = HeaderName::from_bytes(k.as_bytes()).map_err(|err| {
                AttError::fatal(
                    "invalid_config",
                    format!(
                        "LLM profile `{profile_name}` has invalid extra header name `{k}`: {err}"
                    ),
                )
            })?;
            let val = HeaderValue::from_str(v).map_err(|err| {
                AttError::fatal(
                    "invalid_config",
                    format!(
                        "LLM profile `{profile_name}` has invalid extra header value for `{k}`: {err}"
                    ),
                )
            })?;
            headers.insert(name, val);
        }

        let timeout = Duration::from_millis(profile.request_timeout_ms.max(1));
        let connect_timeout = Duration::from_millis(profile.request_timeout_ms.clamp(1, 30_000));
        let mut builder = reqwest::Client::builder()
            .default_headers(headers)
            .timeout(timeout)
            .connect_timeout(connect_timeout);

        if let Some(proxy_url) = &profile.proxy {
            let proxy = reqwest::Proxy::all(proxy_url).map_err(|err| {
                AttError::fatal(
                    "invalid_config",
                    format!("LLM profile `{profile_name}` invalid proxy `{proxy_url}`: {err}"),
                )
            })?;
            builder = builder.proxy(proxy);
        }

        let http = builder.build().map_err(|err| {
            AttError::fatal(
                "http_client_init_failed",
                format!("failed to build HTTP client for profile `{profile_name}`: {err}"),
            )
        })?;

        let rpm = NonZeroU32::new(profile.rpm_limit.max(1)).expect("rpm >= 1");
        let rpm_limiter = Arc::new(RateLimiter::direct(Quota::per_minute(rpm)));

        let seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x9e37_79b9_7f4a_7c15)
            ^ (u64::from(std::process::id()) << 32)
            ^ 0x517c_c1b7_2722_0a95;

        Ok(Self {
            profile_name,
            model,
            profile: profile.clone(),
            endpoint_url,
            http,
            rpm_limiter,
            epoch: Instant::now(),
            cooldown_until_ms: AtomicU64::new(0),
            jitter_state: AtomicU64::new(seed | 1),
            fallback_stage: AtomicU8::new(0),
            base_retry_delay_ms: DEFAULT_BASE_RETRY_DELAY_MS,
        })
    }

    pub fn with_base_retry_delay_ms(mut self, delay_ms: u64) -> Self {
        self.base_retry_delay_ms = delay_ms;
        self
    }

    pub fn profile_name(&self) -> &str {
        &self.profile_name
    }

    pub fn protocol(&self) -> LlmProtocol {
        self.profile.protocol
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    pub fn endpoint_url(&self) -> &str {
        &self.endpoint_url
    }

    pub async fn translate_block(
        &self,
        static_prefix: &StaticPromptPrefix,
        block: &TaskBlock,
        diagnostic: Option<&str>,
        cancel: &CancellationToken,
    ) -> AttResult<Result<LlmCallOutput, LlmSemanticFailure>> {
        let user_message = build_user_message(block, diagnostic)?;
        let schema = att_translation_batch_schema();
        match self
            .send_structured_json::<LlmBatchResponse>(
                static_prefix,
                &user_message,
                "att_translation_batch",
                &schema,
                cancel,
            )
            .await?
        {
            Ok((response, raw_text)) => Ok(Ok(LlmCallOutput { response, raw_text })),
            Err(failure) => Ok(Err(failure)),
        }
    }

    /// 通用结构化 JSON 调用入口，供 `att translate` 与 `att mine` 共同复用传输重试、限速与降级修复。
    pub async fn send_structured_json<T: DeserializeOwned>(
        &self,
        static_prefix: &StaticPromptPrefix,
        user_message: &str,
        schema_name: &str,
        schema: &Value,
        cancel: &CancellationToken,
    ) -> AttResult<Result<(T, String), LlmSemanticFailure>> {
        let mut downgraded_this_call = false;
        let mut attempt: usize = 0;

        loop {
            if cancel.is_cancelled() {
                return Err(AttError::Cancelled);
            }

            let schema_mode = self.current_schema_mode();
            let (sys_prompt, cache_key) =
                static_prefix.for_schema_hint(schema_mode == SchemaMode::PromptOnly);
            let payload = self.build_request_payload(
                sys_prompt,
                cache_key,
                user_message,
                schema_mode,
                schema_name,
                schema,
            );

            self.wait_cooldown(cancel).await?;
            self.wait_rpm(cancel).await?;
            self.wait_cooldown(cancel).await?;

            if cancel.is_cancelled() {
                return Err(AttError::Cancelled);
            }

            let send_res = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(AttError::Cancelled),
                res = self.http.post(&self.endpoint_url).json(&payload).send() => res,
            };

            match send_res {
                Ok(resp) => {
                    let status = resp.status();
                    let retry_after = parse_retry_after(resp.headers());

                    if status.is_success() {
                        let body_text = tokio::select! {
                            biased;
                            _ = cancel.cancelled() => return Err(AttError::Cancelled),
                            res = resp.text() => res,
                        };
                        let body_text = match body_text {
                            Ok(t) => t,
                            Err(err) => {
                                if is_retryable_reqwest_error(&err)
                                    && attempt < self.profile.max_transport_retries
                                {
                                    self.sleep_backoff(attempt, Duration::ZERO, cancel).await?;
                                    attempt += 1;
                                    continue;
                                }
                                return Err(AttError::fatal(
                                    "llm_transport_exhausted",
                                    format!("failed reading LLM response body: {err}"),
                                ));
                            }
                        };

                        return self.parse_response_body_typed::<T>(&body_text, cancel);
                    }

                    let status_code = status.as_u16();
                    let err_body = tokio::select! {
                        biased;
                        _ = cancel.cancelled() => return Err(AttError::Cancelled),
                        res = resp.text() => res.unwrap_or_default(),
                    };

                    if status_code == 400
                        && self.profile.structured_outputs == StructuredOutputsMode::RepairFallback
                        && !downgraded_this_call
                        && schema_mode == SchemaMode::JsonObject
                        && is_json_object_unsupported_400(&err_body)
                    {
                        self.fallback_stage.store(1, Ordering::Release);
                        downgraded_this_call = true;
                        continue;
                    }

                    if is_retryable_http_status(status_code) {
                        if let Some(ra) = retry_after {
                            self.record_cooldown(ra);
                        }
                        if attempt < self.profile.max_transport_retries {
                            self.sleep_backoff(
                                attempt,
                                retry_after.unwrap_or(Duration::ZERO),
                                cancel,
                            )
                            .await?;
                            attempt += 1;
                            continue;
                        }
                        return Err(AttError::fatal_with_details(
                            "llm_transport_exhausted",
                            format!(
                                "LLM HTTP {status_code} retries exhausted after {} attempts: {}",
                                attempt + 1,
                                truncate_excerpt(&err_body, MAX_ERROR_BODY_EXCERPT)
                            ),
                            json!({
                                "status": status_code,
                                "attempts": attempt + 1,
                                "body_excerpt": truncate_excerpt(&err_body, MAX_ERROR_BODY_EXCERPT),
                            }),
                        ));
                    }

                    return Err(AttError::fatal_with_details(
                        "llm_http_error",
                        format!(
                            "non-retryable LLM HTTP {status_code}: {}",
                            truncate_excerpt(&err_body, MAX_ERROR_BODY_EXCERPT)
                        ),
                        json!({
                            "status": status_code,
                            "body_excerpt": truncate_excerpt(&err_body, MAX_ERROR_BODY_EXCERPT),
                        }),
                    ));
                }
                Err(err) => {
                    if is_retryable_reqwest_error(&err)
                        && attempt < self.profile.max_transport_retries
                    {
                        self.sleep_backoff(attempt, Duration::ZERO, cancel).await?;
                        attempt += 1;
                        continue;
                    }
                    return Err(AttError::fatal(
                        "llm_transport_exhausted",
                        format!(
                            "LLM transport error after {} attempt(s): {err}",
                            attempt + 1
                        ),
                    ));
                }
            }
        }
    }

    pub async fn probe_capability(
        &self,
        cancel: &CancellationToken,
    ) -> AttResult<Result<LlmCallOutput, LlmSemanticFailure>> {
        let standard_sys = "You are a health check probe. Reply strictly with valid JSON matching {\"think\":\"ok\",\"items\":[]}.";
        let schema = att_translation_batch_schema();
        let schema_json = serde_json::to_string(&schema)?;
        let prompt_only_sys = format!("{standard_sys}\n\n## Output JSON Schema\n{schema_json}");
        let prefix = StaticPromptPrefix {
            standard_prefix: standard_sys.to_string(),
            standard_cache_key: compute_prompt_cache_key(0, standard_sys),
            prompt_only_prefix: prompt_only_sys.clone(),
            prompt_only_cache_key: compute_prompt_cache_key(0, &prompt_only_sys),
        };
        let user_msg = "Reply with {\"think\":\"ok\",\"items\":[]}.";
        match self
            .send_structured_json::<LlmBatchResponse>(
                &prefix,
                user_msg,
                "att_translation_batch",
                &schema,
                cancel,
            )
            .await?
        {
            Ok((response, raw_text)) => Ok(Ok(LlmCallOutput { response, raw_text })),
            Err(failure) => Ok(Err(failure)),
        }
    }

    fn current_schema_mode(&self) -> SchemaMode {
        match self.profile.structured_outputs {
            StructuredOutputsMode::Strict => SchemaMode::StrictJsonSchema,
            StructuredOutputsMode::RepairFallback => {
                if self.fallback_stage.load(Ordering::Acquire) == 0 {
                    SchemaMode::JsonObject
                } else {
                    SchemaMode::PromptOnly
                }
            }
        }
    }

    fn build_request_payload(
        &self,
        static_prefix: &str,
        cache_key: &str,
        user_message: &str,
        schema_mode: SchemaMode,
        schema_name: &str,
        schema: &Value,
    ) -> Value {
        let mut obj = Map::new();

        for (k, v) in &self.profile.parameters {
            if matches!(
                k.as_str(),
                "model" | "messages" | "input" | "response_format" | "text"
            ) {
                continue;
            }
            if k == "prompt_cache_key" && v.is_null() {
                continue;
            }
            obj.insert(k.clone(), v.clone());
        }

        match self.profile.parameters.get("prompt_cache_key") {
            Some(v) if v.is_null() => {}
            Some(_) => {}
            None => {
                obj.insert(
                    "prompt_cache_key".to_string(),
                    Value::String(cache_key.to_string()),
                );
            }
        }

        if let Some(effort) = self.profile.reasoning_effort {
            match self.profile.protocol {
                LlmProtocol::ChatCompletions => {
                    if !self.profile.parameters.contains_key("reasoning_effort") {
                        obj.insert(
                            "reasoning_effort".to_string(),
                            Value::String(effort.as_str().to_string()),
                        );
                    }
                }
                LlmProtocol::Responses => {
                    if !self.profile.parameters.contains_key("reasoning") {
                        obj.insert(
                            "reasoning".to_string(),
                            json!({ "effort": effort.as_str() }),
                        );
                    } else if let Some(Value::Object(map)) = obj.get_mut("reasoning")
                        && !map.contains_key("effort")
                    {
                        map.insert(
                            "effort".to_string(),
                            Value::String(effort.as_str().to_string()),
                        );
                    }
                }
            }
        }

        obj.insert("model".to_string(), Value::String(self.model.clone()));

        match self.profile.protocol {
            LlmProtocol::ChatCompletions => {
                obj.insert(
                    "messages".to_string(),
                    json!([
                        { "role": "system", "content": static_prefix },
                        { "role": "user", "content": user_message }
                    ]),
                );
                match schema_mode {
                    SchemaMode::StrictJsonSchema => {
                        obj.insert(
                            "response_format".to_string(),
                            json!({
                                "type": "json_schema",
                                "json_schema": {
                                    "name": schema_name,
                                    "strict": true,
                                    "schema": schema,
                                }
                            }),
                        );
                    }
                    SchemaMode::JsonObject => {
                        obj.insert(
                            "response_format".to_string(),
                            json!({ "type": "json_object" }),
                        );
                    }
                    SchemaMode::PromptOnly => {}
                }
            }
            LlmProtocol::Responses => {
                obj.insert(
                    "input".to_string(),
                    json!([
                        { "role": "developer", "content": static_prefix },
                        { "role": "user", "content": user_message }
                    ]),
                );
                match schema_mode {
                    SchemaMode::StrictJsonSchema => {
                        obj.insert(
                            "text".to_string(),
                            json!({
                                "format": {
                                    "type": "json_schema",
                                    "name": schema_name,
                                    "strict": true,
                                    "schema": schema,
                                }
                            }),
                        );
                    }
                    SchemaMode::JsonObject => {
                        obj.insert(
                            "text".to_string(),
                            json!({ "format": { "type": "json_object" } }),
                        );
                    }
                    SchemaMode::PromptOnly => {}
                }
            }
        }

        Value::Object(obj)
    }

    fn parse_response_body_typed<T: DeserializeOwned>(
        &self,
        body_text: &str,
        cancel: &CancellationToken,
    ) -> AttResult<Result<(T, String), LlmSemanticFailure>> {
        let envelope: Value = match serde_json::from_str(body_text) {
            Ok(v) => v,
            Err(err) => {
                return Ok(Err(LlmSemanticFailure {
                    error_code: "invalid_api_json",
                    message: format!("LLM HTTP 200 body is not valid JSON: {err}"),
                    raw_excerpt: truncate_excerpt(body_text, MAX_ERROR_BODY_EXCERPT),
                }));
            }
        };

        let raw_text = match extract_assistant_text(self.profile.protocol, &envelope) {
            Ok(text) => text,
            Err(failure) => return Ok(Err(failure)),
        };

        let parsed = match self.profile.structured_outputs {
            StructuredOutputsMode::Strict => {
                serde_json::from_str::<T>(&raw_text).map_err(|err| LlmSemanticFailure {
                    error_code: "invalid_json",
                    message: format!("strict structured output parse failed: {err}"),
                    raw_excerpt: truncate_excerpt(&raw_text, MAX_ERROR_BODY_EXCERPT),
                })
            }
            StructuredOutputsMode::RepairFallback => {
                let stripped = strip_markdown_fence(&raw_text);
                if let Ok(direct) = serde_json::from_str::<T>(stripped) {
                    Ok(direct)
                } else {
                    let repair_res = att_json_repair::repair_with_cancellation(stripped, || {
                        if cancel.is_cancelled() {
                            Err(AttError::Cancelled)
                        } else {
                            Ok(())
                        }
                    })?;

                    match repair_res {
                        Ok(repaired) => serde_json::from_str::<T>(repaired.json()).map_err(|err| {
                            LlmSemanticFailure {
                                error_code: "invalid_schema",
                                message: format!("repaired JSON failed schema validation: {err}"),
                                raw_excerpt: truncate_excerpt(&raw_text, MAX_ERROR_BODY_EXCERPT),
                            }
                        }),
                        Err(err) => Err(LlmSemanticFailure {
                            error_code: "invalid_json",
                            message: format!("JSON repair failed: {err}"),
                            raw_excerpt: truncate_excerpt(&raw_text, MAX_ERROR_BODY_EXCERPT),
                        }),
                    }
                }
            }
        };

        match parsed {
            Ok(response) => Ok(Ok((response, raw_text))),
            Err(failure) => Ok(Err(failure)),
        }
    }

    async fn wait_cooldown(&self, cancel: &CancellationToken) -> AttResult<()> {
        loop {
            if cancel.is_cancelled() {
                return Err(AttError::Cancelled);
            }
            let now_ms = self.epoch.elapsed().as_millis() as u64;
            let until_ms = self.cooldown_until_ms.load(Ordering::Acquire);
            if until_ms <= now_ms {
                return Ok(());
            }
            let wait = Duration::from_millis(until_ms - now_ms);
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(AttError::Cancelled),
                _ = tokio::time::sleep(wait) => {}
            }
        }
    }

    async fn wait_rpm(&self, cancel: &CancellationToken) -> AttResult<()> {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(AttError::Cancelled),
            _ = self.rpm_limiter.until_ready() => Ok(()),
        }
    }

    fn record_cooldown(&self, retry_after: Duration) {
        let now_ms = self.epoch.elapsed().as_millis() as u64;
        let add_ms = retry_after.as_millis().min(u128::from(u64::MAX / 2)) as u64;
        self.cooldown_until_ms
            .fetch_max(now_ms.saturating_add(add_ms), Ordering::AcqRel);
    }

    async fn sleep_backoff(
        &self,
        attempt: usize,
        retry_after: Duration,
        cancel: &CancellationToken,
    ) -> AttResult<()> {
        let shift = attempt.min(6) as u32;
        let base = self.base_retry_delay_ms.saturating_mul(1u64 << shift);
        let half = base / 2;
        let jitter = if base > 0 {
            self.next_jitter_u64() % (half + 1)
        } else {
            0
        };
        let backoff = Duration::from_millis(half.saturating_add(jitter)).max(retry_after);
        if backoff.is_zero() {
            return Ok(());
        }
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(AttError::Cancelled),
            _ = tokio::time::sleep(backoff) => Ok(()),
        }
    }

    fn next_jitter_u64(&self) -> u64 {
        loop {
            let cur = self.jitter_state.load(Ordering::Relaxed);
            let mut z = cur.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let next_seed = z;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^= z >> 31;
            if self
                .jitter_state
                .compare_exchange_weak(cur, next_seed, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
            {
                return z;
            }
        }
    }
}

pub fn resolve_endpoint_url(base_url: &str, protocol: LlmProtocol) -> String {
    let trimmed = base_url.trim_end_matches('/');
    let needs_v1 = url::Url::parse(base_url)
        .map(|u| u.path().is_empty() || u.path() == "/")
        .unwrap_or(false);
    match protocol {
        LlmProtocol::ChatCompletions => {
            if trimmed.ends_with("/chat/completions") {
                trimmed.to_string()
            } else if needs_v1 {
                format!("{trimmed}/v1/chat/completions")
            } else {
                format!("{trimmed}/chat/completions")
            }
        }
        LlmProtocol::Responses => {
            if trimmed.ends_with("/responses") {
                trimmed.to_string()
            } else if needs_v1 {
                format!("{trimmed}/v1/responses")
            } else {
                format!("{trimmed}/responses")
            }
        }
    }
}

fn is_retryable_http_status(status: u16) -> bool {
    matches!(status, 408 | 429 | 500 | 502 | 503 | 504)
}

fn is_retryable_reqwest_error(err: &reqwest::Error) -> bool {
    err.is_timeout() || err.is_connect() || err.is_request() || err.is_body() || err.is_decode()
}

fn is_json_object_unsupported_400(body: &str) -> bool {
    let lower = body.to_ascii_lowercase();
    lower.contains("json_object")
        || lower.contains("response_format")
        || lower.contains("text.format")
        || lower.contains("text_format")
        || lower.contains("structured")
}

fn parse_retry_after(headers: &HeaderMap) -> Option<Duration> {
    let raw = headers.get(RETRY_AFTER)?.to_str().ok()?.trim();
    if let Ok(secs) = raw.parse::<u64>() {
        return Some(Duration::from_secs(secs));
    }
    if let Ok(target) = httpdate::parse_http_date(raw) {
        let dur = target
            .duration_since(SystemTime::now())
            .unwrap_or(Duration::ZERO);
        return Some(dur);
    }
    None
}

fn extract_assistant_text(
    protocol: LlmProtocol,
    envelope: &Value,
) -> Result<String, LlmSemanticFailure> {
    let excerpt = || truncate_excerpt(&envelope.to_string(), MAX_ERROR_BODY_EXCERPT);

    match protocol {
        LlmProtocol::ChatCompletions => {
            let msg = envelope
                .get("choices")
                .and_then(Value::as_array)
                .and_then(|arr| arr.first())
                .and_then(|c| c.get("message"))
                .ok_or_else(|| LlmSemanticFailure {
                    error_code: "missing_assistant_message",
                    message: "chat completions response missing `choices[0].message`".to_string(),
                    raw_excerpt: excerpt(),
                })?;

            let content_text = match msg.get("content") {
                Some(Value::String(s)) => Some(s.clone()),
                Some(Value::Array(parts)) => {
                    let mut buf = String::new();
                    for part in parts {
                        if let Some(txt) = part.get("text").and_then(Value::as_str) {
                            buf.push_str(txt);
                        }
                    }
                    if buf.is_empty() { None } else { Some(buf) }
                }
                _ => None,
            };

            if let Some(text) = content_text
                && !text.trim().is_empty()
            {
                return Ok(text);
            }

            if let Some(refusal) = msg.get("refusal").and_then(Value::as_str)
                && !refusal.trim().is_empty()
            {
                return Err(LlmSemanticFailure {
                    error_code: "model_refusal",
                    message: format!("model refused request: {refusal}"),
                    raw_excerpt: truncate_excerpt(refusal, MAX_ERROR_BODY_EXCERPT),
                });
            }

            Err(LlmSemanticFailure {
                error_code: "empty_assistant_content",
                message: "chat completions response contained empty assistant content".to_string(),
                raw_excerpt: excerpt(),
            })
        }
        LlmProtocol::Responses => {
            if let Some(output_items) = envelope.get("output").and_then(Value::as_array) {
                let mut text_buf = String::new();
                let mut refusal_buf = String::new();
                for item in output_items {
                    if let Some(parts) = item.get("content").and_then(Value::as_array) {
                        for part in parts {
                            let kind = part.get("type").and_then(Value::as_str).unwrap_or("");
                            if matches!(kind, "output_text" | "text")
                                && let Some(txt) = part.get("text").and_then(Value::as_str)
                            {
                                text_buf.push_str(txt);
                            } else if kind == "refusal"
                                && let Some(ref_txt) = part.get("refusal").and_then(Value::as_str)
                            {
                                refusal_buf.push_str(ref_txt);
                            }
                        }
                    }
                }
                if !text_buf.trim().is_empty() {
                    return Ok(text_buf);
                }
                if !refusal_buf.trim().is_empty() {
                    return Err(LlmSemanticFailure {
                        error_code: "model_refusal",
                        message: format!("model refused request: {refusal_buf}"),
                        raw_excerpt: truncate_excerpt(&refusal_buf, MAX_ERROR_BODY_EXCERPT),
                    });
                }
            }

            if let Some(top_text) = envelope.get("output_text").and_then(Value::as_str)
                && !top_text.trim().is_empty()
            {
                return Ok(top_text.to_string());
            }

            if let Some(refusal) = envelope.get("refusal").and_then(Value::as_str)
                && !refusal.trim().is_empty()
            {
                return Err(LlmSemanticFailure {
                    error_code: "model_refusal",
                    message: format!("model refused request: {refusal}"),
                    raw_excerpt: truncate_excerpt(refusal, MAX_ERROR_BODY_EXCERPT),
                });
            }

            Err(LlmSemanticFailure {
                error_code: "empty_assistant_content",
                message: "responses payload contained no output_text".to_string(),
                raw_excerpt: excerpt(),
            })
        }
    }
}

pub fn strip_markdown_fence(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(after_ticks) = trimmed.strip_prefix("```") {
        let Some(first_nl) = after_ticks.find('\n') else {
            return trimmed;
        };
        let header = after_ticks[..first_nl].trim();
        if header
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            let body = &after_ticks[first_nl + 1..];
            if let Some(stripped) = body.trim_end().strip_suffix("```") {
                return stripped.trim();
            }
        }
    }
    trimmed
}

pub fn truncate_excerpt(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars).collect();
        out.push_str("...");
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_integer_and_httpdate_retry_after_headers() {
        let mut int_headers = HeaderMap::new();
        int_headers.insert(RETRY_AFTER, HeaderValue::from_static("3"));
        assert_eq!(
            parse_retry_after(&int_headers),
            Some(Duration::from_secs(3))
        );

        let mut date_headers = HeaderMap::new();
        let future = SystemTime::now() + Duration::from_secs(5);
        let formatted = httpdate::fmt_http_date(future);
        date_headers.insert(RETRY_AFTER, HeaderValue::from_str(&formatted).unwrap());
        let parsed = parse_retry_after(&date_headers).expect("httpdate Retry-After");
        assert!(parsed >= Duration::from_secs(3) && parsed <= Duration::from_secs(6));
    }

    #[test]
    fn resolves_endpoint_urls_cleanly() {
        assert_eq!(
            resolve_endpoint_url("http://192.168.31.158:8317", LlmProtocol::ChatCompletions),
            "http://192.168.31.158:8317/v1/chat/completions"
        );
        assert_eq!(
            resolve_endpoint_url("http://192.168.31.158:8317/", LlmProtocol::Responses),
            "http://192.168.31.158:8317/v1/responses"
        );
        assert_eq!(
            resolve_endpoint_url("https://api.example.com/v1/", LlmProtocol::ChatCompletions),
            "https://api.example.com/v1/chat/completions"
        );
        assert_eq!(
            resolve_endpoint_url(
                "https://opencode.ai/zen/go/v1",
                LlmProtocol::ChatCompletions
            ),
            "https://opencode.ai/zen/go/v1/chat/completions"
        );
        assert_eq!(
            resolve_endpoint_url(
                "https://api.example.com/v1/chat/completions",
                LlmProtocol::ChatCompletions
            ),
            "https://api.example.com/v1/chat/completions"
        );
        assert_eq!(
            resolve_endpoint_url("https://api.example.com/v1", LlmProtocol::Responses),
            "https://api.example.com/v1/responses"
        );
    }

    #[test]
    fn maps_native_reasoning_effort_by_protocol_without_clobbering_parameters() {
        use crate::config::ReasoningEffort;
        use std::collections::BTreeMap;

        let base_profile =
            |protocol: LlmProtocol,
             effort: Option<ReasoningEffort>,
             params: BTreeMap<String, Value>| LlmProfileConfig {
                protocol,
                url: "http://127.0.0.1:8317".to_string(),
                api_key_env: None,
                api_key: Some("k".into()),
                model: Some("gemini-4-neon-xhigh".to_string()),
                structured_outputs: StructuredOutputsMode::Strict,
                reasoning_effort: effort,
                max_concurrent_requests: 4,
                rpm_limit: 500,
                max_transport_retries: 1,
                request_timeout_ms: 5000,
                proxy: None,
                extra_headers: BTreeMap::new(),
                parameters: params,
            };

        // 1. chat_completions -> 顶层 reasoning_effort
        let chat_client = LlmClient::new(
            "cpa",
            &base_profile(
                LlmProtocol::ChatCompletions,
                Some(ReasoningEffort::Low),
                BTreeMap::new(),
            ),
        )
        .unwrap();
        let chat_payload = chat_client.build_request_payload(
            "sys",
            "ck",
            "user",
            SchemaMode::StrictJsonSchema,
            "s",
            &json!({}),
        );
        assert_eq!(chat_payload["reasoning_effort"], "low");
        assert!(chat_payload.get("reasoning").is_none());

        // 2. responses -> 嵌套 reasoning.effort（同时保留显式 parameters.reasoning 中的其他键）
        let mut resp_params = BTreeMap::new();
        resp_params.insert("reasoning".to_string(), json!({ "summary": "auto" }));
        let resp_client = LlmClient::new(
            "cpa",
            &base_profile(
                LlmProtocol::Responses,
                Some(ReasoningEffort::Medium),
                resp_params,
            ),
        )
        .unwrap();
        let resp_payload = resp_client.build_request_payload(
            "sys",
            "ck",
            "user",
            SchemaMode::StrictJsonSchema,
            "s",
            &json!({}),
        );
        assert_eq!(resp_payload["reasoning"]["effort"], "medium");
        assert_eq!(resp_payload["reasoning"]["summary"], "auto");
        assert!(resp_payload.get("reasoning_effort").is_none());

        // 3. 显式 parameters.reasoning_effort 优先于原生字段
        let mut override_params = BTreeMap::new();
        override_params.insert("reasoning_effort".to_string(), json!("high"));
        let override_client = LlmClient::new(
            "cpa",
            &base_profile(
                LlmProtocol::ChatCompletions,
                Some(ReasoningEffort::Low),
                override_params,
            ),
        )
        .unwrap();
        let override_payload = override_client.build_request_payload(
            "sys",
            "ck",
            "user",
            SchemaMode::StrictJsonSchema,
            "s",
            &json!({}),
        );
        assert_eq!(override_payload["reasoning_effort"], "high");

        // 4. reasoning_effort 为 None 时完全省略
        let default_client = LlmClient::new(
            "cpa",
            &base_profile(LlmProtocol::ChatCompletions, None, BTreeMap::new()),
        )
        .unwrap();
        let default_payload = default_client.build_request_payload(
            "sys",
            "ck",
            "user",
            SchemaMode::StrictJsonSchema,
            "s",
            &json!({}),
        );
        assert!(default_payload.get("reasoning_effort").is_none());
        assert!(default_payload.get("reasoning").is_none());
    }
}

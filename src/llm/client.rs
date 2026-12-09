use std::collections::BTreeMap;
use std::num::NonZeroU32;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use governor::{DefaultDirectRateLimiter, Quota, RateLimiter};
use reqwest::header::{
    AUTHORIZATION, CONTENT_LENGTH, CONTENT_TYPE, HOST, HeaderMap, HeaderName, HeaderValue,
    RETRY_AFTER,
};
use secrecy::ExposeSecret;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::config::{
    LlmProfileConfig, LlmProtocol, StructuredOutputsMode, is_forbidden_extra_header,
};
use crate::error::{AttError, AttResult};
use crate::kernel::batch::TaskBlock;
use crate::llm::prompt::{
    StaticPromptPrefix, att_translation_batch_schema, build_user_message, compute_prompt_cache_key,
};

const DEFAULT_BASE_RETRY_DELAY_MS: u64 = 500;
const MAX_ERROR_BODY_EXCERPT: usize = 512;
pub const READ_BATCH_TOOL_NAME: &str = "read_batch";
pub const SUBMIT_RESULT_TOOL_NAME: &str = "submit_result";
const READ_BATCH_CALL_ID: &str = "call_read_batch_0";
const TOOL_USER_TRIGGER_TEXT: &str =
    "请读取当前任务批次数据，并调用 `submit_result` 工具提交结构化结果（不要直接输出纯文本）。";
const PERMANENT_429_CODES: &[&str] = &[
    "insufficient_quota",
    "account_deactivated",
    "billing_hard_limit_reached",
    "invalid_api_key",
    "billing_not_active",
    "organization_deactivated",
    "credit_balance_too_low",
];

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
    pub finish_reason: Option<String>,
}

#[derive(Debug, Clone)]
pub struct StructuredJsonOutput<T> {
    pub parsed: T,
    pub raw_text: String,
    pub finish_reason: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SchemaMode {
    StrictTool,
    StandardTool,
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
    fallback_stage: AtomicU8, // 0 = StandardTool，1 = PromptOnly（用于 RepairFallback 模式）
    tool_strict_disabled: AtomicBool,
    prompt_cache_key_disabled: AtomicBool,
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
            if is_forbidden_extra_header(k) {
                return Err(AttError::fatal(
                    "invalid_config",
                    format!(
                        "LLM profile `{profile_name}` cannot override reserved header `{k}` in `extra_headers`"
                    ),
                ));
            }
            let name = HeaderName::from_bytes(k.as_bytes()).map_err(|err| {
                AttError::fatal(
                    "invalid_config",
                    format!(
                        "LLM profile `{profile_name}` has invalid extra header name `{k}`: {err}"
                    ),
                )
            })?;
            if matches!(name, AUTHORIZATION | CONTENT_TYPE | HOST | CONTENT_LENGTH) {
                return Err(AttError::fatal(
                    "invalid_config",
                    format!(
                        "LLM profile `{profile_name}` cannot override reserved header `{k}` in `extra_headers`"
                    ),
                ));
            }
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
            tool_strict_disabled: AtomicBool::new(false),
            prompt_cache_key_disabled: AtomicBool::new(false),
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
            .send_structured_json_with_meta::<LlmBatchResponse>(
                static_prefix,
                &user_message,
                "att_translation_batch",
                &schema,
                cancel,
            )
            .await?
        {
            Ok(out) => Ok(Ok(LlmCallOutput {
                response: out.parsed,
                raw_text: out.raw_text,
                finish_reason: out.finish_reason,
            })),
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
        match self
            .send_structured_json_with_meta::<T>(
                static_prefix,
                user_message,
                schema_name,
                schema,
                cancel,
            )
            .await?
        {
            Ok(out) => Ok(Ok((out.parsed, out.raw_text))),
            Err(failure) => Ok(Err(failure)),
        }
    }

    /// 通用结构化 JSON 调用入口（含 `finish_reason` 元数据），支持 SSE 流式与非流式平滑回退。
    pub async fn send_structured_json_with_meta<T: DeserializeOwned>(
        &self,
        static_prefix: &StaticPromptPrefix,
        user_message: &str,
        schema_name: &str,
        schema: &Value,
        cancel: &CancellationToken,
    ) -> AttResult<Result<StructuredJsonOutput<T>, LlmSemanticFailure>> {
        let mut downgraded_schema_this_call = false;
        let mut downgraded_tool_strict_this_call = false;
        let mut downgraded_cache_key_this_call = false;
        let mut attempt: usize = 0;
        let read_timeout = Duration::from_millis(self.profile.read_timeout_ms.max(1));
        let max_retry_after = Duration::from_millis(self.profile.max_retry_after_ms);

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
            let sent_prompt_cache_key = payload.get("prompt_cache_key").is_some();

            self.wait_cooldown(cancel).await?;
            self.wait_rpm(cancel).await?;
            self.wait_cooldown(cancel).await?;

            if cancel.is_cancelled() {
                return Err(AttError::Cancelled);
            }

            tracing::debug!(
                profile = %self.profile_name,
                model = %self.model,
                schema = %schema_name,
                attempt = attempt + 1,
                stream = self.profile.stream,
                "sending LLM request"
            );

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
                        if is_event_stream_content_type(resp.headers()) {
                            match read_sse_assistant_text(
                                self.profile.protocol,
                                resp,
                                read_timeout,
                                cancel,
                            )
                            .await?
                            {
                                SseReadOutcome::Completed(Ok(extracted)) => {
                                    return self.parse_assistant_json_typed::<T>(
                                        &extracted.text,
                                        extracted.finish_reason,
                                        cancel,
                                    );
                                }
                                SseReadOutcome::Completed(Err(failure)) => {
                                    return Ok(Err(failure));
                                }
                                SseReadOutcome::RetryableTransport(err_msg) => {
                                    if attempt < self.profile.max_transport_retries {
                                        let backoff = self.compute_backoff(attempt, Duration::ZERO);
                                        tracing::warn!(
                                            profile = %self.profile_name,
                                            model = %self.model,
                                            attempt = attempt + 1,
                                            max_retries = self.profile.max_transport_retries,
                                            backoff_ms = backoff.as_millis() as u64,
                                            error = %err_msg,
                                            "SSE stream read failed; retrying after backoff"
                                        );
                                        self.sleep_duration(backoff, cancel).await?;
                                        attempt += 1;
                                        continue;
                                    }
                                    return Err(AttError::fatal(
                                        "llm_transport_exhausted",
                                        format!(
                                            "LLM SSE stream failed after {} attempt(s): {err_msg}",
                                            attempt + 1
                                        ),
                                    ));
                                }
                            }
                        }

                        if self.profile.stream {
                            tracing::debug!(
                                profile = %self.profile_name,
                                model = %self.model,
                                content_type = ?resp.headers().get(CONTENT_TYPE),
                                "stream=true received non-SSE response; falling back to JSON body parsing"
                            );
                        }

                        let body_text = match read_plain_body_with_timeout(
                            resp,
                            read_timeout,
                            cancel,
                        )
                        .await?
                        {
                            PlainBodyOutcome::Text(t) => t,
                            PlainBodyOutcome::RetryableTransport(err_msg) => {
                                if attempt < self.profile.max_transport_retries {
                                    let backoff = self.compute_backoff(attempt, Duration::ZERO);
                                    tracing::warn!(
                                        profile = %self.profile_name,
                                        model = %self.model,
                                        attempt = attempt + 1,
                                        max_retries = self.profile.max_transport_retries,
                                        backoff_ms = backoff.as_millis() as u64,
                                        error = %err_msg,
                                        "reading LLM response body failed; retrying after backoff"
                                    );
                                    self.sleep_duration(backoff, cancel).await?;
                                    attempt += 1;
                                    continue;
                                }
                                return Err(AttError::fatal(
                                    "llm_transport_exhausted",
                                    format!("failed reading LLM response body: {err_msg}"),
                                ));
                            }
                        };

                        return self.parse_response_body_typed::<T>(&body_text, cancel);
                    }

                    let status_code = status.as_u16();
                    let err_body = tokio::select! {
                        biased;
                        _ = cancel.cancelled() => return Err(AttError::Cancelled),
                        res = tokio::time::timeout(read_timeout, resp.text()) => {
                            res.ok().and_then(Result::ok).unwrap_or_default()
                        }
                    };

                    if status_code == 400
                        && sent_prompt_cache_key
                        && !downgraded_cache_key_this_call
                        && is_prompt_cache_key_unsupported_400(&err_body)
                    {
                        self.prompt_cache_key_disabled
                            .store(true, Ordering::Release);
                        downgraded_cache_key_this_call = true;
                        tracing::warn!(
                            profile = %self.profile_name,
                            model = %self.model,
                            "endpoint rejected `prompt_cache_key` with HTTP 400; disabling prompt_cache_key and retrying immediately"
                        );
                        continue;
                    }

                    if status_code == 400
                        && schema_mode == SchemaMode::StrictTool
                        && !downgraded_tool_strict_this_call
                        && is_tool_strict_unsupported_400(&err_body)
                    {
                        self.tool_strict_disabled.store(true, Ordering::Release);
                        downgraded_tool_strict_this_call = true;
                        tracing::warn!(
                            profile = %self.profile_name,
                            model = %self.model,
                            "endpoint rejected tool `strict: true` with HTTP 400; retrying with standard tool schema"
                        );
                        continue;
                    }

                    if status_code == 400
                        && self.profile.structured_outputs == StructuredOutputsMode::RepairFallback
                        && !downgraded_schema_this_call
                        && schema_mode == SchemaMode::StandardTool
                        && is_tools_unsupported_400(&err_body)
                    {
                        self.fallback_stage.store(1, Ordering::Release);
                        downgraded_schema_this_call = true;
                        tracing::warn!(
                            profile = %self.profile_name,
                            model = %self.model,
                            "endpoint rejected tool-calling schema with HTTP 400; downgrading to prompt-only schema mode and retrying immediately"
                        );
                        continue;
                    }

                    if status_code == 429
                        && let Some(perm_code) = detect_permanent_429_code(&err_body)
                    {
                        tracing::warn!(
                            profile = %self.profile_name,
                            model = %self.model,
                            permanent_code = %perm_code,
                            "permanent HTTP 429 error detected; failing immediately without retry"
                        );
                        return Err(AttError::fatal_with_details(
                            "llm_http_error",
                            format!(
                                "non-retryable LLM HTTP 429 ({perm_code}): {}",
                                truncate_excerpt(&err_body, MAX_ERROR_BODY_EXCERPT)
                            ),
                            json!({
                                "status": status_code,
                                "permanent_code": perm_code,
                                "body_excerpt": truncate_excerpt(&err_body, MAX_ERROR_BODY_EXCERPT),
                            }),
                        ));
                    }

                    if is_retryable_http_status(status_code) {
                        if let Some(ra) = retry_after {
                            if ra > max_retry_after {
                                tracing::warn!(
                                    profile = %self.profile_name,
                                    model = %self.model,
                                    status = status_code,
                                    retry_after_ms = ra.as_millis() as u64,
                                    max_retry_after_ms = self.profile.max_retry_after_ms,
                                    "Retry-After exceeds max_retry_after_ms; aborting without waiting"
                                );
                                return Err(AttError::fatal_with_details(
                                    "llm_retry_after_exceeded",
                                    format!(
                                        "LLM HTTP {status_code} Retry-After ({}ms) exceeds max_retry_after_ms ({}ms): {}",
                                        ra.as_millis(),
                                        self.profile.max_retry_after_ms,
                                        truncate_excerpt(&err_body, MAX_ERROR_BODY_EXCERPT)
                                    ),
                                    json!({
                                        "status": status_code,
                                        "retry_after_ms": ra.as_millis() as u64,
                                        "max_retry_after_ms": self.profile.max_retry_after_ms,
                                        "body_excerpt": truncate_excerpt(&err_body, MAX_ERROR_BODY_EXCERPT),
                                    }),
                                ));
                            }
                            self.record_cooldown(ra);
                        }
                        if attempt < self.profile.max_transport_retries {
                            let ra_dur = retry_after.unwrap_or(Duration::ZERO);
                            let backoff = self.compute_backoff(attempt, ra_dur);
                            tracing::warn!(
                                profile = %self.profile_name,
                                model = %self.model,
                                status = status_code,
                                attempt = attempt + 1,
                                max_retries = self.profile.max_transport_retries,
                                retry_after_ms = ra_dur.as_millis() as u64,
                                backoff_ms = backoff.as_millis() as u64,
                                "retryable LLM HTTP error; sleeping before retry"
                            );
                            self.sleep_duration(backoff, cancel).await?;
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
                        let backoff = self.compute_backoff(attempt, Duration::ZERO);
                        tracing::warn!(
                            profile = %self.profile_name,
                            model = %self.model,
                            attempt = attempt + 1,
                            max_retries = self.profile.max_transport_retries,
                            backoff_ms = backoff.as_millis() as u64,
                            error = %err,
                            "retryable LLM transport error; sleeping before retry"
                        );
                        self.sleep_duration(backoff, cancel).await?;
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
        let standard_sys = "你是连通性探针。读取任务批次后，请调用 `submit_result` 工具提交 {\"think\":\"ok\",\"items\":[]}。";
        let schema = att_translation_batch_schema();
        let schema_json = serde_json::to_string(&schema)?;
        let prompt_only_sys = format!("{standard_sys}\n\n## 输出 JSON Schema\n{schema_json}");
        let prefix = StaticPromptPrefix {
            standard_prefix: standard_sys.to_string(),
            standard_cache_key: compute_prompt_cache_key(0, standard_sys),
            prompt_only_prefix: prompt_only_sys.clone(),
            prompt_only_cache_key: compute_prompt_cache_key(0, &prompt_only_sys),
        };
        let user_msg = r#"{"probe":true,"expected":{"think":"ok","items":[]}}"#;
        match self
            .send_structured_json_with_meta::<LlmBatchResponse>(
                &prefix,
                user_msg,
                "att_translation_batch",
                &schema,
                cancel,
            )
            .await?
        {
            Ok(out) => Ok(Ok(LlmCallOutput {
                response: out.parsed,
                raw_text: out.raw_text,
                finish_reason: out.finish_reason,
            })),
            Err(failure) => Ok(Err(failure)),
        }
    }

    fn current_schema_mode(&self) -> SchemaMode {
        match self.profile.structured_outputs {
            StructuredOutputsMode::Strict => {
                if self.tool_strict_disabled.load(Ordering::Acquire) {
                    SchemaMode::StandardTool
                } else {
                    SchemaMode::StrictTool
                }
            }
            StructuredOutputsMode::RepairFallback => {
                if self.fallback_stage.load(Ordering::Acquire) == 0 {
                    SchemaMode::StandardTool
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
                "model"
                    | "messages"
                    | "input"
                    | "tools"
                    | "tool_choice"
                    | "response_format"
                    | "text"
                    | "stream"
                    | "prompt_cache_key"
            ) {
                continue;
            }
            obj.insert(k.clone(), v.clone());
        }

        if self.profile.stream {
            obj.insert("stream".to_string(), Value::Bool(true));
        }

        let allow_cache_key = self.profile.send_prompt_cache_key
            && !self.prompt_cache_key_disabled.load(Ordering::Acquire);
        if allow_cache_key {
            match self.profile.parameters.get("prompt_cache_key") {
                Some(Value::Null) | Some(Value::Bool(false)) => {}
                Some(Value::String(s)) if s.trim().is_empty() => {}
                Some(Value::Bool(true)) | None => {
                    obj.insert(
                        "prompt_cache_key".to_string(),
                        Value::String(cache_key.to_string()),
                    );
                }
                Some(other) => {
                    obj.insert("prompt_cache_key".to_string(), other.clone());
                }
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

        let read_batch_args = json!({ "task": schema_name }).to_string();
        let read_batch_params = json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["task"],
            "properties": {
                "task": { "type": "string" }
            }
        });
        let submit_desc = format!("Submit the structured `{schema_name}` JSON result.");

        match self.profile.protocol {
            LlmProtocol::ChatCompletions => match schema_mode {
                SchemaMode::StrictTool | SchemaMode::StandardTool => {
                    let use_strict = schema_mode == SchemaMode::StrictTool;
                    obj.insert(
                        "messages".to_string(),
                        json!([
                            { "role": "system", "content": static_prefix },
                            { "role": "user", "content": TOOL_USER_TRIGGER_TEXT },
                            {
                                "role": "assistant",
                                "content": Value::Null,
                                "tool_calls": [{
                                    "id": READ_BATCH_CALL_ID,
                                    "type": "function",
                                    "function": {
                                        "name": READ_BATCH_TOOL_NAME,
                                        "arguments": read_batch_args,
                                    }
                                }]
                            },
                            {
                                "role": "tool",
                                "tool_call_id": READ_BATCH_CALL_ID,
                                "content": user_message,
                            }
                        ]),
                    );
                    let mut read_fn = json!({
                        "name": READ_BATCH_TOOL_NAME,
                        "description": "Read the current localization task batch.",
                        "parameters": read_batch_params,
                    });
                    let mut submit_fn = json!({
                        "name": SUBMIT_RESULT_TOOL_NAME,
                        "description": submit_desc,
                        "parameters": schema,
                    });
                    if use_strict {
                        read_fn["strict"] = Value::Bool(true);
                        submit_fn["strict"] = Value::Bool(true);
                    }
                    obj.insert(
                        "tools".to_string(),
                        json!([
                            { "type": "function", "function": read_fn },
                            { "type": "function", "function": submit_fn }
                        ]),
                    );
                }
                SchemaMode::PromptOnly => {
                    obj.insert(
                        "messages".to_string(),
                        json!([
                            { "role": "system", "content": static_prefix },
                            { "role": "user", "content": user_message }
                        ]),
                    );
                }
            },
            LlmProtocol::Responses => match schema_mode {
                SchemaMode::StrictTool | SchemaMode::StandardTool => {
                    let use_strict = schema_mode == SchemaMode::StrictTool;
                    obj.insert(
                        "input".to_string(),
                        json!([
                            { "role": "developer", "content": static_prefix },
                            { "role": "user", "content": TOOL_USER_TRIGGER_TEXT },
                            {
                                "type": "function_call",
                                "call_id": READ_BATCH_CALL_ID,
                                "name": READ_BATCH_TOOL_NAME,
                                "arguments": read_batch_args,
                            },
                            {
                                "type": "function_call_output",
                                "call_id": READ_BATCH_CALL_ID,
                                "output": user_message,
                            }
                        ]),
                    );
                    let mut read_tool = json!({
                        "type": "function",
                        "name": READ_BATCH_TOOL_NAME,
                        "description": "Read the current localization task batch.",
                        "parameters": read_batch_params,
                    });
                    let mut submit_tool = json!({
                        "type": "function",
                        "name": SUBMIT_RESULT_TOOL_NAME,
                        "description": submit_desc,
                        "parameters": schema,
                    });
                    if use_strict {
                        read_tool["strict"] = Value::Bool(true);
                        submit_tool["strict"] = Value::Bool(true);
                    }
                    obj.insert("tools".to_string(), json!([read_tool, submit_tool]));
                }
                SchemaMode::PromptOnly => {
                    obj.insert(
                        "input".to_string(),
                        json!([
                            { "role": "developer", "content": static_prefix },
                            { "role": "user", "content": user_message }
                        ]),
                    );
                }
            },
        }

        Value::Object(obj)
    }

    fn parse_response_body_typed<T: DeserializeOwned>(
        &self,
        body_text: &str,
        cancel: &CancellationToken,
    ) -> AttResult<Result<StructuredJsonOutput<T>, LlmSemanticFailure>> {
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

        let extracted = match extract_assistant_text(self.profile.protocol, &envelope) {
            Ok(ext) => ext,
            Err(failure) => return Ok(Err(failure)),
        };

        self.parse_assistant_json_typed::<T>(&extracted.text, extracted.finish_reason, cancel)
    }

    fn parse_assistant_json_typed<T: DeserializeOwned>(
        &self,
        raw_text: &str,
        finish_reason: Option<String>,
        cancel: &CancellationToken,
    ) -> AttResult<Result<StructuredJsonOutput<T>, LlmSemanticFailure>> {
        if let Some(fr) = finish_reason.as_deref()
            && is_abnormal_finish_reason(fr)
        {
            tracing::warn!(
                profile = %self.profile_name,
                model = %self.model,
                finish_reason = %fr,
                "LLM returned abnormal finish_reason"
            );
        }

        let parsed = match self.profile.structured_outputs {
            StructuredOutputsMode::Strict => {
                serde_json::from_str::<T>(raw_text).map_err(|err| LlmSemanticFailure {
                    error_code: "invalid_json",
                    message: format!("strict structured output parse failed: {err}"),
                    raw_excerpt: truncate_excerpt(raw_text, MAX_ERROR_BODY_EXCERPT),
                })
            }
            StructuredOutputsMode::RepairFallback => {
                let stripped = strip_markdown_fence(raw_text);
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
                                raw_excerpt: truncate_excerpt(raw_text, MAX_ERROR_BODY_EXCERPT),
                            }
                        }),
                        Err(err) => Err(LlmSemanticFailure {
                            error_code: "invalid_json",
                            message: format!("JSON repair failed: {err}"),
                            raw_excerpt: truncate_excerpt(raw_text, MAX_ERROR_BODY_EXCERPT),
                        }),
                    }
                }
            }
        };

        match parsed {
            Ok(response) => Ok(Ok(StructuredJsonOutput {
                parsed: response,
                raw_text: raw_text.to_string(),
                finish_reason,
            })),
            Err(failure) => Ok(Err(enrich_parse_failure_with_finish_reason(
                failure,
                finish_reason.as_deref(),
            ))),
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

    fn compute_backoff(&self, attempt: usize, retry_after: Duration) -> Duration {
        let shift = attempt.min(6) as u32;
        let base = self.base_retry_delay_ms.saturating_mul(1u64 << shift);
        let half = base / 2;
        let jitter = if base > 0 {
            self.next_jitter_u64() % (half + 1)
        } else {
            0
        };
        Duration::from_millis(half.saturating_add(jitter)).max(retry_after)
    }

    async fn sleep_duration(&self, dur: Duration, cancel: &CancellationToken) -> AttResult<()> {
        if dur.is_zero() {
            return Ok(());
        }
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(AttError::Cancelled),
            _ = tokio::time::sleep(dur) => Ok(()),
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
    matches!(status, 408 | 429 | 500 | 502 | 503 | 504 | 520..=524)
}

fn is_retryable_reqwest_error(err: &reqwest::Error) -> bool {
    err.is_timeout() || err.is_connect() || err.is_request() || err.is_body() || err.is_decode()
}

fn is_event_stream_content_type(headers: &HeaderMap) -> bool {
    headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| {
            ct.split(';')
                .next()
                .map(str::trim)
                .is_some_and(|mime| mime.eq_ignore_ascii_case("text/event-stream"))
        })
}

fn is_tool_strict_unsupported_400(body: &str) -> bool {
    let lower = body.to_ascii_lowercase();
    if !lower.contains("strict") {
        return false;
    }
    [
        "unknown",
        "unsupported",
        "not support",
        "unrecognized",
        "extra",
        "unexpected",
        "not permitted",
        "not allowed",
        "invalid",
        "forbidden",
        "disallowed",
        "additionalproperties",
        "未知",
        "不支持",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
}

fn is_tools_unsupported_400(body: &str) -> bool {
    let lower = body.to_ascii_lowercase();
    lower.contains("tools")
        || lower.contains("tool_call")
        || lower.contains("function_call")
        || lower.contains("function calling")
        || lower.contains("role 'tool'")
        || lower.contains("role \"tool\"")
        || lower.contains("role: tool")
        || lower.contains("json_object")
        || lower.contains("response_format")
        || lower.contains("text.format")
        || lower.contains("text_format")
        || lower.contains("structured")
}

fn is_prompt_cache_key_unsupported_400(body: &str) -> bool {
    let lower = body.to_ascii_lowercase();
    if !lower.contains("prompt_cache_key") {
        return false;
    }
    [
        "unknown",
        "unsupported",
        "not support",
        "unrecognized",
        "extra",
        "unexpected",
        "not permitted",
        "not allowed",
        "invalid",
        "forbidden",
        "disallowed",
        "未知",
        "不支持",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
}

fn detect_permanent_429_code(body: &str) -> Option<String> {
    let val: Value = serde_json::from_str(body).ok()?;
    let mut candidates: Vec<&str> = Vec::new();
    if let Some(err_obj) = val.get("error").and_then(Value::as_object) {
        if let Some(code) = err_obj.get("code").and_then(Value::as_str) {
            candidates.push(code);
        }
        if let Some(ty) = err_obj.get("type").and_then(Value::as_str) {
            candidates.push(ty);
        }
    } else if let Some(err_str) = val.get("error").and_then(Value::as_str) {
        candidates.push(err_str);
    }
    if let Some(code) = val.get("code").and_then(Value::as_str) {
        candidates.push(code);
    }
    if let Some(ty) = val.get("type").and_then(Value::as_str) {
        candidates.push(ty);
    }
    for cand in candidates {
        let lower = cand.trim().to_ascii_lowercase();
        if PERMANENT_429_CODES.contains(&lower.as_str()) {
            return Some(lower);
        }
    }
    None
}

fn is_abnormal_finish_reason(reason: &str) -> bool {
    let lower = reason.to_ascii_lowercase();
    lower == "length"
        || lower == "max_tokens"
        || lower == "content_filter"
        || lower == "incomplete"
        || lower.starts_with("incomplete:")
        || lower.contains("content_filter")
        || lower.contains("max_output_tokens")
}

fn enrich_parse_failure_with_finish_reason(
    mut failure: LlmSemanticFailure,
    finish_reason: Option<&str>,
) -> LlmSemanticFailure {
    if let Some(fr) = finish_reason
        && is_abnormal_finish_reason(fr)
    {
        let lower = fr.to_ascii_lowercase();
        let kind = if lower.contains("content_filter") {
            "content filtered"
        } else if lower == "length" || lower == "max_tokens" || lower.contains("max_output_tokens")
        {
            "output truncated"
        } else {
            "output incomplete"
        };
        failure.message = format!("{kind} (finish_reason={fr}); {}", failure.message);
    }
    failure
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

#[derive(Debug, Clone)]
struct ExtractedAssistantText {
    text: String,
    finish_reason: Option<String>,
}

enum SseReadOutcome {
    Completed(Result<ExtractedAssistantText, LlmSemanticFailure>),
    RetryableTransport(String),
}

enum PlainBodyOutcome {
    Text(String),
    RetryableTransport(String),
}

async fn read_plain_body_with_timeout(
    mut resp: reqwest::Response,
    read_timeout: Duration,
    cancel: &CancellationToken,
) -> AttResult<PlainBodyOutcome> {
    let mut raw = Vec::new();
    loop {
        let chunk_res = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(AttError::Cancelled),
            res = tokio::time::timeout(read_timeout, resp.chunk()) => res,
        };
        match chunk_res {
            Ok(Ok(Some(bytes))) => raw.extend_from_slice(&bytes),
            Ok(Ok(None)) => break,
            Ok(Err(err)) => {
                if is_retryable_reqwest_error(&err) {
                    return Ok(PlainBodyOutcome::RetryableTransport(err.to_string()));
                }
                return Err(AttError::fatal(
                    "llm_transport_exhausted",
                    format!("failed reading LLM response body: {err}"),
                ));
            }
            Err(_) => {
                return Ok(PlainBodyOutcome::RetryableTransport(format!(
                    "response body idle read timeout after {}ms",
                    read_timeout.as_millis()
                )));
            }
        }
    }
    Ok(PlainBodyOutcome::Text(
        String::from_utf8_lossy(&raw).into_owned(),
    ))
}

async fn read_sse_assistant_text(
    protocol: LlmProtocol,
    mut resp: reqwest::Response,
    read_timeout: Duration,
    cancel: &CancellationToken,
) -> AttResult<SseReadOutcome> {
    let mut acc = SseStreamAccumulator::new(protocol);
    loop {
        let chunk_res = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(AttError::Cancelled),
            res = tokio::time::timeout(read_timeout, resp.chunk()) => res,
        };
        match chunk_res {
            Ok(Ok(Some(bytes))) => {
                acc.push_bytes(&bytes);
                if acc.saw_done {
                    break;
                }
            }
            Ok(Ok(None)) => break,
            Ok(Err(err)) => {
                if is_retryable_reqwest_error(&err) {
                    return Ok(SseReadOutcome::RetryableTransport(err.to_string()));
                }
                return Err(AttError::fatal(
                    "llm_transport_exhausted",
                    format!("failed reading LLM SSE stream: {err}"),
                ));
            }
            Err(_) => {
                return Ok(SseReadOutcome::RetryableTransport(format!(
                    "SSE stream idle read timeout after {}ms",
                    read_timeout.as_millis()
                )));
            }
        }
    }
    Ok(SseReadOutcome::Completed(acc.finish()))
}

#[derive(Debug, Default, Clone)]
struct ToolCallBuffer {
    name: String,
    arguments: String,
    finalized: bool,
}

fn append_tool_name(buf: &mut String, name: &str) {
    if !name.is_empty() && (buf.is_empty() || buf != name) {
        buf.push_str(name);
    }
}

fn append_tool_arguments(buf: &mut String, args: &Value) {
    match args {
        Value::String(s) => buf.push_str(s),
        Value::Object(_) | Value::Array(_) => buf.push_str(&args.to_string()),
        _ => {}
    }
}

fn value_to_tool_arguments_string(args: &Value) -> Option<String> {
    match args {
        Value::String(s) if !s.trim().is_empty() => Some(s.clone()),
        Value::Object(_) | Value::Array(_) => Some(args.to_string()),
        _ => None,
    }
}

fn select_tool_call_arguments(calls: &BTreeMap<usize, ToolCallBuffer>) -> Option<String> {
    if let Some(call) = calls
        .values()
        .find(|c| c.name.trim() == SUBMIT_RESULT_TOOL_NAME && !c.arguments.trim().is_empty())
    {
        return Some(call.arguments.clone());
    }
    calls
        .values()
        .find(|c| c.name.trim() != READ_BATCH_TOOL_NAME && !c.arguments.trim().is_empty())
        .map(|c| c.arguments.clone())
}

fn collect_chat_tool_calls(target: &mut BTreeMap<usize, ToolCallBuffer>, tool_calls: &[Value]) {
    for (pos, tc) in tool_calls.iter().enumerate() {
        let idx = tc
            .get("index")
            .and_then(Value::as_u64)
            .map(|n| n as usize)
            .unwrap_or(pos);
        let entry = target.entry(idx).or_default();
        if let Some(func) = tc.get("function") {
            if let Some(name) = func.get("name").and_then(Value::as_str) {
                append_tool_name(&mut entry.name, name);
            }
            if let Some(args) = func.get("arguments") {
                append_tool_arguments(&mut entry.arguments, args);
            }
        } else {
            if let Some(name) = tc.get("name").and_then(Value::as_str) {
                append_tool_name(&mut entry.name, name);
            }
            if let Some(args) = tc.get("arguments") {
                append_tool_arguments(&mut entry.arguments, args);
            }
        }
    }
}

struct ResponsesExtractedParts {
    tool_args: Option<String>,
    text: Option<String>,
    refusal: Option<String>,
}

fn extract_responses_parts(envelope: &Value) -> ResponsesExtractedParts {
    let mut calls: BTreeMap<usize, ToolCallBuffer> = BTreeMap::new();
    let mut text_buf = String::new();
    let mut refusal_buf = String::new();

    if let Some(output_items) = envelope.get("output").and_then(Value::as_array) {
        for (pos, item) in output_items.iter().enumerate() {
            let item_type = item.get("type").and_then(Value::as_str).unwrap_or("");
            if item_type == "function_call" {
                let entry = calls.entry(pos).or_default();
                if let Some(name) = item.get("name").and_then(Value::as_str) {
                    append_tool_name(&mut entry.name, name);
                }
                if let Some(args) = item.get("arguments") {
                    append_tool_arguments(&mut entry.arguments, args);
                }
                continue;
            }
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
    }

    let tool_args = select_tool_call_arguments(&calls);
    let text = if !text_buf.trim().is_empty() {
        Some(text_buf)
    } else {
        envelope
            .get("output_text")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string)
    };
    let refusal = if !refusal_buf.trim().is_empty() {
        Some(refusal_buf)
    } else {
        envelope
            .get("refusal")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string)
    };

    ResponsesExtractedParts {
        tool_args,
        text,
        refusal,
    }
}

struct SseStreamAccumulator {
    protocol: LlmProtocol,
    raw_buf: Vec<u8>,
    current_event: Option<String>,
    current_data: Vec<String>,
    saw_done: bool,
    chat_tool_calls: BTreeMap<usize, ToolCallBuffer>,
    chat_content: String,
    chat_refusal: String,
    resp_tool_calls: BTreeMap<usize, ToolCallBuffer>,
    resp_item_id_to_index: BTreeMap<String, usize>,
    resp_completed_tool_args: Option<String>,
    resp_delta_text: String,
    resp_done_text: String,
    resp_completed_text: Option<String>,
    resp_refusal_delta: String,
    resp_refusal_done: Option<String>,
    finish_reason: Option<String>,
    stream_error: Option<String>,
    invalid_json_frames: usize,
    valid_json_frames: usize,
    last_raw_excerpt: String,
}

impl SseStreamAccumulator {
    fn new(protocol: LlmProtocol) -> Self {
        Self {
            protocol,
            raw_buf: Vec::new(),
            current_event: None,
            current_data: Vec::new(),
            saw_done: false,
            chat_tool_calls: BTreeMap::new(),
            chat_content: String::new(),
            chat_refusal: String::new(),
            resp_tool_calls: BTreeMap::new(),
            resp_item_id_to_index: BTreeMap::new(),
            resp_completed_tool_args: None,
            resp_delta_text: String::new(),
            resp_done_text: String::new(),
            resp_completed_text: None,
            resp_refusal_delta: String::new(),
            resp_refusal_done: None,
            finish_reason: None,
            stream_error: None,
            invalid_json_frames: 0,
            valid_json_frames: 0,
            last_raw_excerpt: String::new(),
        }
    }

    fn push_bytes(&mut self, bytes: &[u8]) {
        if bytes.is_empty() || self.saw_done {
            return;
        }
        self.raw_buf.extend_from_slice(bytes);
        let mut cursor = 0usize;
        while !self.saw_done {
            let Some(rel_nl) = self.raw_buf[cursor..].iter().position(|&b| b == b'\n') else {
                break;
            };
            let line_end = cursor + rel_nl;
            let mut line_bytes = &self.raw_buf[cursor..line_end];
            if let Some(stripped) = line_bytes.strip_suffix(b"\r") {
                line_bytes = stripped;
            }
            let line = String::from_utf8_lossy(line_bytes).into_owned();
            cursor = line_end + 1;
            self.process_line(&line);
        }
        if cursor > 0 {
            self.raw_buf.drain(..cursor);
        }
    }

    fn process_line(&mut self, line: &str) {
        if line.is_empty() {
            self.dispatch_event();
            return;
        }
        if line.starts_with(':') {
            return;
        }
        let (field, val) = match line.split_once(':') {
            Some((f, v)) => (f, v.strip_prefix(' ').unwrap_or(v)),
            None => (line, ""),
        };
        match field {
            "event" => {
                self.current_event = Some(val.trim().to_string());
            }
            "data" => {
                self.current_data.push(val.to_string());
            }
            _ => {}
        }
    }

    fn dispatch_event(&mut self) {
        let event_name = self.current_event.take();
        if self.current_data.is_empty() {
            return;
        }
        let data = self.current_data.join("\n");
        self.current_data.clear();
        let trimmed = data.trim();
        if trimmed.is_empty() {
            return;
        }
        if trimmed == "[DONE]" {
            self.saw_done = true;
            return;
        }

        self.last_raw_excerpt = truncate_excerpt(trimmed, MAX_ERROR_BODY_EXCERPT);
        let val: Value = match serde_json::from_str(trimmed) {
            Ok(v) => {
                self.valid_json_frames += 1;
                v
            }
            Err(err) => {
                self.invalid_json_frames += 1;
                tracing::debug!(error = %err, "ignoring malformed JSON SSE frame");
                return;
            }
        };

        match self.protocol {
            LlmProtocol::ChatCompletions => self.handle_chat_event(&val),
            LlmProtocol::Responses => self.handle_responses_event(event_name.as_deref(), &val),
        }
    }

    fn handle_chat_event(&mut self, val: &Value) {
        if val.get("error").is_some_and(|e| !e.is_null()) && val.get("choices").is_none() {
            self.stream_error = Some(extract_error_message(val));
            return;
        }
        let Some(choice) = val
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
        else {
            return;
        };

        if let Some(fr) = choice
            .get("finish_reason")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            self.finish_reason = Some(fr.to_string());
        }

        if let Some(delta) = choice.get("delta") {
            if let Some(tool_calls) = delta.get("tool_calls").and_then(Value::as_array) {
                collect_chat_tool_calls(&mut self.chat_tool_calls, tool_calls);
            }
            if let Some(legacy_fc) = delta.get("function_call") {
                let entry = self.chat_tool_calls.entry(0).or_default();
                if let Some(name) = legacy_fc.get("name").and_then(Value::as_str) {
                    append_tool_name(&mut entry.name, name);
                }
                if let Some(args) = legacy_fc.get("arguments") {
                    append_tool_arguments(&mut entry.arguments, args);
                }
            }
            match delta.get("content") {
                Some(Value::String(s)) => self.chat_content.push_str(s),
                Some(Value::Array(parts)) => {
                    for part in parts {
                        if let Some(txt) = part.get("text").and_then(Value::as_str) {
                            self.chat_content.push_str(txt);
                        }
                    }
                }
                _ => {}
            }
            if let Some(refusal) = delta.get("refusal").and_then(Value::as_str) {
                self.chat_refusal.push_str(refusal);
            }
        } else if let Some(msg) = choice.get("message") {
            if self.chat_tool_calls.is_empty()
                && let Some(tool_calls) = msg.get("tool_calls").and_then(Value::as_array)
            {
                collect_chat_tool_calls(&mut self.chat_tool_calls, tool_calls);
            }
            if self.chat_content.is_empty()
                && let Some(s) = msg.get("content").and_then(Value::as_str)
            {
                self.chat_content.push_str(s);
            }
            if let Some(refusal) = msg.get("refusal").and_then(Value::as_str) {
                self.chat_refusal.push_str(refusal);
            }
        }
    }

    fn resolve_responses_tool_index(&self, val: &Value) -> usize {
        if let Some(idx) = val.get("output_index").and_then(Value::as_u64) {
            return idx as usize;
        }
        if let Some(item_id) = val.get("item_id").and_then(Value::as_str)
            && let Some(&idx) = self.resp_item_id_to_index.get(item_id)
        {
            return idx;
        }
        0
    }

    fn handle_responses_event(&mut self, event_name: Option<&str>, val: &Value) {
        let ev_type = val
            .get("type")
            .and_then(Value::as_str)
            .or(event_name)
            .unwrap_or("");

        match ev_type {
            "response.output_item.added" | "response.output_item.done" => {
                if let Some(item) = val.get("item")
                    && item.get("type").and_then(Value::as_str) == Some("function_call")
                {
                    let idx = val
                        .get("output_index")
                        .and_then(Value::as_u64)
                        .map(|n| n as usize)
                        .unwrap_or_else(|| self.resp_tool_calls.len());
                    if let Some(item_id) = item.get("id").and_then(Value::as_str) {
                        self.resp_item_id_to_index.insert(item_id.to_string(), idx);
                    }
                    let entry = self.resp_tool_calls.entry(idx).or_default();
                    if let Some(name) = item.get("name").and_then(Value::as_str) {
                        append_tool_name(&mut entry.name, name);
                    }
                    if ev_type == "response.output_item.done"
                        && let Some(args) =
                            item.get("arguments").and_then(value_to_tool_arguments_string)
                    {
                        entry.arguments = args;
                        entry.finalized = true;
                    }
                }
            }
            "response.function_call_arguments.delta" => {
                let idx = self.resolve_responses_tool_index(val);
                let entry = self.resp_tool_calls.entry(idx).or_default();
                if !entry.finalized
                    && let Some(delta) = val.get("delta")
                {
                    append_tool_arguments(&mut entry.arguments, delta);
                }
            }
            "response.function_call_arguments.done" => {
                let idx = self.resolve_responses_tool_index(val);
                let entry = self.resp_tool_calls.entry(idx).or_default();
                if let Some(name) = val.get("name").and_then(Value::as_str) {
                    append_tool_name(&mut entry.name, name);
                }
                if let Some(args) = val
                    .get("arguments")
                    .and_then(value_to_tool_arguments_string)
                {
                    entry.arguments = args;
                    entry.finalized = true;
                }
            }
            "response.output_text.delta" => {
                if let Some(delta) = val.get("delta").and_then(Value::as_str) {
                    self.resp_delta_text.push_str(delta);
                }
            }
            "response.output_text.done" => {
                if let Some(text) = val.get("text").and_then(Value::as_str) {
                    self.resp_done_text.push_str(text);
                }
            }
            "response.refusal.delta" => {
                if let Some(delta) = val.get("delta").and_then(Value::as_str) {
                    self.resp_refusal_delta.push_str(delta);
                }
            }
            "response.refusal.done" => {
                if let Some(refusal) = val.get("refusal").and_then(Value::as_str) {
                    self.resp_refusal_done = Some(refusal.to_string());
                }
            }
            "response.completed" => {
                let resp_obj = val.get("response").unwrap_or(val);
                if let Some(fr) = extract_responses_finish_reason(resp_obj, false) {
                    self.finish_reason = Some(fr);
                }
                let parts = extract_responses_parts(resp_obj);
                if let Some(tool_args) = parts.tool_args {
                    self.resp_completed_tool_args = Some(tool_args);
                }
                if let Some(text) = parts.text {
                    self.resp_completed_text = Some(text);
                }
                if self.resp_refusal_done.is_none()
                    && let Some(refusal) = parts.refusal
                {
                    self.resp_refusal_done = Some(refusal);
                }
            }
            "response.incomplete" => {
                let resp_obj = val.get("response").unwrap_or(val);
                self.finish_reason = extract_responses_finish_reason(resp_obj, true)
                    .or_else(|| Some("incomplete".to_string()));
                let parts = extract_responses_parts(resp_obj);
                if let Some(tool_args) = parts.tool_args {
                    self.resp_completed_tool_args = Some(tool_args);
                }
                if let Some(text) = parts.text {
                    self.resp_completed_text = Some(text);
                }
            }
            "response.failed" | "error" => {
                self.stream_error = Some(extract_error_message(val));
                if self.finish_reason.is_none() {
                    self.finish_reason = Some("failed".to_string());
                }
            }
            _ => {
                if val.get("error").is_some_and(|e| !e.is_null()) {
                    self.stream_error = Some(extract_error_message(val));
                }
            }
        }
    }

    fn finish(mut self) -> Result<ExtractedAssistantText, LlmSemanticFailure> {
        if !self.saw_done && !self.raw_buf.is_empty() {
            let mut tail = std::mem::take(&mut self.raw_buf);
            if tail.ends_with(b"\r") {
                tail.pop();
            }
            let line = String::from_utf8_lossy(&tail).into_owned();
            self.process_line(&line);
        }
        if !self.current_data.is_empty() {
            self.dispatch_event();
        }

        let empty_msg = |base: &str, fr: Option<&str>| match fr {
            Some(reason) => format!("{base} (finish_reason={reason})"),
            None => base.to_string(),
        };

        match self.protocol {
            LlmProtocol::ChatCompletions => {
                if let Some(tool_args) = select_tool_call_arguments(&self.chat_tool_calls) {
                    return Ok(ExtractedAssistantText {
                        text: tool_args,
                        finish_reason: self.finish_reason,
                    });
                }
                if !self.chat_content.trim().is_empty() {
                    return Ok(ExtractedAssistantText {
                        text: self.chat_content,
                        finish_reason: self.finish_reason,
                    });
                }
                if !self.chat_refusal.trim().is_empty() {
                    return Err(LlmSemanticFailure {
                        error_code: "model_refusal",
                        message: format!("model refused request: {}", self.chat_refusal),
                        raw_excerpt: truncate_excerpt(&self.chat_refusal, MAX_ERROR_BODY_EXCERPT),
                    });
                }
                if let Some(err_msg) = self.stream_error {
                    return Err(LlmSemanticFailure {
                        error_code: "stream_error",
                        message: format!("LLM SSE stream reported error: {err_msg}"),
                        raw_excerpt: self.last_raw_excerpt,
                    });
                }
                if self.valid_json_frames == 0 && self.invalid_json_frames > 0 {
                    return Err(LlmSemanticFailure {
                        error_code: "invalid_api_json",
                        message: "LLM SSE stream contained no valid JSON frames".to_string(),
                        raw_excerpt: self.last_raw_excerpt,
                    });
                }
                Err(LlmSemanticFailure {
                    error_code: "empty_assistant_content",
                    message: empty_msg(
                        "chat completions SSE stream contained empty assistant content",
                        self.finish_reason.as_deref(),
                    ),
                    raw_excerpt: self.last_raw_excerpt,
                })
            }
            LlmProtocol::Responses => {
                let text = select_tool_call_arguments(&self.resp_tool_calls)
                    .or_else(|| self.resp_completed_tool_args.filter(|t| !t.trim().is_empty()))
                    .or_else(|| {
                        if !self.resp_delta_text.trim().is_empty() {
                            Some(self.resp_delta_text)
                        } else if !self.resp_done_text.trim().is_empty() {
                            Some(self.resp_done_text)
                        } else {
                            self.resp_completed_text.filter(|t| !t.trim().is_empty())
                        }
                    });
                if let Some(text) = text {
                    return Ok(ExtractedAssistantText {
                        text,
                        finish_reason: self.finish_reason,
                    });
                }
                let refusal = if !self.resp_refusal_delta.trim().is_empty() {
                    Some(self.resp_refusal_delta)
                } else {
                    self.resp_refusal_done.filter(|r| !r.trim().is_empty())
                };
                if let Some(refusal) = refusal {
                    return Err(LlmSemanticFailure {
                        error_code: "model_refusal",
                        message: format!("model refused request: {refusal}"),
                        raw_excerpt: truncate_excerpt(&refusal, MAX_ERROR_BODY_EXCERPT),
                    });
                }
                if let Some(err_msg) = self.stream_error {
                    return Err(LlmSemanticFailure {
                        error_code: "stream_error",
                        message: format!("responses SSE stream reported error: {err_msg}"),
                        raw_excerpt: self.last_raw_excerpt,
                    });
                }
                if self.valid_json_frames == 0 && self.invalid_json_frames > 0 {
                    return Err(LlmSemanticFailure {
                        error_code: "invalid_api_json",
                        message: "responses SSE stream contained no valid JSON frames".to_string(),
                        raw_excerpt: self.last_raw_excerpt,
                    });
                }
                Err(LlmSemanticFailure {
                    error_code: "empty_assistant_content",
                    message: empty_msg(
                        "responses SSE stream contained no output_text",
                        self.finish_reason.as_deref(),
                    ),
                    raw_excerpt: self.last_raw_excerpt,
                })
            }
        }
    }
}

fn extract_error_message(val: &Value) -> String {
    if let Some(msg) = val
        .get("response")
        .and_then(|r| r.get("error"))
        .and_then(|e| e.get("message"))
        .and_then(Value::as_str)
    {
        return msg.to_string();
    }
    if let Some(msg) = val
        .get("error")
        .and_then(|e| e.get("message"))
        .and_then(Value::as_str)
    {
        return msg.to_string();
    }
    if let Some(msg) = val.get("error").and_then(Value::as_str) {
        return msg.to_string();
    }
    if let Some(msg) = val.get("message").and_then(Value::as_str) {
        return msg.to_string();
    }
    truncate_excerpt(&val.to_string(), MAX_ERROR_BODY_EXCERPT)
}

fn extract_responses_finish_reason(resp_obj: &Value, force_incomplete: bool) -> Option<String> {
    let status = resp_obj
        .get("status")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let incomplete_reason = resp_obj
        .get("incomplete_details")
        .and_then(|d| d.get("reason"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if force_incomplete || status == Some("incomplete") || incomplete_reason.is_some() {
        if let Some(reason) = incomplete_reason {
            return Some(format!("incomplete:{reason}"));
        }
        return Some("incomplete".to_string());
    }
    status.map(str::to_string)
}

fn extract_assistant_text(
    protocol: LlmProtocol,
    envelope: &Value,
) -> Result<ExtractedAssistantText, LlmSemanticFailure> {
    let excerpt = || truncate_excerpt(&envelope.to_string(), MAX_ERROR_BODY_EXCERPT);

    match protocol {
        LlmProtocol::ChatCompletions => {
            let first_choice = envelope
                .get("choices")
                .and_then(Value::as_array)
                .and_then(|arr| arr.first());
            let finish_reason = first_choice
                .and_then(|c| c.get("finish_reason"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let msg =
                first_choice
                    .and_then(|c| c.get("message"))
                    .ok_or_else(|| LlmSemanticFailure {
                        error_code: "missing_assistant_message",
                        message: "chat completions response missing `choices[0].message`"
                            .to_string(),
                        raw_excerpt: excerpt(),
                    })?;

            let mut calls = BTreeMap::new();
            if let Some(tool_calls) = msg.get("tool_calls").and_then(Value::as_array) {
                collect_chat_tool_calls(&mut calls, tool_calls);
            } else if let Some(legacy_fc) = msg.get("function_call") {
                let entry = calls.entry(0).or_default();
                if let Some(name) = legacy_fc.get("name").and_then(Value::as_str) {
                    append_tool_name(&mut entry.name, name);
                }
                if let Some(args) = legacy_fc.get("arguments") {
                    append_tool_arguments(&mut entry.arguments, args);
                }
            }
            if let Some(tool_args) = select_tool_call_arguments(&calls) {
                return Ok(ExtractedAssistantText {
                    text: tool_args,
                    finish_reason,
                });
            }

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
                return Ok(ExtractedAssistantText {
                    text,
                    finish_reason,
                });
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

            let empty_msg = match finish_reason.as_deref() {
                Some(fr) => {
                    format!(
                        "chat completions response contained empty assistant content (finish_reason={fr})"
                    )
                }
                None => "chat completions response contained empty assistant content".to_string(),
            };
            Err(LlmSemanticFailure {
                error_code: "empty_assistant_content",
                message: empty_msg,
                raw_excerpt: excerpt(),
            })
        }
        LlmProtocol::Responses => {
            let finish_reason = extract_responses_finish_reason(envelope, false);
            let parts = extract_responses_parts(envelope);
            if let Some(tool_args) = parts.tool_args {
                return Ok(ExtractedAssistantText {
                    text: tool_args,
                    finish_reason,
                });
            }
            if let Some(text) = parts.text {
                return Ok(ExtractedAssistantText {
                    text,
                    finish_reason,
                });
            }
            if let Some(refusal) = parts.refusal {
                return Err(LlmSemanticFailure {
                    error_code: "model_refusal",
                    message: format!("model refused request: {refusal}"),
                    raw_excerpt: truncate_excerpt(&refusal, MAX_ERROR_BODY_EXCERPT),
                });
            }

            let empty_msg = match finish_reason.as_deref() {
                Some(fr) => {
                    format!("responses payload contained no output_text (finish_reason={fr})")
                }
                None => "responses payload contained no output_text".to_string(),
            };
            Err(LlmSemanticFailure {
                error_code: "empty_assistant_content",
                message: empty_msg,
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
    use std::collections::BTreeMap;

    fn test_profile(
        protocol: LlmProtocol,
        effort: Option<crate::config::ReasoningEffort>,
        params: BTreeMap<String, Value>,
    ) -> LlmProfileConfig {
        LlmProfileConfig {
            protocol,
            url: "http://127.0.0.1:8317".to_string(),
            api_key_env: None,
            api_key: Some("k".into()),
            model: Some("gemini-4-neon-xhigh".to_string()),
            structured_outputs: StructuredOutputsMode::Strict,
            reasoning_effort: effort,
            stream: true,
            send_prompt_cache_key: true,
            max_concurrent_requests: 4,
            rpm_limit: 500,
            max_transport_retries: 1,
            request_timeout_ms: 5000,
            read_timeout_ms: 5000,
            max_retry_after_ms: 120_000,
            proxy: None,
            extra_headers: BTreeMap::new(),
            parameters: params,
        }
    }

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

        // 1. chat_completions -> 顶层 reasoning_effort
        let chat_client = LlmClient::new(
            "cpa",
            &test_profile(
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
            SchemaMode::StrictTool,
            "s",
            &json!({}),
        );
        assert_eq!(chat_payload["reasoning_effort"], "low");
        assert_eq!(chat_payload["stream"], true);
        assert!(chat_payload.get("reasoning").is_none());
        assert_eq!(chat_payload["messages"][3]["role"], "tool");
        assert_eq!(chat_payload["messages"][3]["content"], "user");
        assert_eq!(chat_payload["tools"][1]["function"]["name"], SUBMIT_RESULT_TOOL_NAME);
        assert_eq!(chat_payload["tools"][1]["function"]["strict"], true);

        // 2. responses -> 嵌套 reasoning.effort（同时保留显式 parameters.reasoning 中的其他键）
        let mut resp_params = BTreeMap::new();
        resp_params.insert("reasoning".to_string(), json!({ "summary": "auto" }));
        let resp_client = LlmClient::new(
            "cpa",
            &test_profile(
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
            SchemaMode::StrictTool,
            "s",
            &json!({}),
        );
        assert_eq!(resp_payload["reasoning"]["effort"], "medium");
        assert_eq!(resp_payload["reasoning"]["summary"], "auto");
        assert!(resp_payload.get("reasoning_effort").is_none());
        assert_eq!(resp_payload["input"][2]["type"], "function_call");
        assert_eq!(resp_payload["input"][3]["type"], "function_call_output");
        assert_eq!(resp_payload["input"][3]["output"], "user");
        assert_eq!(resp_payload["tools"][1]["name"], SUBMIT_RESULT_TOOL_NAME);
        assert_eq!(resp_payload["tools"][1]["strict"], true);

        // 3. 显式 parameters.reasoning_effort 优先于原生字段
        let mut override_params = BTreeMap::new();
        override_params.insert("reasoning_effort".to_string(), json!("high"));
        let override_client = LlmClient::new(
            "cpa",
            &test_profile(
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
            SchemaMode::StrictTool,
            "s",
            &json!({}),
        );
        assert_eq!(override_payload["reasoning_effort"], "high");

        // 4. reasoning_effort 为 None 时完全省略
        let default_client = LlmClient::new(
            "cpa",
            &test_profile(LlmProtocol::ChatCompletions, None, BTreeMap::new()),
        )
        .unwrap();
        let default_payload = default_client.build_request_payload(
            "sys",
            "ck",
            "user",
            SchemaMode::StrictTool,
            "s",
            &json!({}),
        );
        assert!(default_payload.get("reasoning_effort").is_none());
        assert!(default_payload.get("reasoning").is_none());
    }

    #[test]
    fn stream_and_prompt_cache_key_controls_and_parameter_filtering() {
        // 1. parameters.stream 与 tools/tool_choice 被过滤，由客户端统一控制
        let mut params = BTreeMap::new();
        params.insert("stream".to_string(), json!(true));
        params.insert("tools".to_string(), json!([]));
        params.insert("tool_choice".to_string(), json!("none"));
        let mut prof = test_profile(LlmProtocol::ChatCompletions, None, params);
        prof.stream = false;
        let client = LlmClient::new("p", &prof).unwrap();
        let payload = client.build_request_payload(
            "sys",
            "ck123",
            "user",
            SchemaMode::StrictTool,
            "s",
            &json!({}),
        );
        assert!(payload.get("stream").is_none());
        assert!(payload.get("tool_choice").is_none());
        assert_eq!(payload["tools"].as_array().unwrap().len(), 2);
        assert_eq!(payload["prompt_cache_key"], "ck123");

        // 2. send_prompt_cache_key = false 关闭注入
        let mut prof_no_ck = test_profile(LlmProtocol::ChatCompletions, None, BTreeMap::new());
        prof_no_ck.send_prompt_cache_key = false;
        let c_no_ck = LlmClient::new("p", &prof_no_ck).unwrap();
        let p_no_ck = c_no_ck.build_request_payload(
            "sys",
            "ck123",
            "user",
            SchemaMode::StrictTool,
            "s",
            &json!({}),
        );
        assert!(p_no_ck.get("prompt_cache_key").is_none());

        // 3. parameters.prompt_cache_key = false 或 "" 均可关闭注入
        for disable_val in [json!(false), json!(""), json!("   "), Value::Null] {
            let mut p = BTreeMap::new();
            p.insert("prompt_cache_key".to_string(), disable_val);
            let prof_p = test_profile(LlmProtocol::ChatCompletions, None, p);
            let c_p = LlmClient::new("p", &prof_p).unwrap();
            let payload_p = c_p.build_request_payload(
                "sys",
                "ck123",
                "user",
                SchemaMode::StrictTool,
                "s",
                &json!({}),
            );
            assert!(payload_p.get("prompt_cache_key").is_none());
        }
    }

    #[test]
    fn sse_accumulator_handles_split_utf8_chat_and_responses_events() {
        // 1. Chat Completions tool_calls SSE：跨多字节 UTF-8 切片拼接 submit_result 参数，且优先于前导 content
        let chat_tool_sse = concat!(
            ": keep-alive\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"准备提交\",\"tool_calls\":[{\"index\":0,\"function\":{\"name\":\"submit_result\",\"arguments\":\"{\\\"think\\\":\\\"好\"}}]},\"finish_reason\":null}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"的\\\",\\\"items\\\":[]}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
            "data: [DONE]\n\n"
        );
        let mut acc_tool = SseStreamAccumulator::new(LlmProtocol::ChatCompletions);
        for chunk in chat_tool_sse.as_bytes().chunks(3) {
            acc_tool.push_bytes(chunk);
        }
        let ext_tool = acc_tool.finish().unwrap();
        assert_eq!(ext_tool.text, r#"{"think":"好的","items":[]}"#);
        assert_eq!(ext_tool.finish_reason.as_deref(), Some("tool_calls"));

        // 2. Chat Completions content 兜底 SSE：在中文字符 UTF-8 字节中间切分 chunk
        let full_sse = concat!(
            ": keep-alive\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"{\\\"think\\\":\\\"好\"},\"finish_reason\":null}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"的\\\",\\\"items\\\":[]}\"},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n"
        );
        let raw = full_sse.as_bytes();
        let mut acc = SseStreamAccumulator::new(LlmProtocol::ChatCompletions);
        for chunk in raw.chunks(3) {
            acc.push_bytes(chunk);
        }
        let ext = acc.finish().unwrap();
        assert_eq!(ext.text, r#"{"think":"好的","items":[]}"#);
        assert_eq!(ext.finish_reason.as_deref(), Some("stop"));

        // 3. Responses API function_call_arguments SSE：delta + done 不重复拼接
        let resp_tool_sse = concat!(
            "event: response.output_item.added\n",
            "data: {\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{\"id\":\"fc_1\",\"type\":\"function_call\",\"name\":\"submit_result\"}}\n\n",
            "event: response.function_call_arguments.delta\n",
            "data: {\"type\":\"response.function_call_arguments.delta\",\"output_index\":0,\"item_id\":\"fc_1\",\"delta\":\"{\\\"think\\\":\\\"工具\"}\n\n",
            "event: response.function_call_arguments.delta\n",
            "data: {\"type\":\"response.function_call_arguments.delta\",\"output_index\":0,\"item_id\":\"fc_1\",\"delta\":\"流\\\",\\\"items\\\":[]}\"}\n\n",
            "event: response.function_call_arguments.done\n",
            "data: {\"type\":\"response.function_call_arguments.done\",\"output_index\":0,\"item_id\":\"fc_1\",\"arguments\":\"{\\\"think\\\":\\\"工具流\\\",\\\"items\\\":[]}\"}\n\n",
            "event: response.completed\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\"}}\n\n"
        );
        let mut acc_rt = SseStreamAccumulator::new(LlmProtocol::Responses);
        for chunk in resp_tool_sse.as_bytes().chunks(5) {
            acc_rt.push_bytes(chunk);
        }
        let ext_rt = acc_rt.finish().unwrap();
        assert_eq!(ext_rt.text, r#"{"think":"工具流","items":[]}"#);
        assert_eq!(ext_rt.finish_reason.as_deref(), Some("completed"));

        // 4. Responses API output_text 兜底 SSE + incomplete_details.reason
        let resp_sse = concat!(
            "event: response.output_text.delta\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"{\\\"think\\\":\\\"截断\"}\n\n",
            "event: response.incomplete\n",
            "data: {\"type\":\"response.incomplete\",\"response\":{\"status\":\"incomplete\",\"incomplete_details\":{\"reason\":\"max_output_tokens\"}}}\n\n"
        );
        let mut acc_r = SseStreamAccumulator::new(LlmProtocol::Responses);
        for chunk in resp_sse.as_bytes().chunks(5) {
            acc_r.push_bytes(chunk);
        }
        let ext_r = acc_r.finish().unwrap();
        assert_eq!(ext_r.text, "{\"think\":\"截断");
        assert_eq!(
            ext_r.finish_reason.as_deref(),
            Some("incomplete:max_output_tokens")
        );
    }

    #[test]
    fn detects_permanent_429_codes_and_cloudflare_statuses() {
        assert_eq!(
            detect_permanent_429_code(
                r#"{"error":{"message":"exceeded quota","type":"insufficient_quota","code":"insufficient_quota"}}"#
            )
            .as_deref(),
            Some("insufficient_quota")
        );
        assert_eq!(
            detect_permanent_429_code(r#"{"error":{"type":"billing_hard_limit_reached"}}"#)
                .as_deref(),
            Some("billing_hard_limit_reached")
        );
        assert_eq!(
            detect_permanent_429_code(r#"{"error":{"code":"rate_limit_exceeded"}}"#),
            None
        );
        for code in 520..=524 {
            assert!(is_retryable_http_status(code));
        }
        assert!(is_prompt_cache_key_unsupported_400(
            r#"{"error":{"message":"Unknown parameter: 'prompt_cache_key'."}}"#
        ));
        assert!(!is_prompt_cache_key_unsupported_400(
            r#"{"error":{"message":"Invalid model name"}}"#
        ));
    }

    #[test]
    fn client_rejects_forbidden_extra_headers() {
        for forbidden in ["authorization", "Content-Type", "Host", "content-length"] {
            let mut prof = test_profile(LlmProtocol::ChatCompletions, None, BTreeMap::new());
            prof.extra_headers
                .insert(forbidden.to_string(), "bad".to_string());
            let err = LlmClient::new("p", &prof).err().expect("must fail");
            assert_eq!(err.error_code(), "invalid_config");
        }
    }
}

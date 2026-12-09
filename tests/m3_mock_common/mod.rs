#![allow(dead_code)]

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;

#[derive(Debug, Clone)]
pub struct RecordedRequest {
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body_json: Value,
    pub received_at: Instant,
}

impl RecordedRequest {
    pub fn batch_payload_text(&self) -> &str {
        if let Some(messages) = self.body_json.get("messages").and_then(Value::as_array)
            && let Some(last) = messages.last()
            && let Some(s) = last.get("content").and_then(Value::as_str)
        {
            return s;
        }
        if let Some(input) = self.body_json.get("input").and_then(Value::as_array)
            && let Some(last) = input.last()
        {
            if let Some(s) = last.get("output").and_then(Value::as_str) {
                return s;
            }
            if let Some(s) = last.get("content").and_then(Value::as_str) {
                return s;
            }
        }
        ""
    }
}

#[derive(Debug, Clone)]
pub enum MockAction {
    Json {
        status: u16,
        headers: Vec<(String, String)>,
        body: Value,
        delay: Duration,
    },
    Text {
        status: u16,
        headers: Vec<(String, String)>,
        body: String,
        delay: Duration,
    },
    Sse {
        status: u16,
        headers: Vec<(String, String)>,
        chunks: Vec<(Vec<u8>, Duration)>,
        end_delay: Duration,
    },
    DropConnection,
}

impl MockAction {
    pub fn sse_chunks(chunks: Vec<(Vec<u8>, Duration)>) -> Self {
        Self::Sse {
            status: 200,
            headers: Vec::new(),
            chunks,
            end_delay: Duration::ZERO,
        }
    }

    pub fn chat_ok(content: &str) -> Self {
        Self::Json {
            status: 200,
            headers: Vec::new(),
            body: serde_json::json!({
                "id": "chatcmpl-mock",
                "object": "chat.completion",
                "choices": [{
                    "index": 0,
                    "message": {
                        "role": "assistant",
                        "content": content
                    },
                    "finish_reason": "stop"
                }]
            }),
            delay: Duration::ZERO,
        }
    }

    pub fn chat_tool_ok(arguments: &str) -> Self {
        Self::Json {
            status: 200,
            headers: Vec::new(),
            body: serde_json::json!({
                "id": "chatcmpl-tool-mock",
                "object": "chat.completion",
                "choices": [{
                    "index": 0,
                    "message": {
                        "role": "assistant",
                        "content": null,
                        "tool_calls": [{
                            "id": "call_submit_0",
                            "type": "function",
                            "function": {
                                "name": "submit_result",
                                "arguments": arguments
                            }
                        }]
                    },
                    "finish_reason": "tool_calls"
                }]
            }),
            delay: Duration::ZERO,
        }
    }

    pub fn chat_refusal(refusal: &str) -> Self {
        Self::Json {
            status: 200,
            headers: Vec::new(),
            body: serde_json::json!({
                "id": "chatcmpl-refusal",
                "object": "chat.completion",
                "choices": [{
                    "index": 0,
                    "message": {
                        "role": "assistant",
                        "content": null,
                        "refusal": refusal
                    },
                    "finish_reason": "stop"
                }]
            }),
            delay: Duration::ZERO,
        }
    }

    pub fn responses_ok(output_text: &str) -> Self {
        Self::Json {
            status: 200,
            headers: Vec::new(),
            body: serde_json::json!({
                "id": "resp-mock",
                "object": "response",
                "output": [{
                    "type": "message",
                    "role": "assistant",
                    "content": [{
                        "type": "output_text",
                        "text": output_text
                    }]
                }]
            }),
            delay: Duration::ZERO,
        }
    }

    pub fn responses_tool_ok(arguments: &str) -> Self {
        Self::Json {
            status: 200,
            headers: Vec::new(),
            body: serde_json::json!({
                "id": "resp-tool-mock",
                "object": "response",
                "status": "completed",
                "output": [{
                    "type": "function_call",
                    "call_id": "call_submit_0",
                    "name": "submit_result",
                    "arguments": arguments
                }]
            }),
            delay: Duration::ZERO,
        }
    }
}

pub type MockHandler = Arc<dyn Fn(&RecordedRequest) -> MockAction + Send + Sync>;

pub struct MockLlmServer {
    pub base_url: String,
    pub requests: Arc<Mutex<Vec<RecordedRequest>>>,
    shutdown: Arc<Notify>,
}

impl MockLlmServer {
    pub async fn start_scripted(actions: Vec<MockAction>) -> Self {
        let queue = Arc::new(Mutex::new(VecDeque::from(actions)));
        Self::start_with_handler(Arc::new(move |_| {
            let mut guard = queue.lock().expect("mock queue poisoned");
            guard.pop_front().unwrap_or_else(|| MockAction::Json {
                status: 500,
                headers: Vec::new(),
                body: serde_json::json!({"error": "mock queue exhausted"}),
                delay: Duration::ZERO,
            })
        }))
        .await
    }

    pub async fn start_with_handler(handler: MockHandler) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback mock server");
        let addr = listener.local_addr().expect("mock local_addr");
        let base_url = format!("http://{addr}/v1");
        let requests = Arc::new(Mutex::new(Vec::new()));
        let req_clone = Arc::clone(&requests);
        let shutdown = Arc::new(Notify::new());
        let shutdown_clone = Arc::clone(&shutdown);

        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = shutdown_clone.notified() => break,
                    accept_res = listener.accept() => {
                        let Ok((stream, _)) = accept_res else { break; };
                        let h = Arc::clone(&handler);
                        let reqs = Arc::clone(&req_clone);
                        tokio::spawn(async move {
                            handle_connection(stream, h, reqs).await;
                        });
                    }
                }
            }
        });

        Self {
            base_url,
            requests,
            shutdown,
        }
    }

    pub fn recorded_requests(&self) -> Vec<RecordedRequest> {
        self.requests.lock().expect("requests lock").clone()
    }
}

impl Drop for MockLlmServer {
    fn drop(&mut self) {
        self.shutdown.notify_waiters();
    }
}

async fn handle_connection(
    mut stream: TcpStream,
    handler: MockHandler,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
) {
    let mut buf = Vec::with_capacity(8192);
    let mut tmp = [0u8; 4096];

    let header_end = loop {
        match stream.read(&mut tmp).await {
            Ok(0) => return,
            Ok(n) => {
                buf.extend_from_slice(&tmp[..n]);
                if let Some(pos) = find_double_crlf(&buf) {
                    break pos;
                }
            }
            Err(_) => return,
        }
    };

    let head_str = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let mut lines = head_str.split("\r\n");
    let req_line = lines.next().unwrap_or("");
    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap_or("POST").to_string();
    let path = parts.next().unwrap_or("/").to_string();

    let mut headers = Vec::new();
    let mut content_length: usize = 0;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let k_trim = k.trim().to_string();
            let v_trim = v.trim().to_string();
            if k_trim.eq_ignore_ascii_case("content-length") {
                content_length = v_trim.parse::<usize>().unwrap_or(0);
            }
            headers.push((k_trim, v_trim));
        }
    }

    let body_start = header_end + 4;
    while buf.len() < body_start + content_length {
        match stream.read(&mut tmp).await {
            Ok(0) => break,
            Ok(n) => buf.extend_from_slice(&tmp[..n]),
            Err(_) => return,
        }
    }

    let body_slice = &buf[body_start..(body_start + content_length).min(buf.len())];
    let body_json: Value = serde_json::from_slice(body_slice).unwrap_or(Value::Null);

    let recorded = RecordedRequest {
        method,
        path,
        headers,
        body_json,
        received_at: Instant::now(),
    };
    requests
        .lock()
        .expect("requests lock")
        .push(recorded.clone());

    let action = handler(&recorded);
    match action {
        MockAction::DropConnection => {
            drop(stream);
        }
        MockAction::Json {
            status,
            headers,
            body,
            delay,
        } => {
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            let body_bytes = serde_json::to_vec(&body).unwrap_or_default();
            write_http_response(
                &mut stream,
                status,
                &headers,
                "application/json",
                &body_bytes,
            )
            .await;
        }
        MockAction::Text {
            status,
            headers,
            body,
            delay,
        } => {
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            write_http_response(
                &mut stream,
                status,
                &headers,
                "text/plain; charset=utf-8",
                body.as_bytes(),
            )
            .await;
        }
        MockAction::Sse {
            status,
            headers,
            chunks,
            end_delay,
        } => {
            write_sse_response(&mut stream, status, &headers, &chunks, end_delay).await;
        }
    }
}

async fn write_sse_response(
    stream: &mut TcpStream,
    status: u16,
    extra_headers: &[(String, String)],
    chunks: &[(Vec<u8>, Duration)],
    end_delay: Duration,
) {
    let reason = if status == 200 { "OK" } else { "Status" };
    let mut head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: text/event-stream; charset=utf-8\r\nCache-Control: no-cache\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n"
    );
    for (k, v) in extra_headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    if stream.write_all(head.as_bytes()).await.is_err() {
        return;
    }
    let _ = stream.flush().await;

    for (bytes, delay) in chunks {
        if !delay.is_zero() {
            tokio::time::sleep(*delay).await;
        }
        if bytes.is_empty() {
            continue;
        }
        let header = format!("{:x}\r\n", bytes.len());
        if stream.write_all(header.as_bytes()).await.is_err() {
            return;
        }
        if stream.write_all(bytes).await.is_err() {
            return;
        }
        if stream.write_all(b"\r\n").await.is_err() {
            return;
        }
        let _ = stream.flush().await;
    }

    if !end_delay.is_zero() {
        tokio::time::sleep(end_delay).await;
    }
    let _ = stream.write_all(b"0\r\n\r\n").await;
    let _ = stream.flush().await;
}

async fn write_http_response(
    stream: &mut TcpStream,
    status: u16,
    extra_headers: &[(String, String)],
    content_type: &str,
    body: &[u8],
) {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        408 => "Request Timeout",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "Status",
    };
    let mut head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (k, v) in extra_headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    let _ = stream.write_all(head.as_bytes()).await;
    let _ = stream.write_all(body).await;
    let _ = stream.flush().await;
}

fn find_double_crlf(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

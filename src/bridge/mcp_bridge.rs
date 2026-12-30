//! Asynchronous stdio JSON-RPC <-> Streamable HTTP/SSE + stdio MCP multiplexer (`mcp-bridge`).
//!
//! Sits between J-Code (reading newline-delimited JSON-RPC over stdin and writing responses/notifications
//! to stdout) and T3 Code's primary Streamable HTTP MCP server, while optionally multiplexing additional
//! upstream MCP servers configured in `BridgeState::jcode_extra_mcp_servers`.
//!
//! Lifecycle & protocol behavior:
//! - Bridges J-Code's stdio MCP client to T3 Code's Streamable HTTP server (`Mcp-Session-Id`,
//!   `MCP-Protocol-Version` defaulting to `2025-06-18`, `Accept`, HTTP `202`/`204` empty acceptance,
//!   and SSE `\r\n\r\n` / `\r\n\r` / `\n\n` / `\r\r` frame boundaries).
//! - Multiplexes `tools/list` and `tools/call` across the primary T3 server and extra HTTP, legacy SSE,
//!   and child-stdio servers under collision-free `<server>__<name>` tool namespaces, while forwarding
//!   `resources/*`, `prompts/*`, and other non-tool methods directly to the primary T3 endpoint.
//! - Handles `initialize`, `ping`, `notifications/initialized`, `shutdown`, and malformed JSON (`-32700`
//!   Parse error) locally, honors `MCP_BRIDGE_META_TIMEOUT_MS` / `MCP_BRIDGE_CALL_TIMEOUT_MS` timeouts,
//!   and tears down the primary T3 HTTP session with `DELETE` on stdin EOF, `Ctrl+C`, or endpoint change.

// Ref: refs/t3code/main/apps/server/src/mcp/AcpMcpStdioBridge.ts (protocolVersion 2025-06-18, -32700 parse error, HTTP DELETE)
// Ref: refs/t3code/main/apps/server/src/mcp/McpHttpServer.ts (mcp-session-id, mcp-protocol-version, allowSessionTermination)
// Ref: refs/t3code/main/packages/shared/src/mcpResponsePayloads.ts (SSE delimiter regex, HTTP 202/204 handling)
// Ref: refs/jcode/master/crates/jcode-base/src/mcp/client.rs (McpClient::shutdown notification, numeric id preservation)

use crate::bridge::elicitation::{
    ASK_QUESTION_TOOL_NAME, ask_question_tool_definition, build_ask_question_elicitation_params,
    format_ask_question_tool_result, send_elicitation_request_async,
};
use crate::bridge::mcp_state::{
    BridgeState, ExtraMcpServer, MCP_PROTOCOL_VERSION_DEFAULT, build_t3_headers_map,
    read_bridge_state_from_path, resolve_bridge_state_path,
};
use crate::core::paths::{AppPaths, non_empty_env, package_version};
use futures_util::StreamExt;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Mutex as AsyncMutex, oneshot};

/// Reads an optional millisecond timeout from environment variable `name`, returning `fallback_ms`
/// when the variable is unset, blank, or fails to parse as `u64`.
///
/// A parsed value of `0` is preserved intentionally so downstream helpers (`timeout_duration` /
/// `timeout_dur`) can treat `0` as an effectively unbounded 24-hour request timeout.
fn parse_timeout_env(name: &str, fallback_ms: u64) -> u64 {
    non_empty_env(name)
        .and_then(|raw| raw.parse::<u64>().ok())
        .unwrap_or(fallback_ms)
}

/// Decoded Server-Sent Events (SSE) frame extracted from an upstream `text/event-stream` response.
#[derive(Debug, Clone)]
struct SseEvent {
    /// SSE `event` field name, defaulting to `"message"` when omitted or empty.
    event: String,
    /// Concatenated `data:` field lines joined with `'\n'`.
    data: String,
}

// Ref: refs/t3code/main/packages/shared/src/mcpResponsePayloads.ts (SSE_EVENT_SEPARATOR: \r\n\r\n | \n\n | \r\r)
/// Scans `buf` for the earliest SSE frame boundary, returning `(byte_index, separator_len)`.
///
/// Recognizes `\r\n\r\n` (4 bytes), `\r\n\r` (3 bytes for mixed CRLF + bare CR blank line),
/// `\r\r` (2 bytes), and `\n\n` (2 bytes) so incremental chunked streams from heterogeneous HTTP
/// servers split frames consistently without waiting for EOF.
fn find_next_sse_separator(buf: &str) -> Option<(usize, usize)> {
    let bytes = buf.as_bytes();
    let mut i = 0;
    while i + 1 < bytes.len() {
        if bytes[i] == b'\r' && bytes[i + 1] == b'\n' {
            // Standard CRLF-CRLF double newline boundary.
            if i + 3 < bytes.len() && bytes[i + 2] == b'\r' && bytes[i + 3] == b'\n' {
                return Some((i, 4));
            }
            // Mixed boundary: CRLF line ending followed immediately by a bare CR blank line.
            if i + 2 < bytes.len() && bytes[i + 2] == b'\r' {
                return Some((i, 3));
            }
        } else if (bytes[i] == b'\r' && bytes[i + 1] == b'\r')
            || (bytes[i] == b'\n' && bytes[i + 1] == b'\n')
        {
            // Bare CR-CR or LF-LF frame separator.
            return Some((i, 2));
        }
        i += 1;
    }
    None
}

/// Drains all complete SSE event blocks from `buffer`, retaining any incomplete trailing frame.
///
/// Enables incremental streaming across arbitrary TCP chunk splits: partial frames stay in `buffer`
/// until subsequent bytes deliver one of the separators matched by `find_next_sse_separator`.
fn split_complete_sse_blocks(buffer: &mut String) -> Vec<String> {
    let mut blocks = Vec::new();
    while let Some((idx, len)) = find_next_sse_separator(buffer) {
        blocks.push(buffer[..idx].to_string());
        buffer.drain(..idx + len);
    }
    blocks
}

/// Parses a single raw SSE event block into an `SseEvent`, returning `None` if no `data:` lines exist.
///
/// Normalizes `\r\n` and bare `\r` line endings to `\n`, ignores empty and `:` comment lines,
/// strips at most one leading space after `:`, defaults `event` to `"message"`, and joins multiple
/// `data:` lines with `'\n'`.
fn parse_sse_block(block: &str) -> Option<SseEvent> {
    let mut event_name = "message".to_string();
    let mut data_lines = Vec::new();
    // Normalize CRLF and bare CR line endings before splitting fields so mixed-EOL frames parse uniformly.
    let normalized = block.replace("\r\n", "\n").replace('\r', "\n");
    for raw_line in normalized.split('\n') {
        if raw_line.is_empty() || raw_line.starts_with(':') {
            continue;
        }
        let (field, raw_val) = match raw_line.find(':') {
            Some(idx) => (&raw_line[..idx], &raw_line[idx + 1..]),
            None => (raw_line, ""),
        };
        // Per the WHATWG SSE spec, remove a single optional space immediately following ':'.
        let value = raw_val.strip_prefix(' ').unwrap_or(raw_val);
        if field == "event" {
            event_name = if value.is_empty() {
                "message".to_string()
            } else {
                value.to_string()
            };
        } else if field == "data" {
            data_lines.push(value.to_string());
        }
    }
    if data_lines.is_empty() {
        None
    } else {
        Some(SseEvent {
            event: event_name,
            data: data_lines.join("\n"),
        })
    }
}

/// Decodes JSON-RPC message payloads from an SSE event's `data` string.
///
/// Ignores blank payloads, `"[DONE]"` stream-termination markers, and non-JSON text. Top-level JSON
/// arrays (JSON-RPC batches) are flattened into individual `Value` elements in order.
fn parse_sse_json_payloads(data: &str) -> Vec<Value> {
    let trimmed = data.trim();
    if trimmed.is_empty() || trimmed == "[DONE]" {
        return Vec::new();
    }
    let Ok(parsed) = serde_json::from_str::<Value>(trimmed) else {
        return Vec::new();
    };
    if let Some(arr) = parsed.as_array() {
        arr.clone()
    } else {
        vec![parsed]
    }
}

/// Incrementally consumes an HTTP `text/event-stream` response and invokes `on_event` per parsed frame.
///
/// Accumulates raw bytes to avoid corrupting multi-byte UTF-8 characters split across network chunks,
/// extracts complete SSE blocks via `split_complete_sse_blocks`, and flushes any remaining unterminated
/// tail block at EOF by appending a synthetic `"\n\n"` separator. Returns transport errors as `Err(String)`.
async fn consume_sse_stream<F>(res: reqwest::Response, mut on_event: F) -> Result<(), String>
where
    F: FnMut(SseEvent),
{
    let mut stream = res.bytes_stream();
    let mut buf = Vec::<u8>::new();
    let mut text_buf = String::new();
    while let Some(chunk_res) = stream.next().await {
        let chunk = chunk_res.map_err(|e| e.to_string())?;
        buf.extend_from_slice(&chunk);
        // Decode valid UTF-8 prefixes incrementally; replace invalid bytes (error_len == Some)
        // with U+FFFD so malformed bytes never wedge the stream, while keeping incomplete trailing
        // multi-byte sequences (error_len == None) buffered for the next chunk.
        loop {
            match std::str::from_utf8(&buf) {
                Ok(valid) => {
                    text_buf.push_str(valid);
                    buf.clear();
                    break;
                }
                Err(e) => {
                    let valid_up_to = e.valid_up_to();
                    if valid_up_to > 0 {
                        if let Ok(valid) = std::str::from_utf8(&buf[..valid_up_to]) {
                            text_buf.push_str(valid);
                        }
                        buf.drain(..valid_up_to);
                    }
                    if let Some(bad_len) = e.error_len() {
                        text_buf.push('\u{FFFD}');
                        buf.drain(..bad_len);
                    } else {
                        break;
                    }
                }
            }
        }
        for block in split_complete_sse_blocks(&mut text_buf) {
            if let Some(ev) = parse_sse_block(&block) {
                on_event(ev);
            }
        }
    }
    // Flush any trailing incomplete UTF-8 byte sequence lossily once the stream reaches EOF.
    if !buf.is_empty() {
        text_buf.push_str(&String::from_utf8_lossy(&buf));
    }
    // Append a synthetic double-newline so a final SSE event missing a trailing blank line still dispatches.
    if !text_buf.trim().is_empty() {
        for block in split_complete_sse_blocks(&mut format!("{text_buf}\n\n")) {
            if let Some(ev) = parse_sse_block(&block) {
                on_event(ev);
            }
        }
    }
    Ok(())
}

/// Consumes a Streamable HTTP MCP response and invokes `on_payload` for every JSON-RPC payload received.
///
/// Treats HTTP `202 Accepted` and `204 No Content` as valid empty acknowledgements (typical for
/// `notifications/initialized` and other notifications), streams `text/event-stream` responses through
/// `consume_sse_stream`, and otherwise parses single JSON objects or batch arrays from the body.
async fn consume_mcp_http_response<F>(res: reqwest::Response, mut on_payload: F)
where
    F: FnMut(Value),
{
    // HTTP 202 Accepted and 204 No Content signify empty notification/request acceptance per MCP Streamable HTTP.
    if matches!(res.status().as_u16(), 202 | 204) {
        return;
    }
    let ct = res
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    // Dispatch SSE streams frame-by-frame rather than buffering the entire HTTP body.
    if ct.contains("text/event-stream") {
        let _ = consume_sse_stream(res, |ev| {
            for payload in parse_sse_json_payloads(&ev.data) {
                on_payload(payload);
            }
        })
        .await;
        return;
    }
    let Ok(text) = res.text().await else {
        return;
    };
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return;
    }
    if let Ok(parsed) = serde_json::from_str::<Value>(trimmed) {
        if let Some(arr) = parsed.as_array() {
            for item in arr {
                on_payload(item.clone());
            }
        } else {
            on_payload(parsed);
        }
    }
}

/// Converts a sorted `BTreeMap` of HTTP header strings into a `reqwest::header::HeaderMap`,
/// silently ignoring entries whose name or value is not valid HTTP header syntax.
fn to_reqwest_headers(map: &BTreeMap<String, String>) -> HeaderMap {
    let mut hm = HeaderMap::new();
    for (k, v) in map {
        if let (Ok(name), Ok(val)) = (
            HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(v),
        ) {
            hm.insert(name, val);
        }
    }
    hm
}

/// Sanitizes an extra MCP server name into a deterministic tool-namespace prefix.
///
/// Lowercases `name`, preserves ASCII `[a-z0-9_-]`, collapses runs of unsupported characters into a
/// single `'_'`, trims leading/trailing `'_'`, and falls back to `"mcp"` if the result would be empty.
fn sanitize_server_prefix(name: &str) -> String {
    let mut cleaned = String::new();
    let mut last_underscore = true;
    for ch in name.trim().to_ascii_lowercase().chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            cleaned.push(ch);
            last_underscore = false;
        } else if !last_underscore {
            cleaned.push('_');
            last_underscore = true;
        }
    }
    let trimmed = cleaned.trim_matches('_');
    if trimmed.is_empty() {
        "mcp".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Returns `true` when `method` is a fast lifecycle or discovery call (`initialize`,
/// `notifications/initialized`, `ping`, `*/list`, or missing method) so callers use `meta_timeout_ms`
/// instead of the long `call_timeout_ms` tool-execution budget.
fn is_meta_method(method: Option<&str>) -> bool {
    let Some(m) = method else {
        return true;
    };
    m == "initialize" || m == "notifications/initialized" || m == "ping" || m.ends_with("/list")
}

/// Cloneable sender that serializes JSON-RPC frames onto the single stdout writer task.
///
/// Using a single MPSC consumer prevents concurrent response tasks and upstream notification streams
/// from interleaving partial JSON lines on J-Code's stdio pipe.
#[derive(Clone)]
struct OutputWriter {
    /// Unbounded channel transmitting single-line JSON strings to the stdout writer task.
    tx: tokio::sync::mpsc::UnboundedSender<String>,
}

impl OutputWriter {
    /// Serializes `val` as compact single-line JSON and enqueues it for stdout output, ignoring errors.
    fn write_json(&self, val: &Value) {
        if let Ok(s) = serde_json::to_string(val) {
            let _ = self.tx.send(s);
        }
    }

    /// Emits a JSON-RPC 2.0 error response with `code` and `message` when `id` is present and non-null.
    ///
    /// JSON-RPC notifications (omitted or `null` `id`) never receive an error reply.
    fn respond_error(&self, id: Option<&Value>, message: &str, code: i64) {
        let Some(id_val) = id else {
            return;
        };
        if id_val.is_null() {
            return;
        }
        self.write_json(&json!({
            "jsonrpc": "2.0",
            "id": id_val,
            "error": { "code": code, "message": message }
        }));
    }
}

/// Mutable Streamable HTTP session and SSE subscription state for the primary T3 Code MCP endpoint.
#[derive(Default)]
struct PrimaryState {
    /// Active `Mcp-Session-Id` assigned by T3 Code's HTTP server.
    session_id: Option<String>,
    /// Negotiated `MCP-Protocol-Version` (initialized from J-Code's request or `2025-06-18`).
    protocol_version: Option<String>,
    /// Monotonic counter bumped on session reset/re-initialize so stale HTTP responses cannot
    /// overwrite `session_id` or `protocol_version` from a newer session.
    /// Ref: refs/t3code/v0.1.18/apps/server/src/mcp/AcpMcpStdioBridge.ts
    session_generation: u64,
    /// Serialized `(endpoint, headers)` key from `endpoint_session_key` matching the initialized session.
    init_negotiated_key: Option<String>,
    /// Cached `result.capabilities` returned by T3 Code during `initialize` for merging capabilities.
    upstream_capabilities: Option<Value>,
    /// Most recent `BridgeState` snapshot retained for sending `DELETE` headers during teardown.
    last_state: Option<BridgeState>,
    /// Active background `GET` SSE notification stream keyed by `"<endpoint>|<session_id>"`.
    sse_task: Option<(String, tokio::task::JoinHandle<()>)>,
}

impl PrimaryState {
    /// Bumps `session_generation` and clears session-scoped credentials so in-flight responses from
    /// an earlier session cannot clobber a newly initialized session.
    fn bump_session_generation(&mut self) -> u64 {
        self.session_generation = self.session_generation.wrapping_add(1);
        self.session_id = None;
        self.init_negotiated_key = None;
        self.upstream_capabilities = None;
        self.session_generation
    }

    /// Records `session_id` only if `request_generation` still matches the active session.
    fn record_session_id_if_current(&mut self, request_generation: u64, sid: String) -> bool {
        if request_generation == self.session_generation {
            self.session_id = Some(sid);
            true
        } else {
            false
        }
    }

    /// Aborts any active primary `GET` SSE notification task and clears `sse_task`.
    fn stop_sse(&mut self) {
        if let Some((_, handle)) = self.sse_task.take() {
            handle.abort();
        }
    }

    /// Constructs outbound HTTP headers for T3 Code requests from `BridgeState` and active session state.
    ///
    /// Merges configured authorization/tool-exposure/custom headers via `build_t3_headers_map`,
    /// sets `Accept` (and `Content-Type: application/json` when `include_content_type` is `true`),
    /// and attaches `Mcp-Session-Id` and `MCP-Protocol-Version` (`2025-06-18` or negotiated) when known.
    fn build_headers(
        &self,
        state: &BridgeState,
        accept: &str,
        include_content_type: bool,
    ) -> BTreeMap<String, String> {
        let mut headers = build_t3_headers_map(state);
        // Advertise accepted response media types (`application/json, text/event-stream` on POST,
        // `text/event-stream` on GET SSE) per MCP 2025-06-18 Streamable HTTP.
        headers.insert("accept".to_string(), accept.to_string());
        if include_content_type {
            headers.insert("content-type".to_string(), "application/json".to_string());
        }
        if let Some(ref sid) = self.session_id {
            headers.insert("mcp-session-id".to_string(), sid.clone());
        }
        if let Some(ref pv) = self.protocol_version {
            headers.insert("mcp-protocol-version".to_string(), pv.clone());
        }
        headers
    }
}

/// Computes a fingerprint string over `state.endpoint` and merged T3 headers to detect bridge-state changes.
fn endpoint_session_key(state: &BridgeState) -> String {
    serde_json::to_string(&(&state.endpoint, build_t3_headers_map(state))).unwrap_or_default()
}

/// Central runtime coordinating the primary T3 Code HTTP session and multiplexed extra MCP servers.
struct BridgeRuntime {
    /// Shared `reqwest::Client` reused across primary T3 HTTP requests and extra HTTP/SSE upstreams.
    http: reqwest::Client,
    /// Thread-safe JSON-RPC line emitter targeting bridge stdout.
    writer: OutputWriter,
    /// Timeout in milliseconds for metadata/lifecycle RPCs (`MCP_BRIDGE_META_TIMEOUT_MS`, default `30_000`; `0` = 24h).
    meta_timeout_ms: u64,
    /// Timeout in milliseconds for tool calls and other non-meta RPCs (`MCP_BRIDGE_CALL_TIMEOUT_MS`, default `600_000`; `0` = 24h).
    call_timeout_ms: u64,
    /// Serializes session initialization, headers, and teardown for the primary T3 Code HTTP endpoint.
    primary: AsyncMutex<PrimaryState>,
    /// Serializes concurrent `ensure_primary_initialized` handshakes so cold starts and retries
    /// never spawn duplicate T3 MCP sessions.
    primary_init_lock: AsyncMutex<()>,
    /// Active upstream clients for `BridgeState::jcode_extra_mcp_servers`, keyed by lowercase server name.
    extra_clients: AsyncMutex<HashMap<String, Arc<UpstreamClient>>>,
    /// Routing table mapping exposed `<prefix>__<name>` (or `<prefix>__<name>_<n>`) tool names to `(UpstreamClient, original_name)`.
    tool_route_map: Mutex<HashMap<String, (Arc<UpstreamClient>, String)>>,
}

const BASE64_HEADER_PREFIX: &str = "=?base64?";
const BASE64_HEADER_SUFFIX: &str = "?=";

/// Encodes `input` as standard RFC 4648 base64 (avoids adding a dependency for one header helper).
fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((triple >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(triple & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

/// Encodes an MCP 2026-07-28 `Mcp-Name` header value using `=?base64?...?=` when non-ASCII,
/// untrimmed, or colliding with the base64 wrapper prefix/suffix.
// Ref: refs/t3code/main/apps/server/src/mcp/AcpMcpStdioBridge.ts (routingHeaderValue)
fn mcp_routing_header_value(value: &str) -> String {
    let is_plain_ascii = value.bytes().all(|b| (0x20..=0x7e).contains(&b));
    let collides_b64 =
        value.starts_with(BASE64_HEADER_PREFIX) && value.ends_with(BASE64_HEADER_SUFFIX);
    if is_plain_ascii && value.trim() == value && !collides_b64 {
        value.to_string()
    } else {
        format!(
            "{BASE64_HEADER_PREFIX}{}{BASE64_HEADER_SUFFIX}",
            encode_base64(value.as_bytes())
        )
    }
}

/// Extracts MCP 2026-07-28 `mcp-method`, optional `mcp-name`, and `_meta` protocolVersion claim
/// from an outbound JSON-RPC envelope.
// Ref: refs/t3code/main/apps/server/src/mcp/AcpMcpStdioBridge.ts (routingHeadersOf, protocolVersionClaimOf)
fn apply_mcp_2026_envelope_headers(msg: &Value, headers: &mut BTreeMap<String, String>) {
    if let Some(pv) = msg
        .pointer("/params/_meta/io.modelcontextprotocol~1protocolVersion")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        headers.insert("mcp-protocol-version".to_string(), pv.to_string());
    }
    let Some(method) = msg.get("method").and_then(Value::as_str) else {
        return;
    };
    headers.insert("mcp-method".to_string(), method.to_string());
    let target_key = match method {
        "tools/call" | "prompts/get" => Some("name"),
        "resources/read" => Some("uri"),
        _ => None,
    };
    if let Some(key) = target_key
        && let Some(target) = msg
            .get("params")
            .and_then(|p| p.get(key))
            .and_then(Value::as_str)
    {
        headers.insert("mcp-name".to_string(), mcp_routing_header_value(target));
    }
}

impl BridgeRuntime {
    /// Creates a `BridgeRuntime` with a shared `reqwest::Client` and configured meta/call timeouts.
    fn new(writer: OutputWriter, meta_timeout_ms: u64, call_timeout_ms: u64) -> Self {
        let http = reqwest::Client::builder()
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            http,
            writer,
            meta_timeout_ms,
            call_timeout_ms,
            primary: AsyncMutex::new(PrimaryState::default()),
            primary_init_lock: AsyncMutex::new(()),
            extra_clients: AsyncMutex::new(HashMap::new()),
            tool_route_map: Mutex::new(HashMap::new()),
        }
    }

    /// Converts a millisecond timeout `ms` into a `Duration`, mapping `0` to a 24-hour sentinel.
    fn timeout_duration(&self, ms: u64) -> Duration {
        if ms == 0 {
            Duration::from_secs(3600 * 24)
        } else {
            Duration::from_millis(ms)
        }
    }

    /// Sends one JSON-RPC payload via HTTP `POST` to the primary T3 Code MCP endpoint.
    ///
    /// Attaches MCP Streamable HTTP headers (`Accept`, `Content-Type`, `Mcp-Session-Id`,
    /// `MCP-Protocol-Version`, and MCP 2026-07-28 `mcp-method`/`mcp-name`) and records any newly
    /// assigned `Mcp-Session-Id` returned in the HTTP response headers.
    async fn post_to_primary(
        &self,
        state: &BridgeState,
        body_str: &str,
        timeout_ms: u64,
    ) -> Result<reqwest::Response, String> {
        let (mut hdrs, request_generation) = {
            let guard = self.primary.lock().await;
            (
                guard.build_headers(state, "application/json, text/event-stream", true),
                guard.session_generation,
            )
        };
        if let Ok(parsed) = serde_json::from_str::<Value>(body_str) {
            apply_mcp_2026_envelope_headers(&parsed, &mut hdrs);
        }
        let res = self
            .http
            .post(&state.endpoint)
            .headers(to_reqwest_headers(&hdrs))
            .body(body_str.to_string())
            .timeout(self.timeout_duration(timeout_ms))
            .send()
            .await
            .map_err(|e| e.to_string())?;
        // Capture or refresh the T3 Code Streamable HTTP session ID only if this request still
        // belongs to the active session generation.
        if let Some(sid) = res
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let mut guard = self.primary.lock().await;
            guard.record_session_id_if_current(request_generation, sid.to_string());
        }
        Ok(res)
    }

    /// Ensures a background HTTP `GET` SSE listener is running for the active primary T3 session.
    ///
    /// Uses `<endpoint>|<session_id>` as a deduplication key so at most one SSE stream is active per
    /// session. Servers that reject `GET` (such as `405 Method Not Allowed`) or return a non-SSE
    /// `Content-Type` exit the background task silently. Upstream notifications received on this
    /// stream are forwarded to stdout, and `notifications/tools/list_changed` clears `tool_route_map`
    /// so subsequent tool calls/listings pick up updated tools.
    async fn maybe_start_primary_sse(self: &Arc<Self>, state: &BridgeState) {
        if state.endpoint.is_empty() {
            return;
        }
        let mut guard = self.primary.lock().await;
        let Some(sid) = guard.session_id.clone() else {
            return;
        };
        let key = format!("{}|{sid}", state.endpoint);
        if let Some((ref cur_key, ref handle)) = guard.sse_task
            && cur_key == &key
            && !handle.is_finished()
        {
            return;
        }
        guard.stop_sse();
        let hdrs = guard.build_headers(state, "text/event-stream", false);
        let endpoint = state.endpoint.clone();
        let runtime = Arc::clone(self);
        let handle = tokio::spawn(async move {
            let Ok(res) = runtime
                .http
                .get(&endpoint)
                .headers(to_reqwest_headers(&hdrs))
                .send()
                .await
            else {
                return;
            };
            if !res.status().is_success() {
                return;
            }
            let ct = res
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_ascii_lowercase();
            if !ct.contains("text/event-stream") {
                return;
            }
            let _ = consume_sse_stream(res, |ev| {
                for payload in parse_sse_json_payloads(&ev.data) {
                    if let Some(method) = payload.get("method").and_then(|v| v.as_str())
                        && payload.get("id").is_none_or(|v| v.is_null())
                    {
                        if method == "notifications/tools/list_changed"
                            && let Ok(mut map) = runtime.tool_route_map.lock()
                        {
                            map.clear();
                        }
                        runtime.writer.write_json(&payload);
                    }
                }
            })
            .await;
        });
        guard.sse_task = Some((key, handle));
    }

    // Ref: refs/t3code/main/apps/server/src/mcp/AcpMcpStdioBridge.ts (terminate HTTP DELETE)
    /// Terminates the active primary T3 Code Streamable HTTP session cleanly via HTTP `DELETE`.
    ///
    /// Aborts any running `GET` SSE listener, clears cached session credentials under `primary`,
    /// and—if both a `session_id` and non-empty `last_state.endpoint` existed—sends an HTTP `DELETE`
    /// with `Mcp-Session-Id` and `MCP-Protocol-Version` headers (bounded by a 1500 ms timeout so
    /// bridge shutdown on stdin EOF or signal never hangs).
    async fn terminate_primary_session(&self) {
        let req_info = {
            let mut guard = self.primary.lock().await;
            guard.stop_sse();
            let sid = guard.session_id.clone();
            let pv = guard.protocol_version.clone();
            guard.bump_session_generation();
            let st = guard.last_state.clone();
            if let (Some(session_id), Some(state)) = (sid, st)
                && !state.endpoint.is_empty()
            {
                // Include T3 auth/custom headers alongside MCP session headers so T3 Code accepts DELETE.
                let mut hdrs = build_t3_headers_map(&state);
                hdrs.insert("mcp-session-id".to_string(), session_id);
                if let Some(ref pv) = pv {
                    hdrs.insert("mcp-protocol-version".to_string(), pv.clone());
                }
                Some((state.endpoint, hdrs))
            } else {
                None
            }
        };
        if let Some((endpoint, hdrs)) = req_info {
            let _ = self
                .http
                .delete(&endpoint)
                .headers(to_reqwest_headers(&hdrs))
                .timeout(Duration::from_millis(1500))
                .send()
                .await;
        }
    }

    /// Lazily performs the MCP `initialize` / `notifications/initialized` handshake with T3 Code.
    ///
    /// Returns `Ok(())` immediately when `state.endpoint` is empty (extra-server-only mode) or when
    /// `endpoint_session_key(state)` already matches the active session. If endpoint or header config
    /// changed since the previous session, terminates the stale session with HTTP `DELETE` first,
    /// negotiates `protocolVersion` (defaulting to `MCP_PROTOCOL_VERSION_DEFAULT` = `"2025-06-18"`),
    /// caches `capabilities`, sends `notifications/initialized`, and starts the `GET` SSE stream.
    async fn ensure_primary_initialized(
        self: &Arc<Self>,
        state: &BridgeState,
    ) -> Result<(), String> {
        if state.endpoint.is_empty() {
            return Ok(());
        }
        let key = endpoint_session_key(state);
        if self.primary.lock().await.init_negotiated_key.as_deref() == Some(&key) {
            return Ok(());
        }
        let _init_guard = self.primary_init_lock.lock().await;
        let (already_ready, needs_terminate) = {
            let guard = self.primary.lock().await;
            (
                guard.init_negotiated_key.as_deref() == Some(&key),
                guard.session_id.is_some() && guard.init_negotiated_key.as_deref() != Some(&key),
            )
        };
        if already_ready {
            return Ok(());
        }
        if needs_terminate {
            self.terminate_primary_session().await;
        }
        let (pv_hint, init_generation) = {
            let mut guard = self.primary.lock().await;
            guard.stop_sse();
            let generation = guard.bump_session_generation();
            guard.last_state = Some(state.clone());
            let pv = guard
                .protocol_version
                .clone()
                .unwrap_or_else(|| MCP_PROTOCOL_VERSION_DEFAULT.to_string());
            (pv, generation)
        };

        let init_body = json!({
            "jsonrpc": "2.0",
            "id": "__bridge_init__",
            "method": "initialize",
            "params": {
                "protocolVersion": pv_hint,
                "capabilities": {},
                "clientInfo": {
                    "name": "t3code-jcode-acp-mcp-bridge",
                    "version": package_version()
                }
            }
        });
        let res = self
            .post_to_primary(state, &init_body.to_string(), self.meta_timeout_ms)
            .await?;
        if !res.status().is_success() {
            let status = res.status().as_u16();
            let err_text = res.text().await.unwrap_or_default();
            let snippet: String = err_text.chars().take(200).collect();
            return Err(format!("T3 Code MCP initialize HTTP {status}: {snippet}"));
        }

        let mut new_pv: Option<String> = None;
        let mut new_caps: Option<Value> = None;
        consume_mcp_http_response(res, |payload| {
            if let Some(res_obj) = payload.get("result").and_then(|v| v.as_object()) {
                if let Some(pv) = res_obj.get("protocolVersion").and_then(|v| v.as_str()) {
                    new_pv = Some(pv.to_string());
                }
                if let Some(caps) = res_obj.get("capabilities").filter(|v| v.is_object()) {
                    new_caps = Some(caps.clone());
                }
            }
        })
        .await;

        {
            let mut guard = self.primary.lock().await;
            if guard.session_generation == init_generation {
                if let Some(pv) = new_pv {
                    guard.protocol_version = Some(pv);
                }
                if let Some(caps) = new_caps {
                    guard.upstream_capabilities = Some(caps);
                }
                guard.init_negotiated_key = Some(key);
            }
        }

        // Complete the MCP handshake; T3 Code typically acknowledges with HTTP 202/204 empty body.
        let _ = self
            .post_to_primary(
                state,
                r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
                self.meta_timeout_ms,
            )
            .await;

        self.maybe_start_primary_sse(state).await;
        Ok(())
    }

    /// Sends one JSON-RPC message to T3 Code's primary MCP endpoint and collects all response payloads.
    ///
    /// Automatically initializes the session if needed, retries once after re-initializing when an
    /// active session triggers HTTP `400` or `404` (indicating a stale or evicted server session),
    /// refreshes `protocol_version` if returned, and parses JSON or SSE responses (returning empty
    /// `Vec` for HTTP `202`/`204` notifications).
    async fn request_primary(
        self: &Arc<Self>,
        state: &BridgeState,
        msg: &Value,
        timeout_ms: u64,
    ) -> Result<Vec<Value>, String> {
        self.ensure_primary_initialized(state).await?;
        let body_str = serde_json::to_string(msg).map_err(|e| e.to_string())?;
        let mut res = self.post_to_primary(state, &body_str, timeout_ms).await?;
        let has_sid = self.primary.lock().await.session_id.is_some();
        // HTTP 400/404 when a session ID was attached usually means T3 Code expired/restarted the session.
        if !res.status().is_success() && matches!(res.status().as_u16(), 400 | 404) && has_sid {
            drop(res);
            self.primary.lock().await.init_negotiated_key = None;
            self.ensure_primary_initialized(state).await?;
            res = self.post_to_primary(state, &body_str, timeout_ms).await?;
        }
        if !res.status().is_success() {
            let status = res.status().as_u16();
            let err_text = res.text().await.unwrap_or_default();
            let snippet: String = err_text.chars().take(200).collect();
            return Err(format!("T3 Code MCP HTTP {status}: {snippet}"));
        }

        self.maybe_start_primary_sse(state).await;
        let mut payloads = Vec::new();
        let mut updated_pv: Option<String> = None;
        consume_mcp_http_response(res, |payload| {
            if let Some(pv) = payload
                .get("result")
                .and_then(|v| v.get("protocolVersion"))
                .and_then(|v| v.as_str())
            {
                updated_pv = Some(pv.to_string());
            }
            payloads.push(payload);
        })
        .await;
        if let Some(pv) = updated_pv {
            self.primary.lock().await.protocol_version = Some(pv);
        }
        Ok(payloads)
    }

    /// Reconciles live `extra_clients` against `BridgeState::jcode_extra_mcp_servers`.
    ///
    /// Matches servers case-insensitively by name and compares serialized config signatures so
    /// unchanged extra servers stay connected while modified or removed servers are closed cleanly.
    async fn sync_extra_clients(
        self: &Arc<Self>,
        servers: Option<&Vec<ExtraMcpServer>>,
    ) -> Vec<Arc<UpstreamClient>> {
        let list = servers.map(Vec::as_slice).unwrap_or(&[]);
        let mut next_names = HashSet::new();
        let mut active = Vec::new();
        let mut guard = self.extra_clients.lock().await;

        for srv in list {
            if srv.name().is_empty() {
                continue;
            }
            let key = srv.name().to_ascii_lowercase();
            let sig = serde_json::to_string(srv).unwrap_or_default();
            next_names.insert(key.clone());
            if let Some(existing) = guard.get(&key)
                && existing.signature == sig
            {
                active.push(Arc::clone(existing));
                continue;
            }
            if let Some(prev) = guard.remove(&key) {
                prev.close().await;
            }
            let created = Arc::new(UpstreamClient::from_server(
                srv.clone(),
                sig,
                self.http.clone(),
                self.writer.clone(),
                self.meta_timeout_ms,
                self.call_timeout_ms,
            ));
            guard.insert(key, Arc::clone(&created));
            active.push(created);
        }

        let to_remove: Vec<String> = guard
            .keys()
            .filter(|k| !next_names.contains(*k))
            .cloned()
            .collect();
        for key in to_remove {
            if let Some(client) = guard.remove(&key) {
                client.close().await;
            }
        }
        active
    }

    /// Tears down the primary T3 Code session (`DELETE`), closes all extra upstream clients,
    /// and clears the multiplexed tool routing map.
    async fn close_all(&self) {
        self.terminate_primary_session().await;
        let clients: Vec<Arc<UpstreamClient>> = {
            let mut guard = self.extra_clients.lock().await;
            guard.drain().map(|(_, v)| v).collect()
        };
        for c in clients {
            c.close().await;
        }
        if let Ok(mut map) = self.tool_route_map.lock() {
            map.clear();
        }
    }

    /// Serves `tools/list` by combining primary T3 Code tools with multiplexed extra-server tools.
    ///
    /// Queries the primary T3 endpoint first (forwarding any interleaved notifications and returning
    /// upstream errors directly). When `extra_clients` is non-empty and the request has no pagination
    /// `cursor`, fetches tools from all extra servers concurrently, namespaces each extra tool as
    /// `<prefix>__<name>` (appending `_2`, `_3`, ... on collision), prefixes descriptions with
    /// `[<server_name>]`, and refreshes `tool_route_map` for subsequent `tools/call` dispatch.
    /// Paginated (`cursor`) listings return only primary tools to preserve upstream cursor semantics.
    async fn list_tools_with_multiplex(
        self: &Arc<Self>,
        state: &BridgeState,
        msg: &Value,
    ) -> Result<Value, String> {
        let extra_clients = self
            .sync_extra_clients(state.jcode_extra_mcp_servers.as_ref())
            .await;
        let msg_id = msg.get("id").cloned().unwrap_or(Value::Null);
        let mut primary_result = json!({ "tools": [] });
        let mut primary_tools: Vec<Value> = Vec::new();

        if !state.endpoint.is_empty() {
            let payloads = self
                .request_primary(state, msg, self.meta_timeout_ms)
                .await?;
            let primary_response = payloads
                .iter()
                .find(|p| p.get("id") == Some(&msg_id))
                .or_else(|| payloads.last())
                .cloned()
                .ok_or_else(|| {
                    "T3 Code MCP returned an empty response to tools/list.".to_string()
                })?;
            for p in &payloads {
                if p != &primary_response
                    && p.get("method").is_some()
                    && p.get("id").is_none_or(|v| v.is_null())
                {
                    self.writer.write_json(p);
                }
            }
            if let Some(err) = primary_response.get("error") {
                return Ok(json!({ "jsonrpc": "2.0", "id": msg_id, "error": err }));
            }
            if let Some(res_obj) = primary_response.get("result") {
                primary_result = res_obj.clone();
                if let Some(tools) = res_obj.get("tools").and_then(|v| v.as_array()) {
                    primary_tools = tools.clone();
                }
            }
        }

        // Preserve upstream pagination cursors by passing paginated requests through without extra merging.
        let has_cursor = msg
            .get("params")
            .and_then(|p| p.get("cursor"))
            .is_some_and(|c| c.is_string());

        // Inject synthetic `ask_question` tool when the ACP proxy advertised a live T3 Code
        // `elicitation/create` relay endpoint, unless T3 Code already provides one natively.
        let elicitation_ready = state
            .elicitation_endpoint
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
            && state
                .elicitation_token
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty());
        if !has_cursor
            && elicitation_ready
            && !primary_tools
                .iter()
                .any(|t| t.get("name").and_then(|v| v.as_str()) == Some(ASK_QUESTION_TOOL_NAME))
        {
            primary_tools.push(ask_question_tool_definition());
        }

        if extra_clients.is_empty() || has_cursor {
            if let Some(obj) = primary_result.as_object_mut() {
                obj.insert("tools".to_string(), Value::Array(primary_tools));
            }
            return Ok(json!({ "jsonrpc": "2.0", "id": msg_id, "result": primary_result }));
        }

        let mut used_names: HashSet<String> = primary_tools
            .iter()
            .filter_map(|t| t.get("name").and_then(|v| v.as_str()).map(str::to_string))
            .collect();
        let mut new_route_map = HashMap::new();
        let mut extra_tools = Vec::new();

        let futs = extra_clients.iter().map(|c| {
            let client = Arc::clone(c);
            async move { (Arc::clone(&client), client.list_tools().await) }
        });
        let settled = futures_util::future::join_all(futs).await;

        for (client, res) in settled {
            // Skip unreachable extra servers so one broken upstream never hides T3 or healthy tools.
            let Ok(tools) = res else {
                continue;
            };
            let prefix = sanitize_server_prefix(&client.server_name);
            for tool in tools {
                let Some(tool_name) = tool
                    .get("name")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                // Namespace extra tools as `<prefix>__<name>`, disambiguating duplicates with `_2`, `_3`, ...
                let base_name = format!("{prefix}__{tool_name}");
                let mut exposed_name = base_name.clone();
                let mut suffix = 2usize;
                while used_names.contains(&exposed_name) {
                    exposed_name = format!("{base_name}_{suffix}");
                    suffix += 1;
                }
                used_names.insert(exposed_name.clone());
                new_route_map.insert(
                    exposed_name.clone(),
                    (Arc::clone(&client), tool_name.to_string()),
                );
                let mut rewritten = tool.clone();
                if let Some(obj) = rewritten.as_object_mut() {
                    obj.insert("name".to_string(), Value::String(exposed_name));
                    let desc = obj
                        .get("description")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                        .map(|d| format!("[{}] {d}", client.server_name))
                        .unwrap_or_else(|| format!("[{}]", client.server_name));
                    obj.insert("description".to_string(), Value::String(desc));
                }
                extra_tools.push(rewritten);
            }
        }

        if let Ok(mut guard) = self.tool_route_map.lock() {
            *guard = new_route_map;
        }

        let mut all_tools = primary_tools;
        all_tools.extend(extra_tools);
        if let Some(obj) = primary_result.as_object_mut() {
            obj.insert("tools".to_string(), Value::Array(all_tools));
        }

        Ok(json!({ "jsonrpc": "2.0", "id": msg_id, "result": primary_result }))
    }

    /// Lazily populates `tool_route_map` from extra MCP servers without calling T3 Code's primary endpoint.
    ///
    /// Invoked when `tools/call` receives a `<prefix>__<name>` tool while `tool_route_map` is empty
    /// (for example after `notifications/tools/list_changed` invalidated the map or before `tools/list`).
    async fn refresh_extra_routes_only(self: &Arc<Self>, state: &BridgeState) {
        let extra_clients = self
            .sync_extra_clients(state.jcode_extra_mcp_servers.as_ref())
            .await;
        if extra_clients.is_empty() {
            return;
        }
        let futs = extra_clients.iter().map(|c| {
            let client = Arc::clone(c);
            async move { (Arc::clone(&client), client.list_tools().await) }
        });
        let settled = futures_util::future::join_all(futs).await;
        if let Ok(mut map) = self.tool_route_map.lock() {
            for (client, res) in settled {
                let Ok(tools) = res else {
                    continue;
                };
                let prefix = sanitize_server_prefix(&client.server_name);
                for tool in tools {
                    let Some(tool_name) = tool
                        .get("name")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                    else {
                        continue;
                    };
                    let candidate = format!("{prefix}__{tool_name}");
                    map.entry(candidate)
                        .or_insert_with(|| (Arc::clone(&client), tool_name.to_string()));
                }
            }
        }
    }

    /// Dispatches one JSON-RPC line from J-Code stdio (local lifecycle, tool routing, or primary HTTP forward).
    ///
    /// Routing behavior:
    /// - Malformed JSON lines emit a JSON-RPC `-32700` Parse error (`"id": null`) and keep the bridge alive.
    /// - `initialize`, `notifications/initialized`, `ping`, and `shutdown` are handled locally without
    ///   requiring an active `BridgeState` (`ping`/`shutdown` reply `{}` only when `id` is non-null).
    /// - Missing bridge state returns `-32001` for all other requests.
    /// - `tools/list` and `<prefix>__<name>` `tools/call` multiplex across primary T3 and extra servers;
    ///   unrouted `tools/call`, `resources/*`, `prompts/*`, and all other MCP methods forward directly to
    ///   the primary T3 endpoint (or return `-32001` when `state.endpoint` is empty, `-32603` on error).
    async fn handle_message(self: &Arc<Self>, line: &str, state_path: &std::path::Path) {
        // Emit JSON-RPC -32700 Parse error and keep the stdin loop alive when a line is invalid JSON.
        let Ok(msg) = serde_json::from_str::<Value>(line) else {
            self.writer.write_json(&json!({
                "jsonrpc": "2.0",
                "id": Value::Null,
                "error": { "code": -32700, "message": "Parse error" }
            }));
            return;
        };
        let id = msg.get("id").cloned();
        let method = msg.get("method").and_then(|v| v.as_str()).unwrap_or("");

        if method == "initialize" {
            let requested_version = msg
                .get("params")
                .and_then(|p| p.get("protocolVersion"))
                .and_then(|v| v.as_str())
                .unwrap_or(MCP_PROTOCOL_VERSION_DEFAULT)
                .to_string();
            {
                let mut guard = self.primary.lock().await;
                guard.protocol_version = Some(requested_version.clone());
                // Clear cached primary session on re-initialize so stale `mcp-session-id` is never reused.
                // Ref: refs/t3code/v0.1.18/apps/server/src/mcp/AcpMcpStdioBridge.ts
                guard.bump_session_generation();
            }
            if let Some(state) = read_bridge_state_from_path(state_path)
                && !state.endpoint.is_empty()
            {
                let _ = self.ensure_primary_initialized(&state).await;
            }
            let (pv, upstream_caps) = {
                let g = self.primary.lock().await;
                (
                    g.protocol_version.clone().unwrap_or(requested_version),
                    g.upstream_capabilities.clone(),
                )
            };
            let mut base_caps = upstream_caps
                .and_then(|v| v.as_object().cloned())
                .unwrap_or_default();
            let mut tools_cap = base_caps
                .get("tools")
                .and_then(|v| v.as_object().cloned())
                .unwrap_or_default();
            tools_cap.insert("listChanged".to_string(), Value::Bool(true));
            base_caps.insert("tools".to_string(), Value::Object(tools_cap));

            self.writer.write_json(&json!({
                "jsonrpc": "2.0",
                "id": id.unwrap_or(Value::Null),
                "result": {
                    "protocolVersion": pv,
                    "capabilities": Value::Object(base_caps),
                    "serverInfo": {
                        "name": "t3-code",
                        "version": package_version()
                    }
                }
            }));
            return;
        }

        // Ref: refs/jcode/master/crates/jcode-base/src/mcp/client.rs (McpClient::shutdown sends `shutdown` notification)
        // Handle `notifications/initialized`, `ping`, and `shutdown` locally without HTTP forwarding;
        // notifications without an id stay silent while requests with a non-null id receive `{}`.
        if method == "notifications/initialized" || method == "ping" || method == "shutdown" {
            if (method == "ping" || method == "shutdown")
                && let Some(ref id_val) = id
                && !id_val.is_null()
            {
                self.writer.write_json(&json!({
                    "jsonrpc": "2.0",
                    "id": id_val,
                    "result": {}
                }));
            }
            return;
        }

        let Some(state) = read_bridge_state_from_path(state_path) else {
            self.writer.respond_error(
                id.as_ref(),
                "T3 Code MCP bridge is inactive (no active T3 Code ACP session).",
                -32001,
            );
            return;
        };

        let result: Result<(), String> = async {
            if method == "tools/list" {
                let resp = self.list_tools_with_multiplex(&state, &msg).await?;
                self.writer.write_json(&resp);
                return Ok(());
            }

            if method == "tools/call" {
                let requested_name = msg
                    .get("params")
                    .and_then(|p| p.get("name"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if requested_name == ASK_QUESTION_TOOL_NAME
                    && let (Some(elicit_endpoint), Some(elicit_token)) = (
                        state
                            .elicitation_endpoint
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty()),
                        state
                            .elicitation_token
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty()),
                    )
                {
                    let args = msg
                        .get("params")
                        .and_then(|p| p.get("arguments"))
                        .cloned()
                        .unwrap_or_else(|| json!({}));
                    let (elicit_params, field_metas) =
                        match build_ask_question_elicitation_params(&args) {
                            Ok(v) => v,
                            Err(validation_err) => {
                                self.writer.write_json(&json!({
                                    "jsonrpc": "2.0",
                                    "id": id.clone().unwrap_or(Value::Null),
                                    "result": {
                                        "content": [
                                            { "type": "text", "text": validation_err }
                                        ],
                                        "isError": true
                                    }
                                }));
                                return Ok(());
                            }
                        };
                    let timeout_ms = if self.call_timeout_ms == 0 {
                        86_400_000
                    } else {
                        self.call_timeout_ms
                    };
                    let acp_result = send_elicitation_request_async(
                        elicit_endpoint,
                        elicit_token,
                        elicit_params,
                        timeout_ms,
                    )
                    .await?;
                    let formatted = format_ask_question_tool_result(&acp_result, &field_metas);
                    self.writer.write_json(&json!({
                        "jsonrpc": "2.0",
                        "id": id.clone().unwrap_or(Value::Null),
                        "result": formatted
                    }));
                    return Ok(());
                }
                let route_empty = self
                    .tool_route_map
                    .lock()
                    .map(|m| m.is_empty() && !m.contains_key(requested_name))
                    .unwrap_or(false);
                if !requested_name.is_empty()
                    && route_empty
                    && requested_name.contains("__")
                    && state
                        .jcode_extra_mcp_servers
                        .as_ref()
                        .is_some_and(|v| !v.is_empty())
                {
                    self.refresh_extra_routes_only(&state).await;
                }
                let route = if !requested_name.is_empty() {
                    self.tool_route_map
                        .lock()
                        .ok()
                        .and_then(|m| m.get(requested_name).cloned())
                } else {
                    None
                };
                // Prefixed extra tool matched in `tool_route_map`: dispatch to that UpstreamClient
                // with the stripped original tool name and restore J-Code's JSON-RPC request id.
                if let Some((client, original_name)) = route {
                    let args = msg
                        .get("params")
                        .and_then(|p| p.get("arguments"))
                        .cloned()
                        .unwrap_or_else(|| json!({}));
                    let mut extra_resp = client.call_tool(&original_name, args).await?;
                    if let Some(obj) = extra_resp.as_object_mut() {
                        obj.insert("id".to_string(), id.clone().unwrap_or(Value::Null));
                    }
                    self.writer.write_json(&extra_resp);
                    return Ok(());
                }
            }

            if state.endpoint.is_empty() {
                self.writer.respond_error(
                    id.as_ref(),
                    "T3 Code MCP endpoint is unavailable for this method.",
                    -32001,
                );
                return Ok(());
            }

            // Primary tools/call plus resources/*, prompts/*, and all other non-tool MCP methods
            // forward directly to T3 Code's primary Streamable HTTP server.
            let timeout_ms = if is_meta_method(Some(method)) {
                self.meta_timeout_ms
            } else {
                self.call_timeout_ms
            };
            let payloads = self.request_primary(&state, &msg, timeout_ms).await?;
            for p in payloads {
                self.writer.write_json(&p);
            }
            Ok(())
        }
        .await;

        if let Err(err) = result {
            self.writer.respond_error(
                id.as_ref(),
                &format!("T3 Code MCP bridge error: {err}"),
                -32603,
            );
        }
    }
}

/// Transport-agnostic client managing one extra MCP server (`Http`, `Sse`, or `Stdio`)
/// configured in `BridgeState::jcode_extra_mcp_servers`.
struct UpstreamClient {
    /// Configured display name of the upstream server (used for prefixing tools and error messages).
    server_name: String,
    /// Serialized `ExtraMcpServer` JSON used by `sync_extra_clients` to detect configuration edits.
    signature: String,
    /// Shared HTTP client for Streamable HTTP and legacy SSE upstreams.
    http: reqwest::Client,
    /// Bridge stdout writer used to forward server-initiated JSON-RPC notifications to J-Code.
    writer: OutputWriter,
    /// Timeout in milliseconds for `initialize`, `tools/list`, and SSE endpoint discovery.
    meta_timeout_ms: u64,
    /// Timeout in milliseconds for `tools/call` executions.
    call_timeout_ms: u64,
    /// Active transport backend (`Http`, `Sse`, or `Stdio`) and its mutable connection state.
    kind: UpstreamKind,
    /// Serializes concurrent `*_ensure_initialized` handshakes for this upstream client.
    init_lock: AsyncMutex<()>,
    /// Monotonic counter generating unique string JSON-RPC IDs (`<prefix>_<seq>`) per request.
    req_seq: AtomicU64,
}

/// Process launch configuration and runtime state for a child-process stdio extra MCP server.
struct StdioUpstreamConfig {
    /// Executable command or binary path to spawn.
    command: String,
    /// Command-line arguments passed to the child MCP server.
    args: Vec<String>,
    /// Additional environment variables injected into the child process.
    env: BTreeMap<String, String>,
    /// Mutable child process handle, stdin pipe, stdout reader task, and pending request map.
    state: AsyncMutex<UpstreamStdioState>,
}

/// Transport variant and connection state for an extra `UpstreamClient`.
enum UpstreamKind {
    /// Streamable HTTP MCP endpoint (`POST` JSON-RPC with optional SSE/JSON responses).
    Http {
        /// Base Streamable HTTP endpoint URL.
        url: String,
        /// Custom static HTTP headers (such as `Authorization` from T3 MCP Gateway or user config).
        headers: BTreeMap<String, String>,
        /// Mutable session ID, negotiated protocol version, and initialization flag.
        state: AsyncMutex<UpstreamHttpState>,
    },
    /// Legacy HTTP+SSE MCP server (`GET` event stream emitting an `endpoint` URL for `POST` RPCs).
    Sse {
        /// Initial SSE stream `GET` URL.
        url: String,
        /// Custom static HTTP headers applied to both the `GET` stream and `POST` calls.
        headers: BTreeMap<String, String>,
        /// Mutable `post_endpoint`, background SSE reader task, and pending RPC map.
        state: AsyncMutex<UpstreamSseState>,
    },
    /// Local child process speaking newline-delimited JSON-RPC over stdin/stdout.
    Stdio(Box<StdioUpstreamConfig>),
}

/// Session state for a Streamable HTTP extra MCP server.
#[derive(Default)]
struct UpstreamHttpState {
    /// Upstream `Mcp-Session-Id` captured from server HTTP response headers.
    session_id: Option<String>,
    /// Negotiated `MCP-Protocol-Version` (defaults to `MCP_PROTOCOL_VERSION_DEFAULT` = `"2025-06-18"`).
    protocol_version: String,
    /// Whether `initialize` and `notifications/initialized` have completed for the current session.
    initialized: bool,
}

/// Shared correlation table mapping string JSON-RPC request IDs to `oneshot` response waiters.
///
/// Used by asynchronous transports (`Sse` and `Stdio`) where replies arrive on a background reader
/// task rather than directly on the write/POST path.
type PendingMap = Arc<Mutex<HashMap<String, oneshot::Sender<Result<Value, String>>>>>;

/// Runtime connection state for a legacy HTTP+SSE extra MCP server.
struct UpstreamSseState {
    /// Resolved RPC `POST` URL announced by the server's initial SSE `endpoint` event.
    post_endpoint: Option<String>,
    /// Whether the SSE stream connected, received `endpoint`, and finished `initialize`.
    initialized: bool,
    /// In-flight JSON-RPC requests awaiting responses on the SSE stream or inline `POST` body.
    pending: PendingMap,
    /// Background Tokio task consuming the server's `GET` SSE stream.
    task: Option<tokio::task::JoinHandle<()>>,
}

/// Runtime process handles and RPC correlation state for a child stdio extra MCP server.
struct UpstreamStdioState {
    /// Spawned child process handle (killed on restart or `close`).
    child: Option<Child>,
    /// Write half of the child's stdin pipe for sending newline-delimited JSON-RPC requests.
    stdin: Option<ChildStdin>,
    /// Whether `initialize` and `notifications/initialized` completed for the current child process.
    initialized: bool,
    /// In-flight JSON-RPC requests awaiting matching `id` lines from the child's stdout.
    pending: PendingMap,
    /// Background Tokio task reading newline-delimited JSON-RPC lines from child stdout.
    reader_task: Option<tokio::task::JoinHandle<()>>,
}

/// Drains `pending` and delivers `Err(reason)` to all callers awaiting an SSE or stdio reply.
///
/// Called when an upstream stream closes, restarts, or exits so callers fail fast instead of
/// hanging until their request timeout expires.
fn reject_all_pending(pending: &PendingMap, reason: &str) {
    if let Ok(mut guard) = pending.lock() {
        for (_, tx) in guard.drain() {
            let _ = tx.send(Err(reason.to_string()));
        }
    }
}

/// Delivers an inbound JSON-RPC response `msg` to the matching waiter in `pending`.
///
/// Matches solely on string `"id"` values (produced by `UpstreamClient::next_id`), silently
/// ignoring unmatched or non-string IDs.
fn resolve_pending_msg(pending: &PendingMap, msg: Value) {
    let Some(id_str) = msg.get("id").and_then(|v| v.as_str()) else {
        return;
    };
    if let Ok(mut guard) = pending.lock()
        && let Some(tx) = guard.remove(id_str)
    {
        let _ = tx.send(Ok(msg));
    }
}

impl UpstreamClient {
    /// Constructs an uninitialized `UpstreamClient` from an `ExtraMcpServer` definition.
    ///
    /// Preserves `signature` for config-change detection by `sync_extra_clients` and initializes
    /// Streamable HTTP `protocol_version` to `MCP_PROTOCOL_VERSION_DEFAULT` (`"2025-06-18"`).
    fn from_server(
        srv: ExtraMcpServer,
        signature: String,
        http: reqwest::Client,
        writer: OutputWriter,
        meta_timeout_ms: u64,
        call_timeout_ms: u64,
    ) -> Self {
        let server_name = srv.name().to_string();
        let kind = match srv {
            ExtraMcpServer::Http { url, headers, .. } => UpstreamKind::Http {
                url,
                headers,
                state: AsyncMutex::new(UpstreamHttpState {
                    session_id: None,
                    protocol_version: MCP_PROTOCOL_VERSION_DEFAULT.to_string(),
                    initialized: false,
                }),
            },
            ExtraMcpServer::Sse { url, headers, .. } => UpstreamKind::Sse {
                url,
                headers,
                state: AsyncMutex::new(UpstreamSseState {
                    post_endpoint: None,
                    initialized: false,
                    pending: Arc::new(Mutex::new(HashMap::new())),
                    task: None,
                }),
            },
            ExtraMcpServer::Stdio {
                command, args, env, ..
            } => UpstreamKind::Stdio(Box::new(StdioUpstreamConfig {
                command,
                args,
                env,
                state: AsyncMutex::new(UpstreamStdioState {
                    child: None,
                    stdin: None,
                    initialized: false,
                    pending: Arc::new(Mutex::new(HashMap::new())),
                    reader_task: None,
                }),
            })),
        };
        Self {
            server_name,
            signature,
            http,
            writer,
            meta_timeout_ms,
            call_timeout_ms,
            kind,
            init_lock: AsyncMutex::new(()),
            req_seq: AtomicU64::new(0),
        }
    }

    /// Generates a unique string JSON-RPC request ID formatted as `"<prefix>_<seq>"`.
    fn next_id(&self, prefix: &str) -> String {
        let n = self.req_seq.fetch_add(1, Ordering::Relaxed) + 1;
        format!("{prefix}_{n}")
    }

    /// Converts a millisecond timeout `ms` into a `Duration`, mapping `0` to a 24-hour sentinel.
    fn timeout_dur(ms: u64) -> Duration {
        if ms == 0 {
            Duration::from_secs(3600 * 24)
        } else {
            Duration::from_millis(ms)
        }
    }

    /// Queries `tools/list` on this extra server (using `meta_timeout_ms`) and returns its tool array.
    async fn list_tools(&self) -> Result<Vec<Value>, String> {
        let resp = match &self.kind {
            UpstreamKind::Http {
                url,
                headers,
                state,
            } => {
                self.http_send_request(
                    url,
                    headers,
                    state,
                    "tools/list",
                    json!({}),
                    self.meta_timeout_ms,
                )
                .await?
            }
            UpstreamKind::Sse {
                url,
                headers,
                state,
            } => {
                self.sse_send_request(
                    url,
                    headers,
                    state,
                    "tools/list",
                    json!({}),
                    self.meta_timeout_ms,
                )
                .await?
            }
            UpstreamKind::Stdio(cfg) => {
                self.stdio_send_request(cfg, "tools/list", json!({}), self.meta_timeout_ms)
                    .await?
            }
        };
        if let Some(err) = resp.get("error") {
            let msg = err
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("tools/list error");
            return Err(msg.to_string());
        }
        Ok(resp
            .get("result")
            .and_then(|r| r.get("tools"))
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default())
    }

    /// Executes `tools/call` on this extra server using the unprefixed `tool_name` and `call_timeout_ms`.
    async fn call_tool(&self, tool_name: &str, args: Value) -> Result<Value, String> {
        let params = json!({ "name": tool_name, "arguments": args });
        match &self.kind {
            UpstreamKind::Http {
                url,
                headers,
                state,
            } => {
                self.http_send_request(
                    url,
                    headers,
                    state,
                    "tools/call",
                    params,
                    self.call_timeout_ms,
                )
                .await
            }
            UpstreamKind::Sse {
                url,
                headers,
                state,
            } => {
                self.sse_send_request(
                    url,
                    headers,
                    state,
                    "tools/call",
                    params,
                    self.call_timeout_ms,
                )
                .await
            }
            UpstreamKind::Stdio(cfg) => {
                self.stdio_send_request(cfg, "tools/call", params, self.call_timeout_ms)
                    .await
            }
        }
    }

    /// Closes this upstream transport cleanly, aborting background tasks, killing child processes,
    /// and rejecting any pending `PendingMap` waiters.
    async fn close(&self) {
        match &self.kind {
            UpstreamKind::Http {
                url,
                headers,
                state,
            } => {
                let (sid, pv) = {
                    let mut g = state.lock().await;
                    g.initialized = false;
                    (g.session_id.take(), g.protocol_version.clone())
                };
                if let Some(session_id) = sid {
                    let mut hdrs = headers.clone();
                    hdrs.insert("mcp-session-id".to_string(), session_id);
                    if !pv.is_empty() {
                        hdrs.insert("mcp-protocol-version".to_string(), pv);
                    }
                    let _ = self
                        .http
                        .delete(url)
                        .headers(to_reqwest_headers(&hdrs))
                        .timeout(Duration::from_millis(1500))
                        .send()
                        .await;
                }
            }
            UpstreamKind::Sse { state, .. } => {
                let mut g = state.lock().await;
                g.initialized = false;
                g.post_endpoint = None;
                if let Some(t) = g.task.take() {
                    t.abort();
                }
                reject_all_pending(
                    &g.pending,
                    &format!("SSE client \"{}\" closed", self.server_name),
                );
            }
            UpstreamKind::Stdio(cfg) => {
                let mut g = cfg.state.lock().await;
                g.initialized = false;
                g.stdin = None;
                if let Some(t) = g.reader_task.take() {
                    t.abort();
                }
                if let Some(mut ch) = g.child.take() {
                    let _ = ch.kill().await;
                }
                reject_all_pending(
                    &g.pending,
                    &format!("Stdio client \"{}\" closed", self.server_name),
                );
            }
        }
    }

    /// Sends an HTTP `POST` JSON-RPC message to a Streamable HTTP extra server.
    ///
    /// Attaches `Content-Type: application/json`, `Accept: application/json, text/event-stream`,
    /// `Mcp-Session-Id` (when set), and `MCP-Protocol-Version` headers, and saves any updated
    /// `Mcp-Session-Id` header returned by the upstream server.
    async fn http_post(
        &self,
        url: &str,
        base_headers: &BTreeMap<String, String>,
        state: &AsyncMutex<UpstreamHttpState>,
        body: &Value,
        timeout_ms: u64,
    ) -> Result<reqwest::Response, String> {
        let mut hdrs = base_headers.clone();
        hdrs.insert("content-type".to_string(), "application/json".to_string());
        hdrs.insert(
            "accept".to_string(),
            "application/json, text/event-stream".to_string(),
        );
        {
            let g = state.lock().await;
            if let Some(ref sid) = g.session_id {
                hdrs.insert("mcp-session-id".to_string(), sid.clone());
            }
            if !g.protocol_version.is_empty() {
                hdrs.insert(
                    "mcp-protocol-version".to_string(),
                    g.protocol_version.clone(),
                );
            }
        }
        let res = self
            .http
            .post(url)
            .headers(to_reqwest_headers(&hdrs))
            .json(body)
            .timeout(Self::timeout_dur(timeout_ms))
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if let Some(sid) = res
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            state.lock().await.session_id = Some(sid.to_string());
        }
        Ok(res)
    }

    /// Ensures a Streamable HTTP extra server has completed `initialize` and `notifications/initialized`.
    ///
    /// Adopts the upstream `protocolVersion` if returned, ignores the HTTP `202`/`204` acknowledgement
    /// on `notifications/initialized`, and marks `state.initialized = true`.
    async fn http_ensure_initialized(
        &self,
        url: &str,
        headers: &BTreeMap<String, String>,
        state: &AsyncMutex<UpstreamHttpState>,
    ) -> Result<(), String> {
        if state.lock().await.initialized {
            return Ok(());
        }
        let _init_guard = self.init_lock.lock().await;
        let pv = {
            let mut g = state.lock().await;
            if g.initialized {
                return Ok(());
            }
            g.session_id = None;
            g.protocol_version.clone()
        };
        let init_id = self.next_id("extra_init");
        let res = self
            .http_post(
                url,
                headers,
                state,
                &json!({
                    "jsonrpc": "2.0",
                    "id": init_id,
                    "method": "initialize",
                    "params": {
                        "protocolVersion": pv,
                        "capabilities": {},
                        "clientInfo": {
                            "name": "t3code-jcode-acp-mcp-bridge",
                            "version": package_version()
                        }
                    }
                }),
                self.meta_timeout_ms,
            )
            .await?;
        if !res.status().is_success() {
            let status = res.status().as_u16();
            let err_text = res.text().await.unwrap_or_default();
            let snippet: String = err_text.chars().take(200).collect();
            return Err(format!("HTTP {status}: {snippet}"));
        }
        let mut new_pv: Option<String> = None;
        consume_mcp_http_response(res, |p| {
            if let Some(v) = p
                .get("result")
                .and_then(|r| r.get("protocolVersion"))
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
            {
                new_pv = Some(v.to_string());
            }
        })
        .await;
        if let Some(pv_val) = new_pv {
            state.lock().await.protocol_version = pv_val;
        }
        let _ = self
            .http_post(
                url,
                headers,
                state,
                &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
                self.meta_timeout_ms,
            )
            .await;
        state.lock().await.initialized = true;
        Ok(())
    }

    /// Sends one JSON-RPC request to a Streamable HTTP extra server and returns the matching response.
    ///
    /// Re-initializes and retries once when an active session returns HTTP `400` or `404`, forwards
    /// any interleaved server notifications to J-Code stdout, and returns an error if the HTTP response
    /// carries no payload matching the generated string request ID.
    async fn http_send_request(
        &self,
        url: &str,
        headers: &BTreeMap<String, String>,
        state: &AsyncMutex<UpstreamHttpState>,
        method: &str,
        params: Value,
        timeout_ms: u64,
    ) -> Result<Value, String> {
        self.http_ensure_initialized(url, headers, state).await?;
        let id = self.next_id("extra");
        let body = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        let mut res = self
            .http_post(url, headers, state, &body, timeout_ms)
            .await?;
        let has_sid = state.lock().await.session_id.is_some();
        // Retry once after re-initializing if an active session ID was rejected with HTTP 400/404.
        if !res.status().is_success() && matches!(res.status().as_u16(), 400 | 404) && has_sid {
            drop(res);
            state.lock().await.initialized = false;
            self.http_ensure_initialized(url, headers, state).await?;
            res = self
                .http_post(url, headers, state, &body, timeout_ms)
                .await?;
        }
        if !res.status().is_success() {
            let status = res.status().as_u16();
            let err_text = res.text().await.unwrap_or_default();
            let snippet: String = err_text.chars().take(200).collect();
            return Err(format!("HTTP {status}: {snippet}"));
        }
        let mut matched: Option<Value> = None;
        consume_mcp_http_response(res, |payload| {
            if payload.get("id").and_then(|v| v.as_str()) == Some(id.as_str()) {
                matched = Some(payload);
            } else if payload.get("method").is_some()
                && payload.get("id").is_none_or(|v| v.is_null())
            {
                self.writer.write_json(&payload);
            }
        })
        .await;
        matched.ok_or_else(|| {
            format!(
                "Empty response from HTTP MCP server \"{}\"",
                self.server_name
            )
        })
    }

    /// Connects and initializes a legacy HTTP+SSE extra MCP server, returning `(post_endpoint, pending)`.
    ///
    /// Opens the `GET` stream with `Accept: text/event-stream`, waits up to `meta_timeout_ms` for the
    /// server's SSE `endpoint` event (resolving relative paths against `url`), spawns the background
    /// reader task to route responses into `pending` and notifications to stdout, and completes the
    /// `initialize` / `notifications/initialized` handshake over `post_endpoint`.
    async fn sse_ensure_initialized(
        &self,
        url: &str,
        headers: &BTreeMap<String, String>,
        state: &AsyncMutex<UpstreamSseState>,
    ) -> Result<(String, PendingMap), String> {
        {
            let guard = state.lock().await;
            if guard.initialized
                && let Some(ref ep) = guard.post_endpoint
                && guard.task.as_ref().is_some_and(|t| !t.is_finished())
            {
                return Ok((ep.clone(), Arc::clone(&guard.pending)));
            }
        }
        let _init_guard = self.init_lock.lock().await;
        let mut guard = state.lock().await;
        if guard.initialized
            && let Some(ref ep) = guard.post_endpoint
            && guard.task.as_ref().is_some_and(|t| !t.is_finished())
        {
            return Ok((ep.clone(), Arc::clone(&guard.pending)));
        }

        if let Some(t) = guard.task.take() {
            t.abort();
        }
        guard.initialized = false;
        guard.post_endpoint = None;
        reject_all_pending(
            &guard.pending,
            &format!("SSE stream reset for \"{}\"", self.server_name),
        );

        let mut req_hdrs = headers.clone();
        req_hdrs.insert("accept".to_string(), "text/event-stream".to_string());
        let res = self
            .http
            .get(url)
            .headers(to_reqwest_headers(&req_hdrs))
            .timeout(Self::timeout_dur(self.meta_timeout_ms))
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !res.status().is_success() {
            let status = res.status().as_u16();
            let err_text = res.text().await.unwrap_or_default();
            let snippet: String = err_text.chars().take(200).collect();
            return Err(format!("SSE connect HTTP {status}: {snippet}"));
        }

        let (ep_tx, ep_rx) = oneshot::channel::<Result<String, String>>();
        let ep_tx_opt = Arc::new(Mutex::new(Some(ep_tx)));
        let base_url = url.to_string();
        let pending = Arc::clone(&guard.pending);
        let writer = self.writer.clone();
        let server_name = self.server_name.clone();

        let task = tokio::spawn(async move {
            let ep_tx_ref = Arc::clone(&ep_tx_opt);
            let pending_ref = Arc::clone(&pending);
            let stream_res = consume_sse_stream(res, |ev| {
                // Legacy HTTP+SSE servers announce their POST RPC target via an `endpoint` event.
                if ev.event == "endpoint" {
                    let raw_ep = ev.data.trim();
                    if !raw_ep.is_empty()
                        && let Some(tx) = ep_tx_ref.lock().ok().and_then(|mut g| g.take())
                    {
                        let resolved = url::Url::parse(&base_url)
                            .and_then(|b| b.join(raw_ep))
                            .map(|u| u.to_string())
                            .map_err(|e| e.to_string());
                        let _ = tx.send(resolved);
                    }
                    return;
                }
                for payload in parse_sse_json_payloads(&ev.data) {
                    if payload.get("id").is_some_and(|v| !v.is_null()) {
                        resolve_pending_msg(&pending_ref, payload);
                    } else if payload.get("method").is_some() {
                        writer.write_json(&payload);
                    }
                }
            })
            .await;

            if let Err(err) = stream_res
                && let Some(tx) = ep_tx_opt.lock().ok().and_then(|mut g| g.take())
            {
                let _ = tx.send(Err(err));
            }
            reject_all_pending(
                &pending,
                &format!("SSE stream closed for \"{server_name}\""),
            );
        });
        guard.task = Some(task);

        let ep = match tokio::time::timeout(Self::timeout_dur(self.meta_timeout_ms), ep_rx).await {
            Ok(Ok(Ok(ep))) => ep,
            Ok(Ok(Err(err))) => {
                if let Some(t) = guard.task.take() {
                    t.abort();
                }
                return Err(err);
            }
            Ok(Err(_)) => {
                if let Some(t) = guard.task.take() {
                    t.abort();
                }
                return Err("SSE endpoint channel closed".to_string());
            }
            Err(_) => {
                if let Some(t) = guard.task.take() {
                    t.abort();
                }
                return Err(format!(
                    "Timed out waiting for SSE endpoint from \"{}\"",
                    self.server_name
                ));
            }
        };
        guard.post_endpoint = Some(ep.clone());
        let pending_clone = Arc::clone(&guard.pending);
        drop(guard);

        let init_resp = self
            .sse_post_rpc(
                &ep,
                headers,
                &pending_clone,
                "initialize",
                json!({
                    "protocolVersion": MCP_PROTOCOL_VERSION_DEFAULT,
                    "capabilities": {},
                    "clientInfo": {
                        "name": "t3code-jcode-acp-mcp-bridge",
                        "version": package_version()
                    }
                }),
                self.meta_timeout_ms,
            )
            .await?;
        if let Some(err) = init_resp.get("error") {
            let msg = err
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("SSE initialize error");
            return Err(msg.to_string());
        }

        let mut notif_hdrs = headers.clone();
        notif_hdrs.insert("content-type".to_string(), "application/json".to_string());
        let _ = self
            .http
            .post(&ep)
            .headers(to_reqwest_headers(&notif_hdrs))
            .json(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
            .timeout(Self::timeout_dur(self.meta_timeout_ms))
            .send()
            .await;

        state.lock().await.initialized = true;
        Ok((ep, pending_clone))
    }

    /// Posts one JSON-RPC request to an SSE server's `post_endpoint` and awaits its correlated reply.
    ///
    /// Registers a `oneshot` channel in `pending` before issuing the `POST` so responses arriving
    /// either inline in the HTTP `POST` body (or `202`/`204` empty acceptances) or asynchronously on
    /// the background `GET` SSE stream resolve the caller cleanly, and removes stale `pending` entries
    /// on HTTP error or timeout.
    async fn sse_post_rpc(
        &self,
        post_endpoint: &str,
        headers: &BTreeMap<String, String>,
        pending: &PendingMap,
        method: &str,
        params: Value,
        timeout_ms: u64,
    ) -> Result<Value, String> {
        let id = self.next_id("sse");
        let (tx, rx) = oneshot::channel::<Result<Value, String>>();
        if let Ok(mut g) = pending.lock() {
            g.insert(id.clone(), tx);
        }

        let mut post_hdrs = headers.clone();
        post_hdrs.insert("content-type".to_string(), "application/json".to_string());
        post_hdrs.insert(
            "accept".to_string(),
            "application/json, text/event-stream".to_string(),
        );

        let post_res = self
            .http
            .post(post_endpoint)
            .headers(to_reqwest_headers(&post_hdrs))
            .json(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }))
            .timeout(Self::timeout_dur(timeout_ms))
            .send()
            .await;

        match post_res {
            Ok(res) if res.status().is_success() => {
                // Consume inline JSON/SSE payloads if provided; HTTP 202/204 leaves resolution to the GET SSE task.
                consume_mcp_http_response(res, |payload| {
                    if payload.get("id").is_some_and(|v| !v.is_null()) {
                        resolve_pending_msg(pending, payload);
                    } else if payload.get("method").is_some() {
                        self.writer.write_json(&payload);
                    }
                })
                .await;
            }
            Ok(res) => {
                let status = res.status().as_u16();
                let err_text = res.text().await.unwrap_or_default();
                let snippet: String = err_text.chars().take(200).collect();
                if let Ok(mut g) = pending.lock() {
                    g.remove(&id);
                }
                return Err(format!("SSE POST HTTP {status}: {snippet}"));
            }
            Err(err) => {
                if let Ok(mut g) = pending.lock() {
                    g.remove(&id);
                }
                return Err(err.to_string());
            }
        }

        match tokio::time::timeout(Self::timeout_dur(timeout_ms), rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err(format!("SSE client \"{}\" closed", self.server_name)),
            Err(_) => {
                if let Ok(mut g) = pending.lock() {
                    g.remove(&id);
                }
                Err(format!(
                    "Timed out waiting for \"{method}\" on \"{}\"",
                    self.server_name
                ))
            }
        }
    }

    /// Ensures the legacy SSE extra server is connected and executes one JSON-RPC request.
    async fn sse_send_request(
        &self,
        url: &str,
        headers: &BTreeMap<String, String>,
        state: &AsyncMutex<UpstreamSseState>,
        method: &str,
        params: Value,
        timeout_ms: u64,
    ) -> Result<Value, String> {
        let (ep, pending) = self.sse_ensure_initialized(url, headers, state).await?;
        self.sse_post_rpc(&ep, headers, &pending, method, params, timeout_ms)
            .await
    }

    /// Spawns and initializes a child-process stdio extra MCP server if not already running.
    ///
    /// Kills any stale child, starts `cfg.command` with piped `stdin`/`stdout` and suppressed
    /// `stderr`, spawns a background line reader that routes replies through `pending` and forwards
    /// child notifications to J-Code stdout, and performs `initialize` + `notifications/initialized`.
    async fn stdio_ensure_initialized(&self, cfg: &StdioUpstreamConfig) -> Result<(), String> {
        {
            let mut guard = cfg.state.lock().await;
            let reader_alive = guard.reader_task.as_ref().is_some_and(|t| !t.is_finished());
            let child_alive = guard
                .child
                .as_mut()
                .is_some_and(|c| c.try_wait().ok().flatten().is_none());
            if guard.initialized && guard.stdin.is_some() && reader_alive && child_alive {
                return Ok(());
            }
        }
        let _init_guard = self.init_lock.lock().await;
        let mut guard = cfg.state.lock().await;
        let reader_alive = guard.reader_task.as_ref().is_some_and(|t| !t.is_finished());
        let child_alive = guard
            .child
            .as_mut()
            .is_some_and(|c| c.try_wait().ok().flatten().is_none());
        if guard.initialized && guard.stdin.is_some() && reader_alive && child_alive {
            return Ok(());
        }
        if let Some(t) = guard.reader_task.take() {
            t.abort();
        }
        if let Some(mut ch) = guard.child.take() {
            let _ = ch.kill().await;
        }
        guard.stdin = None;
        guard.initialized = false;
        reject_all_pending(
            &guard.pending,
            &format!("Stdio client \"{}\" restarted", self.server_name),
        );

        let mut cmd = Command::new(&cfg.command);
        cmd.args(&cfg.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        for (k, v) in &cfg.env {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().map_err(|e| e.to_string())?;
        let stdin = child.stdin.take().ok_or("Missing stdio stdin")?;
        let stdout = child.stdout.take().ok_or("Missing stdio stdout")?;

        let pending = Arc::clone(&guard.pending);
        let writer = self.writer.clone();
        let server_name = self.server_name.clone();
        let reader_task = tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if line.trim().is_empty() {
                    continue;
                }
                if let Ok(msg) = serde_json::from_str::<Value>(&line) {
                    if msg.get("id").is_some_and(|v| !v.is_null()) {
                        resolve_pending_msg(&pending, msg);
                    } else if msg.get("method").is_some() {
                        writer.write_json(&msg);
                    }
                }
            }
            reject_all_pending(
                &pending,
                &format!("Stdio MCP server \"{server_name}\" exited"),
            );
        });

        guard.child = Some(child);
        guard.stdin = Some(stdin);
        guard.reader_task = Some(reader_task);
        drop(guard);

        let init_res = self
            .stdio_raw_request(
                &cfg.state,
                "initialize",
                json!({
                    "protocolVersion": MCP_PROTOCOL_VERSION_DEFAULT,
                    "capabilities": {},
                    "clientInfo": {
                        "name": "t3code-jcode-acp-mcp-bridge",
                        "version": package_version()
                    }
                }),
                self.meta_timeout_ms,
            )
            .await;
        let init_resp = match init_res {
            Ok(resp) => resp,
            Err(err) => {
                let mut guard = cfg.state.lock().await;
                guard.initialized = false;
                guard.stdin = None;
                if let Some(t) = guard.reader_task.take() {
                    t.abort();
                }
                if let Some(mut ch) = guard.child.take() {
                    let _ = ch.kill().await;
                }
                return Err(err);
            }
        };
        if let Some(err) = init_resp.get("error") {
            let mut guard = cfg.state.lock().await;
            guard.initialized = false;
            guard.stdin = None;
            if let Some(t) = guard.reader_task.take() {
                t.abort();
            }
            if let Some(mut ch) = guard.child.take() {
                let _ = ch.kill().await;
            }
            let msg = err
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("Stdio initialize error");
            return Err(msg.to_string());
        }

        let mut guard = cfg.state.lock().await;
        if let Some(ref mut stdin) = guard.stdin {
            let notif = "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n";
            let _ = stdin.write_all(notif.as_bytes()).await;
            let _ = stdin.flush().await;
        }
        guard.initialized = true;
        Ok(())
    }

    /// Writes one newline-delimited JSON-RPC request to a stdio child process and awaits its reply.
    ///
    /// Inserts a `oneshot` waiter into `pending` before writing so early replies cannot race, and
    /// cleans up the `pending` entry if writing fails or `timeout_ms` elapses.
    async fn stdio_raw_request(
        &self,
        state: &AsyncMutex<UpstreamStdioState>,
        method: &str,
        params: Value,
        timeout_ms: u64,
    ) -> Result<Value, String> {
        let id = self.next_id("stdio");
        let (tx, rx) = oneshot::channel::<Result<Value, String>>();
        let pending = {
            let mut guard = state.lock().await;
            let pending = Arc::clone(&guard.pending);
            if guard.stdin.is_none() {
                return Err(format!(
                    "Stdio MCP server \"{}\" is not running",
                    self.server_name
                ));
            }
            if let Ok(mut pg) = pending.lock() {
                pg.insert(id.clone(), tx);
            }
            let payload = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
            let mut line = serde_json::to_string(&payload).map_err(|e| e.to_string())?;
            line.push('\n');
            if let Some(ref mut stdin) = guard.stdin {
                if let Err(err) = stdin.write_all(line.as_bytes()).await {
                    if let Ok(mut pg) = pending.lock() {
                        pg.remove(&id);
                    }
                    guard.initialized = false;
                    guard.stdin = None;
                    if let Some(t) = guard.reader_task.take() {
                        t.abort();
                    }
                    if let Some(mut ch) = guard.child.take() {
                        let _ = ch.kill().await;
                    }
                    return Err(err.to_string());
                }
                let _ = stdin.flush().await;
            }
            pending
        };

        match tokio::time::timeout(Self::timeout_dur(timeout_ms), rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err(format!("Stdio client \"{}\" closed", self.server_name)),
            Err(_) => {
                if let Ok(mut pg) = pending.lock() {
                    pg.remove(&id);
                }
                Err(format!(
                    "Timed out waiting for \"{method}\" on \"{}\"",
                    self.server_name
                ))
            }
        }
    }

    /// Ensures the stdio child process is spawned and initialized, then executes `stdio_raw_request`.
    async fn stdio_send_request(
        &self,
        cfg: &StdioUpstreamConfig,
        method: &str,
        params: Value,
        timeout_ms: u64,
    ) -> Result<Value, String> {
        self.stdio_ensure_initialized(cfg).await?;
        self.stdio_raw_request(&cfg.state, method, params, timeout_ms)
            .await
    }
}

fn is_initialize_request(line: &str) -> bool {
    serde_json::from_str::<Value>(line)
        .ok()
        .and_then(|v| {
            v.get("method")
                .and_then(|m| m.as_str())
                .map(|m| m == "initialize")
        })
        .unwrap_or(false)
}

/// Calls a single tool on T3 Code's Streamable HTTP MCP server using a short-lived MCP session.
///
/// Performs `initialize` -> `notifications/initialized` -> `tools/call`, automatically retrying via
/// T3's deferred `tool_call` wrapper when `t3-tool-exposure` hides `tool_name` from direct dispatch,
/// and sends a best-effort `DELETE` to release the temporary `Mcp-Session-Id`.
pub async fn call_t3_mcp_tool(
    state: &BridgeState,
    tool_name: &str,
    arguments: Value,
    timeout_ms: u64,
) -> Result<Value, String> {
    if state.endpoint.trim().is_empty() {
        return Err("missing T3 MCP endpoint".to_string());
    }
    let http = reqwest::Client::builder()
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    let timeout = Duration::from_millis(timeout_ms.max(1_000));

    let build_hdrs =
        |sid: Option<&str>, pv: &str, include_ct: bool, envelope: Option<&Value>| -> HeaderMap {
            let mut headers = build_t3_headers_map(state);
            headers.insert(
                "accept".to_string(),
                "application/json, text/event-stream".to_string(),
            );
            if include_ct {
                headers.insert("content-type".to_string(), "application/json".to_string());
            }
            headers.insert("mcp-protocol-version".to_string(), pv.to_string());
            if let Some(s) = sid {
                headers.insert("mcp-session-id".to_string(), s.to_string());
            }
            if let Some(msg) = envelope {
                apply_mcp_2026_envelope_headers(msg, &mut headers);
            }
            to_reqwest_headers(&headers)
        };

    // 1. Initialize short-lived MCP session.
    let init_body = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": MCP_PROTOCOL_VERSION_DEFAULT,
            "capabilities": {},
            "clientInfo": {
                "name": "t3code-jcode-acp",
                "version": env!("CARGO_PKG_VERSION")
            }
        }
    });
    let init_res = http
        .post(&state.endpoint)
        .headers(build_hdrs(
            None,
            MCP_PROTOCOL_VERSION_DEFAULT,
            true,
            Some(&init_body),
        ))
        .body(init_body.to_string())
        .timeout(timeout)
        .send()
        .await
        .map_err(|e| format!("MCP initialize failed: {e}"))?;
    if !init_res.status().is_success() {
        return Err(format!(
            "MCP initialize HTTP {}",
            init_res.status().as_u16()
        ));
    }
    let session_id = init_res
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let mut init_err: Option<String> = None;
    let mut negotiated_pv = MCP_PROTOCOL_VERSION_DEFAULT.to_string();
    consume_mcp_http_response(init_res, |payload| {
        if let Some(err) = payload.get("error") {
            init_err = Some(err.to_string());
        }
        if let Some(pv) = payload
            .pointer("/result/protocolVersion")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            negotiated_pv = pv.to_string();
        }
    })
    .await;
    if let Some(err) = init_err {
        return Err(format!("MCP initialize error: {err}"));
    }

    // 2. Best-effort `notifications/initialized`.
    let notif_body = json!({
        "jsonrpc": "2.0",
        "method": "notifications/initialized",
        "params": {}
    });
    let _ = http
        .post(&state.endpoint)
        .headers(build_hdrs(
            session_id.as_deref(),
            &negotiated_pv,
            true,
            Some(&notif_body),
        ))
        .body(notif_body.to_string())
        .timeout(timeout)
        .send()
        .await;

    // 3. Execute `tools/call` (retrying via `tool_call` wrapper when deferred exposure hides it).
    let invoke = |rpc_id: u64, name: String, args: Value| {
        let http = http.clone();
        let endpoint = state.endpoint.clone();
        let req_body = json!({
            "jsonrpc": "2.0",
            "id": rpc_id,
            "method": "tools/call",
            "params": {
                "name": name,
                "arguments": args
            }
        });
        let hdrs = build_hdrs(session_id.as_deref(), &negotiated_pv, true, Some(&req_body));
        async move {
            let res = http
                .post(&endpoint)
                .headers(hdrs)
                .body(req_body.to_string())
                .timeout(timeout)
                .send()
                .await
                .map_err(|e| format!("MCP tools/call failed: {e}"))?;
            if !res.status().is_success() {
                return Err(format!("MCP tools/call HTTP {}", res.status().as_u16()));
            }
            let mut reply: Option<Value> = None;
            consume_mcp_http_response(res, |payload| {
                if payload.get("id").and_then(Value::as_u64) == Some(rpc_id)
                    || (reply.is_none()
                        && (payload.get("result").is_some() || payload.get("error").is_some()))
                {
                    reply = Some(payload);
                }
            })
            .await;
            let Some(msg) = reply else {
                return Err("MCP tools/call returned empty response".to_string());
            };
            if let Some(err) = msg.get("error") {
                return Err(format!("MCP tools/call error: {err}"));
            }
            let Some(result) = msg.get("result").cloned() else {
                return Err("MCP tools/call missing result".to_string());
            };
            if result.get("isError").and_then(Value::as_bool) == Some(true) {
                return Err(format!("MCP tool returned isError: {result}"));
            }
            Ok(result)
        }
    };

    let call_result = match invoke(2, tool_name.to_string(), arguments.clone()).await {
        Ok(res) => Ok(res),
        Err(first_err) if tool_name != "tool_call" => invoke(
            3,
            "tool_call".to_string(),
            json!({ "name": tool_name, "arguments": arguments }),
        )
        .await
        .map_err(|_| first_err),
        Err(err) => Err(err),
    };

    // 4. Best-effort session teardown so we never leak MCP sessions on T3's HTTP server.
    if let Some(ref sid) = session_id {
        let _ = http
            .delete(&state.endpoint)
            .headers(build_hdrs(Some(sid), &negotiated_pv, false, None))
            .timeout(Duration::from_secs(2))
            .send()
            .await;
    }

    call_result
}

/// Returns `true` when an MCP `tools/call` result carries a valid `htmlRender` reference payload.
pub fn mcp_result_has_html_render(result: &Value) -> bool {
    if result.get("isError").and_then(Value::as_bool) == Some(true) {
        return false;
    }
    if result
        .get("htmlRender")
        .or_else(|| {
            result
                .get("structuredContent")
                .and_then(|s| s.get("htmlRender"))
        })
        .is_some_and(Value::is_object)
    {
        return true;
    }
    result
        .get("content")
        .and_then(Value::as_array)
        .is_some_and(|blocks| {
            blocks.iter().any(|b| {
                b.get("text")
                    .and_then(Value::as_str)
                    .and_then(|t| serde_json::from_str::<Value>(t).ok())
                    .is_some_and(|v| v.get("htmlRender").is_some_and(Value::is_object))
            })
        })
}

/// Runs the `mcp-bridge` stdio JSON-RPC server loop and returns the process exit code (`0`).
///
/// Resolves the bridge state file via `T3CODE_JCODE_BRIDGE_STATE_PATH` / `JCODE_T3_BRIDGE_STATE_PATH`
/// (defaulting to `<jcode_dir>/t3-mcp-bridge.json`) and request timeouts via
/// `MCP_BRIDGE_META_TIMEOUT_MS` (default `30_000` ms) and `MCP_BRIDGE_CALL_TIMEOUT_MS` (default
/// `600_000` ms). Spawns a dedicated stdout writer task and dispatches each non-empty stdin line on
/// its own Tokio task.
///
/// On stdin EOF, waits up to 5 seconds for in-flight RPCs to finish; on `Ctrl+C`, aborts in-flight
/// tasks immediately. Before exiting, calls `close_all` to send HTTP `DELETE` to T3 Code's primary
/// MCP session, stop all extra upstream servers, and flush pending stdout lines.
pub async fn run_cli() -> i32 {
    let paths = AppPaths::from_env();
    let state_path = resolve_bridge_state_path(&paths.jcode_dir);
    let meta_timeout_ms = parse_timeout_env("MCP_BRIDGE_META_TIMEOUT_MS", 30_000);
    let call_timeout_ms = parse_timeout_env("MCP_BRIDGE_CALL_TIMEOUT_MS", 600_000);

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    let writer_task = tokio::spawn(async move {
        let mut stdout = tokio::io::stdout();
        while let Some(line) = rx.recv().await {
            if stdout.write_all(line.as_bytes()).await.is_err() {
                break;
            }
            if stdout.write_all(b"\n").await.is_err() {
                break;
            }
            let _ = stdout.flush().await;
        }
    });

    let runtime = Arc::new(BridgeRuntime::new(
        OutputWriter { tx },
        meta_timeout_ms,
        call_timeout_ms,
    ));

    let mut stdin_lines = BufReader::new(tokio::io::stdin()).lines();
    let state_path = Arc::new(state_path);
    let mut in_flight: Vec<tokio::task::JoinHandle<()>> = Vec::new();
    let mut interrupted = false;

    loop {
        in_flight.retain(|h| !h.is_finished());
        tokio::select! {
            line_res = stdin_lines.next_line() => {
                match line_res {
                    Ok(Some(line)) => {
                        if line.trim().is_empty() {
                            continue;
                        }
                        if is_initialize_request(&line) {
                            // Finish handshake inline so protocol_version and session state settle
                            // before any pipelined follow-up RPCs are dispatched.
                            tokio::select! {
                                _ = runtime.handle_message(&line, &state_path) => {}
                                _ = tokio::signal::ctrl_c() => {
                                    interrupted = true;
                                    break;
                                }
                            }
                            continue;
                        }
                        let rt = Arc::clone(&runtime);
                        let sp = Arc::clone(&state_path);
                        in_flight.push(tokio::spawn(async move {
                            rt.handle_message(&line, &sp).await;
                        }));
                    }
                    Ok(None) | Err(_) => break,
                }
            }
            _ = tokio::signal::ctrl_c() => {
                interrupted = true;
                break;
            }
        }
    }

    // Drain in-flight tasks gracefully on stdin EOF (up to 5 s) or abort them immediately on Ctrl+C.
    if interrupted {
        for h in in_flight {
            h.abort();
        }
    } else {
        let _ = tokio::time::timeout(
            Duration::from_secs(5),
            futures_util::future::join_all(in_flight),
        )
        .await;
    }
    // Always terminate the primary T3 Code HTTP session (DELETE) and close extra upstreams on exit.
    runtime.close_all().await;
    drop(runtime);
    let _ = tokio::time::timeout(Duration::from_millis(200), writer_task).await;
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_2026_routing_headers_and_protocol_version_claim() {
        let mut headers = BTreeMap::new();
        let msg = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "t3_thread_list",
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": "2026-07-28"
                }
            }
        });
        apply_mcp_2026_envelope_headers(&msg, &mut headers);
        assert_eq!(
            headers.get("mcp-protocol-version").map(String::as_str),
            Some("2026-07-28")
        );
        assert_eq!(
            headers.get("mcp-method").map(String::as_str),
            Some("tools/call")
        );
        assert_eq!(
            headers.get("mcp-name").map(String::as_str),
            Some("t3_thread_list")
        );

        // Non-ASCII tool/URI names must be base64-wrapped per MCP 2026-07-28.
        let mut uri_headers = BTreeMap::new();
        let read_msg = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "resources/read",
            "params": { "uri": "file:///ข้อมูล.txt" }
        });
        apply_mcp_2026_envelope_headers(&read_msg, &mut uri_headers);
        assert_eq!(
            uri_headers.get("mcp-method").map(String::as_str),
            Some("resources/read")
        );
        let name = uri_headers.get("mcp-name").expect("mcp-name");
        assert!(name.starts_with("=?base64?") && name.ends_with("?="));
    }

    #[test]
    fn stale_session_generation_does_not_overwrite_active_session_id() {
        let mut state = PrimaryState::default();
        let gen1 = state.bump_session_generation();
        assert!(state.record_session_id_if_current(gen1, "sess-1".to_string()));
        assert_eq!(state.session_id.as_deref(), Some("sess-1"));

        let gen2 = state.bump_session_generation();
        assert_eq!(state.session_id, None);
        // Late response from gen1 must be ignored.
        assert!(!state.record_session_id_if_current(gen1, "sess-stale".to_string()));
        assert_eq!(state.session_id, None);
        // Current gen2 response is accepted.
        assert!(state.record_session_id_if_current(gen2, "sess-2".to_string()));
        assert_eq!(state.session_id.as_deref(), Some("sess-2"));
    }
}

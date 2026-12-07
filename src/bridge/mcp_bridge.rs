use crate::bridge::mcp_state::{
    BridgeState, ExtraMcpServer, build_t3_headers_map, read_bridge_state_from_path,
    resolve_bridge_state_path,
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

fn parse_timeout_env(name: &str, fallback_ms: u64) -> u64 {
    non_empty_env(name)
        .and_then(|raw| raw.parse::<u64>().ok())
        .unwrap_or(fallback_ms)
}

#[derive(Debug, Clone)]
struct SseEvent {
    event: String,
    data: String,
}

fn split_complete_sse_blocks(buffer: &mut String) -> Vec<String> {
    let mut blocks = Vec::new();
    loop {
        let crlf_idx = buffer.find("\r\n\r\n").map(|i| (i, 4usize));
        let lf_idx = buffer.find("\n\n").map(|i| (i, 2usize));
        let sep = match (crlf_idx, lf_idx) {
            (Some(a), Some(b)) => Some(if a.0 <= b.0 { a } else { b }),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        let Some((idx, len)) = sep else {
            break;
        };
        blocks.push(buffer[..idx].to_string());
        buffer.drain(..idx + len);
    }
    blocks
}

fn parse_sse_block(block: &str) -> Option<SseEvent> {
    let mut event_name = "message".to_string();
    let mut data_lines = Vec::new();
    for raw_line in block.split('\n') {
        let raw_line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if raw_line.is_empty() || raw_line.starts_with(':') {
            continue;
        }
        let (field, raw_val) = match raw_line.find(':') {
            Some(idx) => (&raw_line[..idx], &raw_line[idx + 1..]),
            None => (raw_line, ""),
        };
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
        match std::str::from_utf8(&buf) {
            Ok(valid) => {
                text_buf.push_str(valid);
                buf.clear();
            }
            Err(e) => {
                let valid_up_to = e.valid_up_to();
                if valid_up_to > 0 {
                    if let Ok(valid) = std::str::from_utf8(&buf[..valid_up_to]) {
                        text_buf.push_str(valid);
                    }
                    buf.drain(..valid_up_to);
                }
            }
        }
        for block in split_complete_sse_blocks(&mut text_buf) {
            if let Some(ev) = parse_sse_block(&block) {
                on_event(ev);
            }
        }
    }
    if !buf.is_empty() {
        text_buf.push_str(&String::from_utf8_lossy(&buf));
    }
    if !text_buf.trim().is_empty() {
        for block in text_buf.split("\n\n") {
            let block = block.trim_end_matches('\r');
            if let Some(ev) = parse_sse_block(block) {
                on_event(ev);
            }
        }
    }
    Ok(())
}

async fn consume_mcp_http_response<F>(res: reqwest::Response, mut on_payload: F)
where
    F: FnMut(Value),
{
    let ct = res
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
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

fn is_meta_method(method: Option<&str>) -> bool {
    let Some(m) = method else {
        return true;
    };
    m == "initialize" || m == "notifications/initialized" || m == "ping" || m.ends_with("/list")
}

#[derive(Clone)]
struct OutputWriter {
    tx: tokio::sync::mpsc::UnboundedSender<String>,
}

impl OutputWriter {
    fn write_json(&self, val: &Value) {
        if let Ok(s) = serde_json::to_string(val) {
            let _ = self.tx.send(s);
        }
    }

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

#[derive(Default)]
struct PrimaryState {
    session_id: Option<String>,
    protocol_version: Option<String>,
    init_negotiated_key: Option<String>,
    upstream_capabilities: Option<Value>,
    sse_task: Option<(String, tokio::task::JoinHandle<()>)>,
}

impl PrimaryState {
    fn stop_sse(&mut self) {
        if let Some((_, handle)) = self.sse_task.take() {
            handle.abort();
        }
    }

    fn build_headers(
        &self,
        state: &BridgeState,
        accept: &str,
        include_content_type: bool,
    ) -> BTreeMap<String, String> {
        let mut headers = build_t3_headers_map(state);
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

fn endpoint_session_key(state: &BridgeState) -> String {
    serde_json::to_string(&(&state.endpoint, build_t3_headers_map(state))).unwrap_or_default()
}

struct BridgeRuntime {
    http: reqwest::Client,
    writer: OutputWriter,
    meta_timeout_ms: u64,
    call_timeout_ms: u64,
    primary: AsyncMutex<PrimaryState>,
    extra_clients: AsyncMutex<HashMap<String, Arc<UpstreamClient>>>,
    tool_route_map: Mutex<HashMap<String, (Arc<UpstreamClient>, String)>>,
}

impl BridgeRuntime {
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
            extra_clients: AsyncMutex::new(HashMap::new()),
            tool_route_map: Mutex::new(HashMap::new()),
        }
    }

    fn timeout_duration(&self, ms: u64) -> Duration {
        if ms == 0 {
            Duration::from_secs(3600 * 24)
        } else {
            Duration::from_millis(ms)
        }
    }

    async fn post_to_primary(
        &self,
        state: &BridgeState,
        body_str: &str,
        timeout_ms: u64,
    ) -> Result<reqwest::Response, String> {
        let hdrs = {
            let guard = self.primary.lock().await;
            guard.build_headers(state, "application/json, text/event-stream", true)
        };
        let res = self
            .http
            .post(&state.endpoint)
            .headers(to_reqwest_headers(&hdrs))
            .body(body_str.to_string())
            .timeout(self.timeout_duration(timeout_ms))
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
            let mut guard = self.primary.lock().await;
            guard.session_id = Some(sid.to_string());
        }
        Ok(res)
    }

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

    async fn ensure_primary_initialized(
        self: &Arc<Self>,
        state: &BridgeState,
    ) -> Result<(), String> {
        if state.endpoint.is_empty() {
            return Ok(());
        }
        let key = endpoint_session_key(state);
        let pv_hint = {
            let mut guard = self.primary.lock().await;
            if guard.init_negotiated_key.as_deref() == Some(&key) {
                return Ok(());
            }
            guard.stop_sse();
            guard.session_id = None;
            guard.upstream_capabilities = None;
            guard
                .protocol_version
                .clone()
                .unwrap_or_else(|| "2025-03-26".to_string())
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
            if let Some(pv) = new_pv {
                guard.protocol_version = Some(pv);
            }
            if let Some(caps) = new_caps {
                guard.upstream_capabilities = Some(caps);
            }
            guard.init_negotiated_key = Some(key);
        }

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

    async fn close_all(&self) {
        self.primary.lock().await.stop_sse();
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

        let has_cursor = msg
            .get("params")
            .and_then(|p| p.get("cursor"))
            .is_some_and(|c| c.is_string());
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

    async fn handle_message(self: &Arc<Self>, line: &str, state_path: &std::path::Path) {
        let Ok(msg) = serde_json::from_str::<Value>(line) else {
            return;
        };
        let id = msg.get("id").cloned();
        let method = msg.get("method").and_then(|v| v.as_str()).unwrap_or("");

        if method == "initialize" {
            let requested_version = msg
                .get("params")
                .and_then(|p| p.get("protocolVersion"))
                .and_then(|v| v.as_str())
                .unwrap_or("2025-03-26")
                .to_string();
            {
                self.primary.lock().await.protocol_version = Some(requested_version.clone());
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

        if method == "notifications/initialized" || method == "ping" {
            if method == "ping"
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

struct UpstreamClient {
    server_name: String,
    signature: String,
    http: reqwest::Client,
    writer: OutputWriter,
    meta_timeout_ms: u64,
    call_timeout_ms: u64,
    kind: UpstreamKind,
    req_seq: AtomicU64,
}

struct StdioUpstreamConfig {
    command: String,
    args: Vec<String>,
    env: BTreeMap<String, String>,
    state: AsyncMutex<UpstreamStdioState>,
}

enum UpstreamKind {
    Http {
        url: String,
        headers: BTreeMap<String, String>,
        state: AsyncMutex<UpstreamHttpState>,
    },
    Sse {
        url: String,
        headers: BTreeMap<String, String>,
        state: AsyncMutex<UpstreamSseState>,
    },
    Stdio(Box<StdioUpstreamConfig>),
}

#[derive(Default)]
struct UpstreamHttpState {
    session_id: Option<String>,
    protocol_version: String,
    initialized: bool,
}

type PendingMap = Arc<Mutex<HashMap<String, oneshot::Sender<Result<Value, String>>>>>;

struct UpstreamSseState {
    post_endpoint: Option<String>,
    initialized: bool,
    pending: PendingMap,
    task: Option<tokio::task::JoinHandle<()>>,
}

struct UpstreamStdioState {
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    initialized: bool,
    pending: PendingMap,
    reader_task: Option<tokio::task::JoinHandle<()>>,
}

fn reject_all_pending(pending: &PendingMap, reason: &str) {
    if let Ok(mut guard) = pending.lock() {
        for (_, tx) in guard.drain() {
            let _ = tx.send(Err(reason.to_string()));
        }
    }
}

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
                    protocol_version: "2025-03-26".to_string(),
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
            req_seq: AtomicU64::new(0),
        }
    }

    fn next_id(&self, prefix: &str) -> String {
        let n = self.req_seq.fetch_add(1, Ordering::Relaxed) + 1;
        format!("{prefix}_{n}")
    }

    fn timeout_dur(ms: u64) -> Duration {
        if ms == 0 {
            Duration::from_secs(3600 * 24)
        } else {
            Duration::from_millis(ms)
        }
    }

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

    async fn close(&self) {
        match &self.kind {
            UpstreamKind::Http { state, .. } => {
                let mut g = state.lock().await;
                g.initialized = false;
                g.session_id = None;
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

    async fn http_ensure_initialized(
        &self,
        url: &str,
        headers: &BTreeMap<String, String>,
        state: &AsyncMutex<UpstreamHttpState>,
    ) -> Result<(), String> {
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

    async fn sse_ensure_initialized(
        &self,
        url: &str,
        headers: &BTreeMap<String, String>,
        state: &AsyncMutex<UpstreamSseState>,
    ) -> Result<(String, PendingMap), String> {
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

        let ep = tokio::time::timeout(Self::timeout_dur(self.meta_timeout_ms), ep_rx)
            .await
            .map_err(|_| {
                format!(
                    "Timed out waiting for SSE endpoint from \"{}\"",
                    self.server_name
                )
            })?
            .map_err(|_| "SSE endpoint channel closed".to_string())??;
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
                    "protocolVersion": "2025-03-26",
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

    async fn stdio_ensure_initialized(&self, cfg: &StdioUpstreamConfig) -> Result<(), String> {
        let mut guard = cfg.state.lock().await;
        if guard.initialized && guard.stdin.is_some() {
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
            .stderr(Stdio::null());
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

        let init_resp = self
            .stdio_raw_request(
                &cfg.state,
                "initialize",
                json!({
                    "protocolVersion": "2025-03-26",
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
    runtime.close_all().await;
    drop(runtime);
    let _ = tokio::time::timeout(Duration::from_millis(200), writer_task).await;
    0
}

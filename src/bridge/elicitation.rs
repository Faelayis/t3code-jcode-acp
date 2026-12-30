//! Interactive ACP `elicitation/create` form schema helpers and localhost relay protocol.
//!
//! T3 Code renders interactive question cards for any `acpRegistry` agent when the agent emits a
//! reverse JSON-RPC `elicitation/create` request (`mode: "form"` with `requestedSchema`). Because
//! J-Code's `jcode acp` transport is one-way and does not expose a native `ask_user` tool, this
//! module connects two producers to the ACP proxy's reverse `elicitation/create` loop over an
//! authenticated loopback TCP channel (`127.0.0.1:<port>`):
//!
//! 1. `mcp-bridge` exposes a synthetic `ask_question` tool inside the `t3-code` MCP server for all
//!    J-Code providers (Claude, OpenAI, OpenRouter, Gemini, Copilot, etc.) and translates tool
//!    arguments into T3 Code's `parseElicitationForm` schema.
//! 2. `agy-shim` advertises `clientCapabilities.elicitation.form` to `agy acp`, intercepts
//!    Antigravity's native `elicitation/create` requests before J-Code's `transport.rs` rejects
//!    them with `-32601`, normalizes `title`/`description` for T3's generic form parser, and
//!    relays the user's answer back to `agy acp`.

// Ref: refs/t3code/main/packages/provider-acp/src/server/adapter.ts (handleElicitation, cognition.ai/allowOther)
// Ref: refs/t3code/main/packages/provider-acp/src/server/elicitationForm.ts (parseElicitationForm)
// Ref: refs/t3code/main/apps/server/src/provider/acp/AntigravityProtocol.ts (extractAntigravityElicitationForm)
// Ref: refs/jcode/master/crates/jcode-provider-antigravity-runtime/src/transport.rs (clientCapabilities, session/request_permission)

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream as StdTcpStream;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader as TokioBufReader};
use tokio::net::TcpStream as TokioTcpStream;

/// Tool name exposed by `mcp-bridge` when T3 Code advertises `clientCapabilities.elicitation.form`.
pub const ASK_QUESTION_TOOL_NAME: &str = "ask_question";
/// Maximum line size (bytes) accepted across the loopback elicitation relay socket.
pub const MAX_ELICITATION_LINE_BYTES: usize = 1024 * 1024;
/// Default wait budget for an interactive user answer over the elicitation relay (10 minutes).
pub const DEFAULT_ELICITATION_TIMEOUT_MS: u64 = 600_000;

/// Single-line JSON envelope sent from `mcp-bridge` or `agy-shim` to the ACP proxy's loopback
/// elicitation relay listener.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ElicitationRelayRequest {
    /// Per-proxy random authentication token read from `BridgeState.elicitation_token`.
    pub token: String,
    /// ACP `elicitation/create` params object (`mode`, `message`, `requestedSchema`, `_meta`).
    /// The ACP proxy fills/overrides `sessionId` with the active T3 Code session before emitting.
    pub params: Value,
}

/// Single-line JSON reply sent back from the ACP proxy to `mcp-bridge` or `agy-shim`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ElicitationRelayResponse {
    /// Successful ACP `CreateElicitationResponse` payload (`{ action, content? }`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    /// JSON-RPC error object when the relay or T3 Code rejected the elicitation request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<Value>,
}

/// Metadata retained per generated form field so `format_ask_question_tool_result` can map T3 Code's
/// `CreateElicitationResponse` back to each question's logical ID, header, and option labels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskQuestionFieldMeta {
    /// Property key used in `requestedSchema.properties` (and returned in `answers`).
    pub id: String,
    /// Short header/section label displayed in T3 Code's UI.
    pub header: String,
    /// Full question prompt shown to the user.
    pub question: String,
    /// Whether multiple options could be selected.
    pub multi_select: bool,
    /// Whether this question was marked required.
    pub required: bool,
}

/// Returns `true` when an inbound ACP `initialize` request's `params.clientCapabilities` advertises
/// `elicitation.form` support (matching T3 Code's `adapter.ts`).
pub fn client_supports_form_elicitation(init_params: &Value) -> bool {
    let Some(form_cap) = init_params
        .get("clientCapabilities")
        .and_then(|c| c.get("elicitation"))
        .and_then(|e| e.get("form"))
    else {
        return false;
    };
    !form_cap.is_null() && form_cap != &Value::Bool(false)
}

/// Returns the MCP `tools/list` schema descriptor for the synthetic `ask_question` tool.
pub fn ask_question_tool_definition() -> Value {
    json!({
        "name": ASK_QUESTION_TOOL_NAME,
        "description": "Ask the user one or more interactive questions in T3 Code's native UI card and wait for their selection or typed response. Use this instead of asking plain-text questions whenever you need clarification, confirmation, or a choice between options. Supports single-select (with automatic 'Other' free-text input), multi-select, and free-text questions. If J-Code moves this tool call to the background while waiting for the user to respond, immediately call `bg` with `action: \"wait\"` and the returned `task_id` (`max_wait_seconds: 600`) instead of guessing or continuing.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "message": {
                    "type": "string",
                    "description": "Optional summary heading shown above the question form."
                },
                "questions": {
                    "type": "array",
                    "minItems": 1,
                    "description": "Ordered list of questions to present in T3 Code's interactive UI.",
                    "items": {
                        "type": "object",
                        "properties": {
                            "id": {
                                "type": "string",
                                "description": "Optional stable field identifier (defaults to q1, q2, ...)."
                            },
                            "header": {
                                "type": "string",
                                "description": "Short tab or section label (e.g. 'Database', 'Approach')."
                            },
                            "question": {
                                "type": "string",
                                "description": "The full question text to ask the user."
                            },
                            "options": {
                                "type": "array",
                                "description": "Selectable choices. Omit or pass [] for a free-text input question. Each option may be a string or an object with `label`, optional `value`, and optional `description`.",
                                "items": {
                                    "oneOf": [
                                        { "type": "string" },
                                        {
                                            "type": "object",
                                            "properties": {
                                                "label": { "type": "string" },
                                                "value": { "type": "string" },
                                                "description": { "type": "string" }
                                            },
                                            "required": ["label"]
                                        }
                                    ]
                                }
                            },
                            "multiSelect": {
                                "type": "boolean",
                                "description": "Allow selecting multiple options (default false)."
                            },
                            "required": {
                                "type": "boolean",
                                "description": "Whether the user must answer this question (default true)."
                            }
                        },
                        "required": ["question"]
                    }
                }
            },
            "required": ["questions"]
        }
    })
}

/// Normalized option entry extracted from an `ask_question` question item.
struct NormalizedOption {
    value: String,
    title: String,
    description: Option<String>,
}

/// Parses an option entry from either a plain string or `{ label, value?, description? }`.
fn parse_option_entry(raw: &Value) -> Option<NormalizedOption> {
    if let Some(s) = raw.as_str() {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return None;
        }
        return Some(NormalizedOption {
            value: trimmed.to_string(),
            title: trimmed.to_string(),
            description: None,
        });
    }
    let obj = raw.as_object()?;
    let label = obj
        .get("label")
        .or_else(|| obj.get("title"))
        .or_else(|| obj.get("value"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let value = obj
        .get("value")
        .or_else(|| obj.get("const"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(label);
    let description = obj
        .get("description")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    Some(NormalizedOption {
        value: value.to_string(),
        title: label.to_string(),
        description,
    })
}

/// Builds an ACP `elicitation/create` `params` payload (compatible with T3 Code's generic
/// `parseElicitationForm`) from `ask_question` MCP tool arguments.
///
/// Supports:
/// - Single-select choice fields (`type: "string"` + `oneOf`) with `_meta["cognition.ai/allowOther"] = true`
///   so T3 Code's UI always offers free-text "Other" input even for required single-choice prompts.
/// - Multi-select choice fields (`type: "array"` + `items.anyOf` + `minItems`).
/// - Free-text fields (`type: "string"` without `oneOf`/`enum`, with `minLength: 1` when required).
/// - Both `multiSelect` and snake_case aliases (`multi_select`, `is_multi_select`).
pub fn build_ask_question_elicitation_params(
    args: &Value,
) -> Result<(Value, Vec<AskQuestionFieldMeta>), String> {
    let obj = args
        .as_object()
        .ok_or_else(|| "ask_question arguments must be a JSON object.".to_string())?;
    let raw_questions = obj
        .get("questions")
        .and_then(|v| v.as_array())
        .filter(|arr| !arr.is_empty())
        .ok_or_else(|| "ask_question requires a non-empty `questions` array.".to_string())?;

    let pad_width = if raw_questions.len() >= 10 { 2 } else { 1 };
    let mut properties = Map::new();
    let mut required_ids: Vec<Value> = Vec::new();
    let mut used_ids: HashSet<String> = HashSet::new();
    let mut metas: Vec<AskQuestionFieldMeta> = Vec::with_capacity(raw_questions.len());
    let mut has_single_choice = false;

    for (idx, item) in raw_questions.iter().enumerate() {
        let q_obj = item.as_object().ok_or_else(|| {
            format!(
                "ask_question.questions[{}] must be an object with a `question` string.",
                idx
            )
        })?;
        let question_text = q_obj
            .get("question")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                format!(
                    "ask_question.questions[{}] requires a non-empty `question` string.",
                    idx
                )
            })?;

        let default_id = if pad_width == 2 {
            format!("q{:02}", idx + 1)
        } else {
            format!("q{}", idx + 1)
        };
        let base_id = q_obj
            .get("id")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or(default_id);
        let mut field_id = base_id.clone();
        let mut suffix = 2usize;
        while !used_ids.insert(field_id.clone()) {
            field_id = format!("{base_id}_{suffix}");
            suffix += 1;
        }

        let header = q_obj
            .get("header")
            .or_else(|| q_obj.get("title"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("Question {}", idx + 1));

        let multi_select = q_obj
            .get("multiSelect")
            .or_else(|| q_obj.get("multi_select"))
            .or_else(|| q_obj.get("is_multi_select"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        let required = q_obj
            .get("required")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);

        let raw_options = q_obj
            .get("options")
            .and_then(|v| v.as_array())
            .map(|arr| {
                let mut seen_values = HashSet::new();
                let mut parsed = Vec::new();
                for raw in arr {
                    if let Some(opt) = parse_option_entry(raw)
                        && seen_values.insert(opt.value.clone())
                    {
                        parsed.push(opt);
                    }
                }
                parsed
            })
            .unwrap_or_default();

        let mut field_schema = Map::new();
        field_schema.insert("title".to_string(), Value::String(header.clone()));
        field_schema.insert(
            "description".to_string(),
            Value::String(question_text.to_string()),
        );

        if raw_options.is_empty() {
            field_schema.insert("type".to_string(), Value::String("string".to_string()));
            if required {
                field_schema.insert("minLength".to_string(), json!(1));
            }
        } else if multi_select {
            let any_of: Vec<Value> = raw_options
                .iter()
                .map(|opt| {
                    let mut entry = Map::new();
                    entry.insert("const".to_string(), Value::String(opt.value.clone()));
                    entry.insert("title".to_string(), Value::String(opt.title.clone()));
                    if let Some(ref desc) = opt.description {
                        entry.insert("description".to_string(), Value::String(desc.clone()));
                    }
                    Value::Object(entry)
                })
                .collect();
            field_schema.insert("type".to_string(), Value::String("array".to_string()));
            field_schema.insert("items".to_string(), json!({ "anyOf": any_of }));
            if required {
                field_schema.insert("minItems".to_string(), json!(1));
            }
        } else {
            has_single_choice = true;
            let one_of: Vec<Value> = raw_options
                .iter()
                .map(|opt| {
                    let mut entry = Map::new();
                    entry.insert("const".to_string(), Value::String(opt.value.clone()));
                    entry.insert("title".to_string(), Value::String(opt.title.clone()));
                    if let Some(ref desc) = opt.description {
                        entry.insert("description".to_string(), Value::String(desc.clone()));
                    }
                    Value::Object(entry)
                })
                .collect();
            field_schema.insert("type".to_string(), Value::String("string".to_string()));
            field_schema.insert("oneOf".to_string(), Value::Array(one_of));
        }

        if required {
            required_ids.push(Value::String(field_id.clone()));
        }
        properties.insert(field_id.clone(), Value::Object(field_schema));
        metas.push(AskQuestionFieldMeta {
            id: field_id,
            header,
            question: question_text.to_string(),
            multi_select,
            required,
        });
    }

    let message = obj
        .get("message")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            if metas.len() == 1 {
                metas[0].question.clone()
            } else {
                format!("Please answer {} questions.", metas.len())
            }
        });

    let mut requested_schema = Map::new();
    requested_schema.insert("type".to_string(), Value::String("object".to_string()));
    requested_schema.insert("properties".to_string(), Value::Object(properties));
    if !required_ids.is_empty() {
        requested_schema.insert("required".to_string(), Value::Array(required_ids));
    }

    let mut params = Map::new();
    params.insert("mode".to_string(), Value::String("form".to_string()));
    params.insert("message".to_string(), Value::String(message));
    params.insert(
        "requestedSchema".to_string(),
        Value::Object(requested_schema),
    );
    if has_single_choice {
        params.insert(
            "_meta".to_string(),
            json!({ "cognition.ai/allowOther": true }),
        );
    }

    Ok((Value::Object(params), metas))
}

/// Formats an ACP `CreateElicitationResponse` (`{ action, content? }`) into an MCP `tools/call`
/// result payload for `ask_question`.
pub fn format_ask_question_tool_result(
    acp_result: &Value,
    fields: &[AskQuestionFieldMeta],
) -> Value {
    let action = acp_result
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("cancel");

    let payload = match action {
        "accept" => {
            let content = acp_result
                .get("content")
                .and_then(|v| v.as_object())
                .cloned()
                .unwrap_or_default();
            let mut answers = Map::new();
            for field in fields {
                if let Some(val) = content.get(&field.id) {
                    answers.insert(field.id.clone(), val.clone());
                }
            }
            for (k, v) in content {
                answers.entry(k).or_insert(v);
            }
            json!({
                "status": "answered",
                "action": "accept",
                "answers": Value::Object(answers),
            })
        }
        "decline" => json!({
            "status": "declined",
            "action": "decline",
            "answers": {},
            "note": "The user or UI declined the question prompt."
        }),
        _ => json!({
            "status": "cancelled",
            "action": action,
            "answers": {},
            "note": "The user cancelled the question prompt without answering."
        }),
    };

    let text = serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string());
    json!({
        "content": [
            {
                "type": "text",
                "text": text
            }
        ],
        "isError": false
    })
}

/// Returns the numeric index `N` if `key` matches Antigravity's `qN` question ID convention.
fn parse_antigravity_question_index(key: &str) -> Option<usize> {
    let digits = key.strip_prefix('q')?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse::<usize>().ok()
}

/// Normalizes an Antigravity (`agy acp`) `elicitation/create` params payload for T3 Code's generic
/// `parseElicitationForm` parser while preserving all property keys (`qN`, `qN_other`) verbatim.
///
/// Antigravity's `ask_question` tool puts the full question text in `property.title` and omits
/// `property.description`, relying on `AntigravityProtocol.ts` to promote `title` -> `question`
/// and synthesize `header: "Question N"`. Under T3 Code's generic `acpRegistry` flavor, leaving
/// `description` empty would cause every card to display the generic top-level `message`
/// (`"The agent has N questions."`) as the question body. Moving `title` -> `description` and
/// assigning `title = "Question <ordinal>"` makes `parseElicitationForm` render the exact question
/// text while preserving `qN` / `qN_other` answer round-tripping back to `agy acp`.
pub fn normalize_antigravity_elicitation_params(mut params: Value) -> Value {
    let is_form = params.get("mode").and_then(|v| v.as_str()) == Some("form");
    if !is_form {
        return params;
    }
    let Some(props) = params
        .get_mut("requestedSchema")
        .and_then(|s| s.get_mut("properties"))
        .and_then(|p| p.as_object_mut())
    else {
        return params;
    };

    let mut question_keys: Vec<(usize, String)> = props
        .keys()
        .filter_map(|k| parse_antigravity_question_index(k).map(|n| (n, k.clone())))
        .collect();
    if question_keys.is_empty() {
        return params;
    }
    question_keys.sort_by_key(|(n, _)| *n);

    for (ordinal, (_, key)) in question_keys.iter().enumerate() {
        let Some(prop_obj) = props.get_mut(key).and_then(|v| v.as_object_mut()) else {
            continue;
        };
        let has_description = prop_obj
            .get("description")
            .and_then(|v| v.as_str())
            .is_some_and(|s| !s.trim().is_empty());
        let title_text = prop_obj
            .get("title")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        if !has_description && let Some(question_text) = title_text {
            prop_obj.insert("description".to_string(), Value::String(question_text));
            prop_obj.insert(
                "title".to_string(),
                Value::String(format!("Question {}", ordinal + 1)),
            );
        }
    }

    params
}

/// Reads a single newline-delimited frame from an async reader up to `max_bytes`.
pub async fn read_bounded_line_async<R: tokio::io::AsyncRead + Unpin>(
    reader: R,
    max_bytes: usize,
) -> Result<String, String> {
    let mut limited = TokioBufReader::new(reader.take((max_bytes + 1) as u64));
    let mut line = String::new();
    let n = limited
        .read_line(&mut line)
        .await
        .map_err(|e| format!("read error: {e}"))?;
    if n == 0 {
        return Err("connection closed before response".to_string());
    }
    if line.len() > max_bytes {
        return Err(format!(
            "elicitation relay message exceeded {max_bytes} bytes"
        ));
    }
    Ok(line)
}

/// Parses a TCP elicitation relay endpoint and requires a loopback IP address so a tampered
/// `BridgeState.elicitation_endpoint` can never exfiltrate tokens or user prompts off-host.
pub fn parse_loopback_tcp_endpoint(endpoint: &str) -> Result<std::net::SocketAddr, String> {
    let addr: std::net::SocketAddr = endpoint
        .trim()
        .parse()
        .map_err(|_| format!("invalid elicitation relay endpoint: {endpoint}"))?;
    if !addr.ip().is_loopback() {
        return Err(format!(
            "refusing non-loopback elicitation relay endpoint: {endpoint}"
        ));
    }
    Ok(addr)
}

/// Sends an `elicitation/create` relay request asynchronously (used by `mcp-bridge`).
pub async fn send_elicitation_request_async(
    endpoint: &str,
    token: &str,
    params: Value,
    timeout_ms: u64,
) -> Result<Value, String> {
    let req = ElicitationRelayRequest {
        token: token.to_string(),
        params,
    };
    let mut serialized =
        serde_json::to_string(&req).map_err(|e| format!("serialize relay request: {e}"))?;
    serialized.push('\n');

    let dur = Duration::from_millis(timeout_ms.max(1_000));
    let work = async {
        #[cfg(unix)]
        if let Some(sock_path) = endpoint.strip_prefix("unix:") {
            let mut stream = tokio::net::UnixStream::connect(sock_path)
                .await
                .map_err(|e| format!("connect elicitation relay {endpoint}: {e}"))?;
            stream
                .write_all(serialized.as_bytes())
                .await
                .map_err(|e| format!("write elicitation relay: {e}"))?;
            stream
                .flush()
                .await
                .map_err(|e| format!("flush elicitation relay: {e}"))?;
            let line = read_bounded_line_async(stream, MAX_ELICITATION_LINE_BYTES).await?;
            return parse_relay_response_line(&line);
        }
        let addr = parse_loopback_tcp_endpoint(endpoint)?;
        let mut stream = TokioTcpStream::connect(addr)
            .await
            .map_err(|e| format!("connect elicitation relay {endpoint}: {e}"))?;
        stream
            .write_all(serialized.as_bytes())
            .await
            .map_err(|e| format!("write elicitation relay: {e}"))?;
        stream
            .flush()
            .await
            .map_err(|e| format!("flush elicitation relay: {e}"))?;
        let line = read_bounded_line_async(stream, MAX_ELICITATION_LINE_BYTES).await?;
        parse_relay_response_line(&line)
    };

    tokio::time::timeout(dur, work)
        .await
        .map_err(|_| format!("Interactive question timed out after {timeout_ms}ms"))?
}

/// Sends an `elicitation/create` relay request synchronously over `std::net::TcpStream`
/// (used by `agy-shim`'s blocking stdio proxy thread).
pub fn send_elicitation_request_sync(
    endpoint: &str,
    token: &str,
    params: Value,
    timeout_ms: u64,
) -> Result<Value, String> {
    let req = ElicitationRelayRequest {
        token: token.to_string(),
        params,
    };
    let mut serialized =
        serde_json::to_string(&req).map_err(|e| format!("serialize relay request: {e}"))?;
    serialized.push('\n');

    let dur = Duration::from_millis(timeout_ms.max(1_000));
    #[cfg(unix)]
    if let Some(sock_path) = endpoint.strip_prefix("unix:") {
        let mut stream = std::os::unix::net::UnixStream::connect(sock_path)
            .map_err(|e| format!("connect elicitation relay {endpoint}: {e}"))?;
        let _ = stream.set_read_timeout(Some(dur));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
        return exchange_elicitation_sync(&mut stream, serialized.as_bytes());
    }
    let addr = parse_loopback_tcp_endpoint(endpoint)?;
    let mut stream = StdTcpStream::connect_timeout(&addr, Duration::from_secs(2))
        .map_err(|e| format!("connect elicitation relay {endpoint}: {e}"))?;
    let _ = stream.set_read_timeout(Some(dur));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
    exchange_elicitation_sync(&mut stream, serialized.as_bytes())
}

fn exchange_elicitation_sync<S: Read + Write>(
    stream: &mut S,
    payload: &[u8],
) -> Result<Value, String> {
    stream
        .write_all(payload)
        .map_err(|e| format!("write elicitation relay: {e}"))?;
    stream
        .flush()
        .map_err(|e| format!("flush elicitation relay: {e}"))?;

    let mut limited = BufReader::new(stream.take((MAX_ELICITATION_LINE_BYTES + 1) as u64));
    let mut line = String::new();
    let n = limited
        .read_line(&mut line)
        .map_err(|e| format!("read elicitation relay: {e}"))?;
    if n == 0 {
        return Err("elicitation relay closed before response".to_string());
    }
    if line.len() > MAX_ELICITATION_LINE_BYTES {
        return Err(format!(
            "elicitation relay response exceeded {MAX_ELICITATION_LINE_BYTES} bytes"
        ));
    }
    parse_relay_response_line(&line)
}

/// Parses a JSON-line reply from the ACP proxy's elicitation relay.
fn parse_relay_response_line(line: &str) -> Result<Value, String> {
    let reply: ElicitationRelayResponse = serde_json::from_str(line.trim())
        .map_err(|e| format!("invalid elicitation relay reply JSON: {e}"))?;
    if let Some(err) = reply.error {
        let msg = err
            .get("message")
            .and_then(|v| v.as_str())
            .unwrap_or("T3 Code elicitation error");
        return Err(msg.to_string());
    }
    reply
        .result
        .ok_or_else(|| "elicitation relay reply omitted `result`".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_tcp_endpoint_validation_blocks_off_host_targets() {
        assert!(parse_loopback_tcp_endpoint("127.0.0.1:43123").is_ok());
        assert!(parse_loopback_tcp_endpoint("[::1]:43123").is_ok());
        assert!(parse_loopback_tcp_endpoint("8.8.8.8:43123").is_err());
        assert!(parse_loopback_tcp_endpoint("0.0.0.0:43123").is_err());
        assert!(parse_loopback_tcp_endpoint("example.com:443").is_err());
    }
}

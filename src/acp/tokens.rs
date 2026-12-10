//! Hybrid per-tool inline token counters, context-compaction detection, and turn summary footers.
//!
//! Mechanism:
//! - Attributes context growth from `usage_update` deltas to completed tool calls (exact delta for a
//!   single completed tool, proportional character-weighted `≈+N tok` split for concurrent batches).
//! - Emits synthetic `compaction_update` events when `usage_update.used` drops by `>= 35%` from `>= 30k`.
//! - Appends optional zero-cost turn usage footers controlled via `/tokens on|off`.

// Ref: refs/t3code/main/packages/provider-acp/src/server/runtimeModel.ts (compaction_update, usage_update)
// Ref: refs/t3code/main/packages/provider-acp/src/server/adapter.ts (compaction_update item, generic ACP omits PromptResponse.usage)
// Ref: refs/jcode/master/src/cli/acp.rs (build_prompt_usage, usage_update)
// Ref: refs/jcode/master/src/cli/acp/event_mapper.rs (Standard profile relies on usage_update drop heuristic for compaction)

use crate::acp::types::TurnTokenMeta;
use crate::core::paths::atomic_write_json_pretty;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

/// Persistent settings for per-turn token footers (`~/.jcode/tokens-config.json`), toggled via `/tokens`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokensConfig {
    /// Whether to append a Markdown italic usage footer after completed `end_turn` prompts.
    #[serde(default = "default_footer")]
    pub footer: bool,
}

/// Serde default helper returning `true` when `footer` is omitted from `tokens-config.json`.
fn default_footer() -> bool {
    true
}

impl Default for TokensConfig {
    /// Returns the default token footer configuration (`footer = true`).
    fn default() -> Self {
        Self { footer: true }
    }
}

/// Reads `TokensConfig` from `config_path`, falling back to defaults if missing or invalid JSON.
pub fn read_tokens_config(config_path: &Path) -> TokensConfig {
    let Ok(content) = fs::read_to_string(config_path) else {
        return TokensConfig::default();
    };
    serde_json::from_str(&content).unwrap_or_default()
}

/// Atomically persists `cfg` to `config_path`, ignoring write errors.
pub fn write_tokens_config(config_path: &Path, cfg: &TokensConfig) {
    let _ = atomic_write_json_pretty(config_path, cfg);
}

/// Formats a token estimate or delta with a `" tok"` suffix (`"420 tok"`, `"1.5k tok"`, `"12k tok"`).
///
/// Non-finite or sub-unit values clamp up to `"1 tok"` for inline tool-call badge readability.
pub fn format_token_count(n: f64) -> String {
    let num = if n.is_finite() {
        n.round().max(1.0)
    } else {
        1.0
    };
    if num >= 10_000.0 {
        format!("{}k tok", (num / 1000.0).round() as u64)
    } else if num >= 1000.0 {
        format!("{:.1}k tok", num / 1000.0)
    } else {
        format!("{} tok", num as u64)
    }
}

/// Formats a token count compactly without a unit suffix (`"0"`, `"420"`, `"1.5k"`, `"12k"`, `"1.0m"`).
///
/// Unlike `format_token_count`, non-negative values clamp at `0.0` so zero token fields render `"0"`.
pub fn format_compact_num(n: f64) -> String {
    let num = if n.is_finite() {
        n.round().max(0.0)
    } else {
        0.0
    };
    if num >= 10_000_000.0 {
        format!("{}m", (num / 1_000_000.0).round() as u64)
    } else if num >= 1_000_000.0 {
        format!("{:.1}m", num / 1_000_000.0)
    } else if num >= 10_000.0 {
        format!("{}k", (num / 1000.0).round() as u64)
    } else if num >= 1000.0 {
        format!("{:.1}k", num / 1000.0)
    } else {
        format!("{}", num as u64)
    }
}

/// Normalizes Antigravity 1.5+ `session/prompt` `result.usage` to the standard ACP contract where
/// `inputTokens` includes `cachedReadTokens` (matching T3 Code's `acpPerTurnPromptUsage`).
///
/// Antigravity reports `inputTokens` as uncached input only, leaving `cachedReadTokens` separate.
/// Without this normalization, T3 Code's generic ACP adapter (`geminiPromptUsage = false`) clamps
/// `cachedInputTokens = min(cachedReadTokens, inputTokens)` and under-reports total input tokens.
pub fn normalize_antigravity_prompt_usage(usage: &Value) -> Value {
    let Some(obj) = usage.as_object() else {
        return usage.clone();
    };
    let cached = obj
        .get("cachedReadTokens")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    if cached == 0 {
        return usage.clone();
    }
    let uncached_in = obj.get("inputTokens").and_then(|v| v.as_u64()).unwrap_or(0);
    let out = obj
        .get("outputTokens")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let total_in = uncached_in.saturating_add(cached);
    let mut normalized = obj.clone();
    normalized.insert("inputTokens".to_string(), json!(total_in));
    if obj.contains_key("totalTokens") {
        normalized.insert(
            "totalTokens".to_string(),
            json!(total_in.saturating_add(out)),
        );
    }
    Value::Object(normalized)
}

/// Measures character length of an optional JSON payload (`str` length or compact JSON serialization).
///
/// Used as a lightweight byte/char proxy for ~4-chars-per-token tool estimates and weighted splits.
pub fn measure_chars(val: Option<&Value>) -> usize {
    let Some(v) = val else {
        return 0;
    };
    if v.is_null() {
        return 0;
    }
    if let Some(s) = v.as_str() {
        return s.chars().count();
    }
    serde_json::to_string(v)
        .map(|s| s.chars().count())
        .unwrap_or(0)
}

/// Matches an existing inline token suffix (` · ~1.2k tok` or ` · +450 tok`) at the end of a tool title.
static TOKEN_SUFFIX_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\s*·\s*[~+]\d+(?:\.\d+)?k?\s*tok$").expect("valid regex"));

/// Removes any previously appended inline token suffix from a tool title before re-annotating it.
pub fn strip_token_suffix(title: &str) -> String {
    TOKEN_SUFFIX_RE.replace(title, "").trim().to_string()
}

/// Accumulated character-size and lifecycle metadata for a single `toolCallId`.
struct ToolMetaEntry {
    /// Clean tool call title with any prior ` · ~N tok` / ` · +N tok` suffix stripped.
    base_title: String,
    /// Peak character count observed across `rawInput` payloads for this tool call.
    input_chars: usize,
    /// Peak combined character count observed across `content` and `rawOutput` payloads.
    output_chars: usize,
    /// Whether the tool call has reached a terminal state (`completed`, `failed`, or non-empty `content`).
    completed: bool,
    /// Guard ensuring `toolCallId` is queued once in `pending_tools_by_session` for `usage_update` reconciliation.
    queued_for_actual: bool,
}

/// Per-session token/compaction state and persistent `/tokens` footer setting (`~/.jcode/tokens-config.json`).
pub struct TokenTracker {
    /// Path to `tokens-config.json`, re-read on turn completion so `/tokens on|off` takes effect immediately.
    tokens_config_path: PathBuf,
    /// Per-`toolCallId` title and payload-size metadata used for inline token estimates and weighted splits.
    tool_meta_by_id: HashMap<String, ToolMetaEntry>,
    /// Most recent `usage_update.used` context size observed per ACP session.
    last_usage_used_by_session: HashMap<String, f64>,
    /// Most recent `usage_update.size` context window limit observed per ACP session.
    last_usage_size_by_session: HashMap<String, f64>,
    /// Most recent `session/prompt` `result.usage` captured via `agy-shim` sideband per ACP session.
    sideband_usage_by_session: HashMap<String, Value>,
    /// Most recent J-Code KV cache miss reason observed in the active turn per ACP session.
    kv_cache_miss_by_session: HashMap<String, String>,
    /// FIFO queue of completed `toolCallId`s awaiting attribution from the next `usage_update` delta.
    pending_tools_by_session: HashMap<String, Vec<String>>,
    /// Active `session/prompt` turn metadata keyed by serialized JSON-RPC request ID.
    prompt_turn_meta: HashMap<String, TurnTokenMeta>,
    /// Monotonic counter generating unique synthetic `jcode-compact-<seq>` compaction identifiers.
    compaction_seq: u64,
}

/// Serializes a non-null JSON-RPC request `id` into a deterministic `HashMap` lookup key.
fn id_key(id: &Value) -> Option<String> {
    if id.is_null() {
        None
    } else {
        Some(serde_json::to_string(id).unwrap_or_default())
    }
}

impl TokenTracker {
    /// Creates a new `TokenTracker` reading `/tokens` footer preferences from `tokens_config_path`.
    pub fn new(tokens_config_path: PathBuf) -> Self {
        Self {
            tokens_config_path,
            tool_meta_by_id: HashMap::new(),
            last_usage_used_by_session: HashMap::new(),
            last_usage_size_by_session: HashMap::new(),
            sideband_usage_by_session: HashMap::new(),
            kv_cache_miss_by_session: HashMap::new(),
            pending_tools_by_session: HashMap::new(),
            prompt_turn_meta: HashMap::new(),
            compaction_seq: 0,
        }
    }

    /// Drops per-session usage history, pending tool queues, and active prompt turn metadata on `session/close`.
    pub fn clear_session(&mut self, session_id: &str) {
        self.last_usage_used_by_session.remove(session_id);
        self.last_usage_size_by_session.remove(session_id);
        self.sideband_usage_by_session.remove(session_id);
        self.kv_cache_miss_by_session.remove(session_id);
        self.pending_tools_by_session.remove(session_id);
        self.prompt_turn_meta
            .retain(|_, meta| meta.session_id != session_id);
    }

    /// Records real `session/prompt` `result.usage` captured via `agy-shim` sideband for the active
    /// Antigravity turn, normalizing `inputTokens` to include `cachedReadTokens` so both T3 Code's
    /// `turnTokenUsage` and `handle_prompt_completion` observe standard ACP token semantics.
    pub fn record_sideband_prompt_usage(&mut self, session_id: &str, usage: Value) {
        if !session_id.is_empty() && usage.is_object() {
            let normalized = normalize_antigravity_prompt_usage(&usage);
            self.sideband_usage_by_session
                .insert(session_id.to_string(), normalized);
        }
    }

    /// Returns `true` when `agy-shim` sideband `result.usage` is already buffered for `session_id`.
    pub fn has_sideband_prompt_usage(&self, session_id: &str) -> bool {
        self.sideband_usage_by_session.contains_key(session_id)
    }

    /// Returns a clone of the captured `agy-shim` sideband `result.usage` object for `session_id`, if any.
    pub fn peek_sideband_prompt_usage(&self, session_id: &str) -> Option<Value> {
        self.sideband_usage_by_session.get(session_id).cloned()
    }

    /// Records a J-Code `kv_cache_miss` reason for the active turn so the turn footer surfaces
    /// cold-cache drops alongside cache hit percentage.
    pub fn record_kv_cache_miss(&mut self, session_id: &str, reason: &str) {
        let trimmed = reason.trim();
        if !session_id.is_empty() && !trimmed.is_empty() {
            self.kv_cache_miss_by_session
                .insert(session_id.to_string(), trimmed.to_string());
        }
    }

    /// Builds a real ACP `compaction_update` notification from J-Code's `ServerEvent::Compaction`
    /// and updates `last_usage_used_by_session` so the `usage_update` drop heuristic does not
    /// emit a duplicate card.
    pub fn emit_real_compaction(
        &mut self,
        session_id: &str,
        trigger: &str,
        pre_tokens: Option<u64>,
        post_tokens: Option<u64>,
    ) -> Value {
        self.pending_tools_by_session
            .insert(session_id.to_string(), Vec::new());
        if let Some(post) = post_tokens {
            self.last_usage_used_by_session
                .insert(session_id.to_string(), post as f64);
        }
        self.compaction_seq += 1;
        let summary_text = match (pre_tokens, post_tokens) {
            (Some(pre), Some(post)) if pre > 0 => format!(
                "Context compacted ({trigger}): {} → {}",
                format_token_count(pre as f64),
                format_token_count(post as f64)
            ),
            _ => format!("Context compacted ({trigger})"),
        };
        json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": session_id,
                "update": {
                    "sessionUpdate": "compaction_update",
                    "compactionId": format!("jcode-compact-{}", self.compaction_seq),
                    "status": "completed",
                    "summary": [{ "type": "text", "text": summary_text }]
                }
            }
        })
    }

    /// Builds a follow-up `usage_update` notification for `post_tokens` after a real compaction so
    /// T3 Code restores the post-compaction `contextUsage` after `compaction_update` clears it.
    pub fn build_usage_update(&self, session_id: &str, used: u64) -> Option<Value> {
        if session_id.is_empty() {
            return None;
        }
        let size = self
            .last_usage_size_by_session
            .get(session_id)
            .copied()
            .filter(|s| s.is_finite() && *s > 0.0)
            .map(|s| s.round() as u64)
            .unwrap_or(0);
        Some(json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": session_id,
                "update": {
                    "sessionUpdate": "usage_update",
                    "used": used,
                    "size": size,
                }
            }
        }))
    }

    /// Snapshots the session's current `usage_update.used` baseline when an outbound `session/prompt` starts.
    pub fn record_prompt_start(&mut self, req_id: &Value, session_id: &str) {
        let Some(key) = id_key(req_id) else {
            return;
        };
        self.sideband_usage_by_session.remove(session_id);
        self.kv_cache_miss_by_session.remove(session_id);
        let start_used = self.last_usage_used_by_session.get(session_id).copied();
        self.prompt_turn_meta.insert(
            key,
            TurnTokenMeta {
                session_id: session_id.to_string(),
                start_used,
                tool_ids: HashSet::new(),
            },
        );
    }

    /// Formats an italicized per-turn token summary footer when a `session/prompt` ends with `"end_turn"`.
    ///
    /// Consumes the matching `TurnTokenMeta` entry, verifies `TokensConfig.footer` is enabled, and
    /// formats billable `inputTokens`/`outputTokens` (from J-Code's `result.usage` or `agy-shim`'s
    /// sideband `prompt_usage`), or falls back to real `usage_update` context occupancy/delta +
    /// completed tool count when the provider omits billable `result.usage`.
    pub fn handle_prompt_completion(&mut self, parsed: &Value) -> Option<(String, String)> {
        let key = parsed.get("id").and_then(id_key)?;
        let turn_meta = self.prompt_turn_meta.remove(&key)?;
        let sideband_usage = self.sideband_usage_by_session.remove(&turn_meta.session_id);
        let kv_cache_miss = self.kv_cache_miss_by_session.remove(&turn_meta.session_id);
        let result = parsed.get("result")?.as_object()?;
        if result.get("stopReason").and_then(|v| v.as_str()) != Some("end_turn") {
            return None;
        }
        if !read_tokens_config(&self.tokens_config_path).footer {
            return None;
        }

        let extract_usage_nums = |u: &serde_json::Map<String, Value>| -> (f64, f64, f64) {
            let in_tok = u.get("inputTokens").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let out_tok = u
                .get("outputTokens")
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0);
            let cached_tok = u
                .get("cachedReadTokens")
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0);
            (in_tok, out_tok, cached_tok)
        };

        let (in_tok, out_tok, cached_tok) = result
            .get("usage")
            .and_then(|v| v.as_object())
            .map(&extract_usage_nums)
            .filter(|(i, o, _)| *i > 0.0 || *o > 0.0)
            .or_else(|| {
                sideband_usage
                    .as_ref()
                    .and_then(|v| v.as_object())
                    .map(&extract_usage_nums)
                    .filter(|(i, o, _)| *i > 0.0 || *o > 0.0)
            })
            .unwrap_or((0.0, 0.0, 0.0));

        let end_used = self
            .last_usage_used_by_session
            .get(&turn_meta.session_id)
            .copied();
        let ctx_size = self
            .last_usage_size_by_session
            .get(&turn_meta.session_id)
            .copied();
        let tool_count = turn_meta.tool_ids.len();

        let has_usage = in_tok > 0.0 || out_tok > 0.0;
        let has_ctx = end_used.is_some_and(|e| e > 0.0);
        if !has_usage && !has_ctx {
            return None;
        }

        let total_in = if cached_tok > in_tok {
            in_tok + cached_tok
        } else {
            in_tok
        };
        let cache_pct = if cached_tok > 0.0 && total_in > 0.0 {
            Some(((cached_tok / total_in) * 100.0).round().clamp(1.0, 100.0) as u64)
        } else {
            None
        };

        // Context-first footer: current context occupancy, then billed input/output for the turn.
        let mut parts = Vec::new();
        if let Some(end) = end_used
            && end > 0.0
        {
            match ctx_size {
                Some(size) if size > 0.0 => {
                    let pct = ((end / size) * 100.0).round().clamp(0.0, 100.0) as u64;
                    parts.push(format!(
                        "{}/{} ctx ({pct}%)",
                        format_compact_num(end),
                        format_compact_num(size)
                    ));
                }
                _ => parts.push(format!("{} ctx", format_compact_num(end))),
            }
        }
        if has_usage {
            match cache_pct {
                Some(pct) => parts.push(format!(
                    "{} in ({pct}% cached)",
                    format_compact_num(total_in)
                )),
                None if in_tok > 0.0 => parts.push(format!("{} in", format_compact_num(total_in))),
                None => {}
            }
            if out_tok > 0.0 {
                parts.push(format!("{} out", format_compact_num(out_tok)));
            }
        }

        if parts.is_empty() {
            return None;
        }

        if tool_count > 0 {
            parts.push(format!(
                "{tool_count} {}",
                if tool_count == 1 { "tool" } else { "tools" }
            ));
        }
        let is_high_ctx = end_used.is_some_and(|end| match ctx_size {
            Some(size) if size > 0.0 => end / size >= 0.50,
            _ => end >= 120_000.0,
        });
        if is_high_ctx {
            parts.push("⚠ high ctx · /compact or delegate_task".to_string());
        }
        if let Some(reason) = kv_cache_miss {
            parts.push(format!("⚠ cache miss ({reason})"));
        }
        Some((turn_meta.session_id, format!("\n\n_{}_", parts.join(" · "))))
    }

    /// Processes outbound `session/update` notifications to annotate tool calls with inline token
    /// badges and detect context compaction.
    ///
    /// Returns `(rewritten_msg, extra_notifications)`:
    /// - For terminal `tool_call` / `tool_call_update` events, estimates `~N tok` from accumulated
    ///   input/output character counts (`chars / 4`), injects it into `update.title`, registers the
    ///   `toolCallId` on active turns, and queues it for exact `usage_update` reconciliation.
    /// - For `usage_update` events where `used` drops by `>= 35%` from at least `30k` tokens,
    ///   clears pending tools and emits a synthetic `compaction_update` notification.
    /// - For `usage_update` events with positive context growth (`used > prev_val`), drains queued
    ///   tools and emits synthetic `tool_call_update` title patches (`+N tok` for one tool, or
    ///   character-weighted `≈+N tok` splits across concurrent tools).
    pub fn apply_tool_inline_tokens(&mut self, msg: Value) -> (Value, Vec<Value>) {
        if msg.get("method").and_then(|v| v.as_str()) != Some("session/update") {
            return (msg, Vec::new());
        }
        let session_id = msg
            .get("params")
            .and_then(|p| p.get("sessionId"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let Some(upd) = msg
            .get("params")
            .and_then(|p| p.get("update"))
            .and_then(|v| v.as_object())
        else {
            return (msg, Vec::new());
        };
        if session_id.is_empty() {
            return (msg, Vec::new());
        }
        let su = upd
            .get("sessionUpdate")
            .and_then(|v| v.as_str())
            .unwrap_or("");

        if su == "tool_call" || su == "tool_call_update" {
            let tid = upd.get("toolCallId").and_then(|v| v.as_str()).unwrap_or("");
            if tid.is_empty() {
                return (msg, Vec::new());
            }
            let meta = self
                .tool_meta_by_id
                .entry(tid.to_string())
                .or_insert_with(|| ToolMetaEntry {
                    base_title: String::new(),
                    input_chars: 0,
                    output_chars: 0,
                    completed: false,
                    queued_for_actual: false,
                });
            if let Some(title) = upd
                .get("title")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
            {
                meta.base_title = strip_token_suffix(title);
            }
            if let Some(ri) = upd.get("rawInput") {
                meta.input_chars = meta.input_chars.max(measure_chars(Some(ri)));
            }
            if upd.get("content").is_some() || upd.get("rawOutput").is_some() {
                let out_len =
                    measure_chars(upd.get("content")) + measure_chars(upd.get("rawOutput"));
                meta.output_chars = meta.output_chars.max(out_len);
            }
            let status = upd.get("status").and_then(|v| v.as_str()).unwrap_or("");
            let is_terminal = status == "completed"
                || status == "failed"
                || (su == "tool_call_update"
                    && upd
                        .get("content")
                        .and_then(|v| v.as_array())
                        .is_some_and(|a| !a.is_empty()));

            if is_terminal && !meta.base_title.is_empty() {
                meta.completed = true;
                for tm in self.prompt_turn_meta.values_mut() {
                    if tm.session_id == session_id {
                        tm.tool_ids.insert(tid.to_string());
                    }
                }
                if meta
                    .base_title
                    .to_ascii_lowercase()
                    .contains("ask_question")
                {
                    return (msg, Vec::new());
                }
                if !meta.queued_for_actual {
                    meta.queued_for_actual = true;
                    self.pending_tools_by_session
                        .entry(session_id.clone())
                        .or_default()
                        .push(tid.to_string());
                }
                let est_tokens = (((meta.input_chars + meta.output_chars) as f64) / 4.0)
                    .round()
                    .max(1.0);
                let new_title =
                    format!("{} · ~{}", meta.base_title, format_token_count(est_tokens));
                let mut next_msg = msg;
                if let Some(upd_mut) = next_msg
                    .get_mut("params")
                    .and_then(|p| p.get_mut("update"))
                    .and_then(|u| u.as_object_mut())
                {
                    upd_mut.insert("title".to_string(), Value::String(new_title));
                }
                return (next_msg, Vec::new());
            }
            return (msg, Vec::new());
        }

        if su == "usage_update"
            && let Some(used) = upd
                .get("used")
                .and_then(|v| v.as_f64())
                .filter(|n| n.is_finite())
        {
            if let Some(size) = upd
                .get("size")
                .and_then(|v| v.as_f64())
                .filter(|n| n.is_finite() && *n > 0.0)
            {
                self.last_usage_size_by_session
                    .insert(session_id.clone(), size);
            }
            let prev = self
                .last_usage_used_by_session
                .insert(session_id.clone(), used);
            // Heuristic compaction detection: a >=35% drop from >=30k used context resets pending
            // tool attribution and emits a synthetic `compaction_update` item for T3 Code UI.
            if let Some(prev_val) = prev {
                if prev_val >= 30_000.0 && used < prev_val * 0.65 {
                    self.pending_tools_by_session
                        .insert(session_id.clone(), Vec::new());
                    self.compaction_seq += 1;
                    let summary_text = format!(
                        "Context compacted: {} → {}",
                        format_token_count(prev_val),
                        format_token_count(used)
                    );
                    // Emit `compaction_update` BEFORE the new `usage_update` so T3 Code clears
                    // pre-compaction contextUsage first and then records the post-compaction value.
                    let compaction_msg = json!({
                        "jsonrpc": "2.0",
                        "method": "session/update",
                        "params": {
                            "sessionId": session_id,
                            "update": {
                                "sessionUpdate": "compaction_update",
                                "compactionId": format!("jcode-compact-{}", self.compaction_seq),
                                "status": "completed",
                                "summary": [{ "type": "text", "text": summary_text }]
                            }
                        }
                    });
                    return (compaction_msg, vec![msg]);
                }

                // Attribute positive `usage_update` context growth back to recently completed tools.
                if used > prev_val {
                    let delta = used - prev_val;
                    let pending = self
                        .pending_tools_by_session
                        .insert(session_id.clone(), Vec::new())
                        .unwrap_or_default();
                    if pending.len() == 1 && delta > 0.0 {
                        let tid = &pending[0];
                        if let Some(meta) = self.tool_meta_by_id.get(tid)
                            && !meta.base_title.is_empty()
                        {
                            let extra = json!({
                                "jsonrpc": "2.0",
                                "method": "session/update",
                                "params": {
                                    "sessionId": session_id,
                                    "update": {
                                        "sessionUpdate": "tool_call_update",
                                        "toolCallId": tid,
                                        "title": format!("{} · +{}", meta.base_title, format_token_count(delta))
                                    }
                                }
                            });
                            return (msg, vec![extra]);
                        }
                    } else if pending.len() > 1 && delta > 0.0 {
                        let valid: Vec<(&String, &ToolMetaEntry)> = pending
                            .iter()
                            .filter_map(|tid| {
                                self.tool_meta_by_id
                                    .get(tid)
                                    .filter(|m| !m.base_title.is_empty())
                                    .map(|m| (tid, m))
                            })
                            .collect();
                        if !valid.is_empty() {
                            let weights: Vec<f64> = valid
                                .iter()
                                .map(|(_, m)| ((m.input_chars + m.output_chars).max(1)) as f64)
                                .collect();
                            let total_weight: f64 = weights.iter().sum();
                            let mut assigned = 0.0f64;
                            let mut extras = Vec::with_capacity(valid.len());
                            // Assign the exact remaining delta to the final tool so rounded shares sum to `delta`.
                            for (idx, (tid, meta)) in valid.iter().enumerate() {
                                let share = if idx == valid.len() - 1 {
                                    (delta - assigned).max(1.0)
                                } else {
                                    ((weights[idx] / total_weight) * delta).round().max(1.0)
                                };
                                assigned += share;
                                extras.push(json!({
                                    "jsonrpc": "2.0",
                                    "method": "session/update",
                                    "params": {
                                        "sessionId": session_id,
                                        "update": {
                                            "sessionUpdate": "tool_call_update",
                                            "toolCallId": tid,
                                            "title": format!("{} · ≈+{}", meta.base_title, format_token_count(share))
                                        }
                                    }
                                }));
                            }
                            return (msg, extras);
                        }
                    }
                }
            }
        }

        (msg, Vec::new())
    }
}

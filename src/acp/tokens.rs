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

/// Per-turn token footer layouts selectable via `/tokens <style>` and previewed via `/tokens preview`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FooterStyle {
    /// Context occupancy first, then billed input/output: `198k/1.0m ctx (19%) · 7.0m in (97% cached) · 52k out`.
    #[default]
    Context,
    /// Per-turn context growth + cache hit: `+198k ctx · +52k out · 97% cached`.
    Delta,
    /// Per-turn context growth and output only: `+198k ctx · +52k out`.
    Minimal,
    /// Context growth + uncached input: `+198k ctx · +238k new in (97% cached) · +52k out`.
    Billing,
    /// Cumulative input with cached tokens: `7.0m in (6.8m cached, 97%) · 52k out · +198k ctx`.
    Legacy,
}

impl FooterStyle {
    /// Every style in preview order.
    pub const ALL: [Self; 5] = [
        Self::Context,
        Self::Delta,
        Self::Minimal,
        Self::Billing,
        Self::Legacy,
    ];

    /// Canonical `/tokens <style>` name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Context => "context",
            Self::Delta => "delta",
            Self::Minimal => "minimal",
            Self::Billing => "billing",
            Self::Legacy => "legacy",
        }
    }

    /// Parses a `/tokens <style>` argument (case-insensitive).
    pub fn parse(raw: &str) -> Option<Self> {
        let raw = raw.trim().to_ascii_lowercase();
        Self::ALL.into_iter().find(|s| s.as_str() == raw)
    }
}

/// Inputs shared by every footer layout.
pub struct FooterStats {
    /// Current context occupancy (`usage_update.used`).
    pub ctx_used: Option<f64>,
    /// Context window size (`usage_update.size`).
    pub ctx_size: Option<f64>,
    /// Context growth during this turn.
    pub ctx_delta: Option<f64>,
    /// Total input tokens billed this turn (cached reads included).
    pub total_in: f64,
    /// Cached-read portion of `total_in`.
    pub cached: f64,
    /// Output tokens this turn.
    pub out: f64,
}

/// Renders the footer segments (without tools/warnings) for `style`.
pub fn footer_parts(style: FooterStyle, s: &FooterStats) -> Vec<String> {
    let pct = (s.cached > 0.0 && s.total_in > 0.0)
        .then(|| ((s.cached / s.total_in) * 100.0).round().clamp(1.0, 100.0) as u64);
    let ctx_abs = s.ctx_used.map(|used| match s.ctx_size {
        Some(size) => format!(
            "{}/{} ctx ({}%)",
            format_compact_num(used),
            format_compact_num(size),
            ((used / size) * 100.0).round().clamp(0.0, 100.0) as u64
        ),
        None => format!("{} ctx", format_compact_num(used)),
    });
    let delta = s
        .ctx_delta
        .map(|d| format!("+{} ctx", format_compact_num(d)));
    let out =
        |prefix: &str| (s.out > 0.0).then(|| format!("{prefix}{} out", format_compact_num(s.out)));
    let mut parts: Vec<String> = Vec::new();
    match style {
        FooterStyle::Context => {
            parts.extend(ctx_abs.clone());
            parts.extend(input_part(s.total_in, pct, ""));
            parts.extend(out(""));
        }
        FooterStyle::Delta => {
            parts.extend(delta);
            parts.extend(out("+"));
            parts.extend(pct.map(|p| format!("{p}% cached")));
        }
        FooterStyle::Minimal => {
            parts.extend(delta);
            parts.extend(out("+"));
        }
        FooterStyle::Billing => {
            parts.extend(delta);
            if s.total_in > 0.0 {
                let new_in = format_compact_num((s.total_in - s.cached).max(0.0));
                parts.push(match pct {
                    Some(p) => format!("+{new_in} new in ({p}% cached)"),
                    None => format!("+{new_in} new in"),
                });
            }
            parts.extend(out("+"));
        }
        FooterStyle::Legacy => {
            if s.total_in > 0.0 {
                parts.push(match pct {
                    Some(p) => format!(
                        "{} in ({} cached, {p}%)",
                        format_compact_num(s.total_in),
                        format_compact_num(s.cached)
                    ),
                    None => format!("{} in", format_compact_num(s.total_in)),
                });
            }
            parts.extend(out(""));
            parts.extend(delta);
        }
    }
    if parts.is_empty() {
        parts.extend(ctx_abs);
    }
    parts
}

fn input_part(total_in: f64, pct: Option<u64>, prefix: &str) -> Option<String> {
    (total_in > 0.0).then(|| match pct {
        Some(p) => format!("{prefix}{} in ({p}% cached)", format_compact_num(total_in)),
        None => format!("{prefix}{} in", format_compact_num(total_in)),
    })
}

/// Builds the `/tokens preview` text: every footer style rendered from one sample turn.
pub fn preview_footers(active: FooterStyle) -> String {
    let sample = FooterStats {
        ctx_used: Some(198_000.0),
        ctx_size: Some(1_048_576.0),
        ctx_delta: Some(198_000.0),
        total_in: 7_015_000.0,
        cached: 6_777_000.0,
        out: 52_000.0,
    };
    let mut lines = vec!["Token footer styles (sample turn, 110 tools):".to_string()];
    for style in FooterStyle::ALL {
        let mut parts = footer_parts(style, &sample);
        parts.push("110 tools".to_string());
        lines.push(format!(
            "- `{}`{}: _{}_",
            style.as_str(),
            if style == active { " (active)" } else { "" },
            parts.join(" · ")
        ));
    }
    lines.push("Switch with `/tokens <style>`.".to_string());
    lines.join("\n")
}

/// Builds a self-contained HTML comparison card for `/tokens preview` rendered via T3 Code's
/// `html_render` MCP tool, using T3's theme CSS variables (`--card`, `--border`, `--primary`, etc.).
pub fn preview_footers_html(active: FooterStyle) -> String {
    let turn1 = FooterStats {
        ctx_used: Some(198_000.0),
        ctx_size: Some(1_048_576.0),
        ctx_delta: Some(198_000.0),
        total_in: 7_015_000.0,
        cached: 6_777_000.0,
        out: 52_000.0,
    };
    let turn2 = FooterStats {
        ctx_used: Some(212_000.0),
        ctx_size: Some(1_048_576.0),
        ctx_delta: Some(14_000.0),
        total_in: 820_000.0,
        cached: 804_000.0,
        out: 2_700.0,
    };

    let mut cards = String::new();
    for style in FooterStyle::ALL {
        let mut t1_parts = footer_parts(style, &turn1);
        t1_parts.push("110 tools".to_string());
        let mut t2_parts = footer_parts(style, &turn2);
        t2_parts.push("4 tools".to_string());

        let (label, desc) = match style {
            FooterStyle::Context => (
                "context",
                "Context occupancy first, then billed input/output",
            ),
            FooterStyle::Delta => ("delta", "Per-turn context growth, output, and cache hit %"),
            FooterStyle::Minimal => ("minimal", "Compact per-turn context growth and output only"),
            FooterStyle::Billing => (
                "billing",
                "Per-turn context growth + uncached new input tokens",
            ),
            FooterStyle::Legacy => ("legacy", "Original cumulative input/cached format"),
        };
        let is_active = style == active;
        let card_class = if is_active { "card active" } else { "card" };
        let badge = if is_active {
            r#"<span class="badge active">active</span>"#
        } else {
            ""
        };
        cards.push_str(&format!(
            r#"<div class="{card_class}">
  <div class="head">
    <span class="title"><code>/tokens {label}</code></span>
    {badge}
  </div>
  <div class="rows">
    <div class="row"><span class="turn">Turn 1</span><span class="footer">{}</span></div>
    <div class="row"><span class="turn">Turn 2</span><span class="footer">{}</span></div>
  </div>
  <div class="note">{desc}</div>
</div>"#,
            t1_parts.join(" · "),
            t2_parts.join(" · ")
        ));
    }

    format!(
        r#"<!doctype html>
<html>
<head>
<meta charset="utf-8" />
<style>
  * {{ box-sizing: border-box; margin: 0; padding: 0; }}
  body {{
    font-family: var(--font-sans, system-ui, -apple-system, sans-serif);
    color: var(--foreground);
    font-size: 13px;
    line-height: 1.45;
  }}
  .stack {{ display: flex; flex-direction: column; gap: 10px; }}
  .card {{
    background: var(--card);
    border: 1px solid var(--border);
    border-radius: var(--radius, 10px);
    padding: 12px 14px;
  }}
  .card.active {{ border-color: var(--primary); }}
  .head {{
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    margin-bottom: 8px;
  }}
  .title {{ font-weight: 600; font-size: 13px; }}
  code {{
    font-family: var(--font-mono, ui-monospace, monospace);
    font-size: 12px;
  }}
  .badge {{
    font-size: 11px;
    font-weight: 600;
    padding: 2px 8px;
    border-radius: 999px;
    background: var(--secondary);
    color: var(--secondary-foreground, var(--foreground));
  }}
  .badge.active {{
    background: var(--primary);
    color: var(--primary-foreground, #fff);
  }}
  .rows {{ display: flex; flex-direction: column; gap: 5px; }}
  .row {{
    background: var(--code-background, var(--secondary));
    border-radius: calc(var(--radius, 10px) - 2px);
    padding: 6px 10px;
    display: flex;
    align-items: baseline;
    gap: 10px;
  }}
  .turn {{
    font-size: 11px;
    font-weight: 600;
    color: var(--muted-foreground, var(--foreground));
    opacity: 0.7;
    white-space: nowrap;
    min-width: 42px;
  }}
  .footer {{
    font-style: italic;
    color: var(--muted-foreground, var(--foreground));
    opacity: 0.9;
    font-size: 12px;
  }}
  .note {{
    margin-top: 6px;
    font-size: 11.5px;
    color: var(--muted-foreground, var(--foreground));
    opacity: 0.78;
  }}
</style>
</head>
<body>
  <div class="stack">{cards}</div>
</body>
</html>"#
    )
}

/// Persistent settings for per-turn token footers (`~/.jcode/tokens-config.json`), toggled via `/tokens`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokensConfig {
    /// Whether to append a Markdown italic usage footer after completed `end_turn` prompts.
    #[serde(default = "default_footer")]
    pub footer: bool,
    /// Footer layout (`context` by default).
    #[serde(default)]
    pub style: FooterStyle,
}

/// Serde default helper returning `true` when `footer` is omitted from `tokens-config.json`.
fn default_footer() -> bool {
    true
}

impl Default for TokensConfig {
    /// Returns the default token footer configuration (`footer = true`).
    fn default() -> Self {
        Self {
            footer: true,
            style: FooterStyle::default(),
        }
    }
}

/// Reads `TokensConfig` from `config_path`, falling back to defaults if missing or invalid JSON.
pub fn read_tokens_config(config_path: &Path) -> TokensConfig {
    let Ok(content) = fs::read_to_string(config_path) else {
        return TokensConfig::default();
    };
    serde_json::from_str(&content).unwrap_or_default()
}

/// Atomically persists `cfg` to `config_path` so all chats share the same `/tokens` preference.
pub fn write_tokens_config(config_path: &Path, cfg: &TokensConfig) -> std::io::Result<()> {
    atomic_write_json_pretty(config_path, cfg)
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
pub fn measure_value_chars(v: &Value) -> usize {
    match v {
        Value::Null => 0,
        Value::Bool(b) => {
            if *b {
                4
            } else {
                5
            }
        }
        Value::Number(n) => n.to_string().len(),
        Value::String(s) => s.chars().count(),
        Value::Array(arr) => arr.iter().map(measure_value_chars).sum(),
        Value::Object(map) => {
            let is_image_block = map.get("type").and_then(Value::as_str) == Some("image");
            map.iter()
                .map(|(k, val)| {
                    // Skip base64 image payloads so image tool outputs don't inflate text token badges.
                    if is_image_block && k == "data" {
                        return 0;
                    }
                    k.chars().count() + measure_value_chars(val)
                })
                .sum()
        }
    }
}

fn measure_chars(val: Option<&Value>) -> usize {
    val.map(measure_value_chars).unwrap_or(0)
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
    /// Owning ACP session ID so `clear_session` evicts completed/stale tool metadata.
    session_id: String,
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

    /// Drops per-session usage history, pending tool queues, tool metadata, and active prompt turn metadata on `session/close`.
    pub fn clear_session(&mut self, session_id: &str) {
        self.tool_meta_by_id
            .retain(|_, meta| meta.session_id != session_id);
        self.last_usage_used_by_session.remove(session_id);
        self.last_usage_size_by_session.remove(session_id);
        self.sideband_usage_by_session.remove(session_id);
        self.kv_cache_miss_by_session.remove(session_id);
        self.pending_tools_by_session.remove(session_id);
        self.prompt_turn_meta
            .retain(|_, meta| meta.session_id != session_id);
    }

    /// Removes a cancelled/aborted prompt from `prompt_turn_meta` so it does not leak.
    pub fn discard_prompt(&mut self, prompt_id_key: &str) {
        self.prompt_turn_meta.remove(prompt_id_key);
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
        let tokens_cfg = read_tokens_config(&self.tokens_config_path);
        if !tokens_cfg.footer {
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
            .map(extract_usage_nums)
            .filter(|(i, o, _)| *i > 0.0 || *o > 0.0)
            .or_else(|| {
                sideband_usage
                    .as_ref()
                    .and_then(|v| v.as_object())
                    .map(extract_usage_nums)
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

        // Billed input includes cache reads; some providers report `inputTokens` without them.
        let total_in = if cached_tok > in_tok {
            in_tok + cached_tok
        } else {
            in_tok
        };
        let stats = FooterStats {
            ctx_used: end_used.filter(|e| *e > 0.0),
            ctx_size: ctx_size.filter(|s| *s > 0.0),
            ctx_delta: end_used.and_then(|end| {
                let baseline = turn_meta.start_used.unwrap_or(0.0);
                (end > baseline).then_some(end - baseline)
            }),
            total_in,
            cached: cached_tok,
            out: out_tok,
        };
        let mut parts = footer_parts(tokens_cfg.style, &stats);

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
                    session_id: session_id.clone(),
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_tokens_config_path(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir()
            .join(format!(
                "t3code-jcode-acp-tokens-test-{name}-{}-{nanos}",
                std::process::id()
            ))
            .join("tokens-config.json")
    }

    #[test]
    fn tokens_config_persists_style_and_toggle_across_chats() {
        let cfg_path = temp_tokens_config_path("shared");
        let cfg = TokensConfig {
            footer: true,
            style: FooterStyle::Minimal,
        };
        write_tokens_config(&cfg_path, &cfg).expect("write tokens-config.json");
        assert_eq!(read_tokens_config(&cfg_path).style, FooterStyle::Minimal);
        assert!(read_tokens_config(&cfg_path).footer);

        // Separate TokenTracker (simulating a different/new chat) picks up the saved global style.
        let mut other_chat = TokenTracker::new(cfg_path.clone());
        other_chat.record_prompt_start(&json!(1), "sess-2");
        let _ = other_chat.apply_tool_inline_tokens(json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "sess-2",
                "update": { "sessionUpdate": "usage_update", "used": 12_000, "size": 1_000_000 }
            }
        }));
        let (_sid, footer) = other_chat
            .handle_prompt_completion(&json!({
                "id": 1,
                "result": {
                    "stopReason": "end_turn",
                    "usage": { "inputTokens": 12_000, "outputTokens": 300, "cachedReadTokens": 0 }
                }
            }))
            .expect("footer should be rendered");
        assert_eq!(footer, "\n\n_+12k ctx · +300 out_");

        // Turning footer off persists globally and suppresses footers in another chat immediately.
        write_tokens_config(
            &cfg_path,
            &TokensConfig {
                footer: false,
                style: FooterStyle::Minimal,
            },
        )
        .expect("persist footer off");
        other_chat.record_prompt_start(&json!(2), "sess-2");
        assert!(
            other_chat
                .handle_prompt_completion(&json!({
                    "id": 2,
                    "result": {
                        "stopReason": "end_turn",
                        "usage": { "inputTokens": 12_000, "outputTokens": 300, "cachedReadTokens": 0 }
                    }
                }))
                .is_none()
        );

        let _ = fs::remove_dir_all(cfg_path.parent().unwrap());
    }

    #[test]
    fn measure_chars_skips_base64_image_data_and_clear_session_evicts_tool_meta() {
        let img_payload = json!([
            { "type": "image", "mimeType": "image/png", "data": "A".repeat(100_000) },
            { "type": "text", "text": "ok" }
        ]);
        let measured = measure_chars(Some(&img_payload));
        assert!(
            measured < 200,
            "base64 image payload must not inflate char estimate, got {measured}"
        );

        let mut tracker = TokenTracker::new(std::env::temp_dir().join("t3j-tokens-img-test.json"));
        let _ = tracker.apply_tool_inline_tokens(json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "sess-evict",
                "update": {
                    "sessionUpdate": "tool_call",
                    "toolCallId": "tc-1",
                    "title": "Read image",
                    "status": "completed",
                    "content": img_payload
                }
            }
        }));
        assert!(tracker.tool_meta_by_id.contains_key("tc-1"));
        tracker.clear_session("sess-evict");
        assert!(!tracker.tool_meta_by_id.contains_key("tc-1"));
    }
}

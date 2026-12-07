use crate::acp::types::TurnTokenMeta;
use crate::core::paths::atomic_write_json_pretty;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokensConfig {
    #[serde(default = "default_footer")]
    pub footer: bool,
}

fn default_footer() -> bool {
    true
}

impl Default for TokensConfig {
    fn default() -> Self {
        Self { footer: true }
    }
}

pub fn read_tokens_config(config_path: &Path) -> TokensConfig {
    let Ok(content) = fs::read_to_string(config_path) else {
        return TokensConfig::default();
    };
    serde_json::from_str(&content).unwrap_or_default()
}

pub fn write_tokens_config(config_path: &Path, cfg: &TokensConfig) {
    let _ = atomic_write_json_pretty(config_path, cfg);
}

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

pub fn format_compact_num(n: f64) -> String {
    let num = if n.is_finite() {
        n.round().max(0.0)
    } else {
        0.0
    };
    if num >= 10_000.0 {
        format!("{}k", (num / 1000.0).round() as u64)
    } else if num >= 1000.0 {
        format!("{:.1}k", num / 1000.0)
    } else {
        format!("{}", num as u64)
    }
}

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

static TOKEN_SUFFIX_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\s*·\s*[~+]\d+(?:\.\d+)?k?\s*tok$").expect("valid regex"));

pub fn strip_token_suffix(title: &str) -> String {
    TOKEN_SUFFIX_RE.replace(title, "").trim().to_string()
}

struct ToolMetaEntry {
    base_title: String,
    input_chars: usize,
    output_chars: usize,
    completed: bool,
    queued_for_actual: bool,
}

pub struct TokenTracker {
    tokens_config_path: PathBuf,
    tool_meta_by_id: HashMap<String, ToolMetaEntry>,
    last_usage_used_by_session: HashMap<String, f64>,
    pending_tools_by_session: HashMap<String, Vec<String>>,
    prompt_turn_meta: HashMap<String, TurnTokenMeta>,
    compaction_seq: u64,
}

fn id_key(id: &Value) -> Option<String> {
    if id.is_null() {
        None
    } else {
        Some(serde_json::to_string(id).unwrap_or_default())
    }
}

impl TokenTracker {
    pub fn new(tokens_config_path: PathBuf) -> Self {
        Self {
            tokens_config_path,
            tool_meta_by_id: HashMap::new(),
            last_usage_used_by_session: HashMap::new(),
            pending_tools_by_session: HashMap::new(),
            prompt_turn_meta: HashMap::new(),
            compaction_seq: 0,
        }
    }

    pub fn record_prompt_start(&mut self, req_id: &Value, session_id: &str) {
        let Some(key) = id_key(req_id) else {
            return;
        };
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

    pub fn handle_prompt_completion(&mut self, parsed: &Value) -> Option<(String, String)> {
        let key = parsed.get("id").and_then(id_key)?;
        let turn_meta = self.prompt_turn_meta.remove(&key)?;
        let result = parsed.get("result")?.as_object()?;
        if result.get("stopReason").and_then(|v| v.as_str()) != Some("end_turn") {
            return None;
        }
        if !read_tokens_config(&self.tokens_config_path).footer {
            return None;
        }
        let u = result.get("usage")?.as_object()?;
        let in_tok = u.get("inputTokens").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let out_tok = u
            .get("outputTokens")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0);
        let cached_tok = u
            .get("cachedReadTokens")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0);
        if in_tok == 0.0 && out_tok == 0.0 {
            return None;
        }

        let mut parts = Vec::new();
        if cached_tok > 0.0 {
            parts.push(format!(
                "{} in ({} cached)",
                format_compact_num(in_tok),
                format_compact_num(cached_tok)
            ));
        } else {
            parts.push(format!("{} in", format_compact_num(in_tok)));
        }
        parts.push(format!("{} out", format_compact_num(out_tok)));
        if let (Some(start), Some(end)) = (
            turn_meta.start_used,
            self.last_usage_used_by_session
                .get(&turn_meta.session_id)
                .copied(),
        ) && end > start
        {
            parts.push(format!("+{} ctx", format_compact_num(end - start)));
        }
        let tool_count = turn_meta.tool_ids.len();
        if tool_count > 0 {
            parts.push(format!(
                "{tool_count} {}",
                if tool_count == 1 { "tool" } else { "tools" }
            ));
        }
        Some((turn_meta.session_id, format!("\n\n_{}_", parts.join(" · "))))
    }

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
            let prev = self
                .last_usage_used_by_session
                .insert(session_id.clone(), used);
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
                    let extra = json!({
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
                    return (msg, vec![extra]);
                }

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

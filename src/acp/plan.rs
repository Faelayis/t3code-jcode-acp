//! Translates J-Code `todo` tool call updates into T3 ACP `plan_update` and `plan_removed` notifications.
//!
//! Contract notes:
//! - Always emits a non-empty `priority` (`"high"`, `"medium"`, `"low"`) on every `PlanEntry`,
//!   because T3's `effect-acp` schema drops notifications missing required fields.
//! - Parses leading JSON payloads after `\nPlan:\n` even when followed by `Goals:` or `Plan change:` sections.

// Ref: refs/t3code/main/packages/effect-acp/src/_generated/schema-v1.gen.ts (PlanEntry requires priority)
// Ref: refs/t3code/main/packages/effect-acp/src/_generated/schema.gen.ts (PlanUpdateContent, PlanEntry)
// Ref: refs/t3code/main/packages/provider-acp/src/server/runtimeModel.ts (plan_update/plan_removed)
// Ref: refs/t3code/main/packages/provider-acp/src/server/adapter.ts (plans keyed by nativePlanId)
// Ref: refs/jcode/master/src/cli/acp.rs (tool_title("todo") == "Updating plan")
// Ref: refs/jcode/master/crates/jcode-app-core/src/tool/todo.rs (TodoTool output with Plan:/Goals:/Plan change:)
// Ref: refs/jcode/master/crates/jcode-protocol/src/wire/events.rs (SwarmStatus, SwarmPlan, Todos)

use crate::acp::types::{PlanEntry, PlanItemStatus};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

/// Extracts a human-readable plan title from a J-Code `todo` tool update, if present.
///
/// Inspects `rawInput.plan.title` first, then scans `content` text blocks for J-Code's
/// `\nPlan:\n` marker followed by a leading JSON object (ignoring trailing `Goals:` or
/// `Plan change:` markdown/text sections via streaming deserialization).
pub fn extract_plan_title(update: &serde_json::Map<String, Value>) -> Option<String> {
    if let Some(from_raw) = update
        .get("rawInput")
        .and_then(|v| v.get("plan"))
        .and_then(|v| v.get("title"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(from_raw.to_string());
    }
    if let Some(blocks) = update.get("content").and_then(|v| v.as_array()) {
        for block in blocks {
            let text = block
                .get("content")
                .and_then(|c| c.get("text"))
                .and_then(|v| v.as_str())
                .or_else(|| block.get("text").and_then(|v| v.as_str()));
            let Some(txt) = text else {
                continue;
            };
            // Stream-parse only the first JSON value after `\nPlan:\n` so trailing `Goals:` /
            // `Plan change:` sections do not trigger a trailing-characters parse error.
            if let Some(idx) = txt.find("\nPlan:\n") {
                let tail = txt[idx + 7..].trim_start();
                if let Some(Ok(parsed)) = serde_json::Deserializer::from_str(tail)
                    .into_iter::<Value>()
                    .next()
                    && let Some(title) = parsed
                        .get("title")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                {
                    return Some(title.to_string());
                }
            }
        }
    }
    None
}

// Ref: refs/t3code/main/packages/effect-acp/src/_generated/schema-v1.gen.ts (PlanEntryPriority: high | medium | low)
/// Normalizes an arbitrary priority label onto T3 Code's required `"high"`, `"medium"`, or `"low"` set.
///
/// Maps `"p0"`/`"p1"`/`"urgent"` to `"high"`, `"p3"`/`"low"` to `"low"`, and defaults everything
/// else (including `None`) to `"medium"` so `PlanEntry.priority` is never omitted.
pub fn normalize_plan_priority(raw: Option<&str>) -> &'static str {
    match raw
        .map(str::trim)
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "high" | "p0" | "p1" | "urgent" => "high",
        "low" | "p3" => "low",
        _ => "medium",
    }
}

/// Normalizes J-Code todo status strings onto `PlanItemStatus` (`Pending` fallback for unknown values).
pub fn normalize_plan_status(status: &str) -> PlanItemStatus {
    match status.trim().to_ascii_lowercase().as_str() {
        "completed" | "done" | "finished" => PlanItemStatus::Completed,
        "cancelled" | "canceled" | "skipped" => PlanItemStatus::Cancelled,
        "in_progress" | "in-progress" | "active" | "running" => PlanItemStatus::InProgress,
        _ => PlanItemStatus::Pending,
    }
}

/// Extracts and parses a leading JSON array (`[...]`) from `text`, ignoring trailing non-JSON lines.
///
/// Tracks string escapes and bracket nesting depth so `\nPlan:\n`, `Goals:`, or `Plan change:`
/// sections appended after the leading todo JSON array do not break deserialization.
pub fn parse_leading_json_array(text: &str) -> Option<Vec<Value>> {
    let trimmed = text.trim_start();
    if !trimmed.starts_with('[') {
        return None;
    }
    let mut depth = 0i32;
    let mut in_str = false;
    let mut esc = false;
    for (idx, ch) in trimmed.char_indices() {
        if in_str {
            if esc {
                esc = false;
            } else if ch == '\\' {
                esc = true;
            } else if ch == '"' {
                in_str = false;
            }
            continue;
        }
        if ch == '"' {
            in_str = true;
        } else if ch == '[' {
            depth += 1;
        } else if ch == ']' {
            depth -= 1;
            if depth == 0 {
                let slice = &trimmed[..=idx];
                return serde_json::from_str::<Value>(slice)
                    .ok()
                    .and_then(|v| v.as_array().cloned());
            }
        }
    }
    None
}

/// Converts raw JSON todo/plan item objects into normalized `PlanEntry` values.
///
/// Accepts `content`, `name`, or `title` as the entry text, drops blank entries, and returns
/// `None` if `items` is empty or yields no valid entries.
pub fn to_plan_entries(items: &[Value]) -> Option<Vec<PlanEntry>> {
    if items.is_empty() {
        return None;
    }
    let mut entries = Vec::new();
    for item in items {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let content = obj
            .get("content")
            .or_else(|| obj.get("name"))
            .or_else(|| obj.get("title"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("");
        if content.is_empty() {
            continue;
        }
        let status = obj
            .get("status")
            .and_then(|v| v.as_str())
            .map(normalize_plan_status)
            .unwrap_or(PlanItemStatus::Pending);
        let priority =
            normalize_plan_priority(obj.get("priority").and_then(|v| v.as_str())).to_string();
        entries.push(PlanEntry {
            content: content.to_string(),
            status,
            priority,
        });
    }
    if entries.is_empty() {
        None
    } else {
        Some(entries)
    }
}

/// Tracks active plans per `(session, slot)` and emits `plan_removed` before switching plans or clearing.
///
/// Separate slots (`"todo"`, `"swarm_plan"`, `"swarm_status"`) emit independent `planId`s so
/// J-Code `/swarm` updates never clobber a session's `todo` checklist in T3 Code's `plans` map.
#[derive(Default)]
pub struct PlanTracker {
    /// Set of `(session_id, toolCallId)` pairs identified as plan/todo tools so follow-up updates
    /// without titles stay tracked and are evicted on `clear_session`.
    plan_tool_call_ids: HashSet<(String, String)>,
    /// Last serialized `{ planId, entries }` signature emitted per `(session, slot)` for deduplication.
    last_emitted_plan: HashMap<(String, &'static str), String>,
    /// Latest extracted `todo` plan title (`planId`) per session, defaulting to `"jcode-plan"` when absent.
    plan_title_by_session: HashMap<String, String>,
    /// Currently active `planId` per `(session, slot)`, used to emit `plan_removed` on clear or ID switch.
    active_plan_id: HashMap<(String, &'static str), String>,
    /// Last emitted swarm subagent signature per `(session_id, call_id)` to prevent multi-worker
    /// oscillation and ensure clean eviction on `clear_session`.
    swarm_subagents: HashMap<(String, String), String>,
}

/// Result of parsing a single `tool_call` or `tool_call_update` payload for plan state.
enum ExtractedPlan {
    /// Non-empty normalized list of plan entries to emit via `plan_update`.
    Entries(Vec<PlanEntry>),
    /// Explicit empty list (`[]`) signaling the active plan was cleared (`plan_removed`).
    Cleared,
}

impl PlanTracker {
    /// Creates an empty `PlanTracker` with no tracked tool calls or active session plans.
    pub fn new() -> Self {
        Self::default()
    }

    /// Removes all cached plan state (`last_emitted`, title, active IDs, swarm subagents) when a session closes.
    pub fn clear_session(&mut self, session_id: &str) {
        self.plan_tool_call_ids.retain(|(sid, _)| sid != session_id);
        self.last_emitted_plan
            .retain(|(sid, _), _| sid != session_id);
        self.plan_title_by_session.remove(session_id);
        self.active_plan_id.retain(|(sid, _), _| sid != session_id);
        self.swarm_subagents.retain(|(sid, _), _| sid != session_id);
    }

    /// Extracts plan entries or a clear signal from a `tool_call` / `tool_call_update` object.
    ///
    /// Inspects leading JSON arrays inside `content` text blocks first, then falls back to
    /// `rawInput.phases[].lanes[].items[]` and `rawInput.todos` / `rawInput.items`.
    fn extract_plan_entries_from_update(
        &mut self,
        session_id: &str,
        update: &serde_json::Map<String, Value>,
    ) -> Option<ExtractedPlan> {
        let su = update.get("sessionUpdate").and_then(|v| v.as_str())?;
        if su != "tool_call" && su != "tool_call_update" {
            return None;
        }
        let title = update
            .get("title")
            .and_then(|v| v.as_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        let tool_call_id = update
            .get("toolCallId")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let is_plan_title =
            title == "updating plan" || title.contains("todo") || title.contains("plan");
        if is_plan_title && !tool_call_id.is_empty() {
            self.plan_tool_call_ids
                .insert((session_id.to_string(), tool_call_id.to_string()));
        }
        // Keep matching follow-up updates by `(session_id, toolCallId)` because they often omit `title`.
        let tracked = is_plan_title
            || (!tool_call_id.is_empty()
                && self
                    .plan_tool_call_ids
                    .contains(&(session_id.to_string(), tool_call_id.to_string())));
        if !tracked {
            return None;
        }

        if let Some(blocks) = update.get("content").and_then(|v| v.as_array()) {
            for block in blocks {
                let text = block
                    .get("content")
                    .and_then(|c| c.get("text"))
                    .and_then(|v| v.as_str())
                    .or_else(|| block.get("text").and_then(|v| v.as_str()));
                if let Some(txt) = text
                    && let Some(arr) = parse_leading_json_array(txt)
                {
                    if arr.is_empty() {
                        return Some(ExtractedPlan::Cleared);
                    }
                    if let Some(entries) = to_plan_entries(&arr) {
                        return Some(ExtractedPlan::Entries(entries));
                    }
                }
            }
        }

        if let Some(raw) = update.get("rawInput").and_then(|v| v.as_object()) {
            // Flatten structured `phases -> lanes -> items` plans in insertion order.
            if let Some(phases) = raw.get("phases").and_then(|v| v.as_array()) {
                let mut flat = Vec::new();
                for phase in phases {
                    if let Some(lanes) = phase.get("lanes").and_then(|v| v.as_array()) {
                        for lane in lanes {
                            if let Some(items) = lane.get("items").and_then(|v| v.as_array()) {
                                flat.extend(items.iter().cloned());
                            }
                        }
                    }
                }
                if let Some(entries) = to_plan_entries(&flat) {
                    return Some(ExtractedPlan::Entries(entries));
                }
            }
            if let Some(arr) = raw
                .get("todos")
                .or_else(|| raw.get("items"))
                .and_then(|v| v.as_array())
            {
                if arr.is_empty() {
                    return Some(ExtractedPlan::Cleared);
                }
                if let Some(entries) = to_plan_entries(arr) {
                    return Some(ExtractedPlan::Entries(entries));
                }
            }
        }

        None
    }

    /// Inspects an outbound `session/update` notification and synthesizes zero or more ACP
    /// `plan_removed` / `plan_update` JSON-RPC notifications.
    ///
    /// Behavior:
    /// - Emits `plan_removed` when an empty todo list clears an active plan or when the session's
    ///   `planId` changes to a new title.
    /// - Deduplicates consecutive identical `{ planId, entries }` payloads per session so repeated
    ///   `tool_call_update` frames do not spam the T3 Code UI.
    pub fn maybe_emit_plan_update(&mut self, msg: &Value) -> Vec<Value> {
        if msg.get("method").and_then(|v| v.as_str()) != Some("session/update") {
            return Vec::new();
        }
        let Some(params) = msg.get("params").and_then(|v| v.as_object()) else {
            return Vec::new();
        };
        let Some(session_id) = params
            .get("sessionId")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
        else {
            return Vec::new();
        };
        let Some(update) = params.get("update").and_then(|v| v.as_object()) else {
            return Vec::new();
        };

        if let Some(title) = extract_plan_title(update) {
            self.plan_title_by_session
                .insert(session_id.to_string(), title);
        }
        let entries = match self.extract_plan_entries_from_update(session_id, update) {
            Some(ExtractedPlan::Entries(entries)) => Some(entries),
            Some(ExtractedPlan::Cleared) => None,
            None => return Vec::new(),
        };

        let plan_id = self
            .plan_title_by_session
            .get(session_id)
            .cloned()
            .unwrap_or_else(|| "jcode-plan".to_string());
        self.emit_slot_update(session_id, "todo", plan_id, entries)
    }

    /// Translates a J-Code `todos` daemon push event (`ServerEvent::Todos`) into ACP
    /// `plan_update` / `plan_removed` notifications on the `"todo"` slot.
    ///
    /// Keeps the session's todo checklist in sync even when swarm workers update or complete
    /// items directly in the daemon without the coordinator issuing another `todo` tool call.
    pub fn emit_todos_snapshot(
        &mut self,
        session_id: &str,
        event: &serde_json::Map<String, Value>,
    ) -> Vec<Value> {
        let Some(raw_payload) = event.get("payload") else {
            return Vec::new();
        };
        let parsed_owned;
        let payload = match raw_payload {
            Value::String(text) => {
                let Ok(v) = serde_json::from_str::<Value>(text) else {
                    return Vec::new();
                };
                parsed_owned = v;
                &parsed_owned
            }
            other => other,
        };

        let entries = match payload {
            Value::Object(obj) => {
                if let Some(title) = obj
                    .get("plan")
                    .and_then(|v| v.get("title"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    self.plan_title_by_session
                        .insert(session_id.to_string(), title.to_string());
                }
                let Some(arr) = obj
                    .get("todos")
                    .or_else(|| obj.get("items"))
                    .and_then(Value::as_array)
                else {
                    return Vec::new();
                };
                if arr.is_empty() {
                    None
                } else {
                    let Some(entries) = to_plan_entries(arr) else {
                        return Vec::new();
                    };
                    Some(entries)
                }
            }
            Value::Array(arr) => {
                if arr.is_empty() {
                    None
                } else {
                    let Some(entries) = to_plan_entries(arr) else {
                        return Vec::new();
                    };
                    Some(entries)
                }
            }
            _ => return Vec::new(),
        };

        let plan_id = self
            .plan_title_by_session
            .get(session_id)
            .cloned()
            .unwrap_or_else(|| "jcode-plan".to_string());
        self.emit_slot_update(session_id, "todo", plan_id, entries)
    }

    /// Translates a J-Code `swarm_plan` server event into ACP `plan_update` / `plan_removed`
    /// notifications on an isolated `"swarm_plan"` slot (`planId = "swarm:<swarm_id>"`).
    pub fn emit_swarm_plan(
        &mut self,
        session_id: &str,
        event: &serde_json::Map<String, Value>,
    ) -> Vec<Value> {
        let Some(items) = event.get("items").and_then(Value::as_array) else {
            return Vec::new();
        };
        let plan_id = event
            .get("swarm_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|id| format!("swarm:{id}"))
            .unwrap_or_else(|| "jcode-swarm".to_string());
        if items.is_empty() {
            return self.emit_slot_update(session_id, "swarm_plan", plan_id, None);
        }
        let entries: Vec<PlanEntry> = items
            .iter()
            .filter_map(|item| {
                let obj = item.as_object()?;
                let base = obj
                    .get("content")
                    .or_else(|| obj.get("name"))
                    .or_else(|| obj.get("title"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())?;
                let assigned = obj
                    .get("assigned_to")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let content = match assigned {
                    Some(owner) => format!("{base} ({owner})"),
                    None => base.to_string(),
                };
                let status = obj
                    .get("status")
                    .and_then(Value::as_str)
                    .map(normalize_plan_status)
                    .unwrap_or(PlanItemStatus::Pending);
                let priority = normalize_plan_priority(obj.get("priority").and_then(Value::as_str))
                    .to_string();
                Some(PlanEntry {
                    content,
                    status,
                    priority,
                })
            })
            .collect();
        if entries.is_empty() {
            return Vec::new();
        }
        self.emit_slot_update(session_id, "swarm_plan", plan_id, Some(entries))
    }

    /// Translates a J-Code `swarm_status` server event into ACP `plan_update` / `plan_removed`
    /// notifications on an isolated `"swarm_status"` slot (`planId = "jcode-swarm-members"`).
    ///
    /// Suppresses solo non-swarm status updates (single non-headless member) so normal single-agent
    /// turns never pop up a spurious swarm checklist card.
    pub fn emit_swarm_status(
        &mut self,
        session_id: &str,
        event: &serde_json::Map<String, Value>,
    ) -> Vec<Value> {
        let Some(members) = event.get("members").and_then(Value::as_array) else {
            return Vec::new();
        };
        let plan_id = "jcode-swarm-members".to_string();
        let has_headless = members.iter().any(|m| {
            m.get("is_headless")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        });
        if members.len() <= 1 && !has_headless {
            return self.emit_slot_update(session_id, "swarm_status", plan_id, None);
        }
        let entries: Vec<PlanEntry> = members
            .iter()
            .filter_map(|member| {
                let obj = member.as_object()?;
                let name = obj
                    .get("friendly_name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        obj.get("session_id")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                    })?;
                let raw_status = obj
                    .get("status")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("");
                let is_clean_detail = |s: &&str| {
                    !s.is_empty()
                        && !s.contains("<t3_code_instructions>")
                        && !s.contains("<user_request>")
                };
                let detail = obj
                    .get("task_label")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(is_clean_detail)
                    .or_else(|| {
                        obj.get("detail")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(is_clean_detail)
                    });
                let content = match detail {
                    Some(d) => format!("{name}: {d}"),
                    None if !raw_status.is_empty() => format!("{name} ({raw_status})"),
                    None => name.to_string(),
                };
                let status = match raw_status.to_ascii_lowercase().as_str() {
                    "failed" | "stopped" | "error" => PlanItemStatus::Cancelled,
                    "working" => PlanItemStatus::InProgress,
                    other => normalize_plan_status(other),
                };
                Some(PlanEntry {
                    content,
                    status,
                    priority: "medium".to_string(),
                })
            })
            .collect();
        if entries.is_empty() {
            return Vec::new();
        }
        self.emit_slot_update(session_id, "swarm_status", plan_id, Some(entries))
    }

    /// Translates an Antigravity on-disk `swarm/members.json` roster into ACP `plan_update` /
    /// `plan_removed` notifications on an isolated `"agy_swarm"` slot (`planId = "agy-swarm"`).
    ///
    /// Skips the `"coordinator"` member and sorts workers deterministically by handle.
    pub fn emit_agy_swarm_members(
        &mut self,
        session_id: &str,
        roster: &serde_json::Map<String, Value>,
    ) -> Vec<Value> {
        let Some(members) = roster.get("members").and_then(Value::as_object) else {
            return Vec::new();
        };
        let plan_id = "agy-swarm".to_string();
        let mut names: Vec<&String> = members.keys().collect();
        names.sort();
        let entries: Vec<PlanEntry> = names
            .into_iter()
            .filter_map(|name| {
                let obj = members.get(name)?.as_object()?;
                if obj.get("role").and_then(Value::as_str) == Some("coordinator") {
                    return None;
                }
                let killed = obj.get("killed").and_then(Value::as_bool).unwrap_or(false)
                    || obj.get("desired_state").and_then(Value::as_str) == Some("KILLED")
                    || obj.get("phase").and_then(Value::as_str) == Some("KILLED");
                let stopped = obj.get("desired_state").and_then(Value::as_str) == Some("STOPPED")
                    || obj.get("phase").and_then(Value::as_str) == Some("STOPPED");
                let parked = matches!(
                    obj.get("wake_mode").and_then(Value::as_str),
                    Some("mentions" | "anything")
                );
                let (state_label, status) = if killed {
                    ("killed", PlanItemStatus::Cancelled)
                } else if stopped {
                    ("stopped", PlanItemStatus::Completed)
                } else if parked {
                    ("waiting", PlanItemStatus::Pending)
                } else {
                    ("working", PlanItemStatus::InProgress)
                };
                Some(PlanEntry {
                    content: format!("@{name} ({state_label})"),
                    status,
                    priority: "medium".to_string(),
                })
            })
            .collect();
        if entries.is_empty() {
            return self.emit_slot_update(session_id, "agy_swarm", plan_id, None);
        }
        self.emit_slot_update(session_id, "agy_swarm", plan_id, Some(entries))
    }

    /// Emits `plan_removed` / `plan_update` for a single `(session_id, slot)` with deduplication.
    fn emit_slot_update(
        &mut self,
        session_id: &str,
        slot: &'static str,
        plan_id: String,
        entries: Option<Vec<PlanEntry>>,
    ) -> Vec<Value> {
        let key = (session_id.to_string(), slot);
        let Some(entries) = entries else {
            if let Some(prev_id) = self.active_plan_id.remove(&key) {
                self.last_emitted_plan.remove(&key);
                return vec![json!({
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": {
                        "sessionId": session_id,
                        "update": {
                            "sessionUpdate": "plan_removed",
                            "planId": prev_id
                        }
                    }
                })];
            }
            return Vec::new();
        };

        let mut emitted = Vec::new();
        if let Some(prev_id) = self.active_plan_id.get(&key)
            && prev_id != &plan_id
        {
            emitted.push(json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": session_id,
                    "update": {
                        "sessionUpdate": "plan_removed",
                        "planId": prev_id
                    }
                }
            }));
        }
        self.active_plan_id.insert(key.clone(), plan_id.clone());
        // Serialize `(planId, entries)` as a canonical change detector to suppress duplicate updates.
        let sig = serde_json::to_string(&json!({ "planId": &plan_id, "entries": &entries }))
            .unwrap_or_default();
        if self.last_emitted_plan.get(&key) == Some(&sig) {
            return emitted;
        }
        self.last_emitted_plan.insert(key, sig);
        emitted.push(json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": session_id,
                "update": {
                    "sessionUpdate": "plan_update",
                    "plan": {
                        "planId": plan_id,
                        "type": "items",
                        "entries": entries
                    }
                }
            }
        }));
        emitted
    }

    /// Translates a J-Code `swarm_status` event into native T3 ACP `tool_call` / `tool_call_update`
    /// notifications annotated with `_meta["t3code.jcode/subagent"]` when the `subagents`
    /// experiment is active in the live T3 server.
    pub fn emit_swarm_subagent_updates(
        &mut self,
        session_id: &str,
        event: &serde_json::Map<String, Value>,
    ) -> Vec<Value> {
        let Some(members) = event.get("members").and_then(Value::as_array) else {
            return Vec::new();
        };
        let has_headless = members.iter().any(|m| {
            m.get("is_headless")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        });
        if members.len() <= 1 && !has_headless {
            return Vec::new();
        }
        let mut emitted = Vec::new();
        for member in members {
            let Some(obj) = member.as_object() else {
                continue;
            };
            let role = obj.get("role").and_then(Value::as_str).unwrap_or("");
            if role.eq_ignore_ascii_case("coordinator") {
                continue;
            }
            let Some(member_sid) = obj
                .get("session_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let name = obj
                .get("friendly_name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(member_sid);
            let raw_status = obj
                .get("status")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("")
                .to_ascii_lowercase();
            let sub_status = match raw_status.as_str() {
                "failed" | "error" => "failed",
                "stopped" | "completed" | "done" | "idle" => "completed",
                _ => "running",
            };
            let detail = obj
                .get("task_label")
                .or_else(|| obj.get("detail"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.starts_with("<t3_code_instructions>"))
                .unwrap_or("");
            let model = obj
                .get("model")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());

            let call_id = format!("jcode-swarm:{member_sid}");
            let sig = format!("{sub_status}|{name}|{detail}|{}", model.unwrap_or(""));
            let worker_key = (session_id.to_string(), call_id.clone());
            let prev = self.swarm_subagents.get(&worker_key);
            if prev.is_some_and(|p| p == &sig) {
                continue;
            }
            let is_new = prev.is_none();
            self.swarm_subagents.insert(worker_key, sig);
            let update_kind = if is_new {
                "tool_call"
            } else {
                "tool_call_update"
            };
            let tool_status = match sub_status {
                "failed" => "failed",
                "completed" => "completed",
                _ => "in_progress",
            };
            emitted.push(json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": session_id,
                    "update": {
                        "sessionUpdate": update_kind,
                        "toolCallId": call_id,
                        "title": format!("Swarm worker @{name}"),
                        "kind": "other",
                        "status": tool_status,
                        "_meta": {
                            "t3code.jcode/subagent": {
                                "nativeTaskId": call_id,
                                "childSessionId": member_sid,
                                "prompt": detail,
                                "title": format!("@{name}"),
                                "model": model,
                                "status": sub_status,
                                "result": Value::Null
                            }
                        }
                    }
                }
            }));
        }
        emitted
    }
}

/// Annotates outbound `tool_call` / `tool_call_update` payloads for subagent/swarm launcher tools
/// with `_meta["t3code.jcode/subagent"]` when the `subagents` experiment is live in T3.
pub fn annotate_subagent_tool_call(msg: &mut Value) {
    if msg.get("method").and_then(Value::as_str) != Some("session/update") {
        return;
    }
    let Some(upd) = msg
        .get_mut("params")
        .and_then(|p| p.get_mut("update"))
        .and_then(Value::as_object_mut)
    else {
        return;
    };
    let kind = upd
        .get("sessionUpdate")
        .and_then(Value::as_str)
        .unwrap_or("");
    if kind != "tool_call" && kind != "tool_call_update" {
        return;
    }
    let Some(tool_call_id) = upd
        .get("toolCallId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
    else {
        return;
    };
    let title = upd.get("title").and_then(Value::as_str).unwrap_or("");
    let raw_input = upd.get("rawInput").and_then(Value::as_object);
    let raw_name = upd
        .get("name")
        .or_else(|| upd.get("toolName"))
        .and_then(Value::as_str)
        .or_else(|| {
            raw_input
                .and_then(|r| r.get("name"))
                .and_then(Value::as_str)
        })
        .unwrap_or("");
    let lower_name = raw_name.trim().to_ascii_lowercase();
    let lower_title = title.trim().to_ascii_lowercase();

    let is_swarm_add = lower_name == "swarm"
        && raw_input
            .and_then(|r| r.get("action"))
            .and_then(Value::as_str)
            .is_some_and(|a| a.eq_ignore_ascii_case("add"));
    let is_subagent_tool = matches!(
        lower_name.as_str(),
        "subagent" | "agent" | "task" | "invoke_subagent"
    ) || is_swarm_add
        || lower_title.starts_with("add swarm worker")
        || lower_title.starts_with("run subagent");
    if !is_subagent_tool {
        return;
    }

    let raw_status = upd
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    let sub_status = match raw_status.as_str() {
        "failed" | "error" => "failed",
        "completed" | "done" => "completed",
        _ => "running",
    };
    let prompt = raw_input
        .and_then(|r| {
            r.get("prompt")
                .or_else(|| r.get("brief"))
                .or_else(|| r.get("task"))
        })
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let sub_title = raw_input
        .and_then(|r| {
            r.get("description")
                .or_else(|| r.get("role"))
                .or_else(|| r.get("name"))
        })
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| {
            let t = title.trim();
            if t.is_empty() {
                None
            } else {
                Some(t.to_string())
            }
        });
    let model = raw_input
        .and_then(|r| r.get("model"))
        .and_then(Value::as_str)
        .map(str::to_string);

    let meta_obj = upd
        .entry("_meta".to_string())
        .or_insert_with(|| Value::Object(serde_json::Map::new()));
    if let Some(meta_map) = meta_obj.as_object_mut()
        && !meta_map.contains_key("t3code.jcode/subagent")
    {
        meta_map.insert(
            "t3code.jcode/subagent".to_string(),
            json!({
                "nativeTaskId": tool_call_id,
                "childSessionId": Value::Null,
                "prompt": prompt,
                "title": sub_title,
                "model": model,
                "status": sub_status,
                "result": Value::Null
            }),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn swarm_subagent_updates_do_not_oscillate_with_multiple_workers_and_clear_on_close() {
        let mut tracker = PlanTracker::new();
        let tick1 = json!({
            "members": [
                { "session_id": "s-a", "friendly_name": "alpha", "status": "running", "detail": "task a" },
                { "session_id": "s-b", "friendly_name": "beta", "status": "running", "detail": "task b" }
            ]
        });
        let e1 = tracker.emit_swarm_subagent_updates("sess-1", tick1.as_object().unwrap());
        assert_eq!(e1.len(), 2);

        // Worker B completes while worker A is unchanged -> only B should emit.
        let tick2 = json!({
            "members": [
                { "session_id": "s-a", "friendly_name": "alpha", "status": "running", "detail": "task a" },
                { "session_id": "s-b", "friendly_name": "beta", "status": "completed", "detail": "task b" }
            ]
        });
        let e2 = tracker.emit_swarm_subagent_updates("sess-1", tick2.as_object().unwrap());
        assert_eq!(e2.len(), 1);
        assert_eq!(
            e2[0]
                .pointer("/params/update/toolCallId")
                .and_then(Value::as_str),
            Some("jcode-swarm:s-b")
        );

        // Repeating tick2 must emit 0 updates (previously oscillated back to A forever).
        let e3 = tracker.emit_swarm_subagent_updates("sess-1", tick2.as_object().unwrap());
        assert!(e3.is_empty(), "unchanged workers must not oscillate");

        // Closing the session must evict swarm_subagents cleanly.
        tracker.clear_session("sess-1");
        assert!(tracker.swarm_subagents.is_empty());
    }
}

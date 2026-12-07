//! Translates J-Code `todo` tool call updates into T3 ACP `plan_update` and `plan_removed` notifications.
//!
//! Contract notes:
//! - Always emits a non-empty `priority` (`"high"`, `"medium"`, `"low"`) on every `PlanEntry`,
//!   because T3's `effect-acp` schema drops notifications missing required fields.
//! - Parses leading JSON payloads after `\nPlan:\n` even when followed by `Goals:` or `Plan change:` sections.

// Ref: refs/t3code/packages/effect-acp/src/_generated/schema-v1.gen.ts (PlanEntry requires priority)
// Ref: refs/t3code/packages/effect-acp/src/_generated/schema.gen.ts (PlanUpdateContent, PlanEntry)
// Ref: refs/t3code/packages/provider-acp/src/server/runtimeModel.ts (plan_update/plan_removed)
// Ref: refs/jcode/src/cli/acp.rs (tool_title("todo") == "Updating plan")
// Ref: refs/jcode/crates/jcode-app-core/src/tool/todo.rs (TodoTool output with Plan:/Goals:/Plan change:)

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

// Ref: refs/t3code/packages/effect-acp/src/_generated/schema-v1.gen.ts (PlanEntryPriority: high | medium | low)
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

/// Tracks active plans per session and emits `plan_removed` before switching plans or clearing `todos: []`.
#[derive(Default)]
pub struct PlanTracker {
    /// Set of `toolCallId`s identified as plan/todo tools so follow-up updates without titles stay tracked.
    plan_tool_call_ids: HashSet<String>,
    /// Last serialized `{ planId, entries }` signature emitted per session for deduplication.
    last_emitted_plan_by_session: HashMap<String, String>,
    /// Latest extracted plan title (`planId`) per session, defaulting to `"jcode-plan"` when absent.
    plan_title_by_session: HashMap<String, String>,
    /// Currently active `planId` per session, used to emit `plan_removed` on clear or title switch.
    active_plan_id_by_session: HashMap<String, String>,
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

    /// Removes all cached plan state (`last_emitted`, title, active ID) when a session closes.
    pub fn clear_session(&mut self, session_id: &str) {
        self.last_emitted_plan_by_session.remove(session_id);
        self.plan_title_by_session.remove(session_id);
        self.active_plan_id_by_session.remove(session_id);
    }

    /// Extracts plan entries or a clear signal from a `tool_call` / `tool_call_update` object.
    ///
    /// Inspects leading JSON arrays inside `content` text blocks first, then falls back to
    /// `rawInput.phases[].lanes[].items[]` and `rawInput.todos` / `rawInput.items`.
    fn extract_plan_entries_from_update(
        &mut self,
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
            self.plan_tool_call_ids.insert(tool_call_id.to_string());
        }
        // Keep matching follow-up updates by `toolCallId` because they often omit `title`.
        let tracked = is_plan_title
            || (!tool_call_id.is_empty() && self.plan_tool_call_ids.contains(tool_call_id));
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
        let entries = match self.extract_plan_entries_from_update(update) {
            Some(ExtractedPlan::Entries(entries)) => entries,
            Some(ExtractedPlan::Cleared) => {
                if let Some(prev_id) = self.active_plan_id_by_session.remove(session_id) {
                    self.last_emitted_plan_by_session.remove(session_id);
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
            }
            None => return Vec::new(),
        };

        let plan_id = self
            .plan_title_by_session
            .get(session_id)
            .cloned()
            .unwrap_or_else(|| "jcode-plan".to_string());
        let mut emitted = Vec::new();
        if let Some(prev_id) = self.active_plan_id_by_session.get(session_id)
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
        self.active_plan_id_by_session
            .insert(session_id.to_string(), plan_id.clone());
        // Serialize `(planId, entries)` as a canonical change detector to suppress duplicate updates.
        let sig = serde_json::to_string(&json!({ "planId": &plan_id, "entries": &entries }))
            .unwrap_or_default();
        if self.last_emitted_plan_by_session.get(session_id) == Some(&sig) {
            return emitted;
        }
        self.last_emitted_plan_by_session
            .insert(session_id.to_string(), sig);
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
}

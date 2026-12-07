use crate::acp::types::{PlanEntry, PlanItemStatus};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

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
            if let Some(idx) = txt.find("\nPlan:\n")
                && let Ok(parsed) = serde_json::from_str::<Value>(txt[idx + 7..].trim())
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
    None
}

pub fn normalize_plan_status(status: &str) -> PlanItemStatus {
    match status.trim().to_ascii_lowercase().as_str() {
        "completed" | "done" | "finished" => PlanItemStatus::Completed,
        "cancelled" | "canceled" | "skipped" => PlanItemStatus::Cancelled,
        "in_progress" | "in-progress" | "active" | "running" => PlanItemStatus::InProgress,
        _ => PlanItemStatus::Pending,
    }
}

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
        let priority = obj
            .get("priority")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());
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

#[derive(Default)]
pub struct PlanTracker {
    plan_tool_call_ids: HashSet<String>,
    last_emitted_plan_by_session: HashMap<String, String>,
    plan_title_by_session: HashMap<String, String>,
    active_plan_id_by_session: HashMap<String, String>,
}

impl PlanTracker {
    pub fn new() -> Self {
        Self::default()
    }

    fn extract_plan_entries_from_update(
        &mut self,
        update: &serde_json::Map<String, Value>,
    ) -> Option<Vec<PlanEntry>> {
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
                    && let Some(entries) = to_plan_entries(&arr)
                {
                    return Some(entries);
                }
            }
        }

        if let Some(raw) = update.get("rawInput").and_then(|v| v.as_object()) {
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
                    return Some(entries);
                }
            }
            if let Some(arr) = raw
                .get("todos")
                .or_else(|| raw.get("items"))
                .and_then(|v| v.as_array())
                && let Some(entries) = to_plan_entries(arr)
            {
                return Some(entries);
            }
        }

        None
    }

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
        let Some(entries) = self.extract_plan_entries_from_update(update) else {
            return Vec::new();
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

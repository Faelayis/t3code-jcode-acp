use crate::core::providers::JcodeProviderInfo;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone)]
pub struct ProviderRoute {
    pub provider_id: String,
    pub provider_label: String,
    pub default_raw: String,
    pub jcode_target: String,
    pub variants: Option<HashMap<String, String>>,
    pub raw_slugs: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct UnifiedModelEntry {
    pub id: String,
    pub name: String,
    pub primary_provider: String,
    pub providers: Vec<ProviderRoute>,
    pub entry_key: String,
}

#[derive(Debug, Clone)]
pub struct RouteMatchHit {
    pub exposed_id: String,
    pub provider_id: String,
    pub route: ProviderRoute,
}

#[derive(Debug, Clone, Default)]
pub struct ModelCatalog {
    pub exposed_list: Vec<UnifiedModelEntry>,
    pub model_by_id: HashMap<String, UnifiedModelEntry>,
    pub route_by_provider_and_raw: HashMap<String, RouteMatchHit>,
    pub raw_bare_to_exposed: HashMap<String, String>,
    pub provider_prefixes: HashSet<String>,
    pub models_by_provider: HashMap<String, (String, usize)>,
    pub all_discovered_providers: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JcodeModelRoute {
    pub provider: Option<String>,
    pub model: Option<String>,
    pub available: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogCachePayload {
    pub fingerprint: String,
    pub cached_at: u64,
    pub routes: Vec<JcodeModelRoute>,
    pub providers: Vec<JcodeProviderInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReasoningOptionInfo {
    pub value: String,
    pub label: String,
}

#[derive(Debug, Clone)]
pub struct T3ReasoningSpec {
    pub supports: bool,
    pub levels: Vec<ReasoningOptionInfo>,
    pub default_value: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelReasoningMeta {
    pub supports_reasoning_effort: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_efforts: Option<Vec<ReasoningOptionInfo>>,
}

#[derive(Debug, Clone)]
pub struct DiscoveredSkill {
    pub name: String,
    pub description: String,
    pub path: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanItemStatus {
    Pending,
    InProgress,
    Completed,
    Cancelled,
}

#[derive(Debug, Clone, Serialize)]
pub struct PlanEntry {
    pub content: String,
    pub status: PlanItemStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priority: Option<String>,
}

#[derive(Debug, Clone)]
pub struct TurnTokenMeta {
    pub session_id: String,
    pub start_used: Option<f64>,
    pub tool_ids: HashSet<String>,
}

#[derive(Debug, Clone)]
pub struct PendingReasoningReq {
    pub session_id: String,
    pub requested_value: String,
    pub prev_effort: String,
}

#[derive(Debug, Clone)]
pub struct InFlightPrompt {
    pub msg: serde_json::Value,
    pub session_id: String,
    pub retried_after_switch: bool,
}

//! Shared ACP protocol bounds (`T3_ACP_MAX_*`), JSON-RPC error codes, and model/plan/token structs.

// Ref: refs/t3code/main/packages/provider-acp-registry/src/server/probe.ts (MAX_MODELS, MAX_ID_LENGTH, MAX_NAME_LENGTH, MAX_DESCRIPTION_LENGTH)
// Ref: refs/t3code/main/packages/provider-acp/src/server/sessionConfig.ts (MAX_OPTION_DESCRIPTORS, MAX_OPTION_CHOICES, MAX_OPTION_ID_LENGTH)
// Ref: refs/t3code/main/packages/effect-acp/src/_generated/schema-v1.gen.ts (PlanEntry requires priority)
// Ref: refs/jcode/master/src/cli/acp.rs (JSONRPC_* error codes)
// Ref: refs/jcode/master/src/cli/commands.rs (ModelListRouteReport)

use crate::core::providers::JcodeProviderInfo;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

/// Maximum number of models accepted by T3 Code's ACP probe (`probe.ts` `MAX_MODELS`).
pub const T3_ACP_MAX_MODELS: usize = 256;
/// Expanded model limit when the `acpLimits` experiment is active in patched T3 `server.asar`.
pub const T3_EXP_MAX_MODELS: usize = 1024;
/// Maximum byte/character length for ACP model IDs and command names (`probe.ts` `MAX_ID_LENGTH`).
pub const T3_ACP_MAX_ID_LENGTH: usize = 128;
/// Maximum length for ACP session `configOptions` identifiers and option values (`sessionConfig.ts` `MAX_OPTION_ID_LENGTH`).
pub const T3_ACP_MAX_OPTION_ID_LENGTH: usize = 256;
/// Maximum length for ACP model display names (`probe.ts` `MAX_NAME_LENGTH`).
pub const T3_ACP_MAX_NAME_LENGTH: usize = 160;
/// Maximum character length for ACP command descriptions and input hints (`probe.ts` `MAX_DESCRIPTION_LENGTH`).
pub const T3_ACP_MAX_DESCRIPTION_LENGTH: usize = 1024;
/// Maximum number of `configOptions` descriptors advertised per ACP session (`sessionConfig.ts` `MAX_OPTION_DESCRIPTORS`).
pub const T3_ACP_MAX_OPTION_DESCRIPTORS: usize = 16;
/// Expanded `configOptions` descriptor limit when `acpLimits` experiment is active.
pub const T3_EXP_MAX_OPTION_DESCRIPTORS: usize = 32;
/// Maximum number of selectable choices in a single ACP `configOptions` dropdown (`sessionConfig.ts` `MAX_OPTION_CHOICES`).
pub const T3_ACP_MAX_OPTION_CHOICES: usize = 64;
/// Expanded select-option choice limit when `acpLimits` experiment is active.
pub const T3_EXP_MAX_OPTION_CHOICES: usize = 256;

/// Standard JSON-RPC 2.0 parse error code (`-32700`).
pub const JSONRPC_PARSE_ERROR: i64 = -32700;
/// Standard JSON-RPC 2.0 invalid parameters error code (`-32602`).
///
/// The proxy remaps J-Code `-32000` errors mentioning unknown options or invalid parameters here.
pub const JSONRPC_INVALID_PARAMS: i64 = -32602;
/// Standard JSON-RPC 2.0 internal error code (`-32603`).
///
/// Non-authentication `-32000` J-Code errors are remapped here so T3 Code does not trigger login prompts.
pub const JSONRPC_INTERNAL_ERROR: i64 = -32603;
/// JSON-RPC server error code (`-32000`) treated by T3 Code (`AcpSessionRuntime.ts`) as authentication required.
pub const JSONRPC_SERVER_ERROR: i64 = -32000;

/// Route mapping a unified model entry to one J-Code backend provider (`<provider>:<model>`).
#[derive(Debug, Clone)]
pub struct ProviderRoute {
    /// Canonical lowercase provider identifier (e.g. `"antigravity"`, `"openrouter"`, `"anthropic-api"`).
    pub provider_id: String,
    /// Human-readable provider label rendered in T3 Code's `Provider` config selector.
    pub provider_label: String,
    /// Default raw J-Code model slug selected when no explicit effort variant overrides it.
    pub default_raw: String,
    /// Full target string passed to J-Code when selecting this route (e.g. `"<provider>:<model>"` or `"openrouter:<model>@<pin>"`).
    pub jcode_target: String,
    /// Optional map from lowercase effort name (e.g. `"medium"`, `"high"`) to `"<provider>:<raw_variant>"` target.
    pub variants: Option<HashMap<String, String>>,
    /// All raw J-Code model slugs collapsed into this route (standalone plus any grouped effort variants).
    pub raw_slugs: Vec<String>,
}

/// Deduplicated model entry exposed to T3 Code across one or more J-Code backend providers.
#[derive(Debug, Clone)]
pub struct UnifiedModelEntry {
    /// Exposed ACP `modelId` shown to T3 Code (bare base slug, or `"<provider>/<default_raw>"` on same-provider key collision).
    pub id: String,
    /// Human-readable display name resolved via `models.dev`, T3 caches, and J-Code caches.
    pub name: String,
    /// Provider ID of the highest-ranked route in `providers` for default selection and fallback resolution.
    pub primary_provider: String,
    /// Ordered list of backend `ProviderRoute`s capable of serving this model.
    pub providers: Vec<ProviderRoute>,
    /// Normalized merge key (from `normalize_merge_key`) or `"<provider>:<raw_lower>"` on collision.
    pub entry_key: String,
}

/// Reverse-lookup hit resolving a provider-qualified model string back to its unified entry and route.
#[derive(Debug, Clone)]
pub struct RouteMatchHit {
    /// Unified `UnifiedModelEntry::id` exposed to T3 Code.
    pub exposed_id: String,
    /// Canonical lowercase provider identifier owning `route`.
    pub provider_id: String,
    /// Cloned route metadata for the matched `(provider_id, raw_slug)` pair.
    pub route: ProviderRoute,
}

/// Aggregated multi-provider catalog indexed by exposed slug, provider prefix, and raw model key.
#[derive(Debug, Clone, Default)]
pub struct ModelCatalog {
    /// Deduplicated model entries ordered globally by display name (`compare_model_names`) then natural ID.
    pub exposed_list: Vec<UnifiedModelEntry>,
    /// Exposed `UnifiedModelEntry::id` of the first model owned by the highest-ranked provider
    /// in configured provider order, used as the fallback for `"default"` and initial/reconciled
    /// session state.
    pub default_model_id: Option<String>,
    /// Lookup index keyed by `entry.id`, lowercase `entry.id`, and `entry.entry_key`.
    pub model_by_id: HashMap<String, UnifiedModelEntry>,
    /// Lookup index keyed by `"<provider>:<id_or_raw>"` and `"<provider>/<id_or_raw>"` (exact and lowercase).
    pub route_by_provider_and_raw: HashMap<String, RouteMatchHit>,
    /// Lookup index mapping exposed IDs, raw slugs, and bare slugs (exact and lowercase) to the exposed `UnifiedModelEntry::id`.
    pub raw_bare_to_exposed: HashMap<String, String>,
    /// Set of known provider prefixes from `ProviderRegistry` plus discovered model routes.
    pub provider_prefixes: HashSet<String>,
    /// Per-provider `(display_name, model_count)` summary keyed by canonical provider ID.
    pub models_by_provider: HashMap<String, (String, usize)>,
    /// Unfiltered provider IDs with at least one available, non-excluded route prior to `acp-config.json` filtering.
    pub all_discovered_providers: Vec<String>,
}

impl ModelCatalog {
    /// Returns the fallback default model entry: the first model of the highest-ranked provider
    /// (`default_model_id`), falling back to `exposed_list.first()` if unset or missing.
    pub fn default_entry(&self) -> Option<&UnifiedModelEntry> {
        self.default_model_id
            .as_deref()
            .and_then(|id| self.model_by_id.get(id))
            .or_else(|| self.exposed_list.first())
    }
}

/// Single route record parsed from `jcode model list --json --no-update`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JcodeModelRoute {
    /// Raw provider name or `"OpenRouter/<Pin>"` subprovider string from J-Code.
    pub provider: Option<String>,
    /// Raw model identifier reported by J-Code.
    pub model: Option<String>,
    /// Optional authentication method label (e.g. `"api"` vs OAuth), used to split `anthropic-api`/`openai-api`.
    #[serde(default)]
    pub method: Option<String>,
    /// Availability flag reported by J-Code; routes without `Some(true)` are excluded from the catalog.
    pub available: Option<bool>,
}

/// On-disk JSON payload persisted in the proxy's model catalog cache file.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogCachePayload {
    /// SHA-256 fingerprint invalidated when `jcode`, auth files, `acp-config.json`, or `models.dev` cache change.
    pub fingerprint: String,
    /// Cache creation timestamp in Unix epoch milliseconds.
    pub cached_at: u64,
    /// Raw `JcodeModelRoute` list fetched from `jcode model list --json --no-update`.
    pub routes: Vec<JcodeModelRoute>,
    /// Provider metadata list fetched from `jcode provider list`.
    pub providers: Vec<JcodeProviderInfo>,
}

/// Option `{ value, label }` pair representing one reasoning/thought effort level in T3 Code.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReasoningOptionInfo {
    /// Machine-readable effort value passed in ACP `configOptions` and `_meta.reasoningEfforts` (e.g. `"high"`).
    pub value: String,
    /// Human-readable UI label for `value` (e.g. `"High"`, `"Extra High"`).
    pub label: String,
}

/// Cached reasoning-effort capabilities harvested from T3 Code's local provider cache files (`~/.t3/caches/*.json`).
#[derive(Debug, Clone)]
pub struct T3ReasoningSpec {
    /// Whether the model exposes a reasoning/thought-level select option in T3 caches.
    pub supports: bool,
    /// Supported reasoning effort choices normalized into `ReasoningOptionInfo` values.
    pub levels: Vec<ReasoningOptionInfo>,
    /// Default effort value derived from `isDefault`, `currentValue`, or the first listed level.
    pub default_value: String,
}

/// Static `_meta` reasoning payload optionally attached to an ACP `availableModels` entry.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelReasoningMeta {
    /// Whether T3 Code should enable the reasoning-effort selector for this model.
    pub supports_reasoning_effort: bool,
    /// Default reasoning effort level when supported.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    /// Available reasoning effort choices when supported.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_efforts: Option<Vec<ReasoningOptionInfo>>,
}

/// Skill or slash-command markdown file discovered under a project or global skill root.
#[derive(Debug, Clone)]
pub struct DiscoveredSkill {
    /// Skill name from YAML frontmatter `name`, or derived from the directory/file stem.
    pub name: String,
    /// Short description parsed from YAML frontmatter `description` (may be empty).
    pub description: String,
    /// Absolute filesystem path to the discovered `SKILL.md` or `.md` command file.
    pub path: String,
}

/// Lifecycle state of an item inside a T3 ACP `plan_update` notification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanItemStatus {
    /// Work item has not started yet.
    Pending,
    /// Work item is currently active.
    InProgress,
    /// Work item finished successfully.
    Completed,
    /// Work item was cancelled or skipped.
    Cancelled,
}

/// Single step entry inside an ACP `plan_update` payload emitted to T3 Code.
#[derive(Debug, Clone, Serialize)]
pub struct PlanEntry {
    /// Human-readable description of the plan step.
    pub content: String,
    /// Normalized execution status of this step.
    pub status: PlanItemStatus,
    /// Priority string (`"high"`, `"medium"`, or `"low"`), always non-empty per T3's `effect-acp` schema.
    pub priority: String,
}

/// Per-prompt token accounting state tracked across one `session/prompt` request/response round-trip.
#[derive(Debug, Clone)]
pub struct TurnTokenMeta {
    /// ACP session identifier owning this prompt turn.
    pub session_id: String,
    /// Context token count (`usage_update.used`) observed immediately before the prompt started, if any.
    pub start_used: Option<f64>,
    /// Unique `toolCallId`s completed during this prompt turn.
    pub tool_ids: HashSet<String>,
}

/// Pending `session/set_reasoning_effort` or `session/set_config_option` (`reasoning_effort`) request awaiting J-Code reply.
#[derive(Debug, Clone)]
pub struct PendingReasoningReq {
    /// ACP session identifier targeted by the effort change request.
    pub session_id: String,
    /// Reasoning effort value requested by T3 Code.
    pub requested_value: String,
    /// Prior effort value restored by the proxy if J-Code rejects the request as unsupported.
    pub prev_effort: String,
}

/// In-flight `session/prompt` payload buffered during a pending Antigravity runtime respawn.
///
/// Enables a single transparent retry in `proxy` when J-Code returns a broken-pipe error
/// immediately after switching the active Antigravity account.
#[derive(Debug, Clone)]
pub struct InFlightPrompt {
    /// Rewritten outbound JSON-RPC `session/prompt` message ready to re-send on retry.
    pub msg: serde_json::Value,
    /// ACP session identifier associated with the prompt.
    pub session_id: String,
    /// Guard preventing more than one automatic broken-pipe retry per prompt request.
    pub retried_after_switch: bool,
}

//! Shared MCP bridge state parsing, header merging, gateway routing, and J-Code MCP config discovery.
//!
//! In the T3 Code <-> J-Code pipeline, `parse_acp_mcp_servers` extracts T3 Code's primary MCP
//! endpoint and per-session servers from ACP `session/new|load|resume|fork` requests, the ACP proxy
//! filters out servers J-Code already loads natively via `read_configured_jcode_mcp_names_for_cwd`
//! and persists `BridgeState` to disk, and both `mcp-bridge` and `agy-shim` consume that state.
//!
//! Routing rules:
//! - Primary `t3-code` stdio bridge definitions supply `t3_endpoint`, `Authorization`, and
//!   `t3-tool-exposure`.
//! - User servers routed through T3 Code's MCP Gateway (`http://.../mcp/up/<name>`) are preserved
//!   as `ExtraMcpServer::Http` entries without clobbering `t3_endpoint`.
//! - `read_configured_jcode_mcp_names_for_cwd` mirrors J-Code's 5-source discovery across
//!   `"servers"` and `"mcpServers"` (including `JCODE_DISABLE_CLAUDE_MCP`) and supports
//!   `${VAR:-default}` string expansion via `expand_mcp_env_string`.

// Ref: refs/t3code/main/packages/provider-acp/src/server/adapter.ts (buildAcpMcpContext, MCP gateway /mcp/up/)
// Ref: refs/t3code/main/apps/server/src/mcp/AcpMcpStdioBridge.ts (T3_ACP_MCP_ENDPOINT, T3_ACP_MCP_AUTHORIZATION, 2025-06-18)
// Ref: refs/t3code/main/apps/server/src/mcp/McpGateway.ts (MCP_GATEWAY_PATH_PREFIX)
// Ref: refs/t3code/main/apps/server/src/mcp/McpInvocationContext.ts (t3-tool-exposure)
// Ref: refs/jcode/master/crates/jcode-base/src/mcp/protocol.rs (McpConfig, McpServerConfig, load_for_dir, expand_environment_string)

use crate::core::paths::{AppPaths, env_with_fallback, non_empty_env};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::Path;

/// URL path marker identifying upstream servers proxied through T3 Code's MCP Gateway
/// (`http://.../mcp/up/<name>`), keeping them separate from T3's primary MCP bridge endpoint.
pub const T3_MCP_GATEWAY_PATH_SEGMENT: &str = "/mcp/up/";
/// Default negotiated MCP protocol version sent when client `initialize` omits one.
pub const MCP_PROTOCOL_VERSION_DEFAULT: &str = "2025-06-18";

/// Returns whether a raw JSON MCP server configuration object is enabled.
///
/// An explicit boolean `"disabled"` field takes precedence (`!disabled`); otherwise, an explicit
/// boolean `"enabled"` field controls status, defaulting to `true` when neither flag is set.
pub fn is_mcp_server_enabled(entry: &serde_json::Map<String, serde_json::Value>) -> bool {
    if let Some(disabled) = entry.get("disabled").and_then(|v| v.as_bool()) {
        return !disabled;
    }
    entry
        .get("enabled")
        .and_then(|v| v.as_bool())
        .unwrap_or(true)
}

/// Returns `true` when `raw_type` names a network-backed MCP transport rather than local stdio.
///
/// Expects a trimmed lowercase string and accepts `"http"`, `"sse"`, `"streamable-http"`,
/// `"streamable_http"`, and `"streamablehttp"`.
pub fn is_remote_mcp_type(raw_type: &str) -> bool {
    matches!(
        raw_type,
        "http" | "sse" | "streamable-http" | "streamable_http" | "streamablehttp"
    )
}

/// Validates that `name` follows POSIX shell identifier syntax (`[A-Za-z_][A-Za-z0-9_]*`)
/// before attempting environment variable lookup during `${VAR}` expansion.
fn is_valid_env_var_name(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some('_' | 'A'..='Z' | 'a'..='z'))
        && chars.all(|ch| matches!(ch, '_' | 'A'..='Z' | 'a'..='z' | '0'..='9'))
}

// Ref: refs/jcode/master/crates/jcode-base/src/mcp/protocol.rs (expand_environment_string)
/// Expands `${VAR}` and `${VAR:-default}` expressions in MCP server strings, headers, and URLs.
///
/// Matches J-Code's environment interpolation semantics:
/// - When `VAR` is set in the current process environment (even if empty), substitutes its value.
/// - When `VAR` is unset and `:-default` is supplied, substitutes `default`.
/// - When `VAR` is unset without a default, the variable name is invalid, or `${` has no closing
///   `}`, preserves the original `${...}` substring verbatim.
pub fn expand_mcp_env_string(value: &str) -> String {
    let mut output = String::with_capacity(value.len());
    let mut remainder = value;
    while let Some(start) = remainder.find("${") {
        output.push_str(&remainder[..start]);
        let expr_start = start + 2;
        let Some(rel_end) = remainder[expr_start..].find('}') else {
            output.push_str(&remainder[start..]);
            return output;
        };
        let end = expr_start + rel_end;
        let expr = &remainder[expr_start..end];
        // Split optional `${VAR:-default}` fallback without validating `default`.
        let (var, default) = match expr.split_once(":-") {
            Some((v, d)) => (v, Some(d)),
            None => (expr, None),
        };
        let literal = &remainder[start..=end];
        if !is_valid_env_var_name(var) {
            output.push_str(literal);
        } else if let Ok(val) = std::env::var(var) {
            output.push_str(&val);
        } else if let Some(def) = default {
            output.push_str(def);
        } else {
            output.push_str(literal);
        }
        remainder = &remainder[end + 1..];
    }
    output.push_str(remainder);
    output
}

/// Inserts lowercased names of enabled MCP server entries from a JSON object map into `names`.
///
/// Skips non-object values, entries disabled according to `is_mcp_server_enabled`, and blank names.
fn add_enabled_mcp_names(names: &mut HashSet<String>, val: Option<&serde_json::Value>) {
    let Some(obj) = val.and_then(|v| v.as_object()) else {
        return;
    };
    for (name, cfg) in obj {
        if let Some(entry) = cfg.as_object()
            && !is_mcp_server_enabled(entry)
        {
            continue;
        }
        let trimmed = name.trim();
        if !trimmed.is_empty() {
            names.insert(trimmed.to_ascii_lowercase());
        }
    }
}

/// Reads an MCP config file at `path` and collects enabled server names from both `"servers"`
/// (J-Code's native `mcp.json` key) and `"mcpServers"` (Claude / `.mcp.json` schema).
///
/// Missing files and malformed JSON are ignored silently.
fn add_mcp_names_from_file(names: &mut HashSet<String>, path: &Path) {
    let Ok(content) = fs::read_to_string(path) else {
        return;
    };
    let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&content) else {
        return;
    };
    // Support both J-Code's `"servers"` map and Claude-compatible `"mcpServers"` map.
    add_enabled_mcp_names(names, parsed.get("servers"));
    add_enabled_mcp_names(names, parsed.get("mcpServers"));
}

// Ref: refs/jcode/master/crates/jcode-base/src/mcp/protocol.rs (McpConfig::load_for_dir)
/// Discovers all enabled MCP server names (lowercased) that J-Code loads natively for `cwd`.
///
/// The ACP proxy uses this set to compute `jcode_extra_mcp_servers` (excluding servers J-Code
/// already loads on its own so `mcp-bridge` does not duplicate their tools), while preserving the
/// full `session_mcp_servers` list for `agy-shim`.
///
/// Mirrors J-Code's 5-source discovery precedence across `"servers"` and `"mcpServers"`:
/// 1. Global J-Code config: `<jcode_dir>/mcp.json` (`"servers"` and `"mcpServers"`).
/// 2. Global Claude Desktop/Code state: `<home_dir>/.claude.json` (`"mcpServers"` globally and
///    under `projects[<cwd>].mcpServers`, matched exactly or ASCII case-insensitively), skipped
///    when `JCODE_DISABLE_CLAUDE_MCP` is `"1"`, `"true"`, or `"yes"`.
/// 3. Global Claude CLI config: `<home_dir>/.claude/mcp.json` (`"servers"` and `"mcpServers"`),
///    also skipped when `JCODE_DISABLE_CLAUDE_MCP` is enabled.
/// 4. Project J-Code config (when `cwd` is non-empty): `<cwd>/.jcode/mcp.json` (`"servers"` and
///    `"mcpServers"`).
/// 5. Project MCP / Claude configs (when `cwd` is non-empty): `<cwd>/.mcp.json` and
///    `<cwd>/.claude/mcp.json` (`"servers"` and `"mcpServers"`).
pub fn read_configured_jcode_mcp_names_for_cwd(
    paths: &AppPaths,
    cwd: Option<&str>,
) -> HashSet<String> {
    let mut names = HashSet::new();
    // Source 1: global J-Code config (`~/.jcode/mcp.json`, checking `"servers"` and `"mcpServers"`).
    add_mcp_names_from_file(&mut names, &paths.jcode_dir.join("mcp.json"));

    let claude_disabled = non_empty_env("JCODE_DISABLE_CLAUDE_MCP")
        .is_some_and(|v| matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes"));
    if !claude_disabled {
        // Source 2: `~/.claude.json` uses `"mcpServers"` (global + per-project `projects[cwd]`), not `"servers"`.
        let claude_json = paths.home_dir.join(".claude.json");
        if let Ok(content) = fs::read_to_string(claude_json)
            && let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&content)
        {
            add_enabled_mcp_names(&mut names, parsed.get("mcpServers"));
            if let Some(cwd_str) = cwd.map(str::trim).filter(|s| !s.is_empty())
                && let Some(projects) = parsed.get("projects").and_then(|v| v.as_object())
            {
                if let Some(proj) = projects.get(cwd_str) {
                    add_enabled_mcp_names(&mut names, proj.get("mcpServers"));
                } else {
                    // Fall back to case-insensitive matching for Windows drive letters/casing differences.
                    for (proj_key, proj_val) in projects {
                        if proj_key.eq_ignore_ascii_case(cwd_str) {
                            add_enabled_mcp_names(&mut names, proj_val.get("mcpServers"));
                        }
                    }
                }
            }
        }
        // Source 3: `~/.claude/mcp.json` (`"servers"` and `"mcpServers"`).
        add_mcp_names_from_file(&mut names, &paths.home_dir.join(".claude").join("mcp.json"));
    }

    if let Some(cwd_str) = cwd.map(str::trim).filter(|s| !s.is_empty()) {
        let base = Path::new(cwd_str);
        // Source 4: workspace-local `<cwd>/.jcode/mcp.json`.
        add_mcp_names_from_file(&mut names, &base.join(".jcode").join("mcp.json"));
        // Source 5: workspace-local `<cwd>/.mcp.json` and `<cwd>/.claude/mcp.json`.
        add_mcp_names_from_file(&mut names, &base.join(".mcp.json"));
        add_mcp_names_from_file(&mut names, &base.join(".claude").join("mcp.json"));
    }

    names
}

/// Key-value pair serialized in ACP's `[{ "name": ..., "value": ... }]` wire format for HTTP
/// headers and stdio environment entries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HeaderEntry {
    /// Header or environment variable name.
    pub name: String,
    /// Header or environment variable value.
    pub value: String,
}

/// Normalized MCP server definition exchanged via [`BridgeState`] and consumed by both
/// `mcp-bridge` and `agy-shim`.
///
/// Serialized with an adjacent lowercase `"type"` tag (`"http"`, `"sse"`, or `"stdio"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum ExtraMcpServer {
    /// Streamable HTTP (or T3 MCP Gateway `/mcp/up/<name>`) MCP server endpoint.
    Http {
        /// Unique server name used for deduplication and tool namespacing (`<name>__<tool>`).
        name: String,
        /// HTTP endpoint URL (for example `http://127.0.0.1:<port>/mcp/up/<name>`).
        url: String,
        /// Optional HTTP request headers forwarded on upstream requests.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        headers: BTreeMap<String, String>,
    },
    /// Legacy Server-Sent Events (SSE) MCP server endpoint.
    Sse {
        /// Unique server name used for deduplication and tool namespacing (`<name>__<tool>`).
        name: String,
        /// SSE endpoint URL.
        url: String,
        /// Optional HTTP request headers sent when opening the SSE stream or posting RPC calls.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        headers: BTreeMap<String, String>,
    },
    /// Local child-process MCP server communicating over newline-delimited stdio JSON-RPC.
    Stdio {
        /// Unique server name used for deduplication and tool namespacing (`<name>__<tool>`).
        name: String,
        /// Executable path or command name to spawn.
        command: String,
        /// Command-line arguments passed to `command`.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        args: Vec<String>,
        /// Environment variables injected into the spawned stdio MCP process.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        env: BTreeMap<String, String>,
    },
}

impl ExtraMcpServer {
    /// Returns the configured server name across `Http`, `Sse`, and `Stdio` variants.
    pub fn name(&self) -> &str {
        match self {
            ExtraMcpServer::Http { name, .. }
            | ExtraMcpServer::Sse { name, .. }
            | ExtraMcpServer::Stdio { name, .. } => name,
        }
    }
}

/// Shared camelCase JSON bridge state written by the ACP proxy and read by `mcp-bridge` and
/// `agy-shim`.
///
/// Stored either in an isolated per-thread temp file (`T3CODE_JCODE_BRIDGE_STATE_PATH`) or in
/// `<jcode_dir>/t3-mcp-bridge.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BridgeState {
    /// T3 Code's primary Streamable HTTP MCP endpoint URL (`http://.../mcp`).
    #[serde(default)]
    pub endpoint: String,
    /// Bearer/auth token sent as the `Authorization` header to T3 Code's MCP server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authorization: Option<String>,
    /// Optional `t3-tool-exposure` header value controlling T3's dynamic/deferred tool visibility.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_exposure: Option<String>,
    /// Merged HTTP headers for T3's primary MCP endpoint (overrides `authorization`/`tool_exposure`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headers: Option<BTreeMap<String, String>>,
    /// Working directory (`cwd`) of the most recent ACP session that updated bridge state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Full list of non-`t3-code` MCP servers supplied by T3 in `session/*`, forwarded to `agy-shim`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_mcp_servers: Option<Vec<ExtraMcpServer>>,
    /// Subset of `session_mcp_servers` excluding servers J-Code already loads natively for `cwd`,
    /// multiplexed by `mcp-bridge`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jcode_extra_mcp_servers: Option<Vec<ExtraMcpServer>>,
    /// Localhost TCP address (`127.0.0.1:<port>`) served by the ACP proxy for relaying interactive
    /// `elicitation/create` UI prompts from `mcp-bridge` (`ask_question`) and `agy-shim` to T3 Code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elicitation_endpoint: Option<String>,
    /// Per-proxy random shared secret required to authenticate requests to `elicitation_endpoint`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elicitation_token: Option<String>,
    /// Optional RFC 3339 UTC timestamp of when the ACP proxy last wrote this state file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
}

/// Structured result produced by [`parse_acp_mcp_servers`] separating T3's primary MCP bridge
/// context from user/session MCP servers.
#[derive(Debug, Clone, Default)]
pub struct ParsedAcpMcpServers {
    /// Primary T3 Code MCP HTTP endpoint URL (never overwritten by `/mcp/up/<name>` gateway entries).
    pub t3_endpoint: String,
    /// Resolved `Authorization` header value for T3's primary MCP endpoint (headers override env).
    pub t3_authorization: String,
    /// Resolved `t3-tool-exposure` header value for T3's primary MCP endpoint (headers override env).
    pub t3_tool_exposure: String,
    /// Case-insensitively merged HTTP headers for T3's primary MCP endpoint.
    pub t3_headers: BTreeMap<String, String>,
    /// Non-primary user/session MCP servers (gateway-routed `Http`, remote `Http`/`Sse`, or `Stdio`).
    pub other_servers: Vec<ExtraMcpServer>,
}

/// Normalizes either an ACP `[{ "name": ..., "value": ... }]` array or a flat JSON object map into
/// a sorted `BTreeMap<String, String>`.
///
/// Keys are trimmed; entries with empty keys, empty string values, or non-string values are omitted.
pub fn normalize_key_value_list(raw: Option<&serde_json::Value>) -> BTreeMap<String, String> {
    let mut result = BTreeMap::new();
    let Some(val) = raw else {
        return result;
    };
    if let Some(arr) = val.as_array() {
        for item in arr {
            let Some(obj) = item.as_object() else {
                continue;
            };
            let name = obj
                .get("name")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("");
            let value = obj.get("value").and_then(|v| v.as_str()).unwrap_or("");
            if !name.is_empty() && !value.is_empty() {
                result.insert(name.to_string(), value.to_string());
            }
        }
        return result;
    }
    if let Some(obj) = val.as_object() {
        for (raw_key, raw_val) in obj {
            let name = raw_key.trim();
            let value = raw_val.as_str().unwrap_or("");
            if !name.is_empty() && !value.is_empty() {
                result.insert(name.to_string(), value.to_string());
            }
        }
    }
    result
}

/// Merges a slice of optional header maps in order using ASCII case-insensitive key deduplication.
///
/// Later maps take precedence over earlier maps for headers matching ignoring case (adopting the
/// winning entry's header name casing and value), while blank keys or empty values are ignored.
pub fn merge_headers_case_insensitive(
    maps: &[Option<&BTreeMap<String, String>>],
) -> BTreeMap<String, String> {
    let mut by_lower: HashMap<String, HeaderEntry> = HashMap::new();
    for map_opt in maps {
        let Some(map) = map_opt else {
            continue;
        };
        for (raw_key, raw_val) in *map {
            let name = raw_key.trim();
            if name.is_empty() || raw_val.is_empty() {
                continue;
            }
            let lower = name.to_ascii_lowercase();
            // Key by lowercased header name so later maps overwrite earlier mixed-case variants.
            by_lower.insert(
                lower,
                HeaderEntry {
                    name: name.to_string(),
                    value: raw_val.clone(),
                },
            );
        }
    }
    let mut merged = BTreeMap::new();
    for entry in by_lower.into_values() {
        merged.insert(entry.name, entry.value);
    }
    merged
}

/// Converts a header or environment `BTreeMap` into ACP [`HeaderEntry`] pairs, skipping entries
/// with empty keys or empty values.
pub fn to_header_entries(headers: &BTreeMap<String, String>) -> Vec<HeaderEntry> {
    headers
        .iter()
        .filter(|(k, v)| !k.is_empty() && !v.is_empty())
        .map(|(k, v)| HeaderEntry {
            name: k.clone(),
            value: v.clone(),
        })
        .collect()
}

/// Searches `headers` for `target_name` using ASCII case-insensitive comparison, returning the
/// header value or an empty `String` when absent.
pub fn find_header_ignore_case(headers: &BTreeMap<String, String>, target_name: &str) -> String {
    for (k, v) in headers {
        if k.eq_ignore_ascii_case(target_name) {
            return v.clone();
        }
    }
    String::new()
}

/// Parses an ACP `session/*` `params.mcpServers` JSON array into T3's primary MCP endpoint context
/// and normalized extra session servers.
///
/// Classification rules:
/// - **T3 primary bridge**: entries named `"t3-code"` (case-insensitive), carrying a
///   `t3-tool-exposure` header, or unnamed entries whose `T3_ACP_MCP_ENDPOINT` does not contain
///   `"/mcp/up/"`. Populates `t3_endpoint`, `t3_authorization`, `t3_tool_exposure`, and `t3_headers`
///   with explicit `headers` overriding env vars case-insensitively.
/// - **Remote HTTP/SSE servers**: entries with a remote `type` (`http`, `sse`, `streamable*`) or
///   non-empty `url` become [`ExtraMcpServer::Sse`] or [`ExtraMcpServer::Http`].
/// - **T3 MCP Gateway servers**: stdio-shaped bridge entries carrying `T3_ACP_MCP_ENDPOINT`
///   (typically `http://.../mcp/up/<name>`) are promoted to [`ExtraMcpServer::Http`] with
///   `Authorization` merged from `T3_ACP_MCP_AUTHORIZATION` + explicit `headers`, without
///   clobbering `t3_endpoint`.
/// - **Local stdio servers**: remaining named entries with a non-empty `command` become
///   [`ExtraMcpServer::Stdio`].
///
/// Duplicate names in `other_servers` are deduplicated case-insensitively while preserving first-seen
/// order and keeping the latest definition.
pub fn parse_acp_mcp_servers(raw_servers: Option<&serde_json::Value>) -> ParsedAcpMcpServers {
    let mut out = ParsedAcpMcpServers::default();
    let Some(arr) = raw_servers.and_then(|v| v.as_array()) else {
        return out;
    };

    let mut other_order: Vec<String> = Vec::new();
    let mut other_by_lower: HashMap<String, ExtraMcpServer> = HashMap::new();
    let mut env_auth = String::new();
    let mut env_exposure = String::new();

    for raw_item in arr {
        let Some(srv) = raw_item.as_object() else {
            continue;
        };
        let name = srv
            .get("name")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("");
        let env_map = normalize_key_value_list(srv.get("env"));
        let hdr_map = normalize_key_value_list(srv.get("headers"));

        // Ref: refs/t3code/main/packages/provider-acp/src/server/adapter.ts (buildAcpMcpContext)
        // Gateway-routed user servers also carry T3_ACP_MCP_ENDPOINT (`<endpoint>/up/<name>`),
        // so only classify `t3-code`, `t3-tool-exposure` callers, or unnamed non-gateway entries as T3 primary.
        let is_t3_bridge = name.eq_ignore_ascii_case("t3-code")
            || !find_header_ignore_case(&hdr_map, "t3-tool-exposure").is_empty()
            || (name.is_empty()
                && env_map
                    .get("T3_ACP_MCP_ENDPOINT")
                    .is_some_and(|u| !u.contains(T3_MCP_GATEWAY_PATH_SEGMENT)));

        if is_t3_bridge {
            let candidate_url = srv
                .get("url")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| env_map.get("T3_ACP_MCP_ENDPOINT").map(String::as_str))
                .unwrap_or("");
            if !candidate_url.is_empty() {
                out.t3_endpoint = candidate_url.to_string();
            }

            let mut env_fallback = BTreeMap::new();
            if let Some(auth) = env_map.get("T3_ACP_MCP_AUTHORIZATION") {
                env_fallback.insert("Authorization".to_string(), auth.clone());
                env_auth = auth.clone();
            }
            if let Some(exp) = env_map.get("T3_ACP_MCP_TOOL_EXPOSURE") {
                env_fallback.insert("t3-tool-exposure".to_string(), exp.clone());
                env_exposure = exp.clone();
            }

            out.t3_headers = merge_headers_case_insensitive(&[
                Some(&out.t3_headers),
                Some(&env_fallback),
                Some(&hdr_map),
            ]);
            continue;
        }

        if name.is_empty() {
            continue;
        }
        let lower_name = name.to_ascii_lowercase();
        let raw_type = srv
            .get("type")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_ascii_lowercase())
            .unwrap_or_default();
        let url = srv
            .get("url")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("");

        if is_remote_mcp_type(&raw_type) || !url.is_empty() {
            if url.is_empty() {
                continue;
            }
            let parsed = if raw_type == "sse" {
                ExtraMcpServer::Sse {
                    name: name.to_string(),
                    url: url.to_string(),
                    headers: hdr_map,
                }
            } else {
                ExtraMcpServer::Http {
                    name: name.to_string(),
                    url: url.to_string(),
                    headers: hdr_map,
                }
            };
            if !other_by_lower.contains_key(&lower_name) {
                other_order.push(lower_name.clone());
            }
            other_by_lower.insert(lower_name, parsed);
            continue;
        }

        // Route T3 MCP Gateway-wrapped user servers (`http://.../mcp/up/<name>`) into
        // `ExtraMcpServer::Http` so callers hit the gateway URL directly without overwriting `t3_endpoint`.
        if let Some(gateway_url) = env_map
            .get("T3_ACP_MCP_ENDPOINT")
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let mut gw_auth = BTreeMap::new();
            if let Some(auth) = env_map.get("T3_ACP_MCP_AUTHORIZATION") {
                gw_auth.insert("Authorization".to_string(), auth.clone());
            }
            let merged_headers = merge_headers_case_insensitive(&[Some(&gw_auth), Some(&hdr_map)]);
            let parsed = ExtraMcpServer::Http {
                name: name.to_string(),
                url: gateway_url.to_string(),
                headers: merged_headers,
            };
            if !other_by_lower.contains_key(&lower_name) {
                other_order.push(lower_name.clone());
            }
            other_by_lower.insert(lower_name, parsed);
            continue;
        }

        let command = srv
            .get("command")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("");
        if command.is_empty() {
            continue;
        }
        let args = srv
            .get("args")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let parsed = ExtraMcpServer::Stdio {
            name: name.to_string(),
            command: command.to_string(),
            args,
            env: env_map,
        };
        if !other_by_lower.contains_key(&lower_name) {
            other_order.push(lower_name.clone());
        }
        other_by_lower.insert(lower_name, parsed);
    }

    // Prefer values from case-insensitively merged `t3_headers` over raw env fallbacks.
    let hdr_auth = find_header_ignore_case(&out.t3_headers, "authorization");
    out.t3_authorization = if hdr_auth.is_empty() {
        env_auth
    } else {
        hdr_auth
    };
    let hdr_exp = find_header_ignore_case(&out.t3_headers, "t3-tool-exposure");
    out.t3_tool_exposure = if hdr_exp.is_empty() {
        env_exposure
    } else {
        hdr_exp
    };
    out.other_servers = other_order
        .into_iter()
        .filter_map(|k| other_by_lower.remove(&k))
        .collect();
    out
}

/// Builds the effective HTTP header map for T3's primary MCP endpoint from `state`.
///
/// Seeds `Authorization` and `t3-tool-exposure` from `state.authorization` and
/// `state.tool_exposure` when non-empty, then lets `state.headers` override them using
/// ASCII case-insensitive header matching.
pub fn build_t3_headers_map(state: &BridgeState) -> BTreeMap<String, String> {
    let mut fallback = BTreeMap::new();
    if let Some(ref auth) = state.authorization
        && !auth.is_empty()
    {
        fallback.insert("Authorization".to_string(), auth.clone());
    }
    if let Some(ref exp) = state.tool_exposure
        && !exp.is_empty()
    {
        fallback.insert("t3-tool-exposure".to_string(), exp.clone());
    }
    merge_headers_case_insensitive(&[Some(&fallback), state.headers.as_ref()])
}

/// Resolves the filesystem path to the shared bridge state JSON file.
///
/// Checks `T3CODE_JCODE_BRIDGE_STATE_PATH` (fallback `JCODE_T3_BRIDGE_STATE_PATH`) before
/// defaulting to `<jcode_dir>/t3-mcp-bridge.json`.
pub fn resolve_bridge_state_path(jcode_dir: &Path) -> std::path::PathBuf {
    env_with_fallback(
        "T3CODE_JCODE_BRIDGE_STATE_PATH",
        "JCODE_T3_BRIDGE_STATE_PATH",
    )
    .map(std::path::PathBuf::from)
    .unwrap_or_else(|| jcode_dir.join("t3-mcp-bridge.json"))
}

/// Loads [`BridgeState`] from `state_path` on disk, falling back to environment variables when no
/// usable state file is available.
///
/// Resolution order:
/// 1. JSON file at `state_path`, accepted when `endpoint` is non-empty after trimming or when
///    either `jcode_extra_mcp_servers` or `session_mcp_servers` is non-empty.
/// 2. `T3_ACP_MCP_ENDPOINT` environment variable with optional `T3_ACP_MCP_AUTHORIZATION` and
///    `T3_ACP_MCP_TOOL_EXPOSURE`.
/// 3. `MCP_BRIDGE_ENDPOINT` environment variable with optional JSON `MCP_BRIDGE_HEADERS`
///    (array or map), extracting `authorization` and `t3-tool-exposure` case-insensitively.
///
/// Returns `None` when none of these sources supplies an active endpoint or extra MCP servers.
pub fn read_bridge_state_from_path(state_path: &Path) -> Option<BridgeState> {
    // Tier 1: persisted bridge state JSON written by the ACP proxy.
    if let Ok(content) = fs::read_to_string(state_path)
        && let Ok(raw) = serde_json::from_str::<BridgeState>(&content)
    {
        let has_endpoint = !raw.endpoint.trim().is_empty();
        let has_extra = raw
            .jcode_extra_mcp_servers
            .as_ref()
            .is_some_and(|v| !v.is_empty())
            || raw
                .session_mcp_servers
                .as_ref()
                .is_some_and(|v| !v.is_empty());
        let has_elicitation = raw
            .elicitation_endpoint
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
            && raw
                .elicitation_token
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty());
        if has_endpoint || has_extra || has_elicitation {
            return Some(BridgeState {
                endpoint: raw.endpoint.trim().to_string(),
                ..raw
            });
        }
    }

    // Tier 2: direct T3 ACP MCP environment variables.
    if let Some(endpoint) = non_empty_env("T3_ACP_MCP_ENDPOINT") {
        return Some(BridgeState {
            endpoint,
            authorization: non_empty_env("T3_ACP_MCP_AUTHORIZATION"),
            tool_exposure: non_empty_env("T3_ACP_MCP_TOOL_EXPOSURE"),
            ..BridgeState::default()
        });
    }

    // Tier 3: generic `MCP_BRIDGE_*` environment variables with optional JSON header list/map.
    if let Some(endpoint) = non_empty_env("MCP_BRIDGE_ENDPOINT") {
        let headers = non_empty_env("MCP_BRIDGE_HEADERS")
            .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
            .map(|v| normalize_key_value_list(Some(&v)))
            .unwrap_or_default();
        let auth = find_header_ignore_case(&headers, "authorization");
        let exp = find_header_ignore_case(&headers, "t3-tool-exposure");
        return Some(BridgeState {
            endpoint,
            authorization: if auth.is_empty() { None } else { Some(auth) },
            tool_exposure: if exp.is_empty() { None } else { Some(exp) },
            headers: if headers.is_empty() {
                None
            } else {
                Some(headers)
            },
            ..BridgeState::default()
        });
    }

    None
}

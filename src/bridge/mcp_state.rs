use crate::core::paths::{env_with_fallback, non_empty_env};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HeaderEntry {
    pub name: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum ExtraMcpServer {
    Http {
        name: String,
        url: String,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        headers: BTreeMap<String, String>,
    },
    Sse {
        name: String,
        url: String,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        headers: BTreeMap<String, String>,
    },
    Stdio {
        name: String,
        command: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        args: Vec<String>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        env: BTreeMap<String, String>,
    },
}

impl ExtraMcpServer {
    pub fn name(&self) -> &str {
        match self {
            ExtraMcpServer::Http { name, .. }
            | ExtraMcpServer::Sse { name, .. }
            | ExtraMcpServer::Stdio { name, .. } => name,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BridgeState {
    #[serde(default)]
    pub endpoint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authorization: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_exposure: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headers: Option<BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_mcp_servers: Option<Vec<ExtraMcpServer>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jcode_extra_mcp_servers: Option<Vec<ExtraMcpServer>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ParsedAcpMcpServers {
    pub t3_endpoint: String,
    pub t3_authorization: String,
    pub t3_tool_exposure: String,
    pub t3_headers: BTreeMap<String, String>,
    pub other_servers: Vec<ExtraMcpServer>,
}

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

pub fn find_header_ignore_case(headers: &BTreeMap<String, String>, target_name: &str) -> String {
    for (k, v) in headers {
        if k.eq_ignore_ascii_case(target_name) {
            return v.clone();
        }
    }
    String::new()
}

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

        let is_t3_bridge = name.eq_ignore_ascii_case("t3-code")
            || env_map.contains_key("T3_ACP_MCP_ENDPOINT")
            || !find_header_ignore_case(&hdr_map, "t3-tool-exposure").is_empty();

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

        if raw_type == "http" || raw_type == "sse" || !url.is_empty() {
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

pub fn resolve_bridge_state_path(jcode_dir: &Path) -> std::path::PathBuf {
    env_with_fallback(
        "T3CODE_JCODE_BRIDGE_STATE_PATH",
        "JCODE_T3_BRIDGE_STATE_PATH",
    )
    .map(std::path::PathBuf::from)
    .unwrap_or_else(|| jcode_dir.join("t3-mcp-bridge.json"))
}

pub fn read_bridge_state_from_path(state_path: &Path) -> Option<BridgeState> {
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
        if has_endpoint || has_extra {
            return Some(BridgeState {
                endpoint: raw.endpoint.trim().to_string(),
                ..raw
            });
        }
    }

    if let Some(endpoint) = non_empty_env("T3_ACP_MCP_ENDPOINT") {
        return Some(BridgeState {
            endpoint,
            authorization: non_empty_env("T3_ACP_MCP_AUTHORIZATION"),
            tool_exposure: non_empty_env("T3_ACP_MCP_TOOL_EXPOSURE"),
            ..BridgeState::default()
        });
    }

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

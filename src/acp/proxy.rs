use crate::accounts::discovery::{
    ActiveAccountState, find_account_choice_value, get_t3_acp_model_options_cache_path,
    list_selectable_antigravity_accounts, read_account_state_file,
    resolve_active_antigravity_account, write_account_state_file,
};
use crate::accounts::switch_ag::execute_switch_ag;
use crate::acp::catalog::{
    LoadedCatalogBundle, build_model_reasoning_meta, format_exposed_model_name, load_catalog,
};
use crate::acp::labels::{
    EFFORT_SORT_ORDER, PREFERRED_EFFORT_ORDER, extract_bare_model_slug,
    extract_effort_from_raw_model, format_effort_label, is_antigravity_broken_pipe_error,
    is_likely_auth_error_message, is_reasoning_option_id, is_unsupported_reasoning_effort_error,
    load_t3_model_reasoning_map, normalize_merge_key, to_title_case_label,
};
use crate::acp::plan::PlanTracker;
use crate::acp::skills::{
    PROJECT_SKILL_SUBDIRS, ag_command, build_normalized_available_commands,
    discover_skills_in_roots, extra_slash_commands, get_project_skill_roots,
    get_skill_search_roots, rewrite_prompt_dollar_skills, usage_command,
};
use crate::acp::tokens::{TokenTracker, read_tokens_config, write_tokens_config};
use crate::acp::types::{
    InFlightPrompt, PendingReasoningReq, ProviderRoute, ReasoningOptionInfo, T3ReasoningSpec,
};
use crate::bridge::mcp_state::{
    ExtraMcpServer, find_header_ignore_case, merge_headers_case_insensitive, parse_acp_mcp_servers,
};
use crate::core::config::{
    AcpConfigPatch, normalize_account_source, normalize_provider_id_list, read_acp_config,
    update_acp_config,
};
use crate::core::model_names::{get_models_dev_cache_path, maybe_background_refresh_models_dev};
use crate::core::paths::{
    AppPaths, atomic_write_json_pretty, env_with_fallback, non_empty_env, package_version,
    unix_millis_now,
};
use crate::core::providers::{
    get_provider_menu_label, get_provider_short_label, matches_usage_heading, resolve_provider_id,
    resolve_usage_target_provider,
};
use chrono::{SecondsFormat, Utc};
use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::process::{Child as StdChild, Command as StdCommand, Stdio};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};

static USAGE_BAR_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"([█░]+)(\s+)(\d+)%").expect("valid regex"));

#[derive(Default)]
struct CapturedMcpState {
    endpoint: String,
    authorization: String,
    tool_exposure: String,
    headers: BTreeMap<String, String>,
    cwd: String,
    session_mcp_servers: Option<Vec<ExtraMcpServer>>,
    jcode_extra_mcp_servers: Option<Vec<ExtraMcpServer>>,
}

struct IsolationCleanupGuard {
    enabled: bool,
    daemon_pid: Option<u32>,
    daemon_child: Option<StdChild>,
    bridge_state_path: PathBuf,
    ag_state_path: PathBuf,
    ag_active_path: PathBuf,
    private_socket_path: Option<PathBuf>,
    cleaned: bool,
}

impl IsolationCleanupGuard {
    fn cleanup(&mut self) {
        if self.cleaned {
            return;
        }
        self.cleaned = true;
        if let Some(pid) = self.daemon_pid {
            kill_process_tree(pid);
        }
        if let Some(ref mut ch) = self.daemon_child {
            let _ = ch.kill();
            let _ = ch.wait();
        }
        if self.enabled {
            let _ = fs::remove_file(&self.bridge_state_path);
            if self.ag_state_path != self.ag_active_path {
                let _ = fs::remove_file(&self.ag_state_path);
            }
            if let Some(ref sock) = self.private_socket_path {
                let _ = fs::remove_file(sock);
            }
        }
    }
}

impl Drop for IsolationCleanupGuard {
    fn drop(&mut self) {
        self.cleanup();
    }
}

fn kill_process_tree(pid: u32) {
    if cfg!(windows) {
        let _ = StdCommand::new("taskkill")
            .args(["/T", "/F", "/PID", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    } else {
        let _ = StdCommand::new("kill")
            .args(["-TERM", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

fn random_hex_8() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mix = (nanos as u64) ^ ((std::process::id() as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15));
    format!("{:08x}", (mix ^ (mix >> 32)) as u32)
}

fn read_configured_jcode_mcp_names(paths: &AppPaths) -> HashSet<String> {
    let mut names = HashSet::new();
    let mut add_from_record = |val: Option<&Value>| {
        let Some(obj) = val.and_then(|v| v.as_object()) else {
            return;
        };
        for (name, cfg) in obj {
            if let Some(entry) = cfg.as_object() {
                if entry.get("disabled").and_then(|v| v.as_bool()) == Some(true)
                    || entry.get("enabled").and_then(|v| v.as_bool()) == Some(false)
                {
                    continue;
                }
            }
            let trimmed = name.trim();
            if !trimmed.is_empty() {
                names.insert(trimmed.to_ascii_lowercase());
            }
        }
    };

    if let Ok(content) = fs::read_to_string(paths.jcode_dir.join("mcp.json"))
        && let Ok(parsed) = serde_json::from_str::<Value>(&content)
    {
        add_from_record(parsed.get("servers"));
    }
    if let Ok(content) = fs::read_to_string(paths.home_dir.join(".claude.json"))
        && let Ok(parsed) = serde_json::from_str::<Value>(&content)
    {
        add_from_record(parsed.get("mcpServers"));
    }
    names
}

fn json_id_key(id: &Value) -> Option<String> {
    if id.is_null() {
        None
    } else {
        Some(serde_json::to_string(id).unwrap_or_default())
    }
}

struct ProxyState {
    paths: AppPaths,
    jcode_cli_env: Vec<(String, String)>,
    isolated_socket_enabled: bool,
    bridge_state_path: PathBuf,
    ag_instance_state_path: PathBuf,
    ag_active_path: PathBuf,
    tokens_config_path: PathBuf,
    model_catalog_cache_path: PathBuf,
    catalog_cache_ttl_ms: u64,
    daemon_pid: Option<u32>,

    captured_mcp: CapturedMcpState,
    bundle: LoadedCatalogBundle,
    last_requested_exposed_id: Option<String>,
    current_exposed_model_id: String,
    current_provider_prefix: String,
    selected_provider_by_model: HashMap<String, String>,
    current_effort: String,
    last_rewritten_config_options: Vec<Value>,
    pending_reasoning_effort_reqs: HashMap<String, PendingReasoningReq>,
    t3_model_reasoning_map: HashMap<String, T3ReasoningSpec>,
    advertised_jcode_effort_options: Vec<ReasoningOptionInfo>,
    known_commands: HashSet<String>,
    last_raw_available_commands: Vec<Value>,

    current_session_cwd: String,
    session_cwd_by_session_id: HashMap<String, String>,
    pending_session_new_cwd_by_req_id: HashMap<String, String>,

    session_ag_account: ActiveAccountState,
    in_flight_prompts: HashMap<String, InFlightPrompt>,
    pending_ag_runtime_respawn_sessions: HashSet<String>,

    plan_tracker: PlanTracker,
    token_tracker: TokenTracker,
    out_tx: tokio::sync::mpsc::UnboundedSender<String>,
}

impl ProxyState {
    fn emit_json(&self, val: &Value) {
        if let Ok(s) = serde_json::to_string(val) {
            let _ = self.out_tx.send(s);
        }
    }

    fn emit_chat_chunk(&self, session_id: &str, text: &str) {
        self.emit_json(&json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": session_id,
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": { "type": "text", "text": text }
                }
            }
        }));
    }

    fn current_provider_prefix(&self) -> &str {
        if self.current_provider_prefix.is_empty() {
            "antigravity"
        } else {
            &self.current_provider_prefix
        }
    }

    fn reload_catalog_bundle(&mut self, bypass_cache: bool) {
        self.bundle = load_catalog(
            &self.paths,
            bypass_cache,
            &self.jcode_cli_env,
            &self.model_catalog_cache_path,
            self.catalog_cache_ttl_ms,
        );
    }

    fn read_active_ag_account(&self) -> ActiveAccountState {
        let inst = if self.isolated_socket_enabled {
            Some(self.ag_instance_state_path.as_path())
        } else {
            None
        };
        resolve_active_antigravity_account(self.bundle.acp_config.account_source, inst, &self.paths)
    }

    fn sync_t3_mcp_bridge_state(&self) {
        let endpoint = if !self.captured_mcp.endpoint.is_empty() {
            self.captured_mcp.endpoint.clone()
        } else {
            non_empty_env("T3_ACP_MCP_ENDPOINT").unwrap_or_default()
        };
        let mut env_fallback = BTreeMap::new();
        if let Some(v) = non_empty_env("T3_ACP_MCP_AUTHORIZATION") {
            env_fallback.insert("Authorization".to_string(), v);
        }
        if let Some(v) = non_empty_env("T3_ACP_MCP_TOOL_EXPOSURE") {
            env_fallback.insert("t3-tool-exposure".to_string(), v);
        }
        let headers = merge_headers_case_insensitive(&[
            Some(&env_fallback),
            Some(&self.captured_mcp.headers),
        ]);
        let authorization = if !self.captured_mcp.authorization.is_empty() {
            self.captured_mcp.authorization.clone()
        } else {
            let from_hdr = find_header_ignore_case(&headers, "authorization");
            if !from_hdr.is_empty() {
                from_hdr
            } else {
                non_empty_env("T3_ACP_MCP_AUTHORIZATION").unwrap_or_default()
            }
        };
        let tool_exposure = if !self.captured_mcp.tool_exposure.is_empty() {
            self.captured_mcp.tool_exposure.clone()
        } else {
            let from_hdr = find_header_ignore_case(&headers, "t3-tool-exposure");
            if !from_hdr.is_empty() {
                from_hdr
            } else {
                non_empty_env("T3_ACP_MCP_TOOL_EXPOSURE").unwrap_or_default()
            }
        };
        let has_session_servers = self
            .captured_mcp
            .session_mcp_servers
            .as_ref()
            .is_some_and(|v| !v.is_empty());
        if endpoint.is_empty() && !has_session_servers {
            return;
        }
        let payload = crate::bridge::mcp_state::BridgeState {
            endpoint,
            authorization: Some(authorization),
            tool_exposure: if tool_exposure.is_empty() {
                None
            } else {
                Some(tool_exposure)
            },
            headers: if headers.is_empty() {
                None
            } else {
                Some(headers)
            },
            cwd: if self.captured_mcp.cwd.is_empty() {
                None
            } else {
                Some(self.captured_mcp.cwd.clone())
            },
            session_mcp_servers: self.captured_mcp.session_mcp_servers.clone(),
            jcode_extra_mcp_servers: self.captured_mcp.jcode_extra_mcp_servers.clone(),
            updated_at: Some(Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)),
        };
        let _ = atomic_write_json_pretty(&self.bridge_state_path, &payload);
    }

    fn capture_mcp_state_from_session_params(
        &mut self,
        params: &serde_json::Map<String, Value>,
        is_session_new: bool,
    ) {
        if let Some(cwd) = params
            .get("cwd")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
        {
            self.captured_mcp.cwd = cwd.to_string();
            self.current_session_cwd = cwd.to_string();
            if let Some(sid) = params
                .get("sessionId")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
            {
                self.session_cwd_by_session_id
                    .insert(sid.to_string(), cwd.to_string());
            }
        }
        if let Some(servers_val) = params.get("mcpServers").filter(|v| v.is_array()) {
            let parsed = parse_acp_mcp_servers(Some(servers_val));
            if !parsed.t3_endpoint.is_empty() {
                self.captured_mcp.endpoint = parsed.t3_endpoint;
                let mut env_fallback = BTreeMap::new();
                if let Some(v) = non_empty_env("T3_ACP_MCP_AUTHORIZATION") {
                    env_fallback.insert("Authorization".to_string(), v);
                }
                if let Some(v) = non_empty_env("T3_ACP_MCP_TOOL_EXPOSURE") {
                    env_fallback.insert("t3-tool-exposure".to_string(), v);
                }
                self.captured_mcp.headers = merge_headers_case_insensitive(&[
                    Some(&env_fallback),
                    Some(&parsed.t3_headers),
                ]);
                self.captured_mcp.authorization = if !parsed.t3_authorization.is_empty() {
                    parsed.t3_authorization
                } else {
                    let from_hdr =
                        find_header_ignore_case(&self.captured_mcp.headers, "authorization");
                    if !from_hdr.is_empty() {
                        from_hdr
                    } else {
                        non_empty_env("T3_ACP_MCP_AUTHORIZATION").unwrap_or_default()
                    }
                };
                self.captured_mcp.tool_exposure = if !parsed.t3_tool_exposure.is_empty() {
                    parsed.t3_tool_exposure
                } else {
                    let from_hdr =
                        find_header_ignore_case(&self.captured_mcp.headers, "t3-tool-exposure");
                    if !from_hdr.is_empty() {
                        from_hdr
                    } else {
                        non_empty_env("T3_ACP_MCP_TOOL_EXPOSURE").unwrap_or_default()
                    }
                };
            } else if !parsed.t3_headers.is_empty() {
                self.captured_mcp.headers = merge_headers_case_insensitive(&[
                    Some(&self.captured_mcp.headers),
                    Some(&parsed.t3_headers),
                ]);
                if !parsed.t3_authorization.is_empty() {
                    self.captured_mcp.authorization = parsed.t3_authorization;
                }
                if !parsed.t3_tool_exposure.is_empty() {
                    self.captured_mcp.tool_exposure = parsed.t3_tool_exposure;
                }
            }

            if !parsed.other_servers.is_empty() || is_session_new {
                let configured = read_configured_jcode_mcp_names(&self.paths);
                let jcode_extra: Vec<ExtraMcpServer> = parsed
                    .other_servers
                    .iter()
                    .filter(|s| !configured.contains(&s.name().to_ascii_lowercase()))
                    .cloned()
                    .collect();
                self.captured_mcp.session_mcp_servers = Some(parsed.other_servers);
                self.captured_mcp.jcode_extra_mcp_servers = Some(jcode_extra);
            }
        }
        self.sync_t3_mcp_bridge_state();
    }

    fn build_provider_config_option(
        &self,
        active_model: &str,
        active_provider: &str,
    ) -> Option<Value> {
        let entry = self
            .bundle
            .catalog
            .model_by_id
            .get(active_model)
            .or_else(|| {
                self.bundle
                    .catalog
                    .model_by_id
                    .get(&active_model.to_ascii_lowercase())
            })?;
        if entry.providers.is_empty() {
            return None;
        }
        let matched = entry
            .providers
            .iter()
            .find(|p| p.provider_id == active_provider)
            .unwrap_or(&entry.providers[0]);
        let opts: Vec<Value> = entry
            .providers
            .iter()
            .map(|p| json!({ "value": p.provider_id, "name": p.provider_label }))
            .collect();
        Some(json!({
            "id": "provider",
            "name": "Provider",
            "description": "Select provider for this model",
            "category": "model_config",
            "type": "select",
            "currentValue": matched.provider_id,
            "options": opts
        }))
    }

    fn build_antigravity_account_config_option(
        &self,
        active_model: &str,
        active_provider: &str,
    ) -> Option<Value> {
        let provider_lower = active_provider.to_ascii_lowercase();
        let model_lower = active_model.to_ascii_lowercase();
        let is_ag = provider_lower == "antigravity"
            || model_lower.starts_with("antigravity/")
            || model_lower.starts_with("antigravity:");
        if !is_ag {
            return None;
        }
        let accounts = list_selectable_antigravity_accounts(
            self.bundle.acp_config.account_source,
            &self.paths,
        );
        if accounts.is_empty() {
            return None;
        }
        let current_value = find_account_choice_value(Some(&self.session_ag_account), &accounts);
        let opts: Vec<Value> = accounts
            .into_iter()
            .map(|acc| {
                json!({
                    "value": acc.value,
                    "name": acc.name,
                    "description": acc.description
                })
            })
            .collect();
        Some(json!({
            "id": "account",
            "name": "Account",
            "description": "Select Google Antigravity account for this session",
            "category": "model_config",
            "type": "select",
            "currentValue": current_value,
            "options": opts
        }))
    }

    fn build_fallback_config_options(&self) -> Vec<Value> {
        let active_model = self
            .last_requested_exposed_id
            .as_deref()
            .unwrap_or(&self.current_exposed_model_id);
        let active_provider = self.current_provider_prefix();
        let provider_opt = self.build_provider_config_option(active_model, active_provider);
        let account_opt =
            self.build_antigravity_account_config_option(active_model, active_provider);

        if !self.last_rewritten_config_options.is_empty() {
            let model_base: Vec<Value> = self
                .last_rewritten_config_options
                .iter()
                .filter(|opt| {
                    let id = opt.get("id").and_then(|v| v.as_str()).unwrap_or("");
                    opt.is_object() && id != "account" && id != "provider"
                })
                .map(|opt| {
                    let mut obj = opt.as_object().cloned().unwrap_or_default();
                    let id = obj.get("id").and_then(|v| v.as_str()).unwrap_or("");
                    if id == "model" && !active_model.is_empty() {
                        let has_opt =
                            obj.get("options")
                                .and_then(|v| v.as_array())
                                .is_some_and(|arr| {
                                    arr.iter().any(|o| {
                                        o.get("value").and_then(|v| v.as_str())
                                            == Some(active_model)
                                    })
                                });
                        if has_opt {
                            obj.insert(
                                "currentValue".to_string(),
                                Value::String(active_model.to_string()),
                            );
                        }
                    } else {
                        let cat = obj.get("category").and_then(|v| v.as_str()).unwrap_or("");
                        let is_reasoning = id == "reasoning_effort"
                            || cat == "thought_level"
                            || is_reasoning_option_id(id);
                        if is_reasoning && !self.current_effort.is_empty() {
                            let has_eff = obj
                                .get("options")
                                .and_then(|v| v.as_array())
                                .is_some_and(|arr| {
                                    arr.iter().any(|o| {
                                        o.get("value").and_then(|v| v.as_str())
                                            == Some(self.current_effort.as_str())
                                    })
                                });
                            if has_eff {
                                obj.insert(
                                    "currentValue".to_string(),
                                    Value::String(self.current_effort.clone()),
                                );
                            }
                        }
                    }
                    Value::Object(obj)
                })
                .collect();

            let mut out = Vec::new();
            let mut inserted_provider = false;
            for opt in model_base {
                let is_model = opt.get("id").and_then(|v| v.as_str()) == Some("model");
                out.push(opt);
                if is_model
                    && !inserted_provider
                    && let Some(ref po) = provider_opt
                {
                    out.push(po.clone());
                    inserted_provider = true;
                }
            }
            if !inserted_provider && let Some(po) = provider_opt {
                out.push(po);
            }
            if let Some(ao) = account_opt {
                out.push(ao);
            }
            return out;
        }

        let effort_options: Vec<Value> = if !self.advertised_jcode_effort_options.is_empty() {
            self.advertised_jcode_effort_options
                .iter()
                .map(|o| json!({ "value": o.value, "name": o.label }))
                .collect()
        } else {
            let eff = if self.current_effort.is_empty() {
                "medium"
            } else {
                &self.current_effort
            };
            vec![json!({ "value": eff, "name": format_effort_label(eff, None) })]
        };

        let mut fallback = vec![json!({
            "id": "model",
            "name": "Model",
            "category": "model",
            "type": "select",
            "currentValue": active_model,
            "options": [{
                "value": active_model,
                "name": format_exposed_model_name(active_model, &self.bundle.catalog, &self.bundle.name_resolver)
            }]
        })];
        if let Some(po) = provider_opt {
            fallback.push(po);
        }
        let eff_cur = if self.current_effort.is_empty() {
            "medium"
        } else {
            &self.current_effort
        };
        fallback.push(json!({
            "id": "reasoning_effort",
            "name": "Reasoning Effort",
            "category": "thought_level",
            "type": "select",
            "currentValue": eff_cur,
            "options": effort_options
        }));
        if let Some(ao) = account_opt {
            fallback.push(ao);
        }
        fallback
    }

    fn resolve_model_and_provider(
        &mut self,
        requested_value: &str,
        explicit_provider_id: Option<&str>,
        effort: &str,
    ) -> (String, String, String, Option<ProviderRoute>) {
        if requested_value.is_empty() {
            return (
                String::new(),
                explicit_provider_id
                    .map(str::to_string)
                    .unwrap_or_else(|| self.current_provider_prefix.clone()),
                String::new(),
                None,
            );
        }

        let catalog = &self.bundle.catalog;
        let registry = &self.bundle.provider_registry;
        let mut entry = None;
        let mut forced_provider = explicit_provider_id.map(|s| s.trim().to_ascii_lowercase());

        if requested_value == "default" && !catalog.exposed_list.is_empty() {
            entry = Some(catalog.exposed_list[0].clone());
        }

        if entry.is_none()
            && let Some(hit) = catalog
                .route_by_provider_and_raw
                .get(requested_value)
                .or_else(|| {
                    catalog
                        .route_by_provider_and_raw
                        .get(&requested_value.to_ascii_lowercase())
                })
        {
            entry = catalog.model_by_id.get(&hit.exposed_id).cloned();
            if forced_provider.is_none() {
                forced_provider = Some(hit.provider_id.clone());
            }
        }

        if entry.is_none() {
            let slash = requested_value.find('/');
            let colon = requested_value.find(':');
            let sep_idx = match (slash, colon) {
                (Some(s), Some(c)) => Some(s.min(c)),
                (Some(s), None) => Some(s),
                (None, Some(c)) => Some(c),
                (None, None) => None,
            };
            if let Some(idx) = sep_idx
                && idx > 0
            {
                let pref = requested_value[..idx].to_ascii_lowercase();
                if catalog.provider_prefixes.contains(&pref) || registry.by_id.contains_key(&pref) {
                    let rest = &requested_value[idx + 1..];
                    if forced_provider.is_none() {
                        forced_provider = Some(pref);
                    }
                    let hit_exposed = catalog
                        .model_by_id
                        .get(rest)
                        .or_else(|| catalog.model_by_id.get(&rest.to_ascii_lowercase()))
                        .or_else(|| catalog.model_by_id.get(&normalize_merge_key(rest)))
                        .map(|e| e.id.clone())
                        .or_else(|| catalog.raw_bare_to_exposed.get(rest).cloned())
                        .or_else(|| {
                            catalog
                                .raw_bare_to_exposed
                                .get(&rest.to_ascii_lowercase())
                                .cloned()
                        });
                    if let Some(exp_id) = hit_exposed {
                        entry = catalog.model_by_id.get(&exp_id).cloned();
                    }
                }
            }
        }

        if entry.is_none() {
            entry = catalog
                .model_by_id
                .get(requested_value)
                .or_else(|| {
                    catalog
                        .model_by_id
                        .get(&requested_value.to_ascii_lowercase())
                })
                .or_else(|| {
                    catalog
                        .model_by_id
                        .get(&normalize_merge_key(requested_value))
                })
                .cloned();
            if entry.is_none() {
                let hit_exposed = catalog
                    .raw_bare_to_exposed
                    .get(requested_value)
                    .or_else(|| {
                        catalog
                            .raw_bare_to_exposed
                            .get(&requested_value.to_ascii_lowercase())
                    });
                if let Some(exp_id) = hit_exposed {
                    entry = catalog.model_by_id.get(exp_id).cloned();
                }
            }
        }

        if let Some(ent) = entry {
            let preferred_from_map = self.selected_provider_by_model.get(&ent.id);
            let route = forced_provider
                .as_deref()
                .and_then(|fp| ent.providers.iter().find(|p| p.provider_id == fp))
                .or_else(|| {
                    preferred_from_map
                        .and_then(|pm| ent.providers.iter().find(|p| p.provider_id == *pm))
                })
                .or_else(|| ent.providers.first())
                .cloned();
            if let Some(r) = route {
                let target = r
                    .variants
                    .as_ref()
                    .filter(|_| !effort.is_empty())
                    .and_then(|v| v.get(effort))
                    .cloned()
                    .unwrap_or_else(|| r.jcode_target.clone());
                self.last_requested_exposed_id = Some(ent.id.clone());
                self.current_provider_prefix = r.provider_id.clone();
                self.selected_provider_by_model
                    .insert(ent.id.clone(), r.provider_id.clone());
                return (ent.id, r.provider_id.clone(), target, Some(r));
            }
        }

        let colon_idx = requested_value.find(':');
        let slash_idx = requested_value.find('/');
        if let Some(s_idx) = slash_idx
            && s_idx > 0
            && colon_idx.is_none_or(|c| s_idx < c)
        {
            let pref = requested_value[..s_idx].to_ascii_lowercase();
            let rest = &requested_value[s_idx + 1..];
            if catalog.provider_prefixes.contains(&pref) || registry.by_id.contains_key(&pref) {
                self.last_requested_exposed_id = Some(rest.to_string());
                self.current_provider_prefix = pref.clone();
                return (
                    rest.to_string(),
                    pref.clone(),
                    format!("{pref}:{rest}"),
                    None,
                );
            }
        }
        if let Some(c_idx) = colon_idx
            && c_idx > 0
        {
            let pref = requested_value[..c_idx].to_ascii_lowercase();
            if catalog.provider_prefixes.contains(&pref) || registry.by_id.contains_key(&pref) {
                let rest = &requested_value[c_idx + 1..];
                self.last_requested_exposed_id = Some(rest.to_string());
                self.current_provider_prefix = pref;
                return (
                    rest.to_string(),
                    self.current_provider_prefix.clone(),
                    requested_value.to_string(),
                    None,
                );
            }
        }

        let fallback_pref = forced_provider
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| self.current_provider_prefix().to_string());
        self.last_requested_exposed_id = Some(requested_value.to_string());
        self.current_provider_prefix = fallback_pref.clone();
        (
            requested_value.to_string(),
            fallback_pref.clone(),
            format!("{fallback_pref}:{requested_value}"),
            None,
        )
    }

    fn resolve_target(&mut self, requested_value: &str) -> String {
        let eff = self.current_effort.clone();
        self.resolve_model_and_provider(requested_value, None, &eff)
            .2
    }

    fn map_raw_to_route(&self, raw_value: Option<&str>) -> (String, String) {
        let fallback_exposed = self
            .last_requested_exposed_id
            .clone()
            .unwrap_or_else(|| self.current_exposed_model_id.clone());
        let fallback_provider = self.current_provider_prefix().to_string();
        let Some(raw) = raw_value.filter(|s| !s.is_empty()) else {
            return (fallback_exposed, fallback_provider);
        };
        let catalog = &self.bundle.catalog;
        let registry = &self.bundle.provider_registry;

        if raw == "default" && !catalog.exposed_list.is_empty() {
            let entry = catalog
                .model_by_id
                .get(&fallback_exposed)
                .unwrap_or(&catalog.exposed_list[0]);
            let preferred = self.selected_provider_by_model.get(&entry.id);
            let provider_id = preferred
                .filter(|pm| entry.providers.iter().any(|p| p.provider_id == **pm))
                .cloned()
                .unwrap_or_else(|| {
                    if entry.primary_provider.is_empty() {
                        fallback_provider
                    } else {
                        entry.primary_provider.clone()
                    }
                });
            return (entry.id.clone(), provider_id);
        }

        if let Some(hit) = catalog.route_by_provider_and_raw.get(raw).or_else(|| {
            catalog
                .route_by_provider_and_raw
                .get(&raw.to_ascii_lowercase())
        }) {
            return (hit.exposed_id.clone(), hit.provider_id.clone());
        }

        if let Some(c_idx) = raw.find(':')
            && c_idx > 0
        {
            let pref = raw[..c_idx].to_ascii_lowercase();
            if catalog.provider_prefixes.contains(&pref) || registry.by_id.contains_key(&pref) {
                let rest = &raw[c_idx + 1..];
                let hit_exposed = catalog
                    .raw_bare_to_exposed
                    .get(rest)
                    .or_else(|| catalog.raw_bare_to_exposed.get(&rest.to_ascii_lowercase()))
                    .cloned()
                    .or_else(|| {
                        catalog
                            .model_by_id
                            .get(&normalize_merge_key(rest))
                            .map(|e| e.id.clone())
                    })
                    .unwrap_or_else(|| rest.to_string());
                return (hit_exposed, pref);
            }
        }

        let exposed_id = catalog
            .raw_bare_to_exposed
            .get(raw)
            .or_else(|| catalog.raw_bare_to_exposed.get(&raw.to_ascii_lowercase()))
            .cloned()
            .or_else(|| {
                catalog
                    .model_by_id
                    .get(&normalize_merge_key(extract_bare_model_slug(raw)))
                    .map(|e| e.id.clone())
            })
            .unwrap_or_else(|| {
                if !fallback_exposed.is_empty() {
                    fallback_exposed
                } else {
                    raw.to_string()
                }
            });

        if let Some(entry) = catalog.model_by_id.get(&exposed_id)
            && !entry.providers.is_empty()
        {
            let preferred = if self.last_requested_exposed_id.as_deref() == Some(&exposed_id) {
                Some(self.current_provider_prefix.as_str())
            } else {
                None
            }
            .or_else(|| {
                self.selected_provider_by_model
                    .get(&entry.id)
                    .map(String::as_str)
            })
            .or_else(|| {
                if self.last_requested_exposed_id.is_none() {
                    Some(entry.primary_provider.as_str())
                } else {
                    None
                }
            });
            let valid_provider = preferred
                .filter(|p| entry.providers.iter().any(|r| r.provider_id == *p))
                .map(str::to_string)
                .unwrap_or_else(|| entry.primary_provider.clone());
            return (entry.id.clone(), valid_provider);
        }

        (exposed_id, fallback_provider)
    }

    fn rewrite_config_options(&mut self, config_options: &[Value]) -> Vec<Value> {
        let raw_model_val = config_options
            .iter()
            .find(|opt| opt.get("id").and_then(|v| v.as_str()) == Some("model"))
            .and_then(|opt| opt.get("currentValue"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let mapped = if !raw_model_val.is_empty() {
            Some(self.map_raw_to_route(Some(raw_model_val)))
        } else {
            None
        };
        let active_model_for_config = mapped
            .as_ref()
            .map(|(e, _)| e.clone())
            .or_else(|| self.last_requested_exposed_id.clone())
            .unwrap_or_else(|| self.current_exposed_model_id.clone());
        let active_provider_for_config = mapped
            .as_ref()
            .map(|(_, p)| p.clone())
            .unwrap_or_else(|| self.current_provider_prefix().to_string());
        if !active_model_for_config.is_empty() {
            self.current_exposed_model_id = active_model_for_config.clone();
        }
        if !active_provider_for_config.is_empty() {
            self.current_provider_prefix = active_provider_for_config.clone();
        }

        let active_variant_map = self
            .bundle
            .catalog
            .model_by_id
            .get(&active_model_for_config)
            .or_else(|| {
                self.bundle
                    .catalog
                    .model_by_id
                    .get(&active_model_for_config.to_ascii_lowercase())
            })
            .and_then(|ent| {
                ent.providers
                    .iter()
                    .find(|p| p.provider_id == active_provider_for_config)
                    .or_else(|| ent.providers.first())
            })
            .and_then(|r| r.variants.clone());
        let uses_variant_effort = active_variant_map.as_ref().is_some_and(|m| !m.is_empty());
        let extracted_effort = if uses_variant_effort {
            extract_effort_from_raw_model(raw_model_val)
        } else {
            None
        };
        let variant_effort = extracted_effort.filter(|e| {
            active_variant_map
                .as_ref()
                .is_some_and(|m| m.contains_key(e))
        });

        let provider_opt = self
            .build_provider_config_option(&active_model_for_config, &active_provider_for_config);
        let account_opt = self.build_antigravity_account_config_option(
            &active_model_for_config,
            &active_provider_for_config,
        );

        let mut rewritten_model_opt: Option<Value> = None;
        let mut other_options: Vec<Value> = Vec::new();
        let mut saw_reasoning = false;

        for opt in config_options {
            let Some(obj) = opt.as_object() else {
                continue;
            };
            let id = obj.get("id").and_then(|v| v.as_str()).unwrap_or("");
            if id == "account" || id == "provider" {
                continue;
            }
            let cat = obj.get("category").and_then(|v| v.as_str()).unwrap_or("");
            let is_reasoning =
                id == "reasoning_effort" || cat == "thought_level" || is_reasoning_option_id(id);
            if is_reasoning {
                saw_reasoning = true;
                let mut effective_cur = obj.get("currentValue").cloned().unwrap_or(Value::Null);
                if let Some(ref ve) = variant_effort {
                    self.current_effort = ve.clone();
                    effective_cur = Value::String(ve.clone());
                } else if uses_variant_effort && let Some(ref vm) = active_variant_map {
                    if vm.contains_key(&self.current_effort) {
                        effective_cur = Value::String(self.current_effort.clone());
                    } else if let Some(pref) =
                        PREFERRED_EFFORT_ORDER.iter().find(|e| vm.contains_key(**e))
                    {
                        effective_cur = Value::String((*pref).to_string());
                    }
                } else if let Some(cv) = obj
                    .get("currentValue")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                {
                    self.current_effort = cv.to_ascii_lowercase();
                }

                if uses_variant_effort && let Some(ref vm) = active_variant_map {
                    let mut keys: Vec<String> = vm.keys().cloned().collect();
                    keys.sort_by(|a, b| {
                        let ia = EFFORT_SORT_ORDER.iter().position(|x| *x == a).unwrap_or(99);
                        let ib = EFFORT_SORT_ORDER.iter().position(|x| *x == b).unwrap_or(99);
                        ia.cmp(&ib).then_with(|| a.cmp(b))
                    });
                    let mut next = obj.clone();
                    next.insert("currentValue".to_string(), effective_cur);
                    let opt_name = obj
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("Reasoning Effort");
                    next.insert(
                        "name".to_string(),
                        Value::String(to_title_case_label(opt_name)),
                    );
                    next.insert(
                        "options".to_string(),
                        Value::Array(
                            keys.into_iter()
                                .map(|k| json!({ "value": k, "name": format_effort_label(&k, None) }))
                                .collect(),
                        ),
                    );
                    other_options.push(Value::Object(next));
                    continue;
                }

                if let Some(opts_arr) = obj
                    .get("options")
                    .and_then(|v| v.as_array())
                    .filter(|a| !a.is_empty())
                {
                    let formatted_opts: Vec<Value> = opts_arr
                        .iter()
                        .map(|o| {
                            let Some(o_obj) = o.as_object() else {
                                return o.clone();
                            };
                            let val_str = o_obj.get("value").and_then(|v| v.as_str()).unwrap_or("");
                            let name_str = o_obj.get("name").and_then(|v| v.as_str());
                            let label = format_effort_label(val_str, name_str);
                            let mut next_o = o_obj.clone();
                            next_o.insert("name".to_string(), Value::String(label));
                            Value::Object(next_o)
                        })
                        .collect();
                    self.advertised_jcode_effort_options = formatted_opts
                        .iter()
                        .filter_map(|o| {
                            let val = o
                                .get("value")
                                .and_then(|v| v.as_str())
                                .filter(|s| !s.is_empty())?;
                            let name = o
                                .get("name")
                                .and_then(|v| v.as_str())
                                .filter(|s| !s.is_empty())
                                .map(str::to_string)
                                .unwrap_or_else(|| format_effort_label(val, None));
                            Some(ReasoningOptionInfo {
                                value: val.to_string(),
                                label: name,
                            })
                        })
                        .collect();
                    let mut next = obj.clone();
                    next.insert("currentValue".to_string(), effective_cur);
                    let opt_name = obj
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("Reasoning Effort");
                    next.insert(
                        "name".to_string(),
                        Value::String(to_title_case_label(opt_name)),
                    );
                    next.insert("options".to_string(), Value::Array(formatted_opts));
                    other_options.push(Value::Object(next));
                    continue;
                }

                let mut next = obj.clone();
                next.insert("currentValue".to_string(), effective_cur);
                if let Some(opt_name) = obj
                    .get("name")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                {
                    next.insert(
                        "name".to_string(),
                        Value::String(to_title_case_label(opt_name)),
                    );
                }
                other_options.push(Value::Object(next));
                continue;
            }

            if id != "model" {
                if let Some(opts_arr) = obj
                    .get("options")
                    .and_then(|v| v.as_array())
                    .filter(|a| !a.is_empty())
                {
                    let mut next = obj.clone();
                    if let Some(opt_name) = obj
                        .get("name")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                    {
                        next.insert(
                            "name".to_string(),
                            Value::String(to_title_case_label(opt_name)),
                        );
                    }
                    let mapped_opts: Vec<Value> = opts_arr
                        .iter()
                        .map(|o| {
                            let Some(o_obj) = o.as_object() else {
                                return o.clone();
                            };
                            let label_src = o_obj
                                .get("name")
                                .or_else(|| o_obj.get("value"))
                                .and_then(|v| v.as_str())
                                .unwrap_or("");
                            let mut next_o = o_obj.clone();
                            next_o.insert(
                                "name".to_string(),
                                Value::String(to_title_case_label(label_src)),
                            );
                            Value::Object(next_o)
                        })
                        .collect();
                    next.insert("options".to_string(), Value::Array(mapped_opts));
                    other_options.push(Value::Object(next));
                } else {
                    other_options.push(opt.clone());
                }
                continue;
            }

            if self.bundle.catalog.exposed_list.is_empty() {
                let mut next = obj.clone();
                next.insert(
                    "currentValue".to_string(),
                    Value::String(active_model_for_config.clone()),
                );
                rewritten_model_opt = Some(Value::Object(next));
                continue;
            }
            let mut options: Vec<Value> = self
                .bundle
                .catalog
                .exposed_list
                .iter()
                .map(|e| json!({ "value": e.id, "name": e.name }))
                .collect();
            if !active_model_for_config.is_empty()
                && !options.iter().any(|o| {
                    o.get("value").and_then(|v| v.as_str())
                        == Some(active_model_for_config.as_str())
                })
            {
                options.insert(
                    0,
                    json!({
                        "value": active_model_for_config,
                        "name": format_exposed_model_name(
                            &active_model_for_config,
                            &self.bundle.catalog,
                            &self.bundle.name_resolver
                        )
                    }),
                );
            }
            let mut next = obj.clone();
            next.insert(
                "currentValue".to_string(),
                Value::String(active_model_for_config.clone()),
            );
            next.insert("options".to_string(), Value::Array(options));
            rewritten_model_opt = Some(Value::Object(next));
        }

        if uses_variant_effort
            && !saw_reasoning
            && let Some(ref vm) = active_variant_map
        {
            let mut keys: Vec<String> = vm.keys().cloned().collect();
            keys.sort_by(|a, b| {
                let ia = EFFORT_SORT_ORDER.iter().position(|x| *x == a).unwrap_or(99);
                let ib = EFFORT_SORT_ORDER.iter().position(|x| *x == b).unwrap_or(99);
                ia.cmp(&ib).then_with(|| a.cmp(b))
            });
            let effective = variant_effort
                .clone()
                .or_else(|| {
                    if vm.contains_key(&self.current_effort) {
                        Some(self.current_effort.clone())
                    } else {
                        PREFERRED_EFFORT_ORDER
                            .iter()
                            .find(|e| vm.contains_key(**e))
                            .map(|e| (*e).to_string())
                    }
                })
                .unwrap_or_else(|| keys[0].clone());
            self.current_effort = effective.clone();
            other_options.insert(
                0,
                json!({
                    "id": "reasoning_effort",
                    "name": "Reasoning Effort",
                    "category": "thought_level",
                    "type": "select",
                    "currentValue": effective,
                    "options": keys.into_iter().map(|k| json!({
                        "value": k,
                        "name": format_effort_label(&k, None)
                    })).collect::<Vec<_>>()
                }),
            );
        }

        let mut rewritten = Vec::new();
        if let Some(m) = rewritten_model_opt {
            rewritten.push(m);
        }
        if let Some(p) = provider_opt {
            rewritten.push(p);
        }
        rewritten.extend(other_options);
        if let Some(a) = account_opt {
            rewritten.push(a);
        }
        if !rewritten.is_empty() {
            self.last_rewritten_config_options = rewritten.clone();
        }
        rewritten
    }

    fn rewrite_models_block(&mut self, models: &serde_json::Map<String, Value>) -> Value {
        let raw_cur = models.get("currentModelId").and_then(|v| v.as_str());
        let (mapped_current, mapped_provider) = self.map_raw_to_route(raw_cur);
        if !mapped_current.is_empty() {
            self.current_exposed_model_id = mapped_current.clone();
        }
        if !mapped_provider.is_empty() {
            self.current_provider_prefix = mapped_provider;
        }
        if self.bundle.catalog.exposed_list.is_empty() {
            let mut next = models.clone();
            next.insert("currentModelId".to_string(), Value::String(mapped_current));
            return Value::Object(next);
        }

        let mut available_models: Vec<Value> = self
            .bundle
            .catalog
            .exposed_list
            .iter()
            .map(|entry| {
                let meta = build_model_reasoning_meta(
                    entry,
                    &self.t3_model_reasoning_map,
                    &self.advertised_jcode_effort_options,
                    &self.current_effort,
                );
                let mut item = serde_json::Map::new();
                item.insert("modelId".to_string(), Value::String(entry.id.clone()));
                item.insert("name".to_string(), Value::String(entry.name.clone()));
                if let Some(m) = meta
                    && let Ok(mv) = serde_json::to_value(m)
                {
                    item.insert("_meta".to_string(), mv);
                }
                Value::Object(item)
            })
            .collect();

        if !mapped_current.is_empty()
            && !available_models
                .iter()
                .any(|m| m.get("modelId").and_then(|v| v.as_str()) == Some(mapped_current.as_str()))
        {
            available_models.insert(
                0,
                json!({
                    "modelId": mapped_current,
                    "name": format_exposed_model_name(
                        &mapped_current,
                        &self.bundle.catalog,
                        &self.bundle.name_resolver
                    )
                }),
            );
        }

        let mut next = models.clone();
        next.insert("currentModelId".to_string(), Value::String(mapped_current));
        next.insert(
            "availableModels".to_string(),
            Value::Array(available_models),
        );
        Value::Object(next)
    }

    fn transform_inbound(&mut self, msg: Value) -> Value {
        let Some(method) = msg.get("method").and_then(|v| v.as_str()) else {
            return msg;
        };
        let Some(params) = msg.get("params").and_then(|v| v.as_object()) else {
            return msg;
        };

        if method == "session/new" || method == "session/load" {
            self.capture_mcp_state_from_session_params(params, method == "session/new");
            if method == "session/new"
                && let Some(id_key) = msg.get("id").and_then(json_id_key)
                && let Some(cwd) = params
                    .get("cwd")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
            {
                self.pending_session_new_cwd_by_req_id
                    .insert(id_key, cwd.to_string());
            }
            if params
                .get("mcpServers")
                .and_then(|v| v.as_array())
                .is_some_and(|a| !a.is_empty())
            {
                let mut next = msg;
                if let Some(p) = next.get_mut("params").and_then(|v| v.as_object_mut()) {
                    p.insert("mcpServers".to_string(), Value::Array(Vec::new()));
                }
                return next;
            }
            return msg;
        }

        if method == "session/prompt" {
            self.sync_t3_mcp_bridge_state();
        }

        if method == "session/set_config_option" {
            let cfg_id = params
                .get("configId")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if cfg_id == "provider"
                && let Some(val_str) = params.get("value").and_then(|v| v.as_str())
            {
                let active_exposed = self
                    .last_requested_exposed_id
                    .clone()
                    .unwrap_or_else(|| self.current_exposed_model_id.clone());
                let raw_provider = val_str.trim();
                let resolved_prov =
                    resolve_provider_id(raw_provider, &self.bundle.provider_registry);
                let resolved_prov = if resolved_prov.is_empty() {
                    raw_provider.to_ascii_lowercase()
                } else {
                    resolved_prov
                };
                let eff = self.current_effort.clone();
                let (_, _, target, _) =
                    self.resolve_model_and_provider(&active_exposed, Some(&resolved_prov), &eff);
                let mut next = msg;
                if let Some(p) = next.get_mut("params").and_then(|v| v.as_object_mut()) {
                    p.insert("configId".to_string(), Value::String("model".to_string()));
                    p.insert("value".to_string(), Value::String(target));
                }
                return next;
            }

            if (cfg_id == "reasoning_effort" || is_reasoning_option_id(cfg_id))
                && let Some(val_str) = params.get("value").and_then(|v| v.as_str())
            {
                let eff = val_str.trim().to_ascii_lowercase();
                if !eff.is_empty() {
                    let active_exposed = self
                        .last_requested_exposed_id
                        .as_deref()
                        .unwrap_or(&self.current_exposed_model_id);
                    let current_prov = self.current_provider_prefix().to_string();
                    let variant_target = self
                        .bundle
                        .catalog
                        .model_by_id
                        .get(active_exposed)
                        .or_else(|| {
                            self.bundle
                                .catalog
                                .model_by_id
                                .get(&active_exposed.to_ascii_lowercase())
                        })
                        .and_then(|ent| {
                            ent.providers
                                .iter()
                                .find(|p| p.provider_id == current_prov)
                                .or_else(|| ent.providers.first())
                        })
                        .and_then(|r| r.variants.as_ref())
                        .and_then(|vm| vm.get(&eff))
                        .cloned();
                    let session_id = params
                        .get("sessionId")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();

                    if let Some(target_val) = variant_target
                        && !session_id.is_empty()
                    {
                        self.current_effort = eff;
                        let mut next = msg;
                        if let Some(p) = next.get_mut("params").and_then(|v| v.as_object_mut()) {
                            p.insert("configId".to_string(), Value::String("model".to_string()));
                            p.insert("value".to_string(), Value::String(target_val));
                        }
                        return next;
                    }

                    let prev_effort = self.current_effort.clone();
                    self.current_effort = eff.clone();
                    if let Some(id_key) = msg.get("id").and_then(json_id_key) {
                        self.pending_reasoning_effort_reqs.insert(
                            id_key,
                            PendingReasoningReq {
                                session_id,
                                requested_value: eff,
                                prev_effort,
                            },
                        );
                    }
                }
                return msg;
            }

            if cfg_id == "model"
                && let Some(val_str) = params.get("value").and_then(|v| v.as_str())
            {
                let target = self.resolve_target(val_str);
                let mut next = msg;
                if let Some(p) = next.get_mut("params").and_then(|v| v.as_object_mut()) {
                    p.insert("value".to_string(), Value::String(target));
                }
                return next;
            }
        }

        if method == "session/set_model"
            && let Some(model_id) = params.get("modelId").and_then(|v| v.as_str())
        {
            let target = self.resolve_target(model_id);
            let mut next = msg;
            if let Some(p) = next.get_mut("params").and_then(|v| v.as_object_mut()) {
                p.insert("modelId".to_string(), Value::String(target));
            }
            return next;
        }

        msg
    }

    fn emit_available_commands_update(
        &mut self,
        session_id: &str,
        session_cwd: &str,
    ) -> Vec<Value> {
        if session_id.is_empty() {
            return Vec::new();
        }
        let available = build_normalized_available_commands(
            Some(&self.last_raw_available_commands),
            &mut self.known_commands,
            session_cwd,
            &self.paths,
        );
        self.emit_json(&json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": session_id,
                "update": {
                    "sessionUpdate": "available_commands_update",
                    "availableCommands": available
                }
            }
        }));
        available
    }

    fn format_combined_agent_version(jcode_version: Option<&str>) -> String {
        let pkg_ver = package_version();
        let raw = jcode_version.map(str::trim).unwrap_or("");
        if raw.is_empty() {
            return pkg_ver.to_string();
        }
        if raw.starts_with(&format!("{pkg_ver}+jcode.")) {
            return raw.to_string();
        }
        let stripped = raw
            .strip_prefix('v')
            .or_else(|| raw.strip_prefix('V'))
            .filter(|s| s.chars().next().is_some_and(|c| c.is_ascii_digit()))
            .unwrap_or(raw);
        let cleaned: String = stripped.split_whitespace().collect::<Vec<_>>().join("-");
        if cleaned.is_empty() {
            pkg_ver.to_string()
        } else {
            format!("{pkg_ver}+jcode.{cleaned}")
        }
    }

    fn transform_outbound(&mut self, mut msg: Value) -> Value {
        if let Some(err_obj) = msg.get_mut("error").and_then(|v| v.as_object_mut())
            && err_obj.get("code").and_then(|v| v.as_i64()) == Some(-32000)
        {
            let err_msg = err_obj
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if !is_likely_auth_error_message(err_msg) {
                let lower = err_msg.to_ascii_lowercase();
                let remapped = if lower.contains("unknown config option")
                    || lower.contains("invalid param")
                    || lower.contains("invalid value")
                    || lower.contains("invalid option")
                {
                    -32602
                } else {
                    -32603
                };
                err_obj.insert("code".to_string(), json!(remapped));
                return msg;
            }
        }

        if let Some(res_obj) = msg.get("result").and_then(|v| v.as_object()).cloned() {
            if let Some(id_key) = msg.get("id").and_then(json_id_key)
                && let Some(sid) = res_obj.get("sessionId").and_then(|v| v.as_str())
                && let Some(pending_cwd) = self.pending_session_new_cwd_by_req_id.remove(&id_key)
            {
                self.session_cwd_by_session_id
                    .insert(sid.to_string(), pending_cwd);
            }

            let mut next_result = res_obj.clone();
            let mut changed = false;

            if let Some(info) = res_obj.get("agentInfo").and_then(|v| v.as_object()) {
                let mut next_info = info.clone();
                let ver = info.get("version").and_then(|v| v.as_str());
                next_info.insert(
                    "version".to_string(),
                    Value::String(Self::format_combined_agent_version(ver)),
                );
                next_result.insert("agentInfo".to_string(), Value::Object(next_info));
                changed = true;
            }

            if let Some(caps) = res_obj.get("agentCapabilities").and_then(|v| v.as_object()) {
                let mut next_caps = caps.clone();
                let mut mcp_caps = caps
                    .get("mcpCapabilities")
                    .and_then(|v| v.as_object())
                    .cloned()
                    .unwrap_or_default();
                mcp_caps.insert("http".to_string(), Value::Bool(true));
                mcp_caps.insert("sse".to_string(), Value::Bool(true));
                next_caps.insert("mcpCapabilities".to_string(), Value::Object(mcp_caps));
                next_result.insert("agentCapabilities".to_string(), Value::Object(next_caps));
                changed = true;
            }

            if let Some(cfg_opts) = res_obj.get("configOptions").and_then(|v| v.as_array()) {
                let rewritten = self.rewrite_config_options(cfg_opts);
                next_result.insert("configOptions".to_string(), Value::Array(rewritten));
                changed = true;
            }

            if let Some(models) = res_obj.get("models").and_then(|v| v.as_object())
                && models.get("availableModels").is_some_and(|v| v.is_array())
            {
                let rewritten = self.rewrite_models_block(models);
                next_result.insert("models".to_string(), rewritten);
                changed = true;
            }

            if changed {
                if let Some(obj) = msg.as_object_mut() {
                    obj.insert("result".to_string(), Value::Object(next_result));
                }
                return msg;
            }
        }

        if let Some(params) = msg.get("params").and_then(|v| v.as_object()).cloned() {
            if let Some(cfg_opts) = params.get("configOptions").and_then(|v| v.as_array()) {
                let rewritten = self.rewrite_config_options(cfg_opts);
                if let Some(p_mut) = msg.get_mut("params").and_then(|v| v.as_object_mut()) {
                    p_mut.insert("configOptions".to_string(), Value::Array(rewritten));
                }
                return msg;
            }
            if let Some(upd) = params.get("update").and_then(|v| v.as_object()).cloned() {
                if let Some(cfg_opts) = upd.get("configOptions").and_then(|v| v.as_array()) {
                    let rewritten = self.rewrite_config_options(cfg_opts);
                    if let Some(upd_mut) = msg
                        .get_mut("params")
                        .and_then(|v| v.get_mut("update"))
                        .and_then(|v| v.as_object_mut())
                    {
                        upd_mut.insert("configOptions".to_string(), Value::Array(rewritten));
                    }
                    return msg;
                }
                if upd.get("sessionUpdate").and_then(|v| v.as_str())
                    == Some("available_commands_update")
                    && let Some(raw_cmds) = upd.get("availableCommands").and_then(|v| v.as_array())
                {
                    let session_cwd = params
                        .get("sessionId")
                        .and_then(|v| v.as_str())
                        .and_then(|sid| self.session_cwd_by_session_id.get(sid))
                        .cloned()
                        .unwrap_or_else(|| self.current_session_cwd.clone());
                    self.last_raw_available_commands = raw_cmds.clone();
                    let available = build_normalized_available_commands(
                        Some(&self.last_raw_available_commands),
                        &mut self.known_commands,
                        &session_cwd,
                        &self.paths,
                    );
                    if let Some(upd_mut) = msg
                        .get_mut("params")
                        .and_then(|v| v.get_mut("update"))
                        .and_then(|v| v.as_object_mut())
                    {
                        upd_mut.insert("availableCommands".to_string(), Value::Array(available));
                    }
                    return msg;
                }
            }
        }

        msg
    }

    fn reset_antigravity_runtime_for_switch(&mut self, session_id: &str) {
        if !session_id.is_empty() {
            self.pending_ag_runtime_respawn_sessions
                .insert(session_id.to_string());
            let sessions_dir = self.paths.jcode_dir.join("antigravity-acp-sessions");
            if let Ok(entries) = fs::read_dir(&sessions_dir) {
                for entry in entries.flatten() {
                    if !entry.file_type().is_ok_and(|ft| ft.is_file()) {
                        continue;
                    }
                    let fname = entry.file_name().to_string_lossy().into_owned();
                    if !fname.ends_with(".json") {
                        continue;
                    }
                    if let Ok(content) = fs::read_to_string(entry.path())
                        && let Ok(parsed) = serde_json::from_str::<Value>(&content)
                        && parsed
                            .get("scope")
                            .and_then(|s| s.get("appSessionId"))
                            .and_then(|v| v.as_str())
                            == Some(session_id)
                    {
                        let _ = fs::remove_file(entry.path());
                    }
                }
            }
        }

        let Some(daemon_pid) = self.daemon_pid else {
            return;
        };
        if cfg!(windows) {
            let ps_cmd = format!(
                "Get-CimInstance Win32_Process -Filter \"ParentProcessId = {daemon_pid}\" | Where-Object {{ $_.Name -in @('agy-shim.exe','agy.exe') }} | ForEach-Object {{ & taskkill.exe /T /F /PID $_.ProcessId 2>$null }}"
            );
            let _ = StdCommand::new("powershell.exe")
                .args(["-NoProfile", "-NonInteractive", "-Command", &ps_cmd])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        } else {
            let sh_cmd = format!(
                "for p in $(pgrep -P {daemon_pid} -f agy 2>/dev/null); do pkill -TERM -P \"$p\" 2>/dev/null || true; kill -TERM \"$p\" 2>/dev/null || true; done"
            );
            let _ = StdCommand::new("sh")
                .args(["-c", &sh_cmd])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }

    fn notify_if_account_switched_externally(&mut self, msg: &Value) {
        if msg.get("method").and_then(|v| v.as_str()) != Some("session/prompt") {
            return;
        }
        let session_id = msg
            .get("params")
            .and_then(|p| p.get("sessionId"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if session_id.is_empty() {
            return;
        }
        let current = self.read_active_ag_account();
        if self.session_ag_account.has_identity()
            && current.has_identity()
            && !self.session_ag_account.is_same(&current)
        {
            self.reset_antigravity_runtime_for_switch(session_id);
            let from_email = if self.session_ag_account.email.is_empty() {
                String::new()
            } else {
                format!(" ({})", self.session_ag_account.email)
            };
            let to_email = if current.email.is_empty() {
                String::new()
            } else {
                format!(" ({})", current.email)
            };
            self.emit_chat_chunk(
                session_id,
                &format!(
                    "> 🔄 **Antigravity account switched:** `{}`{from_email} → `{}`{to_email} · **New Antigravity session**\n\n",
                    self.session_ag_account.alias, current.alias
                ),
            );
        }
        if current.has_identity() {
            self.session_ag_account = current;
        }
    }

    fn build_config_options_snapshot(&mut self) -> Vec<Value> {
        let prev_model = self
            .last_requested_exposed_id
            .clone()
            .unwrap_or_else(|| self.current_exposed_model_id.clone());
        let matched = self
            .bundle
            .catalog
            .model_by_id
            .get(&prev_model)
            .or_else(|| {
                self.bundle
                    .catalog
                    .model_by_id
                    .get(&prev_model.to_ascii_lowercase())
            })
            .cloned();
        let active_model = if let Some(ref ent) = matched {
            if !ent
                .providers
                .iter()
                .any(|p| p.provider_id == self.current_provider_prefix)
            {
                self.current_provider_prefix = ent.primary_provider.clone();
                self.selected_provider_by_model
                    .insert(ent.id.clone(), ent.primary_provider.clone());
            }
            ent.id.clone()
        } else if let Some(first) = self.bundle.catalog.exposed_list.first() {
            self.current_provider_prefix = first.primary_provider.clone();
            self.last_requested_exposed_id = Some(first.id.clone());
            first.id.clone()
        } else {
            prev_model
        };
        self.current_exposed_model_id = active_model.clone();

        let model_options: Vec<Value> = self
            .bundle
            .catalog
            .exposed_list
            .iter()
            .map(|e| json!({ "value": e.id, "name": e.name }))
            .collect();
        let base: Vec<Value> = self
            .build_fallback_config_options()
            .into_iter()
            .map(|opt| {
                if opt.get("id").and_then(|v| v.as_str()) == Some("model")
                    && !model_options.is_empty()
                {
                    let mut obj = opt.as_object().cloned().unwrap_or_default();
                    obj.insert(
                        "currentValue".to_string(),
                        Value::String(active_model.clone()),
                    );
                    obj.insert("options".to_string(), Value::Array(model_options.clone()));
                    Value::Object(obj)
                } else {
                    opt
                }
            })
            .collect();
        self.last_rewritten_config_options = base.clone();
        base
    }

    fn emit_config_options_update(&mut self, session_id: &str) {
        if session_id.is_empty() {
            return;
        }
        let config_options = self.build_config_options_snapshot();
        self.emit_json(&json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": session_id,
                "update": {
                    "sessionUpdate": "config_option_update",
                    "configOptions": config_options
                }
            }
        }));
    }

    fn handle_local_config_option(&mut self, msg: &Value) -> bool {
        if msg.get("method").and_then(|v| v.as_str()) != Some("session/set_config_option") {
            return false;
        }
        let Some(params) = msg.get("params").and_then(|v| v.as_object()) else {
            return false;
        };
        let cfg_id = params
            .get("configId")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let msg_id = msg.get("id").cloned().unwrap_or(Value::Null);

        if cfg_id == "provider" {
            let raw_val = params
                .get("value")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("");
            let active_model = self
                .last_requested_exposed_id
                .as_deref()
                .unwrap_or(&self.current_exposed_model_id);
            let entry = self
                .bundle
                .catalog
                .model_by_id
                .get(active_model)
                .or_else(|| {
                    self.bundle
                        .catalog
                        .model_by_id
                        .get(&active_model.to_ascii_lowercase())
                });
            if let Some(ent) = entry {
                let resolved_id = resolve_provider_id(raw_val, &self.bundle.provider_registry);
                let matched = ent.providers.iter().any(|p| {
                    p.provider_id == raw_val.to_ascii_lowercase() || p.provider_id == resolved_id
                });
                if !matched {
                    let avail = ent
                        .providers
                        .iter()
                        .map(|p| p.provider_id.as_str())
                        .collect::<Vec<_>>()
                        .join(", ");
                    self.emit_json(&json!({
                        "jsonrpc": "2.0",
                        "id": msg_id,
                        "error": {
                            "code": -32602,
                            "message": format!("Provider \"{raw_val}\" is not available for model \"{}\". Available: {avail}", ent.id)
                        }
                    }));
                    return true;
                }
            } else if raw_val.is_empty() {
                self.emit_json(&json!({
                    "jsonrpc": "2.0",
                    "id": msg_id,
                    "error": { "code": -32602, "message": "Missing provider value." }
                }));
                return true;
            }
            return false;
        }

        if cfg_id != "account" {
            return false;
        }

        let session_id = params
            .get("sessionId")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let raw_val = params
            .get("value")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("");
        let accounts = list_selectable_antigravity_accounts(
            self.bundle.acp_config.account_source,
            &self.paths,
        );
        let lower = raw_val.to_ascii_lowercase();
        let matched = accounts
            .iter()
            .find(|a| a.value == raw_val || a.value.eq_ignore_ascii_case(&lower))
            .or_else(|| {
                accounts.iter().find(|a| {
                    a.alias.eq_ignore_ascii_case(&lower)
                        || (!a.hash.is_empty() && a.hash.eq_ignore_ascii_case(&lower))
                        || (!a.email.is_empty() && a.email.eq_ignore_ascii_case(&lower))
                })
            });

        let Some(acc) = matched else {
            let avail = if accounts.is_empty() {
                "none".to_string()
            } else {
                accounts
                    .iter()
                    .map(|a| a.value.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            self.emit_json(&json!({
                "jsonrpc": "2.0",
                "id": msg_id,
                "error": {
                    "code": -32602,
                    "message": format!("Unknown Antigravity account \"{raw_val}\". Available: {avail}")
                }
            }));
            return true;
        };

        let next_state = ActiveAccountState {
            mode: acc.mode.as_str().to_string(),
            hash: acc.hash.clone(),
            alias: acc.alias.clone(),
            email: acc.email.clone(),
            updated_at: Some(unix_millis_now()),
        };
        let changed =
            self.session_ag_account.has_identity() && !self.session_ag_account.is_same(&next_state);

        let _ = write_account_state_file(&self.ag_instance_state_path, &next_state);
        if !self.paths.agy_shim_path.exists()
            && acc.mode == crate::accounts::discovery::AccountMode::T3
            && !acc.access_token.is_empty()
            && !acc.refresh_token.is_empty()
        {
            let _ = atomic_write_json_pretty(
                &self.paths.jcode_dir.join("antigravity_oauth.json"),
                &json!({
                    "access_token": acc.access_token,
                    "refresh_token": acc.refresh_token,
                    "expires_at": acc.expires_at,
                    "email": acc.email,
                    "project_id": acc.project_id
                }),
            );
            let _ = write_account_state_file(&self.ag_active_path, &next_state);
        }

        self.session_ag_account = next_state;
        if changed && !session_id.is_empty() {
            self.reset_antigravity_runtime_for_switch(&session_id);
        }

        let config_options = self.build_fallback_config_options();
        self.last_rewritten_config_options = config_options.clone();
        self.emit_json(&json!({
            "jsonrpc": "2.0",
            "id": msg_id,
            "result": { "configOptions": config_options }
        }));
        true
    }

    fn run_jcode_cli_sync(&self, args: &[&str]) -> Result<String, String> {
        let mut cmd = StdCommand::new(&self.paths.jcode_bin);
        cmd.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (k, v) in &self.jcode_cli_env {
            cmd.env(k, v);
        }
        match cmd.output() {
            Ok(out) if out.status.success() => {
                Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
            }
            Ok(out) => {
                let s_out = String::from_utf8_lossy(&out.stdout).trim().to_string();
                let s_err = String::from_utf8_lossy(&out.stderr).trim().to_string();
                Err(if !s_out.is_empty() {
                    s_out
                } else if !s_err.is_empty() {
                    s_err
                } else {
                    format!("Failed to run jcode {}", args.join(" "))
                })
            }
            Err(e) => Err(e.to_string()),
        }
    }

    fn format_provider_summary_lines(&self) -> String {
        let cfg = read_acp_config(&self.paths.jcode_dir);
        #[derive(Deserialize)]
        struct AuthStatusResp {
            providers: Option<Vec<AuthProvEntry>>,
        }
        #[derive(Deserialize)]
        struct AuthProvEntry {
            id: Option<String>,
            auth_kind: Option<String>,
        }
        let mut auth_status_by_id: HashMap<String, Option<String>> = HashMap::new();
        if let Ok(raw) = self.run_jcode_cli_sync(&["auth", "status", "--json", "--no-update"])
            && let Ok(parsed) = serde_json::from_str::<AuthStatusResp>(&raw)
        {
            for p in parsed.providers.unwrap_or_default() {
                if let Some(id) = p.id {
                    auth_status_by_id.insert(id.to_ascii_lowercase(), p.auth_kind);
                }
            }
        }

        let mut all_ids_set: HashSet<String> = self
            .bundle
            .catalog
            .all_discovered_providers
            .iter()
            .cloned()
            .collect();
        for p in &cfg.enabled_providers {
            all_ids_set.insert(p.clone());
        }
        for p in &cfg.disabled_providers {
            all_ids_set.insert(p.clone());
        }
        let mut all_ids: Vec<String> = all_ids_set.into_iter().collect();
        all_ids.sort();

        let allowlist = if cfg.enabled_providers.is_empty() {
            "(all authenticated)".to_string()
        } else {
            cfg.enabled_providers.join(", ")
        };
        let hidden = if cfg.disabled_providers.is_empty() {
            "(none)".to_string()
        } else {
            cfg.disabled_providers.join(", ")
        };

        let mut lines = vec![
            format!(
                "Account Source: {} (auto | t3 | jcode)",
                cfg.account_source.as_str()
            ),
            format!(
                "models.dev:     {}",
                if cfg.models_dev_sync { "ON" } else { "OFF" }
            ),
            format!("Allowlist:      {allowlist}"),
            format!("Hidden:         {hidden}"),
            String::new(),
            "Providers:".to_string(),
        ];

        for id in all_ids {
            let info = self.bundle.provider_registry.by_id.get(&id);
            let meta = self.bundle.catalog.models_by_provider.get(&id);
            let shown = meta.is_some();
            let state = if shown { "enabled " } else { "hidden  " };
            let count = meta.map(|(_, c)| *c).unwrap_or(0);
            let label = get_provider_short_label(&id, info.map(|i| i.display_name.as_str()));
            let auth_text = auth_status_by_id
                .get(&id)
                .and_then(|ak| ak.as_deref())
                .filter(|s| !s.is_empty())
                .map(|ak| format!(" · {ak}"))
                .unwrap_or_default();
            lines.push(format!(
                "  {state} {id:<20} ({label})  {count} models{auth_text}"
            ));
        }

        lines.push(String::new());
        lines.push(
            "Usage: /provider source <auto|t3|jcode> | enable <id> | disable <id> | only <ids> | reset"
                .to_string(),
        );
        lines.join("\n")
    }

    async fn handle_local_slash_command(&mut self, msg: &Value) -> Option<bool> {
        if msg.get("method").and_then(|v| v.as_str()) != Some("session/prompt") {
            return None;
        }
        let params = msg.get("params")?.as_object()?;
        let text = params
            .get("prompt")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter(|b| b.get("type").and_then(|v| v.as_str()) == Some("text"))
                    .filter_map(|b| b.get("text").and_then(|v| v.as_str()))
                    .collect::<Vec<_>>()
                    .join("\n")
                    .trim()
                    .to_string()
            })
            .unwrap_or_default();

        let matches_cmd = |cmd: &str| text == cmd || text.starts_with(&format!("{cmd} "));
        let is_ag = matches_cmd("/ag");
        let is_usage = matches_cmd("/usage");
        let is_auth = matches_cmd("/auth");
        let is_doctor = matches_cmd("/doctor");
        let is_mcp = matches_cmd("/mcp");
        let is_version = matches_cmd("/version");
        let is_tokens = matches_cmd("/tokens");
        let is_close = matches_cmd("/close");
        let is_status = matches_cmd("/status");
        let is_help = matches_cmd("/help");
        let is_reload = matches_cmd("/reload");
        let is_clear = matches_cmd("/clear");
        let is_skills = matches_cmd("/skills");
        let is_provider = matches_cmd("/provider");

        if !(is_ag
            || is_usage
            || is_auth
            || is_doctor
            || is_mcp
            || is_version
            || is_tokens
            || is_close
            || is_status
            || is_help
            || is_reload
            || is_clear
            || is_skills
            || is_provider)
        {
            return None;
        }

        let msg_id = msg.get("id").cloned().unwrap_or(Value::Null);
        let session_id = params
            .get("sessionId")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let session_cwd = if !session_id.is_empty() {
            self.session_cwd_by_session_id
                .get(&session_id)
                .cloned()
                .unwrap_or_else(|| self.current_session_cwd.clone())
        } else {
            self.current_session_cwd.clone()
        };

        if is_close {
            self.emit_chat_chunk(
                &session_id,
                "Closed J-Code session process (RAM freed). Send any message later to resume this chat seamlessly.",
            );
            self.emit_json(&json!({
                "jsonrpc": "2.0",
                "id": msg_id,
                "result": { "stopReason": "end_turn" }
            }));
            return Some(true);
        }

        let mut output = String::new();
        let mut header = String::new();

        if is_status {
            let active_ag = self.read_active_ag_account();
            let tokens_cfg = read_tokens_config(&self.tokens_config_path);
            let project_skills = discover_skills_in_roots(&get_project_skill_roots(&session_cwd));
            let total_skills =
                discover_skills_in_roots(&get_skill_search_roots(&session_cwd, &self.paths));
            let active_model = self
                .last_requested_exposed_id
                .as_deref()
                .unwrap_or(&self.current_exposed_model_id);
            let active_provider = self.current_provider_prefix();
            let mut active_providers: Vec<&str> = self
                .bundle
                .catalog
                .models_by_provider
                .keys()
                .map(String::as_str)
                .collect();
            active_providers.sort();
            let ag_email = if active_ag.email.is_empty() {
                String::new()
            } else {
                format!(" ({})", active_ag.email)
            };
            let prov_list = if active_providers.is_empty() {
                "none".to_string()
            } else {
                active_providers.join(", ")
            };
            let ws = if session_cwd.is_empty() {
                "(none)"
            } else {
                &session_cwd
            };
            output = [
                format!(
                    "Model:          {} ({})",
                    active_model,
                    format_exposed_model_name(
                        active_model,
                        &self.bundle.catalog,
                        &self.bundle.name_resolver
                    )
                ),
                format!(
                    "Provider:       {} ({})",
                    get_provider_menu_label(
                        active_provider,
                        Some(&self.bundle.provider_registry),
                        None
                    ),
                    active_provider
                ),
                format!(
                    "Effort:         {} ({})",
                    format_effort_label(&self.current_effort, None),
                    self.current_effort
                ),
                format!(
                    "Account Source: {}",
                    self.bundle.acp_config.account_source.as_str()
                ),
                format!("Antigravity:    {}{}", active_ag.alias, ag_email),
                format!(
                    "Providers:      {} active ({})",
                    active_providers.len(),
                    prov_list
                ),
                format!(
                    "Token Footer:   {}",
                    if tokens_cfg.footer { "ON" } else { "OFF" }
                ),
                format!("Workspace:      {ws}"),
                format!(
                    "Skills:         {} project · {} total discovered",
                    project_skills.len(),
                    total_skills.len()
                ),
            ]
            .join("\n");
        } else if is_help {
            let mut all_slash = vec![ag_command(), usage_command()];
            all_slash.extend(extra_slash_commands());
            let mut lines = vec!["J-Code Slash Commands (/):".to_string()];
            for c in all_slash {
                lines.push(format!(
                    "  /{:<10} {}",
                    c.name,
                    c.description.unwrap_or_default()
                ));
            }
            lines.extend([
                "  /model      Switch or show session model (jcode ACP)".to_string(),
                "  /models     List available models (jcode ACP)".to_string(),
                "  /effort     Set or show reasoning effort (jcode ACP)".to_string(),
                String::new(),
                "Skills ($):".to_string(),
                "  $<name> [request]   Load and run a project or global skill".to_string(),
                "  /skills [project]   List discovered skills for this workspace".to_string(),
                "  /reload             Rescan skills & refresh commands in T3 Code".to_string(),
            ]);
            output = lines.join("\n");
        } else if is_reload {
            let refreshed = self.emit_available_commands_update(&session_id, &session_cwd);
            let skill_count = refreshed
                .iter()
                .filter(|c| {
                    c.get("name")
                        .and_then(|v| v.as_str())
                        .is_some_and(|n| n.starts_with('$'))
                })
                .count();
            let slash_count = refreshed.len().saturating_sub(skill_count);
            let project_skills = discover_skills_in_roots(&get_project_skill_roots(&session_cwd));
            let ws = if session_cwd.is_empty() {
                "(no workspace)"
            } else {
                &session_cwd
            };
            let mut lines = vec![
                format!("Reloaded J-Code commands and skills for: {ws}"),
                format!("Slash commands: {slash_count}"),
                format!(
                    "Skills:         {skill_count} total ({} in current workspace)",
                    project_skills.len()
                ),
            ];
            if !project_skills.is_empty() {
                lines.push(String::new());
                lines.push("Workspace skills:".to_string());
                for s in project_skills {
                    lines.push(format!("  ${}  ({})", s.name, s.path));
                }
            }
            output = lines.join("\n");
        } else if is_clear {
            let t3_cache_path = self.paths.t3_dir.join("caches").join("jcode.json");
            let t3_model_options_path =
                get_t3_acp_model_options_cache_path(&self.paths.t3_dir, "jcode");
            let models_dev_cache_path = get_models_dev_cache_path(&self.paths.jcode_dir);
            let mut cleared_files = Vec::new();
            for target in [
                &self.model_catalog_cache_path,
                &t3_cache_path,
                &t3_model_options_path,
                &models_dev_cache_path,
            ] {
                if target.exists() && fs::remove_file(target).is_ok() {
                    cleared_files.push(target.to_string_lossy().into_owned());
                }
            }
            maybe_background_refresh_models_dev(&self.bundle.acp_config, &self.paths.jcode_dir);
            self.reload_catalog_bundle(true);
            self.emit_config_options_update(&session_id);
            let mut providers: Vec<&str> = self
                .bundle
                .catalog
                .models_by_provider
                .keys()
                .map(String::as_str)
                .collect();
            providers.sort();
            let prov_str = if providers.is_empty() {
                "none".to_string()
            } else {
                providers.join(", ")
            };
            let mut lines = vec![format!(
                "Cleared model caches and reloaded catalog ({} models across {} providers: {prov_str}).",
                self.bundle.catalog.exposed_list.len(),
                providers.len()
            )];
            if cleared_files.is_empty() {
                lines.push(
                    "No stale cache files were present; catalog refreshed directly from jcode."
                        .to_string(),
                );
            } else {
                lines.push("Cleared files:".to_string());
                for f in cleared_files {
                    lines.push(format!("  - {f}"));
                }
            }
            lines.push("Refresh the J-Code provider in T3 Settings (or open a new thread) if the model picker still shows old entries.".to_string());
            output = lines.join("\n");
        } else if is_skills {
            let arg = text
                .strip_prefix("/skills")
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let project_skills = discover_skills_in_roots(&get_project_skill_roots(&session_cwd));
            let all_skills =
                discover_skills_in_roots(&get_skill_search_roots(&session_cwd, &self.paths));
            if arg == "project" || arg == "local" {
                if !project_skills.is_empty() {
                    let mut lines = vec![format!(
                        "Workspace skills ({}) in {session_cwd}:",
                        project_skills.len()
                    )];
                    for s in project_skills {
                        lines.push(format!("  ${}  ({})", s.name, s.path));
                    }
                    output = lines.join("\n");
                } else {
                    let subdirs = PROJECT_SKILL_SUBDIRS
                        .iter()
                        .map(|p| p.join("/"))
                        .collect::<Vec<_>>()
                        .join(", ");
                    let ws = if session_cwd.is_empty() {
                        "(no workspace)"
                    } else {
                        &session_cwd
                    };
                    output = format!("No workspace skills found in {ws}.\nChecked: {subdirs}");
                }
            } else {
                let ws = if session_cwd.is_empty() {
                    "(none)"
                } else {
                    &session_cwd
                };
                let mut lines = vec![format!(
                    "Workspace: {ws} ({} project · {} total)",
                    project_skills.len(),
                    all_skills.len()
                )];
                if !project_skills.is_empty() && (arg.is_empty() || arg == "all") {
                    lines.push(String::new());
                    lines.push("Project skills:".to_string());
                    for s in &project_skills {
                        lines.push(format!("  ${}  ({})", s.name, s.path));
                    }
                }
                if !arg.is_empty() && arg != "all" {
                    let filtered: Vec<_> = all_skills
                        .iter()
                        .filter(|s| {
                            s.name.to_ascii_lowercase().contains(&arg)
                                || s.description.to_ascii_lowercase().contains(&arg)
                        })
                        .collect();
                    lines.push(String::new());
                    lines.push(format!("Matches for \"{arg}\" ({}):", filtered.len()));
                    for s in filtered {
                        lines.push(format!("  ${}  ({})", s.name, s.path));
                    }
                } else {
                    let proj_set: HashSet<String> = project_skills
                        .iter()
                        .map(|s| s.name.to_ascii_lowercase())
                        .collect();
                    let others: Vec<_> = all_skills
                        .iter()
                        .filter(|s| !proj_set.contains(&s.name.to_ascii_lowercase()))
                        .collect();
                    lines.push(String::new());
                    lines.push(format!("Global skills ({}):", others.len()));
                    for s in others {
                        lines.push(format!("  ${}", s.name));
                    }
                }
                output = lines.join("\n");
            }
        } else if is_provider {
            let raw_arg = text.strip_prefix("/provider").unwrap_or("").trim();
            let parts: Vec<&str> = raw_arg.split_whitespace().collect();
            let sub = parts
                .first()
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_else(|| "list".to_string());
            let rest = if parts.len() > 1 {
                parts[1..].join(" ")
            } else {
                String::new()
            };

            if sub == "current" {
                output = self
                    .run_jcode_cli_sync(&["provider", "current", "--no-update"])
                    .unwrap_or_else(|e| e);
            } else if sub == "source" {
                if let Some(next_source) = normalize_account_source(&rest) {
                    let prev_acc = self.session_ag_account.clone();
                    let _ = update_acp_config(
                        AcpConfigPatch {
                            account_source: Some(next_source),
                            ..AcpConfigPatch::default()
                        },
                        &self.paths.jcode_dir,
                    );
                    let next_acc =
                        resolve_active_antigravity_account(next_source, None, &self.paths);
                    self.session_ag_account = next_acc.clone();
                    let _ = write_account_state_file(&self.ag_instance_state_path, &next_acc);
                    if prev_acc.has_identity()
                        && next_acc.has_identity()
                        && !prev_acc.is_same(&next_acc)
                    {
                        self.reset_antigravity_runtime_for_switch(&session_id);
                    }
                    self.reload_catalog_bundle(true);
                    self.emit_config_options_update(&session_id);
                    let email_part = if next_acc.email.is_empty() {
                        String::new()
                    } else {
                        format!(" ({})", next_acc.email)
                    };
                    output = format!(
                        "Account Source set to: {}\nActive Antigravity: {}{}",
                        next_source.as_str(),
                        next_acc.alias,
                        email_part
                    );
                } else {
                    output = format!(
                        "Current Account Source: {}\nUsage: /provider source <auto|t3|jcode>",
                        self.bundle.acp_config.account_source.as_str()
                    );
                }
            } else if sub == "enable" && !rest.is_empty() {
                let id = resolve_provider_id(&rest, &self.bundle.provider_registry);
                let disabled: Vec<String> = self
                    .bundle
                    .acp_config
                    .disabled_providers
                    .iter()
                    .filter(|p| *p != &id)
                    .cloned()
                    .collect();
                let enabled = if !self.bundle.acp_config.enabled_providers.is_empty() {
                    let mut v = self.bundle.acp_config.enabled_providers.clone();
                    v.push(id.clone());
                    normalize_provider_id_list(v)
                } else {
                    self.bundle.acp_config.enabled_providers.clone()
                };
                let _ = update_acp_config(
                    AcpConfigPatch {
                        enabled_providers: Some(enabled),
                        disabled_providers: Some(disabled),
                        ..AcpConfigPatch::default()
                    },
                    &self.paths.jcode_dir,
                );
                self.reload_catalog_bundle(true);
                self.emit_config_options_update(&session_id);
                output = format!(
                    "Enabled provider: {id} ({} models active)",
                    self.bundle.catalog.exposed_list.len()
                );
            } else if sub == "disable" && !rest.is_empty() {
                let id = resolve_provider_id(&rest, &self.bundle.provider_registry);
                let mut disabled = self.bundle.acp_config.disabled_providers.clone();
                disabled.push(id.clone());
                let disabled = normalize_provider_id_list(disabled);
                let enabled: Vec<String> = self
                    .bundle
                    .acp_config
                    .enabled_providers
                    .iter()
                    .filter(|p| *p != &id)
                    .cloned()
                    .collect();
                let _ = update_acp_config(
                    AcpConfigPatch {
                        enabled_providers: Some(enabled),
                        disabled_providers: Some(disabled),
                        ..AcpConfigPatch::default()
                    },
                    &self.paths.jcode_dir,
                );
                self.reload_catalog_bundle(true);
                self.emit_config_options_update(&session_id);
                output = format!(
                    "Disabled provider: {id} ({} models active)",
                    self.bundle.catalog.exposed_list.len()
                );
            } else if sub == "only" && !rest.is_empty() {
                let ids = normalize_provider_id_list(
                    rest.split(|c: char| c == ',' || c.is_whitespace())
                        .filter(|s| !s.is_empty())
                        .map(|item| resolve_provider_id(item, &self.bundle.provider_registry)),
                );
                let _ = update_acp_config(
                    AcpConfigPatch {
                        enabled_providers: Some(ids.clone()),
                        disabled_providers: Some(Vec::new()),
                        ..AcpConfigPatch::default()
                    },
                    &self.paths.jcode_dir,
                );
                self.reload_catalog_bundle(true);
                self.emit_config_options_update(&session_id);
                let id_str = if ids.is_empty() {
                    "(none)".to_string()
                } else {
                    ids.join(", ")
                };
                output = format!(
                    "Showing only providers: {id_str} ({} models active)",
                    self.bundle.catalog.exposed_list.len()
                );
            } else if sub == "reset" {
                let _ = update_acp_config(
                    AcpConfigPatch {
                        account_source: Some(crate::core::config::AccountSource::Auto),
                        enabled_providers: Some(Vec::new()),
                        disabled_providers: Some(Vec::new()),
                        provider_order: Some(Vec::new()),
                        models_dev_sync: None,
                    },
                    &self.paths.jcode_dir,
                );
                self.reload_catalog_bundle(true);
                self.emit_config_options_update(&session_id);
                output = format!(
                    "Reset provider configuration to defaults ({} models active).",
                    self.bundle.catalog.exposed_list.len()
                );
            } else {
                output = self.format_provider_summary_lines();
            }
        } else if is_tokens {
            let arg = text
                .strip_prefix("/tokens")
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let mut cfg = read_tokens_config(&self.tokens_config_path);
            if arg.is_empty() || arg == "status" {
                output = format!(
                    "Turn token footer: {}\nUsage: /tokens on | off | status",
                    if cfg.footer { "ON" } else { "OFF" }
                );
            } else if arg == "on" || arg == "enable" {
                cfg.footer = true;
                write_tokens_config(&self.tokens_config_path, &cfg);
                output = "Turn token footer: ON".to_string();
            } else if arg == "off" || arg == "disable" {
                cfg.footer = false;
                write_tokens_config(&self.tokens_config_path, &cfg);
                output = "Turn token footer: OFF".to_string();
            } else {
                output = "Usage: /tokens on | off | status".to_string();
            }
        } else if is_auth || is_doctor || is_mcp || is_version {
            let cli_args: &[&str] = if is_auth {
                &["auth", "status", "--no-update"]
            } else if is_doctor {
                &["auth", "doctor", "--no-update"]
            } else if is_mcp {
                &["mcp", "list"]
            } else {
                &["--version"]
            };
            let res = self.run_jcode_cli_sync(cli_args).unwrap_or_else(|e| e);
            output = if is_version {
                format!("t3code-jcode-acp v{}\n{res}", package_version())
            } else {
                res
            };
        } else if is_ag {
            let raw_arg = text.strip_prefix("/ag").unwrap_or("").trim();
            let raw_arg = if raw_arg.is_empty() { "list" } else { raw_arg };
            let parts: Vec<String> = raw_arg.split_whitespace().map(str::to_string).collect();
            if parts
                .first()
                .is_some_and(|p| p.eq_ignore_ascii_case("source"))
            {
                let next_src = parts.get(1).and_then(|s| normalize_account_source(s));
                if let Some(ns) = next_src {
                    let before = self.session_ag_account.clone();
                    let _ = update_acp_config(
                        AcpConfigPatch {
                            account_source: Some(ns),
                            ..AcpConfigPatch::default()
                        },
                        &self.paths.jcode_dir,
                    );
                    self.bundle.acp_config.account_source = ns;
                    let after = resolve_active_antigravity_account(ns, None, &self.paths);
                    self.session_ag_account = after.clone();
                    let _ = write_account_state_file(&self.ag_instance_state_path, &after);
                    if before.has_identity() && after.has_identity() && !before.is_same(&after) {
                        self.reset_antigravity_runtime_for_switch(&session_id);
                    }
                    self.emit_config_options_update(&session_id);
                    let email_part = if after.email.is_empty() {
                        String::new()
                    } else {
                        format!(" / {}", after.email)
                    };
                    output = format!(
                        "Account Source set to: {} (active: {}{})",
                        ns.as_str(),
                        after.alias,
                        email_part
                    );
                } else {
                    output = format!(
                        "Current Account Source: {}\nUsage: /ag source <auto|t3|jcode>",
                        self.bundle.acp_config.account_source.as_str()
                    );
                }
            } else {
                let before = self.read_active_ag_account();
                let (code, stdout, stderr) =
                    execute_switch_ag(&parts, &self.paths, Some(&self.ag_instance_state_path))
                        .await;
                output = if code == 0 {
                    if !stdout.is_empty() { stdout } else { stderr }
                } else if !stderr.is_empty() {
                    if !stdout.is_empty() {
                        format!("{stderr}\n{stdout}")
                    } else {
                        stderr
                    }
                } else {
                    "Failed to run /ag".to_string()
                };

                let global_after =
                    read_account_state_file(&self.ag_active_path).unwrap_or_else(|| {
                        resolve_active_antigravity_account(
                            self.bundle.acp_config.account_source,
                            None,
                            &self.paths,
                        )
                    });
                if global_after.has_identity() {
                    self.session_ag_account = global_after.clone();
                    if self.isolated_socket_enabled {
                        let _ =
                            write_account_state_file(&self.ag_instance_state_path, &global_after);
                    }
                }
                if global_after.has_identity() && !before.is_same(&global_after) {
                    self.reset_antigravity_runtime_for_switch(&session_id);
                    self.emit_config_options_update(&session_id);
                    let from_label = if before.has_identity() {
                        let be = if before.email.is_empty() {
                            String::new()
                        } else {
                            format!(" ({})", before.email)
                        };
                        format!("`{}`{be} → ", before.alias)
                    } else {
                        String::new()
                    };
                    let ae = if global_after.email.is_empty() {
                        String::new()
                    } else {
                        format!(" ({})", global_after.email)
                    };
                    header = format!(
                        "🔄 **Switched Antigravity:** {from_label}`{}`{ae} · **New Antigravity session**\n\n",
                        global_after.alias
                    );
                }
            }
        } else if is_usage {
            let usage_arg = text
                .strip_prefix("/usage")
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let is_all = usage_arg == "all" || usage_arg == "--all";
            let use_cache = usage_arg == "cache" || usage_arg == "--cache";
            let target_provider = if is_all {
                "all".to_string()
            } else {
                resolve_usage_target_provider(
                    if use_cache { "" } else { &usage_arg },
                    self.current_provider_prefix(),
                    &self.bundle.provider_registry,
                )
            };

            let mut parts = Vec::new();
            if target_provider == "all" || target_provider == "antigravity" {
                let switch_args = if use_cache {
                    vec!["limits".to_string(), "--cache".to_string()]
                } else {
                    vec!["limits".to_string()]
                };
                let (code, stdout, stderr) = execute_switch_ag(
                    &switch_args,
                    &self.paths,
                    Some(&self.ag_instance_state_path),
                )
                .await;
                if code == 0 && !stdout.is_empty() {
                    parts.push(stdout);
                } else if !stderr.is_empty() {
                    parts.push(stderr);
                }
            }

            if target_provider != "antigravity" {
                match self.run_jcode_cli_sync(&["usage", "--no-update"]) {
                    Ok(jcode_usage) => {
                        let normalized = USAGE_BAR_RE
                            .replace_all(&jcode_usage, |caps: &regex::Captures<'_>| {
                                let bar = &caps[1];
                                let sp = &caps[2];
                                let pct: f64 = caps[3].parse().unwrap_or(0.0);
                                let left_pct = (100.0 - pct).clamp(0.0, 100.0);
                                let w = bar.chars().count();
                                let filled = ((left_pct / 100.0) * (w as f64)).round() as usize;
                                let filled = filled.min(w);
                                format!(
                                    "{}{}{}{:>3}% left",
                                    "■".repeat(filled),
                                    "□".repeat(w - filled),
                                    sp,
                                    left_pct.round() as u64
                                )
                            })
                            .replace('█', "□")
                            .replace('░', "■");

                        struct Group {
                            title: String,
                            blocks: Vec<String>,
                        }
                        let mut groups: Vec<Group> = Vec::new();
                        for block in normalized.replace("\r\n", "\n").split("\n\n") {
                            let trimmed = block.trim();
                            let lines: Vec<&str> = trimmed.lines().collect();
                            let is_heading = lines.len() >= 2
                                && !lines[1].trim().is_empty()
                                && lines[1].trim().chars().all(|c| c == '-');
                            if is_heading {
                                groups.push(Group {
                                    title: lines[0].trim().to_string(),
                                    blocks: vec![trimmed.to_string()],
                                });
                            } else if let Some(last) = groups.last_mut() {
                                last.blocks.push(trimmed.to_string());
                            }
                        }

                        if target_provider == "all" {
                            let other: Vec<String> = groups
                                .into_iter()
                                .filter(|g| !g.title.eq_ignore_ascii_case("antigravity"))
                                .map(|g| g.blocks.join("\n\n"))
                                .collect();
                            if !other.is_empty() {
                                parts.push(other.join("\n\n"));
                            }
                        } else {
                            let matched: Vec<String> = groups
                                .into_iter()
                                .filter(|g| {
                                    matches_usage_heading(
                                        &g.title,
                                        &target_provider,
                                        &self.bundle.provider_registry,
                                    )
                                })
                                .map(|g| g.blocks.join("\n\n"))
                                .collect();
                            if !matched.is_empty() {
                                parts.push(matched.join("\n\n"));
                            } else {
                                parts.push(format!(
                                    "No usage section found for provider \"{target_provider}\". Run /usage all to view every provider."
                                ));
                            }
                        }
                    }
                    Err(e) => {
                        if parts.is_empty() {
                            parts.push(e);
                        }
                    }
                }
            }
            output = parts.join("\n\n");
        }

        self.emit_chat_chunk(&session_id, &format!("{header}```\n{output}\n```"));
        self.emit_json(&json!({
            "jsonrpc": "2.0",
            "id": msg_id,
            "result": { "stopReason": "end_turn" }
        }));
        Some(false)
    }
}

pub async fn run_cli(extra_args: &[String]) -> i32 {
    let paths = AppPaths::from_env();
    let jcode_cli_env: Vec<(String, String)> =
        if non_empty_env("JCODE_ANTIGRAVITY_CLI").is_none() && paths.agy_shim_path.exists() {
            vec![(
                "JCODE_ANTIGRAVITY_CLI".to_string(),
                paths.agy_shim_path.to_string_lossy().into_owned(),
            )]
        } else {
            Vec::new()
        };

    let acp_cfg_boot = read_acp_config(&paths.jcode_dir);
    maybe_background_refresh_models_dev(&acp_cfg_boot, &paths.jcode_dir);

    let instance_id = format!("{}-{}", std::process::id(), random_hex_8());
    let shared_daemon = env_with_fallback("T3CODE_JCODE_SHARED_DAEMON", "JCODE_SHARED_DAEMON")
        .as_deref()
        == Some("1");
    let has_socket_arg = extra_args.iter().any(|a| a == "--socket");
    let isolated_socket_enabled = !shared_daemon && !has_socket_arg;

    let tmp_dir = std::env::temp_dir();
    let private_socket_path = if isolated_socket_enabled {
        Some(tmp_dir.join(format!("t3code-jcode-acp-{instance_id}.sock")))
    } else {
        None
    };
    let bridge_state_path = if isolated_socket_enabled {
        tmp_dir.join(format!("t3code-jcode-bridge-{instance_id}.json"))
    } else {
        paths.jcode_dir.join("t3-mcp-bridge.json")
    };
    let ag_active_path = paths.jcode_dir.join("ag-active.json");
    let ag_instance_state_path = if isolated_socket_enabled {
        tmp_dir.join(format!("t3code-jcode-ag-{instance_id}.json"))
    } else {
        ag_active_path.clone()
    };

    let tokens_config_path = paths.jcode_dir.join("tokens-config.json");
    let model_catalog_cache_path = paths.jcode_dir.join("acp-model-catalog-cache.json");
    let catalog_cache_ttl_ms = env_with_fallback(
        "T3CODE_JCODE_CATALOG_CACHE_TTL_MS",
        "JCODE_CATALOG_CACHE_TTL_MS",
    )
    .and_then(|s| s.parse::<u64>().ok())
    .unwrap_or(10 * 60 * 1000)
    .max(30_000);

    let bundle = load_catalog(
        &paths,
        false,
        &jcode_cli_env,
        &model_catalog_cache_path,
        catalog_cache_ttl_ms,
    );
    let current_exposed_model_id = bundle
        .catalog
        .exposed_list
        .first()
        .map(|e| e.id.clone())
        .unwrap_or_else(|| "default".to_string());
    let current_provider_prefix = bundle
        .catalog
        .exposed_list
        .first()
        .map(|e| e.primary_provider.clone())
        .unwrap_or_else(|| "antigravity".to_string());

    let inst_state_opt = if isolated_socket_enabled {
        Some(ag_instance_state_path.as_path())
    } else {
        None
    };
    let session_ag_account = resolve_active_antigravity_account(
        bundle.acp_config.account_source,
        inst_state_opt,
        &paths,
    );
    if isolated_socket_enabled && session_ag_account.has_identity() {
        let _ = write_account_state_file(&ag_instance_state_path, &session_ag_account);
    }

    let t3_model_reasoning_map = load_t3_model_reasoning_map(&paths.t3_dir);

    let mut child_env: Vec<(String, String)> = jcode_cli_env.clone();
    let bridge_str = bridge_state_path.to_string_lossy().into_owned();
    let ag_state_str = ag_instance_state_path.to_string_lossy().into_owned();
    child_env.push((
        "T3CODE_JCODE_BRIDGE_STATE_PATH".to_string(),
        bridge_str.clone(),
    ));
    child_env.push(("JCODE_T3_BRIDGE_STATE_PATH".to_string(), bridge_str));
    child_env.push((
        "T3CODE_JCODE_AG_STATE_PATH".to_string(),
        ag_state_str.clone(),
    ));
    child_env.push(("JCODE_AG_STATE_PATH".to_string(), ag_state_str));

    let mut daemon_child_handle: Option<StdChild> = None;
    let mut daemon_pid: Option<u32> = None;
    if isolated_socket_enabled && let Some(ref sock_path) = private_socket_path {
        let mut d_cmd = StdCommand::new(&paths.jcode_bin);
        d_cmd
            .args([
                "--no-update",
                "--provider",
                "auto",
                "--socket",
                &sock_path.to_string_lossy(),
                "serve",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        for (k, v) in &child_env {
            d_cmd.env(k, v);
        }
        if let Ok(ch) = d_cmd.spawn() {
            daemon_pid = Some(ch.id());
            daemon_child_handle = Some(ch);
        }
    }

    let cleanup_guard = Arc::new(Mutex::new(IsolationCleanupGuard {
        enabled: isolated_socket_enabled,
        daemon_pid,
        daemon_child: daemon_child_handle,
        bridge_state_path: bridge_state_path.clone(),
        ag_state_path: ag_instance_state_path.clone(),
        ag_active_path: ag_active_path.clone(),
        private_socket_path: private_socket_path.clone(),
        cleaned: false,
    }));

    let mut child_args: Vec<String> = vec![
        "acp".to_string(),
        "--no-update".to_string(),
        "--provider".to_string(),
        "auto".to_string(),
    ];
    if isolated_socket_enabled && let Some(ref sock_path) = private_socket_path {
        child_args.push("--socket".to_string());
        child_args.push(sock_path.to_string_lossy().into_owned());
    }
    child_args.extend(extra_args.iter().cloned());

    let mut acp_cmd = Command::new(&paths.jcode_bin);
    acp_cmd
        .args(&child_args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    for (k, v) in &child_env {
        acp_cmd.env(k, v);
    }

    let mut child: Child = match acp_cmd.spawn() {
        Ok(c) => c,
        Err(err) => {
            eprintln!("[t3code-jcode-acp] spawn error: {err}");
            if let Ok(mut g) = cleanup_guard.lock() {
                g.cleanup();
            }
            return 1;
        }
    };

    let mut child_stdin: Option<ChildStdin> = child.stdin.take();
    let child_stdout = match child.stdout.take() {
        Some(s) => s,
        None => {
            let _ = child.kill().await;
            if let Ok(mut g) = cleanup_guard.lock() {
                g.cleanup();
            }
            return 1;
        }
    };

    let (out_tx, mut out_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    let stdout_writer_task = tokio::spawn(async move {
        let mut stdout = tokio::io::stdout();
        while let Some(line) = out_rx.recv().await {
            if stdout.write_all(line.as_bytes()).await.is_err() {
                break;
            }
            if stdout.write_all(b"\n").await.is_err() {
                break;
            }
            let _ = stdout.flush().await;
        }
    });

    let known_commands: HashSet<String> = [
        "ag", "usage", "tokens", "close", "status", "help", "reload", "clear", "skills",
        "provider", "swarm", "compact", "memory", "auth", "doctor", "mcp", "version",
    ]
    .into_iter()
    .map(str::to_string)
    .collect();

    let mut state = ProxyState {
        paths,
        jcode_cli_env,
        isolated_socket_enabled,
        bridge_state_path,
        ag_instance_state_path,
        ag_active_path,
        tokens_config_path: tokens_config_path.clone(),
        model_catalog_cache_path,
        catalog_cache_ttl_ms,
        daemon_pid,
        captured_mcp: CapturedMcpState::default(),
        bundle,
        last_requested_exposed_id: None,
        current_exposed_model_id,
        current_provider_prefix,
        selected_provider_by_model: HashMap::new(),
        current_effort: "medium".to_string(),
        last_rewritten_config_options: Vec::new(),
        pending_reasoning_effort_reqs: HashMap::new(),
        t3_model_reasoning_map,
        advertised_jcode_effort_options: Vec::new(),
        known_commands,
        last_raw_available_commands: Vec::new(),
        current_session_cwd: String::new(),
        session_cwd_by_session_id: HashMap::new(),
        pending_session_new_cwd_by_req_id: HashMap::new(),
        session_ag_account,
        in_flight_prompts: HashMap::new(),
        pending_ag_runtime_respawn_sessions: HashSet::new(),
        plan_tracker: PlanTracker::new(),
        token_tracker: TokenTracker::new(tokens_config_path),
        out_tx,
    };

    state.sync_t3_mcp_bridge_state();

    let mut stdin_lines = BufReader::new(tokio::io::stdin()).lines();
    let mut child_lines = BufReader::new(child_stdout).lines();
    let mut close_requested = false;
    let mut exit_code: i32 = 0;

    async fn write_to_child(stdin: &mut Option<ChildStdin>, line: &str) {
        if let Some(w) = stdin.as_mut() {
            if w.write_all(line.as_bytes()).await.is_ok() && w.write_all(b"\n").await.is_ok() {
                let _ = w.flush().await;
            }
        }
    }

    loop {
        tokio::select! {
            res = stdin_lines.next_line() => {
                match res {
                    Ok(Some(line)) => {
                        if line.trim().is_empty() {
                            continue;
                        }
                        if let Ok(raw_msg) = serde_json::from_str::<Value>(&line) {
                            let session_cwd = raw_msg
                                .get("params")
                                .and_then(|p| p.get("sessionId"))
                                .and_then(|v| v.as_str())
                                .and_then(|sid| state.session_cwd_by_session_id.get(sid))
                                .cloned()
                                .unwrap_or_else(|| state.current_session_cwd.clone());
                            let parsed = rewrite_prompt_dollar_skills(
                                &raw_msg,
                                &state.known_commands,
                                &session_cwd,
                                &state.paths,
                            );
                            if let Some(should_close) = state.handle_local_slash_command(&parsed).await {
                                if should_close {
                                    close_requested = true;
                                    drop(child_stdin.take());
                                    break;
                                }
                                continue;
                            }
                            if state.handle_local_config_option(&parsed) {
                                continue;
                            }
                            state.notify_if_account_switched_externally(&parsed);
                            let transformed = state.transform_inbound(parsed);

                            if transformed.get("method").and_then(|v| v.as_str()) == Some("session/cancel")
                                && let Some(cancel_sid) = transformed
                                    .get("params")
                                    .and_then(|p| p.get("sessionId"))
                                    .and_then(|v| v.as_str())
                            {
                                state
                                    .in_flight_prompts
                                    .retain(|_, entry| entry.session_id != cancel_sid);
                            }

                            if transformed.get("method").and_then(|v| v.as_str()) == Some("session/prompt")
                                && let Some(id_val) = transformed.get("id")
                                && !id_val.is_null()
                                && let Some(id_key) = json_id_key(id_val)
                            {
                                let sid = transformed
                                    .get("params")
                                    .and_then(|p| p.get("sessionId"))
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("")
                                    .to_string();
                                if state.pending_ag_runtime_respawn_sessions.contains(&sid) {
                                    state.in_flight_prompts.insert(
                                        id_key,
                                        InFlightPrompt {
                                            msg: transformed.clone(),
                                            session_id: sid.clone(),
                                            retried_after_switch: false,
                                        },
                                    );
                                }
                                state.token_tracker.record_prompt_start(id_val, &sid);
                            }

                            if let Ok(serialized) = serde_json::to_string(&transformed) {
                                write_to_child(&mut child_stdin, &serialized).await;
                            }
                        } else {
                            write_to_child(&mut child_stdin, &line).await;
                        }
                    }
                    Ok(None) | Err(_) => {
                        drop(child_stdin.take());
                        tokio::select! {
                            status = child.wait() => {
                                exit_code = status.ok().and_then(|s| s.code()).unwrap_or(0);
                            }
                            _ = tokio::time::sleep(Duration::from_millis(500)) => {
                                let _ = child.kill().await;
                                let _ = child.wait().await;
                            }
                        }
                        break;
                    }
                }
            }

            res = child_lines.next_line() => {
                match res {
                    Ok(Some(line)) => {
                        if line.trim().is_empty() {
                            continue;
                        }
                        if let Ok(parsed) = serde_json::from_str::<Value>(&line) {
                            let id_key_opt = parsed.get("id").and_then(json_id_key);
                            if let Some(ref key) = id_key_opt
                                && let Some(pending) = state.pending_reasoning_effort_reqs.remove(key)
                                && let Some(err_obj) = parsed.get("error")
                            {
                                if !pending.prev_effort.is_empty() {
                                    state.current_effort = pending.prev_effort;
                                }
                                if is_unsupported_reasoning_effort_error(err_obj) {
                                    let cfg_opts = state.build_fallback_config_options();
                                    state.emit_json(&json!({
                                        "jsonrpc": "2.0",
                                        "id": parsed.get("id").cloned().unwrap_or(Value::Null),
                                        "result": { "configOptions": cfg_opts }
                                    }));
                                    continue;
                                }
                            }

                            if let Some(ref key) = id_key_opt
                                && let Some(mut entry) = state.in_flight_prompts.remove(key)
                            {
                                if let Some(err_obj) = parsed.get("error")
                                    && state.pending_ag_runtime_respawn_sessions.contains(&entry.session_id)
                                    && !entry.retried_after_switch
                                    && is_antigravity_broken_pipe_error(err_obj)
                                {
                                    state.pending_ag_runtime_respawn_sessions.remove(&entry.session_id);
                                    entry.retried_after_switch = true;
                                    if let Ok(retry_line) = serde_json::to_string(&entry.msg) {
                                        state.in_flight_prompts.insert(key.clone(), entry);
                                        write_to_child(&mut child_stdin, &retry_line).await;
                                        continue;
                                    }
                                }
                                state.pending_ag_runtime_respawn_sessions.remove(&entry.session_id);
                            }

                            if id_key_opt.is_some()
                                && let Some((sid, footer)) = state.token_tracker.handle_prompt_completion(&parsed)
                            {
                                state.emit_chat_chunk(&sid, &footer);
                            }

                            let transformed = state.transform_outbound(parsed);
                            let plan_source = transformed.clone();
                            let (out_msg, extras) = state.token_tracker.apply_tool_inline_tokens(transformed);
                            state.emit_json(&out_msg);
                            for extra in extras {
                                state.emit_json(&extra);
                            }
                            for plan_msg in state.plan_tracker.maybe_emit_plan_update(&plan_source) {
                                state.emit_json(&plan_msg);
                            }
                        } else {
                            let _ = state.out_tx.send(line);
                        }
                    }
                    Ok(None) | Err(_) => {
                        exit_code = child.wait().await.ok().and_then(|s| s.code()).unwrap_or(0);
                        break;
                    }
                }
            }

            _ = tokio::signal::ctrl_c() => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                break;
            }
        }
    }

    if close_requested {
        tokio::time::sleep(Duration::from_millis(150)).await;
        let _ = child.kill().await;
        let _ = child.wait().await;
    }

    drop(state);
    let _ = tokio::time::timeout(Duration::from_millis(200), stdout_writer_task).await;
    if let Ok(mut g) = cleanup_guard.lock() {
        g.cleanup();
    }
    exit_code
}

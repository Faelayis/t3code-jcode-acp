//! Bidirectional JSON-RPC ACP stdio proxy connecting T3 Code to J-Code.
//!
//! Seven core responsibilities organized through this file:
//! 1. **Per-thread daemon isolation**: private sockets (`--socket`), temporary daemon launch
//!    (`--temporary-server --owner-pid`), and `IsolationCleanupGuard` process-tree/socket teardown.
//! 2. **Outbound menu & catalog translation**: rewrites `configOptions` (`model`, `provider`,
//!    `reasoning_effort`, `account`) and bounds T3 payloads (`256` models, `64` option choices).
//! 3. **Inbound request adaptation**: strips/bridges MCP servers on `session/new|load|resume|fork`,
//!    maps `session/set_model` / `session/set_reasoning_effort` / `session/set_config_option`, and clears state on `session/close`.
//! 4. **Local slash commands**: handles `/ag`, `/usage`, `/provider`, `/tokens`, `/skills`,
//!    `/status`, etc., while honoring J-Code's leading-space escape (`" /cmd"`).
//! 5. **Local `account` & `provider` switching**: updates state without a round-trip and emits
//!    `config_option_update` notifications.
//! 6. **Recovery & compatibility**: single retry on broken-pipe respawn after Antigravity account switch
//!    and suppression of spurious unsupported `reasoning_effort` errors.
//! 7. **Main Tokio `select!` pump**: duplexes stdin/child stdout with `$skill` rewrites, plan updates,
//!    inline token counters, and graceful shutdown.
//!
//! Additional protocol invariants:
//! - **Non-auth error remapping (no 429 auto-switch)**: J-Code `-32000` (`JSONRPC_SERVER_ERROR`)
//!   responses whose message fails `is_likely_auth_error_message` (such as rate-limit/quota 429
//!   or invalid-parameter errors) are remapped to `-32602` or `-32603` so T3 Code does not open
//!   an auth prompt, and Antigravity accounts are never auto-switched automatically.
//! - **Shared-daemon opt-out**: setting `T3CODE_JCODE_SHARED_DAEMON=1` (`JCODE_SHARED_DAEMON=1`),
//!   `JCODE_SOCKET`, or passing `--socket` disables per-thread isolation and reuses shared state.

// Ref: refs/t3code/main/packages/provider-acp/src/server/AcpSessionRuntime.ts (session/new|load|resume|fork, -32000 auth error)
// Ref: refs/t3code/main/packages/provider-acp/src/server/runtimeModel.ts (findModelConfigOption category="model")
// Ref: refs/t3code/main/packages/provider-acp/src/server/sessionConfig.ts (isAcpThoughtLevelOption, MAX_OPTION_CHOICES=64)
// Ref: refs/t3code/main/packages/provider-acp-registry/src/server/probe.ts (MAX_MODELS=256, category="model_config")
// Ref: refs/jcode/master/src/cli/acp.rs (handle_request, session/set_model, session/set_reasoning_effort, session/close, leading-space escape)
// Ref: refs/jcode/master/crates/jcode-base/src/provider/mod.rs (MultiProvider::set_model claude-oauth@<label>:<model>, openai-oauth@<label>:<model>)
// Ref: refs/jcode/master/crates/jcode-base/src/provider/account_selection.rs (set_model_on_saved_account)
// Ref: refs/jcode/master/crates/jcode-app-core/src/server/lifecycle.rs (JCODE_TEMP_SERVER, JCODE_SERVER_OWNER_PID, metadata_path)
// Ref: refs/jcode/master/crates/jcode-app-core/src/server/socket.rs (sibling debug socket cleanup)

use crate::accounts::discovery::{
    ActiveAccountState, delete_antigravity_session_mappings, discover_jcode_oauth_accounts,
    find_account_choice_value, is_jcode_oauth_pool_failover_enabled,
    list_selectable_antigravity_accounts, prune_mismatched_antigravity_session_mappings,
    read_account_state_file, resolve_active_antigravity_account,
    resolve_antigravity_account_models, resolve_stored_session_antigravity_account,
    write_account_state_file, write_session_antigravity_account,
};
use crate::accounts::switch_ag::execute_switch_ag;
use crate::acp::catalog::{
    LoadedCatalogBundle, bound_models_for_t3_with_limit, build_model_reasoning_meta,
    format_exposed_model_name, load_catalog, model_subprovider_label,
};
use crate::acp::labels::{
    EFFORT_SORT_ORDER, EFFORT_SUFFIX_RE, PREFERRED_EFFORT_ORDER, extract_bare_model_slug,
    extract_effort_from_raw_model, format_effort_label, is_antigravity_broken_pipe_error,
    is_antigravity_session_not_found_error, is_likely_auth_error_message,
    is_provider_auth_or_unavailable_error, is_quota_or_rate_limit_error, is_reasoning_option_id,
    is_unsupported_reasoning_effort_error, load_t3_model_reasoning_map, normalize_merge_key,
    to_title_case_label,
};
use crate::acp::plan::{PlanTracker, annotate_subagent_tool_call};
use crate::acp::skills::{
    PROJECT_SKILL_SUBDIRS, ag_command, build_normalized_available_commands,
    discover_skills_in_roots, experiments_command, extra_slash_commands, get_project_skill_roots,
    get_skill_search_roots, rewrite_prompt_dollar_skills, usage_command,
};
use crate::acp::tokens::{
    FooterStyle, TokenTracker, preview_footers, preview_footers_html, read_tokens_config,
    write_tokens_config,
};
use crate::acp::types::{
    InFlightPrompt, JSONRPC_INTERNAL_ERROR, JSONRPC_INVALID_PARAMS, JSONRPC_SERVER_ERROR,
    PendingReasoningReq, ProviderRoute, ReasoningOptionInfo, T3_ACP_MAX_OPTION_CHOICES,
    T3_EXP_MAX_MODELS, T3_EXP_MAX_OPTION_CHOICES, T3ReasoningSpec, UnifiedModelEntry,
};
use crate::bridge::agy_shim::AGY_EVENT_TAP_ENV;
use crate::bridge::elicitation::{
    ElicitationRelayRequest, ElicitationRelayResponse, MAX_ELICITATION_LINE_BYTES,
    build_ask_question_elicitation_params, client_supports_form_elicitation,
    read_bounded_line_async,
};
use crate::bridge::mcp_bridge::{call_t3_mcp_tool, mcp_result_has_html_render};
use crate::bridge::mcp_state::{
    ExtraMcpServer, find_header_ignore_case, merge_headers_case_insensitive, parse_acp_mcp_servers,
    read_configured_jcode_mcp_names_for_cwd,
};
use crate::commands::experiments::{
    claim_autopatch_restart_slot, disable_experiments_completely, format_patch_state,
    spawn_detached_t3_restart,
};
use crate::commands::setup::clear_model_caches;
use crate::core::compat::CompatProfile;
use crate::core::config::{
    AcpConfigPatch, EffectiveExperiments, normalize_provider_id_list, parse_experiment_args,
    read_acp_config, resolve_effective_experiments, update_acp_config,
};
use crate::core::model_names::maybe_background_refresh_models_dev_for_t3;
use crate::core::paths::{
    AppPaths, atomic_write_json_pretty, env_with_fallback, non_empty_env, package_version,
    unix_millis_now,
};
use crate::core::providers::{
    get_provider_menu_label, get_provider_short_label, matches_usage_heading, resolve_provider_id,
    resolve_usage_target_provider,
};
use crate::core::t3_patch::{
    T3PatchState, apply_t3_patch, find_t3_resources_dir, inspect_t3_patch,
    read_live_patched_caps_from_env,
};
use chrono::{SecondsFormat, Utc};
use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::process::{Child as StdChild, Command as StdCommand, Stdio};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
#[cfg(not(unix))]
use tokio::net::TcpListener;
#[cfg(unix)]
use tokio::net::UnixListener;
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::oneshot;

/// Matches J-Code `usage --no-update` ASCII progress bars (`█`/`░` runs followed by `<N>%`).
///
/// Used by `/usage` to invert J-Code's consumed percentage into remaining capacity (`■`/`□` and
/// `<N>% left`) so non-Antigravity bars match `/ag` quota output formatting.
static USAGE_BAR_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"([█░]+)(\s+)(\d+)%").expect("valid regex"));

/// Minimum seconds between background `<jcode_dir>/t3-quota.json` refreshes for T3's `/usage`.
///
/// `/usage` forces a refresh; `session/prompt` and proxy startup respect this debounce so a busy
/// thread never re-runs `jcode usage --no-update` on every turn.
const QUOTA_REFRESH_MIN_INTERVAL_SECS: u64 = 120;

/// T3 Code MCP bridge credentials, workspace path, and external session servers captured inbound.
///
/// Populated from `session/new`, `session/load`, `session/resume`, and `session/fork` parameters
/// before the proxy replaces `params.mcpServers` with `[]` (J-Code rejects session-scoped MCP
/// arrays natively) and persisted via `BridgeState` for `mcp-bridge` and `agy-shim`.
#[derive(Default)]
struct CapturedMcpState {
    /// Primary T3 Code MCP bridge endpoint URL extracted from the `t3-code` server definition.
    endpoint: String,
    /// `Authorization` header value paired with `endpoint` for T3 MCP bridge HTTP requests.
    authorization: String,
    /// `t3-tool-exposure` header controlling which T3 MCP tools are surfaced through the bridge.
    tool_exposure: String,
    /// Case-insensitively merged HTTP headers forwarded when connecting to T3's MCP bridge.
    headers: BTreeMap<String, String>,
    /// Most recent non-empty workspace directory (`cwd`) seen on session initialization/forking.
    cwd: String,
    /// All non-`t3-code` session servers from `params.mcpServers`, including `/mcp/up/<name>` gateway URLs.
    session_mcp_servers: Option<Vec<ExtraMcpServer>>,
    /// Subset of `session_mcp_servers` not already configured natively in J-Code for `cwd`.
    jcode_extra_mcp_servers: Option<Vec<ExtraMcpServer>>,
}

// ---------------------------------------------------------------------------
// Part 1: Per-thread daemon isolation & cleanup guard
// ---------------------------------------------------------------------------

/// RAII guard owning the per-instance `jcode serve` daemon and temporary isolation files.
///
/// Ensures the private daemon process tree, private socket (`*.sock`), sibling debug/lock/server
/// metadata files, and per-instance `BridgeState` / Antigravity state JSON files are cleaned up on
/// `/close`, stdin EOF, `Ctrl+C`, spawn errors, or unexpected drops.
struct IsolationCleanupGuard {
    /// Whether per-thread socket and state-file isolation is active (`false` in shared-daemon mode).
    enabled: bool,
    /// OS process ID of the temporary `jcode serve` daemon spawned by `run_cli`, if started.
    daemon_pid: Option<u32>,
    /// Owned standard-library child handle used to terminate and reap the temporary daemon.
    daemon_child: Option<StdChild>,
    /// Path to the serialized `BridgeState` JSON file (removed on cleanup only when `enabled`).
    bridge_state_path: PathBuf,
    /// Path to the per-instance Antigravity state file (removed if distinct from `ag_active_path`).
    ag_state_path: PathBuf,
    /// Global `~/.jcode/ag-active.json` path, retained as a guard so shared state is never deleted.
    ag_active_path: PathBuf,
    /// Temporary socket path passed via `--socket` to both `jcode serve` and `jcode acp`.
    private_socket_path: Option<PathBuf>,
    /// Per-instance internal IPC Unix socket paths (elicitation relay + `agy-shim` event tap).
    ipc_socket_paths: Vec<PathBuf>,
    /// Idempotency latch preventing duplicate kills or file removals if `cleanup` precedes `drop`.
    cleaned: bool,
}

impl IsolationCleanupGuard {
    /// Idempotently kills the temporary daemon process tree and deletes temporary isolation files.
    ///
    /// Leaves global shared files (`ag_active_path` and shared `t3-mcp-bridge.json` when
    /// `enabled` is `false`) untouched, while cleaning sibling `<base>-debug.sock`,
    /// `.daemon.lock`, `.spawning`, and `.server.json` files alongside `private_socket_path`.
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
        for sock in &self.ipc_socket_paths {
            let _ = fs::remove_file(sock);
        }
        if self.enabled {
            let _ = fs::remove_file(&self.bridge_state_path);
            if self.ag_state_path != self.ag_active_path {
                let _ = fs::remove_file(&self.ag_state_path);
            }
            if let Some(ref sock) = self.private_socket_path {
                let _ = fs::remove_file(sock);
                if let Some(fname) = sock.file_name().and_then(|s| s.to_str()) {
                    if let Some(base) = fname.strip_suffix(".sock") {
                        let _ = fs::remove_file(sock.with_file_name(format!("{base}-debug.sock")));
                    }
                    let _ = fs::remove_file(sock.with_file_name(format!("{fname}.daemon.lock")));
                    let _ = fs::remove_file(sock.with_file_name(format!("{fname}.spawning")));
                    let _ = fs::remove_file(sock.with_file_name(format!("{fname}.server.json")));
                }
            }
        }
    }
}

impl Drop for IsolationCleanupGuard {
    /// Runs `cleanup` automatically when the guard leaves scope on normal exit or panic.
    fn drop(&mut self) {
        self.cleanup();
    }
}

/// Terminates `pid` and its descendant process tree during isolated daemon teardown.
///
/// Runs `taskkill /T /F /PID` on Windows or `kill -TERM` on Unix with detached stdio, ignoring
/// failures when the process has already exited.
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

/// Generates an 8-character lowercase hex identifier from epoch nanoseconds and process ID.
///
/// Mixes `SystemTime` nanos with `std::process::id()` via a 64-bit golden-ratio multiplier so
/// concurrent proxy processes receive distinct temp socket and state filenames without extra crates.
fn random_hex_8() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mix = (nanos as u64) ^ ((std::process::id() as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15));
    format!("{:08x}", (mix ^ (mix >> 32)) as u32)
}

/// Returns `true` when an Antigravity `ProviderRoute` matches any cached model key in `allowed`.
fn antigravity_route_allowed(
    entry_id: &str,
    route: &ProviderRoute,
    allowed: &HashSet<String>,
) -> bool {
    let matches = |s: &str| {
        allowed.contains(&s.to_ascii_lowercase()) || allowed.contains(&normalize_merge_key(s))
    };
    if matches(entry_id) || matches(&route.default_raw) {
        return true;
    }
    route.raw_slugs.iter().any(|raw| {
        if matches(raw) {
            return true;
        }
        if let Some(caps) = EFFORT_SUFFIX_RE.captures(raw) {
            return matches(&caps[1]);
        }
        false
    })
}

/// Returns `true` if `obj` represents the ACP model selector (`category == "model"` or `id == "model"`).
fn is_model_config_option(obj: &serde_json::Map<String, Value>) -> bool {
    obj.get("category").and_then(|v| v.as_str()) == Some("model")
        || obj.get("id").and_then(|v| v.as_str()) == Some("model")
}

/// Returns `true` if `obj` represents an ACP thought/reasoning-effort select option.
///
/// Mirrors T3 Code's `isAcpThoughtLevelOption` check (`id == "reasoning_effort"`,
/// `category == "thought_level"`, `category == "thinking"` with `type == "select"`, or any ID
/// recognized by `is_reasoning_option_id`).
fn is_thought_config_option(obj: &serde_json::Map<String, Value>) -> bool {
    let id = obj.get("id").and_then(|v| v.as_str()).unwrap_or("");
    let cat = obj.get("category").and_then(|v| v.as_str()).unwrap_or("");
    let opt_type = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");
    id == "reasoning_effort"
        || cat == "thought_level"
        || (cat == "thinking" && opt_type == "select")
        || is_reasoning_option_id(id)
}

/// Caps a `configOptions` choice list to `max_choices` entries for T3 Code,
/// preserving `current_val` in the final slot if it fell outside the cutoff.
fn bound_select_options_for_t3(
    options: Vec<Value>,
    current_val: &str,
    max_choices: usize,
) -> Vec<Value> {
    let limit = max_choices.max(1);
    if options.len() <= limit {
        return options;
    }
    let mut bounded: Vec<Value> = options.iter().take(limit).cloned().collect();
    if !current_val.is_empty()
        && !bounded
            .iter()
            .any(|o| o.get("value").and_then(|v| v.as_str()) == Some(current_val))
        && let Some(cur) = options
            .iter()
            .find(|o| o.get("value").and_then(|v| v.as_str()) == Some(current_val))
    {
        bounded[limit - 1] = cur.clone();
    }
    bounded
}

/// Serializes a non-null JSON-RPC `id` (`Value`) into a canonical `HashMap` lookup key.
///
/// Returns `None` for JSON `null` (notifications without an ID) and compact JSON text for numeric
/// or string request identifiers.
fn json_id_key(id: &Value) -> Option<String> {
    if id.is_null() {
        None
    } else {
        Some(serde_json::to_string(id).unwrap_or_default())
    }
}

/// Maps an ACP provider ID to J-Code's per-session OAuth route prefix when multi-account
/// switching is supported (`"claude-oauth"` or `"openai-oauth"`). API-key routes (`"anthropic-api"`,
/// `"openai-api"`) intentionally return `None`.
fn jcode_oauth_method_for_provider(provider_id: &str) -> Option<&'static str> {
    match provider_id.trim().to_ascii_lowercase().as_str() {
        "claude" => Some("claude-oauth"),
        "openai" => Some("openai-oauth"),
        _ => None,
    }
}

/// Parses an explicit J-Code OAuth model target (`claude-oauth[@<label>]:<model>` or
/// `openai-oauth[@<label>]:<model>`) into `(provider_id, optional_label, bare_model)`.
fn parse_jcode_oauth_model_target(raw: &str) -> Option<(&'static str, Option<&str>, &str)> {
    let (prefix, rest) = raw.trim().split_once(':')?;
    let rest = rest.trim();
    if rest.is_empty() {
        return None;
    }
    let (method, label) = match prefix.split_once('@') {
        Some((m, lbl)) => {
            let lbl = lbl.trim();
            (m.trim(), (!lbl.is_empty()).then_some(lbl))
        }
        None => (prefix.trim(), None),
    };
    let provider_id = match method.to_ascii_lowercase().as_str() {
        "claude-oauth" => "claude",
        "openai-oauth" => "openai",
        _ => return None,
    };
    Some((provider_id, label, rest))
}

/// Generates a 64-character hex authentication secret for the per-proxy loopback elicitation relay.
fn generate_elicitation_token() -> String {
    let mut hasher = Sha256::new();
    hasher.update(std::process::id().to_le_bytes());
    hasher.update(unix_millis_now().to_le_bytes());
    hasher.update(random_hex_8().as_bytes());
    let addr = (&hasher as *const Sha256) as usize;
    hasher.update(addr.to_le_bytes());
    format!("{:x}", hasher.finalize())
}

/// Constant-time byte slice comparison for authenticating loopback elicitation relay tokens.
fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&a, &b) in left.iter().zip(right.iter()) {
        diff |= a ^ b;
    }
    diff == 0
}

/// Extracts the chosen action (`"restart"`, `"disable"`, or `"continue"`) from T3 Code's
/// JSON-RPC response to the unpatched-`--experiment` Ask UI `elicitation/create` prompt.
pub fn parse_experiment_ask_action(msg: &Value) -> &'static str {
    let Some(result) = msg.get("result") else {
        return "continue";
    };
    if result.get("action").and_then(|v| v.as_str()) != Some("accept") {
        return "continue";
    }
    let choice = result
        .get("content")
        .and_then(|c| c.get("action"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if choice == "restart" || choice.contains("restart") && !choice.contains("without") {
        "restart"
    } else if choice == "disable" || choice.contains("disable") {
        "disable"
    } else {
        "continue"
    }
}

/// Incoming interactive prompt request forwarded from the loopback TCP listener to the main
/// `ProxyState` select loop.
struct IncomingElicitation {
    params: Value,
    reply_tx: oneshot::Sender<ElicitationRelayResponse>,
}

/// Held `session/prompt` and original 429/quota error awaiting an explicit manual user choice.
struct HeldQuotaPrompt {
    original_err: Value,
    entry: InFlightPrompt,
    prompt_id_key: String,
}

/// Extracts the chosen action value from T3 Code's response to the manual quota recovery card.
pub fn parse_quota_recovery_action(msg: &Value) -> Option<String> {
    let result = msg.get("result")?;
    if result.get("action").and_then(Value::as_str) != Some("accept") {
        return None;
    }
    result
        .get("content")
        .and_then(|c| c.get("action"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Outstanding reverse `elicitation/create` request awaiting T3 Code's JSON-RPC response on stdin.
struct PendingElicitation {
    session_id: String,
    reply_tx: oneshot::Sender<ElicitationRelayResponse>,
}

/// Handles one authenticated `ElicitationRelayRequest` connection on either Unix or TCP.
async fn handle_elicitation_connection<R, W>(
    read_half: R,
    mut write_half: W,
    expected_token: String,
    tx: tokio::sync::mpsc::UnboundedSender<IncomingElicitation>,
) where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let reply = match read_bounded_line_async(read_half, MAX_ELICITATION_LINE_BYTES).await {
        Ok(line) => match serde_json::from_str::<ElicitationRelayRequest>(line.trim()) {
            Ok(req) => {
                if !constant_time_eq(req.token.as_bytes(), expected_token.as_bytes()) {
                    ElicitationRelayResponse {
                        result: None,
                        error: Some(json!({
                            "code": -32001,
                            "message": "Unauthorized elicitation relay token"
                        })),
                    }
                } else {
                    let (reply_tx, reply_rx) = oneshot::channel();
                    if tx
                        .send(IncomingElicitation {
                            params: req.params,
                            reply_tx,
                        })
                        .is_err()
                    {
                        ElicitationRelayResponse {
                            result: None,
                            error: Some(json!({
                                "code": -32603,
                                "message": "ACP proxy elicitation loop is closed"
                            })),
                        }
                    } else {
                        match reply_rx.await {
                            Ok(resp) => resp,
                            Err(_) => ElicitationRelayResponse {
                                result: Some(json!({ "action": "cancel" })),
                                error: None,
                            },
                        }
                    }
                }
            }
            Err(err) => ElicitationRelayResponse {
                result: None,
                error: Some(json!({
                    "code": -32700,
                    "message": format!("Invalid elicitation relay JSON: {err}")
                })),
            },
        },
        Err(err) => ElicitationRelayResponse {
            result: None,
            error: Some(json!({
                "code": -32603,
                "message": err
            })),
        },
    };
    if let Ok(mut serialized) = serde_json::to_string(&reply) {
        serialized.push('\n');
        let _ = write_half.write_all(serialized.as_bytes()).await;
        let _ = write_half.flush().await;
    }
}

/// Binds a Unix domain socket (on Unix, invisible to T3 Code's TCP `PortScanner`) or loopback TCP
/// listener (`127.0.0.1:0` on Windows) for authenticated `ElicitationRelayRequest` messages.
async fn start_elicitation_relay_listener(
    token: String,
    req_tx: tokio::sync::mpsc::UnboundedSender<IncomingElicitation>,
) -> Option<(String, Option<PathBuf>, tokio::task::JoinHandle<()>)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let sock_path = std::env::temp_dir().join(format!(
            "t3j-elicit-{}-{}.sock",
            std::process::id(),
            random_hex_8()
        ));
        let _ = fs::remove_file(&sock_path);
        let listener = UnixListener::bind(&sock_path).ok()?;
        let _ = fs::set_permissions(&sock_path, fs::Permissions::from_mode(0o600));
        let endpoint = format!("unix:{}", sock_path.to_string_lossy());
        let handle = tokio::spawn(async move {
            while let Ok((stream, _peer)) = listener.accept().await {
                let (read_half, write_half) = stream.into_split();
                tokio::spawn(handle_elicitation_connection(
                    read_half,
                    write_half,
                    token.clone(),
                    req_tx.clone(),
                ));
            }
        });
        Some((endpoint, Some(sock_path), handle))
    }
    #[cfg(not(unix))]
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.ok()?;
        let endpoint = listener.local_addr().ok()?.to_string();
        let handle = tokio::spawn(async move {
            while let Ok((stream, _peer)) = listener.accept().await {
                let (read_half, write_half) = stream.into_split();
                tokio::spawn(handle_elicitation_connection(
                    read_half,
                    write_half,
                    token.clone(),
                    req_tx.clone(),
                ));
            }
        });
        Some((endpoint, None, handle))
    }
}

/// Authenticates and forwards newline-delimited JSON tap events from `agy-shim`.
async fn handle_tap_connection<S: AsyncRead + Unpin>(
    stream: S,
    expected_token: String,
    tx: tokio::sync::mpsc::UnboundedSender<Value>,
) {
    let mut lines = BufReader::new(stream).lines();
    let Ok(Some(first_line)) = lines.next_line().await else {
        return;
    };
    let Ok(auth) = serde_json::from_str::<Value>(&first_line) else {
        return;
    };
    if auth.get("tapAuth").and_then(Value::as_str) != Some(expected_token.as_str()) {
        return;
    }
    while let Ok(Some(line)) = lines.next_line().await {
        if let Ok(val) = serde_json::from_str::<Value>(&line)
            && tx.send(val).is_err()
        {
            break;
        }
    }
}

/// Mutable session, catalog, MCP, and retry state maintained for one ACP proxy process lifetime.
struct ProxyState {
    /// Resolved host filesystem directories and executable paths (`T3CODE_HOME`, `JCODE_HOME`, `jcode`, `agy-shim`).
    paths: AppPaths,
    /// Environment overrides applied to synchronous `jcode` CLI probes (such as `JCODE_ANTIGRAVITY_CLI`).
    jcode_cli_env: Vec<(String, String)>,
    /// Whether this proxy uses an isolated daemon socket and per-instance state files.
    isolated_socket_enabled: bool,
    /// Path where `CapturedMcpState` is serialized as `BridgeState` for `mcp-bridge` and `agy-shim`.
    bridge_state_path: PathBuf,
    /// Per-instance Antigravity active-account state path (equals `ag_active_path` in shared mode).
    ag_instance_state_path: PathBuf,
    /// Global `~/.jcode/ag-active.json` state file path used when persisting shared account switches.
    ag_active_path: PathBuf,
    /// Path to `tokens-config.json` controlling turn summary token footers (`/tokens on|off`).
    tokens_config_path: PathBuf,
    /// Path to `acp-model-catalog-cache.json` storing fingerprinted routes and provider info.
    model_catalog_cache_path: PathBuf,
    /// Catalog cache TTL in milliseconds (`T3CODE_JCODE_CATALOG_CACHE_TTL_MS`, floor `30_000` ms).
    catalog_cache_ttl_ms: u64,
    /// OS PID of the isolated `jcode serve` daemon so account switches can terminate stale `agy` children.
    daemon_pid: Option<u32>,

    /// Latest T3 MCP bridge endpoint, headers, `cwd`, and session MCP servers intercepted inbound.
    captured_mcp: CapturedMcpState,
    /// Assembled multi-provider catalog, ACP config, name resolver, and provider registry.
    bundle: LoadedCatalogBundle,
    /// Most recent exposed model ID requested by T3 Code or resolved from `resolve_model_and_provider`.
    last_requested_exposed_id: Option<String>,
    /// Active exposed ACP `modelId` currently reflected in T3 Code's model menu.
    current_exposed_model_id: String,
    /// Active canonical lowercase provider prefix (falls back to `"antigravity"` when empty).
    current_provider_prefix: String,
    /// Sticky provider selection keyed by exposed `UnifiedModelEntry::id` across model switches.
    selected_provider_by_model: HashMap<String, String>,
    /// Sticky J-Code OAuth account label pinned per provider (`"claude"` or `"openai"`).
    /// Absent key selects `"auto"` (`Auto (<active>)` when J-Code pool failover is enabled)
    /// or `"default"` (`Default (<active>)` when disabled/excluded), while both `"auto"` and
    /// `"default"` are accepted inbound.
    selected_oauth_account_by_provider: HashMap<String, String>,
    /// Active lowercase reasoning effort level (initialized to `"medium"`).
    current_effort: String,
    /// Most recent rewritten `configOptions` array sent to T3 Code, reused for fallback snapshots.
    last_rewritten_config_options: Vec<Value>,
    /// Pending `reasoning_effort` requests keyed by `json_id_key` for unsupported-error suppression.
    pending_reasoning_effort_reqs: HashMap<String, PendingReasoningReq>,
    /// Cached per-model reasoning metadata read from T3 Code's `~/.t3/caches/*.json` files.
    t3_model_reasoning_map: HashMap<String, T3ReasoningSpec>,
    /// Reasoning effort choices last advertised by J-Code, reused when building fallback menus.
    advertised_jcode_effort_options: Vec<ReasoningOptionInfo>,
    /// Command names treated as un-prefixed built-in slash commands when normalizing `availableCommands`.
    known_commands: HashSet<String>,
    /// Last raw `availableCommands` payload received from J-Code for zero-round-trip `/reload`.
    last_raw_available_commands: Vec<Value>,
    /// Canonical JSON signature of the last `available_commands_update` emitted per `sessionId`,
    /// used to suppress redundant notifications while auto-syncing newly added `$skills`.
    last_emitted_commands_sig_by_session: HashMap<String, String>,
    /// Session ID queued for post-response `available_commands_update` sync after `new`/`load`/`resume`/`fork`.
    pending_commands_sync_session: Option<String>,

    /// Most recent non-empty workspace `cwd` seen across session requests.
    current_session_cwd: String,
    /// Per-session workspace `cwd` map updated on session setup/responses and cleared on `session/close`.
    session_cwd_by_session_id: HashMap<String, String>,
    /// Pending `session/new` / `load` / `resume` / `fork` request IDs mapped to their `cwd` until `sessionId` returns.
    pending_session_new_cwd_by_req_id: HashMap<String, String>,
    /// Pending `session/load` / `session/resume` request IDs mapped to their known `sessionId`
    /// (since ACP `session/load` replies omit `sessionId` in `result`).
    pending_session_setup_sid_by_req_id: HashMap<String, String>,
    /// Request IDs for `session/new` / `session/load` / `session/resume` / `session/fork` so the proxy auto-syncs
    /// `available_commands_update` after reply (ensuring workspace `$skills` appear without needing `/reload`).
    pending_commands_sync_req_ids: HashSet<String>,

    /// Last observed Antigravity account state for detecting external switches before `session/prompt`.
    session_ag_account: ActiveAccountState,
    /// In-flight `session/prompt` payloads buffered during a pending Antigravity runtime respawn.
    in_flight_prompts: HashMap<String, InFlightPrompt>,
    /// Active `(req_id_key, session_id)` prompt turns used to route `agy-shim` sideband events.
    active_prompt_sessions: Vec<(String, String)>,
    /// Sessions whose Antigravity runtime was reset and whose next prompt gets one broken-pipe retry.
    pending_ag_runtime_respawn_sessions: HashSet<String>,

    /// Stateful translator converting J-Code `todo` tool updates into ACP `plan_update` events.
    plan_tracker: PlanTracker,
    /// Active `session/prompt` sessions that emitted non-empty assistant text (suppresses orphan footers on silent turns).
    saw_assistant_text_by_session: HashSet<String>,
    /// Stateful per-tool inline token estimator, compaction detector, and turn footer formatter.
    token_tracker: TokenTracker,
    /// Loopback TCP address (`127.0.0.1:<port>`) accepting interactive elicitation relay calls.
    elicitation_endpoint: Option<String>,
    /// Per-proxy random authentication token guarding `elicitation_endpoint`.
    elicitation_token: Option<String>,
    /// Whether the connected ACP client (T3 Code) advertised `clientCapabilities.elicitation.form`.
    client_supports_form_elicitation: bool,
    /// Most recently active T3 Code ACP `sessionId`, used when emitting reverse `elicitation/create`.
    active_session_id: String,
    /// Monotonic counter generating unique JSON-RPC IDs for reverse `elicitation/create` requests.
    next_elicitation_seq: u64,
    /// Outstanding reverse `elicitation/create` requests keyed by canonical `json_id_key`.
    pending_elicitations: HashMap<String, PendingElicitation>,
    /// Effective experimental feature flags (`acp-config.json` + env + `--experiment` arg).
    experiments: EffectiveExperiments,
    /// Capabilities advertised by the live T3 server process via `T3CODE_JCODE_PATCHED_CAPS`.
    live_patched_caps: Vec<String>,
    /// Optional one-time notice shown on the first `session/prompt` when auto-patch needs a T3 restart.
    pending_restart_notice: Option<String>,
    /// Whether to show a one-time interactive Ask UI (`elicitation/create`) on the first `session/prompt`
    /// when `--experiment` is enabled without a live patched T3 server.
    pending_experiment_action_prompt: bool,
    /// JSON-RPC request ID key for the active internal experiment Ask UI elicitation, if any.
    experiment_elicit_id: Option<String>,
    /// Held first `session/prompt` `(transformed_msg, session_id, prompt_id)` awaiting the experiment Ask UI answer.
    held_experiment_prompt: Option<(Value, String, Value)>,
    /// JSON-RPC request ID key for an active manual quota/429 recovery `elicitation/create` card.
    quota_elicit_id: Option<String>,
    /// Held failed `session/prompt` awaiting explicit user choice on `quota_elicit_id`.
    held_quota_prompt: Option<HeldQuotaPrompt>,
    /// Last time `<jcode_dir>/t3-quota.json` was refreshed for T3's sidebar `/usage` panel.
    last_quota_refresh: Option<std::time::Instant>,
    /// Internal `session/set_config_option` (`model`) queued for `jcode acp` when switching
    /// Antigravity accounts falls back to a model available on the newly selected account,
    /// or when `session/load` restores an invalid provider for the active model.
    pending_jcode_model_sync: Option<Value>,
    /// Deduplicates `(session_id, exposed_model_id)` route-healing syncs per session.
    last_healed_route_sync: Option<(String, String)>,
    /// Detected T3 Code & J-Code versions and version-gated compatibility profile.
    compat: CompatProfile,
    /// Unbounded channel sender feeding serialized JSON-RPC lines to the stdout writer task.
    out_tx: tokio::sync::mpsc::UnboundedSender<String>,
}

impl ProxyState {
    /// Returns `true` if the live T3 server process confirmed capability `cap` via `T3CODE_JCODE_PATCHED_CAPS`.
    fn live_has_cap(&self, cap: &str) -> bool {
        self.live_patched_caps.iter().any(|c| c == cap)
    }

    /// Returns the effective max model count allowed by the live T3 server process.
    fn effective_max_models(&self) -> usize {
        let Some(unpatched_cap) = self.compat.t3_spec().max_models_unpatched else {
            return usize::MAX;
        };
        if self.experiments.acp_limits && self.live_has_cap("limits") {
            T3_EXP_MAX_MODELS
        } else {
            unpatched_cap
        }
    }

    /// Returns the effective max select-option choice count allowed by the live T3 server process.
    fn effective_max_option_choices(&self) -> usize {
        if self.experiments.acp_limits && self.live_has_cap("limits") {
            T3_EXP_MAX_OPTION_CHOICES
        } else {
            T3_ACP_MAX_OPTION_CHOICES
        }
    }

    /// Returns `true` when `subProviders` is enabled and loaded in the live T3 server process.
    fn live_subproviders_enabled(&self) -> bool {
        self.experiments.sub_providers && self.live_has_cap("subproviders")
    }

    /// Returns `true` when `subagents` is enabled and loaded in the live T3 server process.
    fn live_subagents_enabled(&self) -> bool {
        self.experiments.subagents && self.live_has_cap("subagents")
    }

    /// True when T3 Code's patched `snapshotForCwd` handles per-workspace project skills, so the
    /// proxy should keep project-only skills out of the global `available_commands_update` list.
    fn live_workspace_skills_enabled(&self) -> bool {
        self.experiments.any_enabled() && !self.live_patched_caps.is_empty()
    }

    /// Builds a `QuotaAccountFilter` scoped to this session's active Antigravity/OAuth accounts
    /// and current visible models per provider.
    fn build_quota_account_filter(&self) -> crate::core::quota::QuotaAccountFilter {
        let mut model_ids_by_provider: HashMap<String, Vec<String>> = HashMap::new();
        for entry in self.visible_exposed_entries() {
            for route in entry.providers {
                let list = model_ids_by_provider.entry(route.provider_id).or_default();
                if !list.contains(&entry.id) {
                    list.push(entry.id.clone());
                }
            }
        }
        crate::core::quota::QuotaAccountFilter {
            ag_state_path: if self.isolated_socket_enabled {
                Some(self.ag_instance_state_path.clone())
            } else {
                None
            },
            oauth_account_by_provider: self.selected_oauth_account_by_provider.clone(),
            model_ids_by_provider,
        }
    }

    /// Synchronously updates Antigravity windows in `<jcode_dir>/t3-quota.json` when the `quota`
    /// experiment is enabled and live in T3, avoiding any race with T3's `publishLiveConfiguration` snapshot.
    fn sync_antigravity_quota_cache_now(&self) {
        if !self.experiments.quota || !self.live_has_cap("quota") {
            return;
        }
        let filter = self.build_quota_account_filter();
        crate::core::quota::sync_antigravity_quota_cache_in_place(&self.paths, &filter);
    }

    /// Refreshes `<jcode_dir>/t3-quota.json` for T3's sidebar `/usage` when the `quota` experiment is on
    /// and live in T3.
    ///
    /// Debounced to at most once per [`QUOTA_REFRESH_MIN_INTERVAL_SECS`] unless `force` is set, and
    /// never spawns `agy` (Antigravity bars come only from explicit `--live` caches).
    fn schedule_quota_refresh(&mut self, force: bool) {
        if !self.experiments.quota || !self.live_has_cap("quota") {
            return;
        }
        let now = std::time::Instant::now();
        if !force
            && self.last_quota_refresh.is_some_and(|prev| {
                now.duration_since(prev) < Duration::from_secs(QUOTA_REFRESH_MIN_INTERVAL_SECS)
            })
        {
            return;
        }
        self.last_quota_refresh = Some(now);
        let paths = self.paths.clone();
        let filter = self.build_quota_account_filter();
        tokio::spawn(async move {
            let _ = crate::core::quota::refresh_quota_cache_for_account(&paths, &filter).await;
        });
    }

    /// Serializes `val` as compact JSON and sends it to the stdout writer task, ignoring channel errors.
    fn emit_json(&self, val: &Value) {
        if let Ok(s) = serde_json::to_string(val) {
            let _ = self.out_tx.send(s);
        }
    }

    /// Translates J-Code extended-profile `_jcode/server_event` notifications (including
    /// `turn_event`-wrapped payloads) into standard ACP `session/update` notifications or
    /// `TokenTracker` telemetry (`reasoning_delta` -> `agent_thought_chunk`, `compaction` ->
    /// `compaction_update`, `kv_cache_miss` -> turn footer warning).
    fn handle_jcode_server_event(&mut self, parsed: &Value) {
        let Some(params) = parsed.get("params").and_then(Value::as_object) else {
            return;
        };
        let Some(session_id) = params.get("sessionId").and_then(Value::as_str) else {
            return;
        };
        if session_id.is_empty() {
            return;
        }
        let Some(mut event) = params.get("event").and_then(Value::as_object) else {
            return;
        };
        while event.get("type").and_then(Value::as_str) == Some("turn_event") {
            let Some(inner) = event.get("event").and_then(Value::as_object) else {
                return;
            };
            event = inner;
        }
        match event.get("type").and_then(Value::as_str) {
            Some("reasoning_delta") => {
                // J-Code >= 1.6.1 emits native `session/update` `agent_thought_chunk` alongside
                // `_jcode/server_event` `reasoning_delta`; skip the extended duplicate to avoid
                // doubling every thinking token in T3 Code.
                // Ref: refs/jcode/v1.6.1/src/cli/acp/event_mapper.rs
                let native_reasoning = self
                    .compat
                    .jcode_version
                    .is_some_and(|v| v >= crate::core::compat::SemVer::new(1, 6, 1));
                if !native_reasoning
                    && let Some(text) = event.get("text").and_then(Value::as_str)
                    && !text.is_empty()
                {
                    self.emit_json(&json!({
                        "jsonrpc": "2.0",
                        "method": "session/update",
                        "params": {
                            "sessionId": session_id,
                            "update": {
                                "sessionUpdate": "agent_thought_chunk",
                                "content": {
                                    "type": "text",
                                    "text": text,
                                }
                            }
                        }
                    }));
                }
            }
            Some("compaction") => {
                let trigger = event
                    .get("trigger")
                    .and_then(Value::as_str)
                    .unwrap_or("background");
                let pre_tokens = event.get("pre_tokens").and_then(Value::as_u64);
                let post_tokens = event.get("post_tokens").and_then(Value::as_u64);
                let msg = self.token_tracker.emit_real_compaction(
                    session_id,
                    trigger,
                    pre_tokens,
                    post_tokens,
                );
                self.emit_json(&msg);
                // T3 Code clears `contextUsage` on `compaction_update`; restore the post-compaction value.
                if let Some(post) = post_tokens
                    && let Some(usage_msg) = self.token_tracker.build_usage_update(session_id, post)
                {
                    self.emit_json(&usage_msg);
                }
            }
            Some("kv_cache_miss") => {
                let reason = event
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown");
                self.token_tracker.record_kv_cache_miss(session_id, reason);
            }
            Some("todos") => {
                for msg in self.plan_tracker.emit_todos_snapshot(session_id, event) {
                    self.emit_json(&msg);
                }
            }
            Some("swarm_plan") => {
                for msg in self.plan_tracker.emit_swarm_plan(session_id, event) {
                    self.emit_json(&msg);
                }
            }
            Some("swarm_status") => {
                let msgs = if self.live_subagents_enabled() {
                    self.plan_tracker
                        .emit_swarm_subagent_updates(session_id, event)
                } else {
                    self.plan_tracker.emit_swarm_status(session_id, event)
                };
                for msg in msgs {
                    self.emit_json(&msg);
                }
            }
            _ => {}
        }
    }

    /// Returns `true` for raw `extended`-profile status banners emitted by J-Code's `event_mapper`
    /// (`[Jcode compacted context: ...]` / `[Jcode MCP status: ...]`) that would clutter T3 chat.
    fn is_jcode_extended_noise_chunk(parsed: &Value) -> bool {
        if parsed.get("method").and_then(Value::as_str) != Some("session/update") {
            return false;
        }
        let Some(upd) = parsed
            .get("params")
            .and_then(|p| p.get("update"))
            .and_then(Value::as_object)
        else {
            return false;
        };
        if upd.get("sessionUpdate").and_then(Value::as_str) != Some("agent_message_chunk") {
            return false;
        }
        let Some(text) = upd
            .get("content")
            .and_then(|c| c.get("text"))
            .and_then(Value::as_str)
        else {
            return false;
        };
        let trimmed = text.trim();
        (trimmed.starts_with("[Jcode compacted context:") && trimmed.ends_with(']'))
            || (trimmed.starts_with("[Jcode MCP status:") && trimmed.ends_with(']'))
    }

    /// Resolves the active T3 Code `sessionId` for routing sideband events from `agy-shim`.
    fn active_sideband_session_id(&self) -> Option<String> {
        self.active_prompt_sessions
            .iter()
            .rev()
            .find(|(req_key, _)| self.in_flight_prompts.contains_key(req_key))
            .or_else(|| self.active_prompt_sessions.last())
            .map(|(_, sid)| sid.clone())
    }

    /// Processes a sideband JSON payload tapped from `agy-shim` (`session_update` or `prompt_usage`)
    /// and forwards live thinking, tool calls, plans, and usage updates to T3 Code.
    fn handle_agy_tap_event(&mut self, tap_msg: Value) {
        let Some(sid) = self.active_sideband_session_id() else {
            return;
        };
        let Some(kind) = tap_msg.get("kind").and_then(Value::as_str) else {
            return;
        };
        match kind {
            "session_update" => {
                let Some(update) = tap_msg.get("update").filter(|u| u.is_object()).cloned() else {
                    return;
                };
                let wrapped = json!({
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": {
                        "sessionId": sid,
                        "update": update,
                    }
                });
                let (out_msg, extras) = self.token_tracker.apply_tool_inline_tokens(wrapped);
                self.emit_json(&out_msg);
                for extra in extras {
                    self.emit_json(&extra);
                }
            }
            "prompt_usage" => {
                if let Some(usage) = tap_msg.get("usage").filter(|u| u.is_object()).cloned() {
                    self.token_tracker.record_sideband_prompt_usage(&sid, usage);
                }
            }
            "agy_swarm_members" => {
                if let Some(roster) = tap_msg.get("roster").and_then(Value::as_object) {
                    for msg in self.plan_tracker.emit_agy_swarm_members(&sid, roster) {
                        self.emit_json(&msg);
                    }
                }
            }
            _ => {}
        }
    }

    /// Used to surface local slash-command output, turn token footers, and external Antigravity
    /// account-switch notices directly inside T3 Code's chat stream without invoking J-Code.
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

    /// Returns the active canonical provider prefix, defaulting to `"antigravity"` when empty.
    fn current_provider_prefix(&self) -> &str {
        if self.current_provider_prefix.is_empty() {
            "antigravity"
        } else {
            &self.current_provider_prefix
        }
    }

    /// Rebuilds `self.bundle` from `load_catalog`, optionally bypassing the on-disk catalog cache.
    ///
    /// Local `/clear` and `/provider` mutations pass `bypass_cache = true` so updated provider
    /// allowlists/denylists and newly discovered routes take effect immediately.
    fn reload_catalog_bundle(&mut self, bypass_cache: bool) {
        self.bundle = load_catalog(
            &self.paths,
            bypass_cache,
            &self.jcode_cli_env,
            &self.model_catalog_cache_path,
            self.catalog_cache_ttl_ms,
        );
    }

    /// Resolves the active Antigravity account using per-instance state when isolated.
    fn read_active_ag_account(&self) -> ActiveAccountState {
        let inst = if self.isolated_socket_enabled {
            Some(self.ag_instance_state_path.as_path())
        } else {
            None
        };
        resolve_active_antigravity_account(inst, &self.paths)
    }

    /// Builds a `BridgeState` snapshot from captured T3 MCP metadata and environment fallbacks.
    fn build_t3_bridge_state(&self) -> Option<crate::bridge::mcp_state::BridgeState> {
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
        let advertise_elicitation = self.client_supports_form_elicitation
            && self.elicitation_endpoint.is_some()
            && self.elicitation_token.is_some();
        if endpoint.is_empty() && !has_session_servers && !advertise_elicitation {
            return None;
        }
        Some(crate::bridge::mcp_state::BridgeState {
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
            elicitation_endpoint: if advertise_elicitation {
                self.elicitation_endpoint.clone()
            } else {
                None
            },
            elicitation_token: if advertise_elicitation {
                self.elicitation_token.clone()
            } else {
                None
            },
            updated_at: Some(Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)),
        })
    }

    /// Atomically writes `BridgeState` JSON to `self.bridge_state_path` for `mcp-bridge` and `agy-shim`.
    ///
    /// Merges captured T3 headers with `T3_ACP_MCP_ENDPOINT`, `T3_ACP_MCP_AUTHORIZATION`, and
    /// `T3_ACP_MCP_TOOL_EXPOSURE` environment fallbacks; skips writing when neither an endpoint nor
    /// any non-empty `session_mcp_servers` entry has been observed.
    fn sync_t3_mcp_bridge_state(&self) {
        if let Some(payload) = self.build_t3_bridge_state() {
            let _ = atomic_write_json_pretty(&self.bridge_state_path, &payload);
        }
    }

    /// Consumes an inbound JSON-RPC response from T3 Code if it matches our internal one-time
    /// unpatched-`--experiment` Ask UI elicitation.
    ///
    /// Returns `None` if `msg` is not a response to the experiment Ask UI; `Some(Some(prompt))`
    /// when the held `session/prompt` should now be forwarded to `jcode acp`; or `Some(None)`
    /// when T3 Code is restarting and the prompt was completed synthetically.
    fn handle_experiment_elicitation_response(&mut self, msg: &Value) -> Option<Option<Value>> {
        if msg.get("method").is_some() {
            return None;
        }
        let expected_id = self.experiment_elicit_id.as_deref()?;
        let id_key = msg.get("id").and_then(json_id_key)?;
        if id_key != expected_id {
            return None;
        }
        self.experiment_elicit_id = None;
        let (held_prompt, sid, prompt_id) = self.held_experiment_prompt.take()?;

        match parse_experiment_ask_action(msg) {
            "restart" => {
                let state = inspect_t3_patch(
                    self.experiments.t3_resources_dir.as_deref(),
                    &self.experiments,
                )
                .state;
                if matches!(state, T3PatchState::NotFound) {
                    self.emit_chat_chunk(
                        &sid,
                        "> ⚠️ **Experiments:** T3 installation (server.asar / standalone t3) was not found. Continuing in fallback mode.\n\n",
                    );
                    return Some(Some(held_prompt));
                }
                let needs_apply = !matches!(state, T3PatchState::Patched(_));
                match spawn_detached_t3_restart(
                    self.experiments.t3_resources_dir.as_deref(),
                    needs_apply,
                ) {
                    Ok(()) => {
                        let label = if needs_apply {
                            "Patching & restarting T3 Code..."
                        } else {
                            "Restarting T3 Code..."
                        };
                        self.emit_chat_chunk(&sid, &format!("> 🔄 **Experiments:** {label}\n\n"));
                        self.emit_json(&json!({
                            "jsonrpc": "2.0",
                            "id": prompt_id,
                            "result": { "stopReason": "end_turn" },
                        }));
                        Some(None)
                    }
                    Err(err) => {
                        self.emit_chat_chunk(
                            &sid,
                            &format!(
                                "> ⚠️ **Experiments:** Could not restart automatically ({err}). Continuing in fallback mode.\n\n"
                            ),
                        );
                        Some(Some(held_prompt))
                    }
                }
            }
            "disable" => {
                match disable_experiments_completely(&self.paths) {
                    Ok(summary) => {
                        self.experiments = EffectiveExperiments::default();
                        self.emit_chat_chunk(&sid, &format!("> ✅ **Experiments:** {summary}\n\n"));
                    }
                    Err(err) => {
                        self.emit_chat_chunk(
                            &sid,
                            &format!("> ⚠️ **Experiments:** Failed to disable ({err}).\n\n"),
                        );
                    }
                }
                Some(Some(held_prompt))
            }
            _ => Some(Some(held_prompt)),
        }
    }

    /// Emits a one-time reverse `elicitation/create` Ask UI when `--experiment` is active without a
    /// live patched T3 server, holding `transformed` until the user picks an action.
    fn maybe_emit_experiment_ask_ui(
        &mut self,
        sid: &str,
        prompt_id: Value,
        transformed: Value,
    ) -> Option<Value> {
        if !self.pending_experiment_action_prompt {
            return Some(transformed);
        }
        self.pending_experiment_action_prompt = false;
        if !self.client_supports_form_elicitation || sid.is_empty() {
            return Some(transformed);
        }
        let patch_state = inspect_t3_patch(
            self.experiments.t3_resources_dir.as_deref(),
            &self.experiments,
        )
        .state;
        if matches!(patch_state, T3PatchState::NotFound) {
            return Some(transformed);
        }
        let patched_on_disk = matches!(patch_state, T3PatchState::Patched(_));
        let restart_label = if patched_on_disk {
            "Restart T3 Code"
        } else {
            "Patch & Restart T3 Code"
        };
        let args = json!({
            "message": "Experiments (--experiment) is enabled, but the live T3 Code server is running unpatched.",
            "questions": [{
                "id": "action",
                "header": "Experiments",
                "question": "How would you like to handle the unpatched T3 server.asar?",
                "options": [
                    {
                        "value": "restart",
                        "label": restart_label,
                        "description": "Applies server.asar patch if needed and restarts T3 Code (reloads all open chats)."
                    },
                    {
                        "value": "continue",
                        "label": "Continue without restart",
                        "description": "Proceed in safe fallback mode until T3 Code is restarted."
                    },
                    {
                        "value": "disable",
                        "label": "Disable --experiment",
                        "description": "Removes --experiment from T3 settings.json, resets acp-config.json, and reverts any patch."
                    }
                ]
            }]
        });
        let Ok((mut params, _)) = build_ask_question_elicitation_params(&args) else {
            return Some(transformed);
        };
        if let Some(obj) = params.as_object_mut() {
            obj.insert("sessionId".to_string(), Value::String(sid.to_string()));
        }
        self.next_elicitation_seq = self.next_elicitation_seq.wrapping_add(1);
        let req_id = Value::String(format!(
            "t3code-jcode-exp-elicit-{}",
            self.next_elicitation_seq
        ));
        let Some(id_key) = json_id_key(&req_id) else {
            return Some(transformed);
        };
        self.experiment_elicit_id = Some(id_key);
        self.held_experiment_prompt = Some((transformed, sid.to_string(), prompt_id));
        self.emit_json(&json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "method": "elicitation/create",
            "params": params,
        }));
        None
    }

    /// Offers a manual-only `elicitation/create` recovery card when a prompt fails with 429/quota
    /// or an unauthenticated/unusable provider error.
    ///
    /// Never auto-switches or auto-retries: holds `err_resp` until the user explicitly chooses
    /// another Antigravity account, another model, disabling the broken provider, or `"stop"`.
    fn maybe_prompt_quota_recovery(
        &mut self,
        entry: InFlightPrompt,
        prompt_id_key: String,
        err_resp: Value,
    ) -> Option<Value> {
        if !self.client_supports_form_elicitation
            || self.quota_elicit_id.is_some()
            || entry.retried_after_switch
        {
            return Some(err_resp);
        }
        let Some(err_obj) = err_resp.get("error") else {
            return Some(err_resp);
        };
        let is_auth_unavail = is_provider_auth_or_unavailable_error(err_obj);
        let is_quota = !is_auth_unavail && is_quota_or_rate_limit_error(err_obj);
        if !is_auth_unavail && !is_quota {
            return Some(err_resp);
        }
        let mut options = Vec::new();
        let active_prov = self.current_provider_prefix();
        if active_prov.eq_ignore_ascii_case("antigravity") {
            let accounts = list_selectable_antigravity_accounts(&self.paths);
            let active_state = self.read_active_ag_account();
            let current_choice = find_account_choice_value(Some(&active_state), &accounts);
            for acc in accounts
                .into_iter()
                .filter(|a| a.value != current_choice)
                .take(2)
            {
                options.push(json!({
                    "value": format!("ag:{}", acc.value),
                    "label": format!("Switch Antigravity → {}", acc.name),
                    "description": "Manually switch active Antigravity account and retry this turn."
                }));
            }
        }
        for model in self
            .bundle
            .catalog
            .exposed_list
            .iter()
            .filter(|m| {
                let exclude_prov = if is_auth_unavail {
                    active_prov
                } else {
                    "antigravity"
                };
                !m.primary_provider.eq_ignore_ascii_case(exclude_prov)
                    && m.id != self.current_exposed_model_id
            })
            .take(2)
        {
            options.push(json!({
                "value": format!("model:{}", model.id),
                "label": format!("Switch model → {} ({})", model.name, model.primary_provider),
                "description": "Continue in this thread using another available model."
            }));
        }
        if is_auth_unavail
            && !active_prov.is_empty()
            && !active_prov.eq_ignore_ascii_case("antigravity")
        {
            options.push(json!({
                "value": format!("disable:{active_prov}"),
                "label": format!("Disable {active_prov} in catalog & stop"),
                "description": "Hide this unauthenticated provider from T3's model picker and keep the error."
            }));
        }
        if options.is_empty() {
            return Some(err_resp);
        }
        options.push(json!({
            "value": "stop",
            "label": "Stop (keep error)",
            "description": "Do not switch account or model; return the original error."
        }));
        let (card_msg, card_header) = if is_auth_unavail {
            (
                "Provider authentication failed or unavailable. Choose how to continue:",
                "Provider Auth",
            )
        } else {
            (
                "Quota or rate limit reached (429). Choose how to continue:",
                "Quota / 429",
            )
        };
        let args = json!({
            "message": card_msg,
            "questions": [{
                "id": "action",
                "header": card_header,
                "question": "How would you like to recover this turn?",
                "options": options
            }]
        });
        let Ok((mut params, _)) = build_ask_question_elicitation_params(&args) else {
            return Some(err_resp);
        };
        if let Some(obj) = params.as_object_mut() {
            obj.insert(
                "sessionId".to_string(),
                Value::String(entry.session_id.clone()),
            );
        }
        self.next_elicitation_seq = self.next_elicitation_seq.wrapping_add(1);
        let req_id = Value::String(format!(
            "t3code-jcode-quota-elicit-{}",
            self.next_elicitation_seq
        ));
        let Some(id_key) = json_id_key(&req_id) else {
            return Some(err_resp);
        };
        self.quota_elicit_id = Some(id_key);
        self.held_quota_prompt = Some(HeldQuotaPrompt {
            original_err: err_resp,
            entry,
            prompt_id_key,
        });
        self.emit_json(&json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "method": "elicitation/create",
            "params": params,
        }));
        None
    }

    /// Resolves T3 Code's answer to `quota_elicit_id`, returning messages to send to `jcode acp`
    /// (empty `Vec` if the user chose `"stop"` or declined and the original error was emitted).
    async fn handle_quota_elicitation_response(&mut self, msg: &Value) -> Option<Vec<Value>> {
        if msg.get("method").is_some() {
            return None;
        }
        let expected_id = self.quota_elicit_id.as_deref()?;
        let id_key = msg.get("id").and_then(json_id_key)?;
        if id_key != expected_id {
            return None;
        }
        self.quota_elicit_id = None;
        let mut held = self.held_quota_prompt.take()?;
        let Some(choice) = parse_quota_recovery_action(msg) else {
            self.active_prompt_sessions
                .retain(|(k, _)| k != &held.prompt_id_key);
            self.token_tracker.discard_prompt(&held.prompt_id_key);
            let out = self.transform_outbound(held.original_err);
            self.emit_json(&out);
            return Some(Vec::new());
        };
        if choice == "stop" {
            self.active_prompt_sessions
                .retain(|(k, _)| k != &held.prompt_id_key);
            self.token_tracker.discard_prompt(&held.prompt_id_key);
            let out = self.transform_outbound(held.original_err);
            self.emit_json(&out);
            return Some(Vec::new());
        }
        let mut to_child = Vec::new();
        if let Some(selector) = choice.strip_prefix("ag:") {
            let switch_args = vec![selector.to_string()];
            let (code, stdout, stderr) = execute_switch_ag(
                &switch_args,
                &self.paths,
                Some(&self.ag_instance_state_path),
            )
            .await;
            if code != 0 {
                let err_text = if !stderr.trim().is_empty() {
                    stderr.trim()
                } else {
                    stdout.trim()
                };
                self.emit_chat_chunk(
                    &held.entry.session_id,
                    &format!("> ⚠️ Account switch failed: {err_text}\n\n"),
                );
                self.active_prompt_sessions
                    .retain(|(k, _)| k != &held.prompt_id_key);
                self.token_tracker.discard_prompt(&held.prompt_id_key);
                let out = self.transform_outbound(held.original_err);
                self.emit_json(&out);
                return Some(Vec::new());
            }
            self.session_ag_account = self.read_active_ag_account();
            self.persist_session_antigravity_account(&held.entry.session_id);
            self.sync_antigravity_quota_cache_now();
            self.schedule_quota_refresh(true);
            let _ =
                delete_antigravity_session_mappings(&self.paths.jcode_dir, &held.entry.session_id);
            self.kill_daemon_agy_children();
            self.emit_config_options_update(&held.entry.session_id);
            self.emit_chat_chunk(
                &held.entry.session_id,
                &format!("> 🔄 Switched Antigravity account to `{selector}` · retrying turn\n\n"),
            );
        } else if let Some(exposed_id) = choice.strip_prefix("model:") {
            if let Some(entry) = self.bundle.catalog.model_by_id.get(exposed_id).cloned()
                && let Some(route) = entry.providers.first()
            {
                let eff = self.current_effort.clone();
                let (resolved_model, resolved_prov, target, _) =
                    self.resolve_model_and_provider(&entry.id, Some(&route.provider_id), &eff);
                let final_target = if target.is_empty() {
                    route.jcode_target.clone()
                } else {
                    target
                };
                self.current_exposed_model_id = if resolved_model.is_empty() {
                    entry.id.clone()
                } else {
                    resolved_model
                };
                self.current_provider_prefix = if resolved_prov.is_empty() {
                    route.provider_id.clone()
                } else {
                    resolved_prov
                };
                self.selected_provider_by_model.insert(
                    self.current_exposed_model_id.clone(),
                    self.current_provider_prefix.clone(),
                );
                self.last_requested_exposed_id = Some(self.current_exposed_model_id.clone());
                self.next_elicitation_seq = self.next_elicitation_seq.wrapping_add(1);
                to_child.push(json!({
                    "jsonrpc": "2.0",
                    "id": format!("t3code-jcode-quota-model-{}", self.next_elicitation_seq),
                    "method": "session/set_model",
                    "params": {
                        "sessionId": held.entry.session_id,
                        "modelId": final_target,
                    }
                }));
                let cfg_opts = self.build_fallback_config_options();
                self.emit_json(&json!({
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": {
                        "sessionId": held.entry.session_id,
                        "update": {
                            "sessionUpdate": "config_option_update",
                            "configOptions": cfg_opts,
                        }
                    }
                }));
                self.emit_chat_chunk(
                    &held.entry.session_id,
                    &format!(
                        "> 🔄 Switched model to **{}** (`{}`) · retrying turn\n\n",
                        entry.name, self.current_provider_prefix
                    ),
                );
            } else {
                self.active_prompt_sessions
                    .retain(|(k, _)| k != &held.prompt_id_key);
                self.token_tracker.discard_prompt(&held.prompt_id_key);
                let out = self.transform_outbound(held.original_err);
                self.emit_json(&out);
                return Some(Vec::new());
            }
        } else if let Some(prov_id) = choice.strip_prefix("disable:") {
            let id = resolve_provider_id(prov_id, &self.bundle.provider_registry);
            if !id.is_empty() {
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
                self.emit_config_options_update(&held.entry.session_id);
                self.emit_chat_chunk(
                    &held.entry.session_id,
                    &format!(
                        "> 🚫 Disabled provider `{id}` in catalog ({} models active)\n\n",
                        self.bundle.catalog.exposed_list.len()
                    ),
                );
            }
            let out = self.transform_outbound(held.original_err);
            self.emit_json(&out);
            return Some(Vec::new());
        } else {
            let out = self.transform_outbound(held.original_err);
            self.emit_json(&out);
            return Some(Vec::new());
        }

        held.entry.retried_after_switch = true;
        let retry_msg = held.entry.msg.clone();
        self.in_flight_prompts
            .insert(held.prompt_id_key, held.entry);
        to_child.push(retry_msg);
        Some(to_child)
    }

    /// Emits clean JSON-RPC internal error responses for any in-flight prompts if `jcode acp`
    /// exits unexpectedly, preventing T3 Code from seeing an opaque EOF stream-closed failure.
    fn fail_in_flight_prompts_on_child_exit(&mut self, exit_code: i32) {
        let mut pending: Vec<Value> = self
            .in_flight_prompts
            .drain()
            .filter_map(|(_, entry)| entry.msg.get("id").cloned())
            .filter(|id| !id.is_null())
            .collect();
        if let Some(held) = self.held_quota_prompt.take()
            && let Some(id) = held.entry.msg.get("id").cloned()
            && !id.is_null()
        {
            pending.push(id);
        }
        for req_id in pending {
            // Use `JSONRPC_INTERNAL_ERROR` (-32603) so T3 does not misclassify a child exit as auth (-32000).
            self.emit_json(&json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "error": {
                    "code": JSONRPC_INTERNAL_ERROR,
                    "message": format!(
                        "J-Code ACP subprocess exited unexpectedly (exit code {exit_code}) before completing the turn. Retry the turn or run `t3code-jcode-acp doctor`."
                    )
                }
            }));
        }
    }

    /// Consumes an inbound JSON-RPC response from T3 Code if it matches an outstanding reverse
    /// `elicitation/create` request emitted by this proxy.
    fn handle_inbound_response(&mut self, msg: &Value) -> bool {
        if msg.get("method").is_some() {
            return false;
        }
        let Some(id_key) = msg.get("id").and_then(json_id_key) else {
            return false;
        };
        let Some(pending) = self.pending_elicitations.remove(&id_key) else {
            return false;
        };
        let _ = pending.reply_tx.send(ElicitationRelayResponse {
            result: msg.get("result").cloned(),
            error: msg.get("error").cloned(),
        });
        true
    }

    /// Cancels all pending reverse `elicitation/create` requests belonging to `session_id` so
    /// waiting `mcp-bridge` / `agy-shim` callers unblock immediately on `session/cancel` or `close`.
    fn cancel_pending_elicitations_for_session(&mut self, session_id: &str) {
        if self
            .held_experiment_prompt
            .as_ref()
            .is_some_and(|(_, sid, _)| sid == session_id)
        {
            self.held_experiment_prompt = None;
            self.experiment_elicit_id = None;
        }
        if self
            .held_quota_prompt
            .as_ref()
            .is_some_and(|h| h.entry.session_id == session_id)
        {
            self.held_quota_prompt = None;
            self.quota_elicit_id = None;
        }
        let matching_keys: Vec<String> = self
            .pending_elicitations
            .iter()
            .filter(|(_, entry)| entry.session_id == session_id)
            .map(|(k, _)| k.clone())
            .collect();
        for key in matching_keys {
            if let Some(pending) = self.pending_elicitations.remove(&key) {
                let _ = pending.reply_tx.send(ElicitationRelayResponse {
                    result: Some(json!({ "action": "cancel" })),
                    error: None,
                });
            }
        }
    }

    /// Emits a reverse JSON-RPC `elicitation/create` request to T3 Code on behalf of `mcp-bridge`
    /// (`ask_question`) or `agy-shim` (`agy acp`), binding it to the active T3 Code `sessionId`.
    fn dispatch_elicitation_request(&mut self, incoming: IncomingElicitation) {
        if !self.client_supports_form_elicitation {
            let _ = incoming.reply_tx.send(ElicitationRelayResponse {
                result: None,
                error: Some(json!({
                    "code": -32601,
                    "message": "Connected ACP client did not advertise form elicitation support."
                })),
            });
            return;
        }
        let session_id = if !self.active_session_id.is_empty() {
            self.active_session_id.clone()
        } else if let Some(sid) = self
            .session_cwd_by_session_id
            .keys()
            .find(|s| !s.is_empty())
        {
            sid.clone()
        } else {
            let _ = incoming.reply_tx.send(ElicitationRelayResponse {
                result: None,
                error: Some(json!({
                    "code": -32001,
                    "message": "No active T3 Code ACP session available for interactive question."
                })),
            });
            return;
        };
        let Some(mut params_obj) = incoming.params.as_object().cloned() else {
            let _ = incoming.reply_tx.send(ElicitationRelayResponse {
                result: None,
                error: Some(json!({
                    "code": JSONRPC_INVALID_PARAMS,
                    "message": "elicitation/create params must be a JSON object."
                })),
            });
            return;
        };
        params_obj.insert("sessionId".to_string(), Value::String(session_id.clone()));

        self.next_elicitation_seq = self.next_elicitation_seq.wrapping_add(1);
        let req_id = Value::String(format!("t3code-jcode-elicit-{}", self.next_elicitation_seq));
        let Some(id_key) = json_id_key(&req_id) else {
            return;
        };
        self.pending_elicitations.insert(
            id_key,
            PendingElicitation {
                session_id,
                reply_tx: incoming.reply_tx,
            },
        );
        self.emit_json(&json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "method": "elicitation/create",
            "params": Value::Object(params_obj),
        }));
    }

    /// Extracts workspace `cwd`, T3 MCP bridge auth/headers, and session MCP servers from session params.
    ///
    /// Invoked on `session/new`, `session/load`, `session/resume`, and `session/fork` before
    /// `transform_inbound` strips `params.mcpServers`. Separates T3's `t3-code` endpoint from
    /// user session servers (`session_mcp_servers`), filters out servers already configured natively
    /// in J-Code for `cwd` into `jcode_extra_mcp_servers`, and persists `BridgeState` to disk.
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
                let cwd_opt = if self.captured_mcp.cwd.is_empty() {
                    None
                } else {
                    Some(self.captured_mcp.cwd.as_str())
                };
                let configured = read_configured_jcode_mcp_names_for_cwd(&self.paths, cwd_opt);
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

    /// Returns lowercased + normalized model keys allowed for the active Antigravity account,
    /// or `None` when unfiltered (native J-Code mode or missing T3 cache).
    fn active_antigravity_allowed_models(&self) -> Option<HashSet<String>> {
        let active = if self.session_ag_account.has_identity() {
            self.session_ag_account.clone()
        } else {
            self.read_active_ag_account()
        };
        let slugs = resolve_antigravity_account_models(&self.paths, &active)?;
        let mut allowed = HashSet::with_capacity(slugs.len() * 2);
        for slug in slugs {
            allowed.insert(slug.to_ascii_lowercase());
            allowed.insert(normalize_merge_key(&slug));
        }
        Some(allowed)
    }

    /// Returns `exposed_list` filtered by the active Antigravity account's cached model access.
    ///
    /// Non-Antigravity routes are always preserved; if an entry only has an Antigravity route that
    /// is absent from the active account's cache, it is hidden. Falls back to the unfiltered list
    /// if filtering would hide every model.
    fn visible_exposed_entries(&self) -> Vec<UnifiedModelEntry> {
        let Some(allowed) = self.active_antigravity_allowed_models() else {
            return self.bundle.catalog.exposed_list.clone();
        };
        let mut filtered = Vec::with_capacity(self.bundle.catalog.exposed_list.len());
        for entry in &self.bundle.catalog.exposed_list {
            let providers: Vec<ProviderRoute> = entry
                .providers
                .iter()
                .filter(|p| {
                    p.provider_id != "antigravity"
                        || antigravity_route_allowed(&entry.id, p, &allowed)
                })
                .cloned()
                .collect();
            if providers.is_empty() {
                continue;
            }
            let primary_provider = if providers
                .iter()
                .any(|p| p.provider_id == entry.primary_provider)
            {
                entry.primary_provider.clone()
            } else {
                providers[0].provider_id.clone()
            };
            let mut next = entry.clone();
            next.primary_provider = primary_provider;
            next.providers = providers;
            filtered.push(next);
        }
        if filtered.is_empty() && !self.bundle.catalog.exposed_list.is_empty() {
            self.bundle.catalog.exposed_list.clone()
        } else {
            filtered
        }
    }

    /// Returns the catalog entries advertised to T3 Code.
    ///
    /// When T3's live client-side account-scope patch is active, keeps the full catalog union so
    /// switching accounts in the UI filters models instantly (0ms) in both directions without
    /// waiting for a backend round-trip. Otherwise falls back to [`Self::visible_exposed_entries`].
    fn catalog_exposed_entries(&self) -> Vec<UnifiedModelEntry> {
        let client_account_scope_live = (self.experiments.quota && self.live_has_cap("quota"))
            || (self.experiments.sub_providers && self.live_has_cap("subproviders"));
        if client_account_scope_live {
            self.bundle.catalog.exposed_list.clone()
        } else {
            self.visible_exposed_entries()
        }
    }

    /// Queues an internal `session/set_config_option` (`model`) for `jcode acp` when an account
    /// switch had to fall back to a different model.
    fn queue_jcode_model_sync(&mut self, session_id: &str, exposed_model_id: &str) {
        if session_id.is_empty() || exposed_model_id.is_empty() {
            return;
        }
        let eff = self.current_effort.clone();
        let prov = self.current_provider_prefix.clone();
        let (_, _, target, _) = self.resolve_model_and_provider(
            exposed_model_id,
            if prov.is_empty() {
                None
            } else {
                Some(prov.as_str())
            },
            &eff,
        );
        if target.is_empty() {
            return;
        }
        self.next_elicitation_seq = self.next_elicitation_seq.wrapping_add(1);
        self.pending_jcode_model_sync = Some(json!({
            "jsonrpc": "2.0",
            "id": format!("t3code-jcode-quota-model-{}", self.next_elicitation_seq),
            "method": "session/set_config_option",
            "params": {
                "sessionId": session_id,
                "configId": "model",
                "value": target
            }
        }));
    }

    /// Builds a synthetic ACP `"provider"` select config option (`category: "model_config"`).
    ///
    /// Lists every `ProviderRoute` supporting `active_model` (filtered by the active Antigravity
    /// account's cached models when applicable), marking `active_provider` (or the first available
    /// route if unmatched) as `currentValue`. Returns `None` when `active_model` is absent from
    /// the catalog or exposes no routes.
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
        let allowed = self.active_antigravity_allowed_models();
        let providers: Vec<&ProviderRoute> = entry
            .providers
            .iter()
            .filter(|p| {
                p.provider_id != "antigravity"
                    || allowed
                        .as_ref()
                        .is_none_or(|a| antigravity_route_allowed(&entry.id, p, a))
            })
            .collect();
        let providers: Vec<&ProviderRoute> = if providers.is_empty() {
            entry.providers.iter().collect()
        } else {
            providers
        };
        if providers.is_empty() {
            return None;
        }
        let matched = providers
            .iter()
            .find(|p| p.provider_id == active_provider)
            .copied()
            .unwrap_or(providers[0]);
        let opts: Vec<Value> = providers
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

    /// Builds a synthetic ACP `"account"` select config option (`category: "model_config"`).
    ///
    /// Emits T3/native profiles when targeting `"antigravity"`, or J-Code OAuth accounts when
    /// targeting `"claude"` (`auth.json`) or `"openai"` (`openai-auth.json`), never for API-key
    /// routes (`"anthropic-api"` / `"openai-api"`). For Claude/OpenAI with `>= 2` accounts, prepends
    /// `"auto"` (`Auto (<active>)` / `"Use J-Code active account & pool failover"`) when J-Code pool
    /// failover is enabled, or `"default"` (`Default (<active>)` / `"Use J-Code active account"`)
    /// when disabled/excluded.
    fn build_account_config_option(
        &self,
        active_model: &str,
        active_provider: &str,
    ) -> Option<Value> {
        let provider_lower = active_provider.to_ascii_lowercase();
        let model_lower = active_model.to_ascii_lowercase();
        let is_ag = provider_lower == "antigravity"
            || model_lower.starts_with("antigravity/")
            || model_lower.starts_with("antigravity:");
        if is_ag {
            let accounts = list_selectable_antigravity_accounts(&self.paths);
            if accounts.is_empty() {
                return None;
            }
            let current_value =
                find_account_choice_value(Some(&self.session_ag_account), &accounts);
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
            return Some(json!({
                "id": "account",
                "name": "Account",
                "description": "Select Google Antigravity account for this session",
                "category": "model_config",
                "type": "select",
                "currentValue": current_value,
                "options": opts
            }));
        }

        if provider_lower != "claude" && provider_lower != "openai" {
            return None;
        }
        if !self.compat.jcode_supports_oauth_account_pools() {
            return None;
        }
        let list = discover_jcode_oauth_accounts(&provider_lower, &self.paths.jcode_dir);
        if list.accounts.is_empty() {
            return None;
        }
        let pinned = self
            .selected_oauth_account_by_provider
            .get(&provider_lower)
            .filter(|lbl| list.accounts.iter().any(|acc| acc.label == **lbl))
            .cloned();

        let mut opts: Vec<Value> = Vec::with_capacity(list.accounts.len() + 1);
        let current_value = if list.accounts.len() >= 2 {
            let active_display = list
                .active_label
                .as_deref()
                .and_then(|al| {
                    list.accounts
                        .iter()
                        .find(|a| a.label == al)
                        .map(|a| a.name.as_str())
                })
                .or(list.active_label.as_deref())
                .unwrap_or(list.accounts[0].name.as_str());
            let pool_failover =
                is_jcode_oauth_pool_failover_enabled(&provider_lower, &self.paths.jcode_dir, &list);
            let (unpinned_value, unpinned_name, unpinned_desc) = if pool_failover {
                (
                    "auto",
                    format!("Auto ({active_display})"),
                    "Use J-Code active account & pool failover",
                )
            } else {
                (
                    "default",
                    format!("Default ({active_display})"),
                    "Use J-Code active account",
                )
            };
            opts.push(json!({
                "value": unpinned_value,
                "name": unpinned_name,
                "description": unpinned_desc
            }));
            for acc in &list.accounts {
                opts.push(json!({
                    "value": acc.label,
                    "name": acc.name,
                    "description": acc.description
                }));
            }
            pinned.unwrap_or_else(|| unpinned_value.to_string())
        } else {
            let acc = &list.accounts[0];
            opts.push(json!({
                "value": acc.label,
                "name": acc.name,
                "description": acc.description
            }));
            acc.label.clone()
        };

        let provider_title = if provider_lower == "claude" {
            "Claude"
        } else {
            "OpenAI"
        };
        Some(json!({
            "id": "account",
            "name": "Account",
            "description": format!("Select {provider_title} OAuth account for this session"),
            "category": "model_config",
            "type": "select",
            "currentValue": current_value,
            "options": opts
        }))
    }

    /// Rewrites `<provider>:<raw_model>` into `<oauth_method>@<label>:<raw_model>` when a J-Code
    /// OAuth account label is pinned for `provider_id`.
    fn apply_pinned_oauth_target(&self, provider_id: &str, target: String) -> String {
        if let Some(oauth_method) = jcode_oauth_method_for_provider(provider_id)
            && let Some(pinned_label) = self.selected_oauth_account_by_provider.get(provider_id)
            && !pinned_label.is_empty()
        {
            let raw_model = target
                .split_once(':')
                .map(|(_, rest)| rest)
                .unwrap_or(target.as_str());
            return format!("{oauth_method}@{pinned_label}:{raw_model}");
        }
        target
    }

    /// Builds a `configOptions` array locally when replying without a fresh J-Code response.
    ///
    /// Used after local `/ag`, `/provider`, `/clear`, `account` config changes, or suppressed
    /// `reasoning_effort` errors: refreshes `model`/`reasoning_effort` `currentValue` inside
    /// `last_rewritten_config_options` and re-injects current `provider` and `account` menus, or
    /// synthesizes minimal options if no prior `configOptions` have been cached.
    fn build_fallback_config_options(&self) -> Vec<Value> {
        let active_model = self
            .last_requested_exposed_id
            .as_deref()
            .unwrap_or(&self.current_exposed_model_id);
        let active_provider = self.current_provider_prefix();
        let provider_opt = self.build_provider_config_option(active_model, active_provider);
        let account_opt = self.build_account_config_option(active_model, active_provider);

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
                    if is_model_config_option(&obj) && !active_model.is_empty() {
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
                    } else if is_thought_config_option(&obj) && !self.current_effort.is_empty() {
                        let has_eff =
                            obj.get("options")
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
                    Value::Object(obj)
                })
                .collect();

            let mut out = Vec::new();
            let mut inserted_provider = false;
            for opt in model_base {
                let is_model = opt.as_object().is_some_and(is_model_config_option);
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

    /// Resolves a T3 model request into `(exposed_id, provider_id, jcode_target, route)`.
    ///
    /// Updates `last_requested_exposed_id`, `current_provider_prefix`, and (on catalog matches)
    /// `selected_provider_by_model`. Checks `"default"`, exact/lowercase `route_by_provider_and_raw`,
    /// `<provider>/<model>` or `<provider>:<model>` prefixes, `model_by_id`/`raw_bare_to_exposed`,
    /// and uncataloged provider-qualified fallbacks, applying any matching effort `variants` entry.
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

        // 1. `"default"` resolves to the first model of the highest-ranked provider in the catalog.
        if requested_value == "default" {
            entry = catalog.default_entry().cloned();
        }

        // 2. Exact or lowercase `<provider>:<raw>` / `<provider>/<raw>` route index lookup.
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

        // 2b. Explicit J-Code OAuth account target (`claude-oauth[@<label>]:<model>` or `openai-oauth[@<label>]:<model>`).
        if entry.is_none()
            && let Some((prov_id, opt_label, rest)) =
                parse_jcode_oauth_model_target(requested_value)
        {
            if forced_provider.is_none() {
                forced_provider = Some(prov_id.to_string());
            }
            match opt_label {
                Some(lbl) => {
                    self.selected_oauth_account_by_provider
                        .insert(prov_id.to_string(), lbl.to_string());
                }
                None => {
                    self.selected_oauth_account_by_provider.remove(prov_id);
                }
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

        // 3. Split `<provider>/<rest>` or `<provider>:<rest>` when the prefix is a known provider.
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

        // 4. Bare exposed ID, normalized merge key, or bare raw slug lookup.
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

        // 5. Pick the route (explicit provider > per-model sticky provider > primary route) and
        //    swap in any effort-specific variant slug when `variants` defines `effort`.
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
                let raw_target = r
                    .variants
                    .as_ref()
                    .filter(|_| !effort.is_empty())
                    .and_then(|v| v.get(effort))
                    .cloned()
                    .unwrap_or_else(|| r.jcode_target.clone());
                let target = self.apply_pinned_oauth_target(&r.provider_id, raw_target);
                self.last_requested_exposed_id = Some(ent.id.clone());
                self.current_provider_prefix = r.provider_id.clone();
                self.selected_provider_by_model
                    .insert(ent.id.clone(), r.provider_id.clone());
                return (ent.id, r.provider_id.clone(), target, Some(r));
            }
        }

        // 6. Uncataloged fallback: normalize explicit OAuth targets or `<provider>/<model>` to
        //    `<provider>:<model>`, pass `<provider>:<model>` through, or qualify bare strings.
        if let Some((prov_id, opt_label, rest)) = parse_jcode_oauth_model_target(requested_value) {
            self.last_requested_exposed_id = Some(rest.to_string());
            self.current_provider_prefix = prov_id.to_string();
            if let Some(lbl) = opt_label {
                self.selected_oauth_account_by_provider
                    .insert(prov_id.to_string(), lbl.to_string());
                return (
                    rest.to_string(),
                    prov_id.to_string(),
                    requested_value.to_string(),
                    None,
                );
            }
            self.selected_oauth_account_by_provider.remove(prov_id);
            let oauth_method = jcode_oauth_method_for_provider(prov_id).unwrap_or(prov_id);
            return (
                rest.to_string(),
                prov_id.to_string(),
                format!("{oauth_method}:{rest}"),
                None,
            );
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
                let target = self.apply_pinned_oauth_target(&pref, format!("{pref}:{rest}"));
                self.last_requested_exposed_id = Some(rest.to_string());
                self.current_provider_prefix = pref.clone();
                return (rest.to_string(), pref, target, None);
            }
        }
        if let Some(c_idx) = colon_idx
            && c_idx > 0
        {
            let pref = requested_value[..c_idx].to_ascii_lowercase();
            if catalog.provider_prefixes.contains(&pref) || registry.by_id.contains_key(&pref) {
                let rest = &requested_value[c_idx + 1..];
                let target = self.apply_pinned_oauth_target(&pref, requested_value.to_string());
                self.last_requested_exposed_id = Some(rest.to_string());
                self.current_provider_prefix = pref.clone();
                return (rest.to_string(), pref, target, None);
            }
        }

        let fallback_pref = forced_provider
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| self.current_provider_prefix().to_string());
        let target = self.apply_pinned_oauth_target(
            &fallback_pref,
            format!("{fallback_pref}:{requested_value}"),
        );
        self.last_requested_exposed_id = Some(requested_value.to_string());
        self.current_provider_prefix = fallback_pref.clone();
        (requested_value.to_string(), fallback_pref, target, None)
    }

    /// Convenience wrapper returning only the J-Code `<provider>:<model>` target for `requested_value`.
    fn resolve_target(&mut self, requested_value: &str) -> String {
        let eff = self.current_effort.clone();
        self.resolve_model_and_provider(requested_value, None, &eff)
            .2
    }

    /// Reverse-maps an outbound J-Code model string back to `(exposed_id, provider_id)` without mutating state.
    ///
    /// Handles `None`/empty strings, `"default"`, `<provider>:<raw>` routes, and bare model slugs,
    /// preserving sticky provider selections when multiple routes share one exposed model ID.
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

        if raw == "default"
            && let Some(entry) = catalog
                .model_by_id
                .get(&fallback_exposed)
                .or_else(|| catalog.default_entry())
        {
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

        if let Some((prov_id, _label, rest)) = parse_jcode_oauth_model_target(raw) {
            let prefixed = format!("{prov_id}:{rest}");
            if let Some(hit) = catalog
                .route_by_provider_and_raw
                .get(&prefixed)
                .or_else(|| {
                    catalog
                        .route_by_provider_and_raw
                        .get(&prefixed.to_ascii_lowercase())
                })
            {
                return (hit.exposed_id.clone(), hit.provider_id.clone());
            }
            let exposed_id = catalog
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
            return (exposed_id, prov_id.to_string());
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

    // -----------------------------------------------------------------------
    // Part 2: Outbound config-option / menu rewriting (`model`, `provider`, `account`, `reasoning_effort`)
    // -----------------------------------------------------------------------

    /// Rewrites J-Code's `configOptions` array into T3 Code's unified `model`, `provider`,
    /// `reasoning_effort`, and `account` controls.
    ///
    /// Maps the current raw model back to its exposed catalog ID, syncs `current_exposed_model_id` /
    /// `current_provider_prefix` / `current_effort`, detects effort-encoded Antigravity `variants`,
    /// strips upstream `account`/`provider` entries to prevent duplicates, normalizes labels and
    /// `thought_level` categories, bounds dropdowns to T3's `256`-model / `64`-choice caps, and
    /// caches the result in `last_rewritten_config_options`.
    fn rewrite_config_options(&mut self, config_options: &[Value]) -> Vec<Value> {
        // Resolve the active exposed model/provider from the incoming `model` config option.
        let raw_model_val = config_options
            .iter()
            .filter_map(|opt| opt.as_object())
            .find(|obj| is_model_config_option(obj))
            .and_then(|obj| obj.get("currentValue"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        // Sync pinned OAuth account only when `jcode` explicitly echoes `@<label>`; never clear
        // the proxy's pinned account when `jcode` echoes a bare resolved model name.
        if let Some((prov_id, Some(lbl), _)) = parse_jcode_oauth_model_target(raw_model_val) {
            self.selected_oauth_account_by_provider
                .insert(prov_id.to_string(), lbl.to_string());
        }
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
        let mut active_provider_for_config = mapped
            .as_ref()
            .map(|(_, p)| p.clone())
            .unwrap_or_else(|| self.current_provider_prefix().to_string());
        if !active_model_for_config.is_empty() {
            self.current_exposed_model_id = active_model_for_config.clone();
        }

        // Heal mismatched provider routes reported by `jcode` (e.g. `session/load` restoring
        // `opencode-go:gemini-4-hydrogen-medium` due to `JCODE_OPENROUTER_CACHE_NAMESPACE`
        // leaking into `provider_key` during session creation).
        if let Some(ent) = self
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
            && !ent.providers.is_empty()
            && !ent
                .providers
                .iter()
                .any(|p| p.provider_id == active_provider_for_config)
        {
            let preferred = self.selected_provider_by_model.get(&ent.id);
            if let Some(healed_prov) = preferred
                .and_then(|pm| ent.providers.iter().find(|p| p.provider_id == *pm))
                .or_else(|| ent.providers.first())
                .map(|p| p.provider_id.clone())
            {
                let ent_id = ent.id.clone();
                active_provider_for_config = healed_prov.clone();
                self.selected_provider_by_model
                    .insert(ent_id.clone(), healed_prov.clone());
                self.current_provider_prefix = healed_prov;
                if !self.active_session_id.is_empty() {
                    let sync_key = (self.active_session_id.clone(), ent_id.clone());
                    if self.last_healed_route_sync.as_ref() != Some(&sync_key) {
                        self.last_healed_route_sync = Some(sync_key);
                        let sid = self.active_session_id.clone();
                        self.queue_jcode_model_sync(&sid, &ent_id);
                    }
                }
            }
        }

        if !active_provider_for_config.is_empty() {
            self.current_provider_prefix = active_provider_for_config.clone();
        }

        // Check whether the selected route encodes reasoning effort as model-slug `variants`.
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
        let account_opt =
            self.build_account_config_option(&active_model_for_config, &active_provider_for_config);

        let mut rewritten_model_opt: Option<Value> = None;
        let mut other_options: Vec<Value> = Vec::new();
        let mut saw_reasoning = false;

        for opt in config_options {
            let Some(obj) = opt.as_object() else {
                continue;
            };
            let id = obj.get("id").and_then(|v| v.as_str()).unwrap_or("");
            // Drop any upstream `account`/`provider` selectors; the proxy builds canonical ones.
            if id == "account" || id == "provider" {
                continue;
            }
            if is_thought_config_option(obj) {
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

                let cur_eff_str = effective_cur.as_str().unwrap_or("");
                if uses_variant_effort && let Some(ref vm) = active_variant_map {
                    // Replace upstream effort choices with the route's sorted `variants` keys.
                    let mut keys: Vec<String> = vm.keys().cloned().collect();
                    keys.sort_by(|a, b| {
                        let ia = EFFORT_SORT_ORDER.iter().position(|x| *x == a).unwrap_or(99);
                        let ib = EFFORT_SORT_ORDER.iter().position(|x| *x == b).unwrap_or(99);
                        ia.cmp(&ib).then_with(|| a.cmp(b))
                    });
                    let mut next = obj.clone();
                    next.insert(
                        "category".to_string(),
                        Value::String("thought_level".to_string()),
                    );
                    next.insert("currentValue".to_string(), effective_cur.clone());
                    let opt_name = obj
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("Reasoning Effort");
                    next.insert(
                        "name".to_string(),
                        Value::String(to_title_case_label(opt_name)),
                    );
                    let opts: Vec<Value> = keys
                        .into_iter()
                        .map(|k| json!({ "value": k, "name": format_effort_label(&k, None) }))
                        .collect();
                    let max_choices = self.effective_max_option_choices();
                    next.insert(
                        "options".to_string(),
                        Value::Array(bound_select_options_for_t3(opts, cur_eff_str, max_choices)),
                    );
                    other_options.push(Value::Object(next));
                    continue;
                }

                if let Some(opts_arr) = obj
                    .get("options")
                    .and_then(|v| v.as_array())
                    .filter(|a| !a.is_empty())
                {
                    // Cache J-Code's native effort options so local snapshots retain valid choices.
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
                    next.insert(
                        "category".to_string(),
                        Value::String("thought_level".to_string()),
                    );
                    next.insert("currentValue".to_string(), effective_cur.clone());
                    let opt_name = obj
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("Reasoning Effort");
                    next.insert(
                        "name".to_string(),
                        Value::String(to_title_case_label(opt_name)),
                    );
                    let max_choices = self.effective_max_option_choices();
                    next.insert(
                        "options".to_string(),
                        Value::Array(bound_select_options_for_t3(
                            formatted_opts,
                            cur_eff_str,
                            max_choices,
                        )),
                    );
                    other_options.push(Value::Object(next));
                    continue;
                }

                let mut next = obj.clone();
                next.insert(
                    "category".to_string(),
                    Value::String("thought_level".to_string()),
                );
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

            if !is_model_config_option(obj) {
                // Title-case non-model option names/choices and cap dropdown length to 64.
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
                    let cur_val = obj
                        .get("currentValue")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    let max_choices = self.effective_max_option_choices();
                    next.insert(
                        "options".to_string(),
                        Value::Array(bound_select_options_for_t3(
                            mapped_opts,
                            cur_val,
                            max_choices,
                        )),
                    );
                    other_options.push(Value::Object(next));
                } else {
                    other_options.push(opt.clone());
                }
                continue;
            }

            // Rewrite the `model` selector using the deduplicated catalog bounded to 256 entries.
            if self.bundle.catalog.exposed_list.is_empty() {
                let mut next = obj.clone();
                next.insert(
                    "currentValue".to_string(),
                    Value::String(active_model_for_config.clone()),
                );
                rewritten_model_opt = Some(Value::Object(next));
                continue;
            }
            let use_sp = self.live_subproviders_enabled();
            let catalog_entries = self.catalog_exposed_entries();
            let mut options: Vec<Value> = catalog_entries
                .iter()
                .map(|e| {
                    let mut item = json!({ "value": e.id, "name": e.name });
                    if use_sp
                        && let Some(sp) = model_subprovider_label(e, &self.bundle.provider_registry)
                        && let Some(obj_m) = item.as_object_mut()
                    {
                        obj_m.insert("_meta".to_string(), json!({ "subProvider": sp }));
                    }
                    item
                })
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
            let max_models = self.effective_max_models();
            let bounded_opts = bound_models_for_t3_with_limit(
                options,
                "value",
                &active_model_for_config,
                max_models,
            );
            let mut next = obj.clone();
            next.insert(
                "currentValue".to_string(),
                Value::String(active_model_for_config.clone()),
            );
            next.insert("options".to_string(), Value::Array(bounded_opts));
            rewritten_model_opt = Some(Value::Object(next));
        }

        // Synthesize a `reasoning_effort` selector if J-Code omitted one for a variant-backed model.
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

        // Order final menu descriptors: `model`, `provider`, remaining options, then `account`.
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

    /// Rewrites an ACP `models` response block (`currentModelId` and `availableModels`).
    ///
    /// Reverse-maps `currentModelId` to its exposed catalog ID, populates `availableModels` from
    /// `bundle.catalog.exposed_list` with conditional `_meta` reasoning metadata (omitting static
    /// `_meta` on multi-provider models so T3 probes `Provider`/`Account`), ensures `mapped_current`
    /// is retained, and caps the list to `T3_ACP_MAX_MODELS` (`256`).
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

        let use_sp = self.live_subproviders_enabled();
        let catalog_entries = self.catalog_exposed_entries();
        let mut available_models: Vec<Value> = catalog_entries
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
                let mut meta_val = meta
                    .and_then(|m| serde_json::to_value(m).ok())
                    .unwrap_or_else(|| json!({}));
                if use_sp
                    && let Some(sp) = model_subprovider_label(entry, &self.bundle.provider_registry)
                    && let Some(m_obj) = meta_val.as_object_mut()
                {
                    m_obj.insert("subProvider".to_string(), Value::String(sp));
                }
                if meta_val.as_object().is_some_and(|m| !m.is_empty()) {
                    item.insert("_meta".to_string(), meta_val);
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

        let max_models = self.effective_max_models();
        let bounded_models = bound_models_for_t3_with_limit(
            available_models,
            "modelId",
            &mapped_current,
            max_models,
        );
        let mut next = models.clone();
        next.insert("currentModelId".to_string(), Value::String(mapped_current));
        next.insert("availableModels".to_string(), Value::Array(bounded_models));
        Value::Object(next)
    }

    /// Applies an inbound reasoning-effort change (`session/set_reasoning_effort` or `configId == "reasoning_effort"`).
    ///
    /// When the active model/provider encodes effort in model-slug `variants` (e.g. Antigravity
    /// thinking tiers) and `session_id` is non-empty, rewrites the call into a `model` selection
    /// (`session/set_config_option` with `configId: "model"`). Otherwise forwards the effort
    /// request and stores a `PendingReasoningReq` so unsupported-effort errors can be masked.
    fn apply_reasoning_effort_request(
        &mut self,
        msg: Value,
        val_str: &str,
        session_id: &str,
    ) -> Value {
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

            if let Some(target_val) = variant_target
                && !session_id.is_empty()
            {
                self.current_effort = eff;
                let mut next = msg;
                if let Some(obj_mut) = next.as_object_mut() {
                    obj_mut.insert(
                        "method".to_string(),
                        Value::String("session/set_config_option".to_string()),
                    );
                }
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
                        session_id: session_id.to_string(),
                        requested_value: eff,
                        prev_effort,
                    },
                );
            }
        }
        msg
    }

    // -----------------------------------------------------------------------
    // Part 3: Inbound ACP request rewriting (`session/*`, model/effort mapping)
    // -----------------------------------------------------------------------

    /// Adapts an inbound JSON-RPC request from T3 Code before forwarding it to `jcode acp`.
    ///
    /// Handles four request families:
    /// - `session/new` / `session/load` / `session/resume` / `session/fork`: captures MCP state
    ///   for `BridgeState`, records pending `cwd` for `new`/`fork`, and replaces `params.mcpServers`
    ///   with `[]` because J-Code rejects session-scoped MCP server arrays.
    /// - `session/prompt`: flushes `BridgeState` to disk so `mcp-bridge` / `agy-shim` see fresh
    ///   auth headers and `cwd`.
    /// - `session/set_config_option`: translates `provider` and Claude/OpenAI OAuth `account`
    ///   switches into `model` routes, delegates reasoning options to
    ///   `apply_reasoning_effort_request`, and resolves `model` IDs.
    /// - `session/set_reasoning_effort` / `session/set_model`: translates effort/model targets into
    ///   J-Code `<provider>:<model>` routing strings.
    fn transform_inbound(&mut self, msg: Value) -> Value {
        let Some(method) = msg.get("method").and_then(|v| v.as_str()) else {
            return msg;
        };
        let Some(params) = msg.get("params").and_then(|v| v.as_object()) else {
            return msg;
        };

        if method == "initialize" {
            self.compat.update_t3_from_client_info(params);
            self.client_supports_form_elicitation =
                client_supports_form_elicitation(&Value::Object(params.clone()));
            self.sync_t3_mcp_bridge_state();
            return msg;
        }

        if let Some(sid) = params
            .get("sessionId")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            && method != "session/close"
        {
            self.active_session_id = sid.to_string();
        }

        // Session lifecycle requests: persist T3 MCP bridge config & `cwd`, restore/reconcile
        // Antigravity account state on `load`/`resume`, then strip `mcpServers`.
        if matches!(
            method,
            "session/new" | "session/load" | "session/resume" | "session/fork"
        ) {
            self.capture_mcp_state_from_session_params(
                params,
                matches!(method, "session/new" | "session/fork"),
            );
            if matches!(method, "session/load" | "session/resume")
                && let Some(sid) = params
                    .get("sessionId")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
            {
                self.active_session_id = sid.to_string();
                self.restore_and_reconcile_antigravity_session(sid);
                if let Some(cwd) = params
                    .get("cwd")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        (!self.current_session_cwd.is_empty())
                            .then_some(self.current_session_cwd.as_str())
                    })
                {
                    self.session_cwd_by_session_id
                        .insert(sid.to_string(), cwd.to_string());
                }
                if let Some(id_key) = msg.get("id").and_then(json_id_key) {
                    self.pending_session_setup_sid_by_req_id
                        .insert(id_key, sid.to_string());
                }
            }
            // Remember the requested `cwd` by request ID until J-Code assigns `sessionId` in the reply,
            // and flag `new`/`load`/`resume`/`fork` replies for automatic `available_commands_update` sync
            // so workspace `$skills` are immediately visible without requiring a manual `/reload`.
            if matches!(
                method,
                "session/new" | "session/load" | "session/resume" | "session/fork"
            ) && let Some(id_key) = msg.get("id").and_then(json_id_key)
            {
                self.pending_commands_sync_req_ids.insert(id_key.clone());
                if let Some(cwd) = params
                    .get("cwd")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        (!self.current_session_cwd.is_empty())
                            .then_some(self.current_session_cwd.as_str())
                    })
                {
                    self.pending_session_new_cwd_by_req_id
                        .insert(id_key, cwd.to_string());
                }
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

        // Refresh `BridgeState` on each prompt in case headers or env changed mid-session.
        if method == "session/prompt" {
            self.sync_t3_mcp_bridge_state();
            self.schedule_quota_refresh(false);
        }

        // Translate `configOptions` mutations (`provider`, `reasoning_effort`, `model`) to J-Code targets.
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
                && let Some(val_str) = params
                    .get("value")
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
            {
                let session_id = params
                    .get("sessionId")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                return self.apply_reasoning_effort_request(msg, &val_str, &session_id);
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

            // Translate valid Claude/OpenAI OAuth `account` selections into `model` targets (`<method>@<label>:<model>` or `<method>:<model>`).
            if cfg_id == "account"
                && let Some(val_str) = params.get("value").and_then(|v| v.as_str())
            {
                let active_provider = self.current_provider_prefix().to_ascii_lowercase();
                if let Some(oauth_method) = jcode_oauth_method_for_provider(&active_provider) {
                    let raw_val = val_str.trim();
                    let active_exposed = self
                        .last_requested_exposed_id
                        .clone()
                        .unwrap_or_else(|| self.current_exposed_model_id.clone());
                    let eff = self.current_effort.clone();
                    let target = if raw_val.eq_ignore_ascii_case("default")
                        || raw_val.eq_ignore_ascii_case("auto")
                    {
                        self.selected_oauth_account_by_provider
                            .remove(&active_provider);
                        let (_, _, resolved_target, _) = self.resolve_model_and_provider(
                            &active_exposed,
                            Some(&active_provider),
                            &eff,
                        );
                        let raw_model = resolved_target
                            .split_once(':')
                            .map(|(_, rest)| rest)
                            .unwrap_or(resolved_target.as_str());
                        format!("{oauth_method}:{raw_model}")
                    } else {
                        let list =
                            discover_jcode_oauth_accounts(&active_provider, &self.paths.jcode_dir);
                        if let Some(matched) = list.accounts.iter().find(|acc| {
                            acc.label == raw_val
                                || acc.label.eq_ignore_ascii_case(raw_val)
                                || (!acc.email.is_empty()
                                    && acc.email.eq_ignore_ascii_case(raw_val))
                        }) {
                            self.selected_oauth_account_by_provider
                                .insert(active_provider.clone(), matched.label.clone());
                        }
                        let (_, _, resolved_target, _) = self.resolve_model_and_provider(
                            &active_exposed,
                            Some(&active_provider),
                            &eff,
                        );
                        resolved_target
                    };
                    let mut next = msg;
                    if let Some(p) = next.get_mut("params").and_then(|v| v.as_object_mut()) {
                        p.insert("configId".to_string(), Value::String("model".to_string()));
                        p.insert("value".to_string(), Value::String(target));
                    }
                    self.schedule_quota_refresh(true);
                    return next;
                }
            }
        }

        // Legacy/direct reasoning-effort setter (`session/set_reasoning_effort`).
        if method == "session/set_reasoning_effort"
            && let Some(val_str) = params
                .get("effort")
                .or_else(|| params.get("reasoningEffort"))
                .and_then(|v| v.as_str())
                .map(str::to_string)
        {
            let session_id = params
                .get("sessionId")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            return self.apply_reasoning_effort_request(msg, &val_str, &session_id);
        }

        // Legacy/direct model setter (`session/set_model`), preserving `modelId` vs `model` key name.
        if method == "session/set_model"
            && let Some(model_id) = params
                .get("modelId")
                .or_else(|| params.get("model"))
                .and_then(|v| v.as_str())
        {
            let has_model_id = params.contains_key("modelId");
            let target = self.resolve_target(model_id);
            let mut next = msg;
            if let Some(p) = next.get_mut("params").and_then(|v| v.as_object_mut()) {
                let key = if has_model_id { "modelId" } else { "model" };
                p.insert(key.to_string(), Value::String(target));
            }
            return next;
        }

        msg
    }

    /// Re-normalizes slash commands and workspace/global `$skill` entries and emits `available_commands_update`.
    ///
    /// Returns the emitted command descriptors (or an empty `Vec` when `session_id` is empty).
    fn emit_available_commands_update(
        &mut self,
        session_id: &str,
        session_cwd: &str,
    ) -> Vec<Value> {
        if session_id.is_empty() {
            return Vec::new();
        }
        let include_project_skills = !self.live_workspace_skills_enabled();
        let available = build_normalized_available_commands(
            Some(&self.last_raw_available_commands),
            &mut self.known_commands,
            session_cwd,
            &self.paths,
            self.experiments.any_enabled(),
            include_project_skills,
        );
        let sig = serde_json::to_string(&available).unwrap_or_default();
        self.last_emitted_commands_sig_by_session
            .insert(session_id.to_string(), sig);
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

    /// Re-scans commands and workspace/global `$skills` and emits `available_commands_update`
    /// only if the normalized list differs from what was last emitted for `session_id`.
    fn maybe_emit_available_commands_if_changed(&mut self, session_id: &str, session_cwd: &str) {
        if session_id.is_empty() {
            return;
        }
        let include_project_skills = !self.live_workspace_skills_enabled();
        let available = build_normalized_available_commands(
            Some(&self.last_raw_available_commands),
            &mut self.known_commands,
            session_cwd,
            &self.paths,
            self.experiments.any_enabled(),
            include_project_skills,
        );
        let sig = serde_json::to_string(&available).unwrap_or_default();
        if self.last_emitted_commands_sig_by_session.get(session_id) == Some(&sig) {
            return;
        }
        self.last_emitted_commands_sig_by_session
            .insert(session_id.to_string(), sig);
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
    }

    /// Formats the combined `<proxy_ver>+jcode.<jcode_ver>` string advertised in `agentInfo.version`.
    ///
    /// Strips a leading `'v'`/`'V'` before numeric versions, collapses whitespace with `'-'`, and
    /// avoids double-prefixing if `jcode_version` already starts with `<proxy_ver>+jcode.`.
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

    /// Adapts an outbound JSON-RPC response or notification from `jcode acp` before sending to T3 Code.
    ///
    /// Performs four outbound translations:
    /// - Remaps non-auth `-32000` (`JSONRPC_SERVER_ERROR`) errors (including quota/429 and invalid
    ///   option errors) to `-32602` or `-32603` so T3 Code does not prompt for re-authentication.
    /// - Correlates `session/new`/`session/fork` replies to `session_cwd_by_session_id`, formats
    ///   `agentInfo.version`, and enables `mcpCapabilities.http` / `mcpCapabilities.sse`.
    /// - Rewrites `configOptions` and `models` payloads inside RPC results, params, or `session/update`
    ///   events using the unified catalog.
    /// - Normalizes `available_commands_update` with built-in proxy commands and workspace `$skills`.
    fn transform_outbound(&mut self, mut msg: Value) -> Value {
        // Remap non-auth `-32000` errors so T3 Code treats only true auth errors as login prompts;
        // on true auth errors, attach `data.details` for T3 Code `v0.1.15+` `describeFailure`.
        if let Some(err_obj) = msg.get_mut("error").and_then(|v| v.as_object_mut())
            && err_obj.get("code").and_then(|v| v.as_i64()) == Some(JSONRPC_SERVER_ERROR)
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
                    JSONRPC_INVALID_PARAMS
                } else {
                    JSONRPC_INTERNAL_ERROR
                };
                err_obj.insert("code".to_string(), json!(remapped));
                return msg;
            }
            if !err_obj.contains_key("data") && !err_msg.is_empty() {
                let active_prov = self.current_provider_prefix();
                let details = if active_prov.is_empty()
                    || active_prov.eq_ignore_ascii_case("antigravity")
                {
                    "Run `jcode login` or `t3code-jcode-acp switch-ag` to sign in or select an active account."
                        .to_string()
                } else {
                    format!(
                        "Run `jcode login` to re-authenticate `{active_prov}`, or hide it with `t3code-jcode-acp config --exclude-provider {active_prov}`."
                    )
                };
                err_obj.insert("data".to_string(), json!({ "details": details }));
                return msg;
            }
        }

        // Rewrite `result` payloads (`initialize`, `session/new|load|resume|fork`, `session/set_*`).
        if let Some(res_obj) = msg.get("result").and_then(|v| v.as_object()).cloned() {
            let id_key = msg.get("id").and_then(json_id_key);
            let setup_sid = res_obj
                .get("sessionId")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| {
                    id_key
                        .as_ref()
                        .and_then(|k| self.pending_session_setup_sid_by_req_id.remove(k))
                });
            if let Some(sid) = setup_sid.as_deref() {
                self.active_session_id = sid.to_string();
                let mut should_sync_commands = false;
                if let Some(ref key) = id_key {
                    if let Some(pending_cwd) = self.pending_session_new_cwd_by_req_id.remove(key) {
                        self.session_cwd_by_session_id
                            .insert(sid.to_string(), pending_cwd);
                    }
                    should_sync_commands = self.pending_commands_sync_req_ids.remove(key);
                }
                self.persist_session_antigravity_account(sid);
                if should_sync_commands {
                    self.pending_commands_sync_session = Some(sid.to_string());
                }
            }

            let mut next_result = res_obj.clone();
            let mut changed = false;

            if let Some(info) = res_obj.get("agentInfo").and_then(|v| v.as_object()) {
                let mut next_info = info.clone();
                let ver = info.get("version").and_then(|v| v.as_str());
                if let Some(v) = ver {
                    self.compat.update_jcode_from_agent_info(v);
                }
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

        // Rewrite outbound notification `params` (`configOptions` or `session/update` payloads).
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
                    let sid_str = params
                        .get("sessionId")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    let session_cwd = (!sid_str.is_empty())
                        .then(|| self.session_cwd_by_session_id.get(sid_str))
                        .flatten()
                        .cloned()
                        .unwrap_or_else(|| self.current_session_cwd.clone());
                    self.last_raw_available_commands = raw_cmds.clone();
                    let include_project_skills = !self.live_workspace_skills_enabled();
                    let available = build_normalized_available_commands(
                        Some(&self.last_raw_available_commands),
                        &mut self.known_commands,
                        &session_cwd,
                        &self.paths,
                        self.experiments.any_enabled(),
                        include_project_skills,
                    );
                    if !sid_str.is_empty() && !session_cwd.is_empty() {
                        let sig = serde_json::to_string(&available).unwrap_or_default();
                        self.last_emitted_commands_sig_by_session
                            .insert(sid_str.to_string(), sig);
                    }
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

    /// Persists `self.session_ag_account` for `session_id` under `<jcode_dir>/ag-session-accounts/`.
    fn persist_session_antigravity_account(&self, session_id: &str) {
        if !session_id.is_empty() && self.session_ag_account.has_identity() {
            let _ = write_session_antigravity_account(
                &self.paths.jcode_dir,
                session_id,
                &self.session_ag_account,
            );
        }
    }

    /// Restores the Antigravity account previously bound to `session_id` on `session/load` / `session/resume`
    /// and prunes any mismatched `antigravity-acp-sessions/*.json` mappings before a prompt runs.
    ///
    /// In isolated mode without an explicit `T3CODE_JCODE_AG_PROFILE_HASH` / `JCODE_AG_PROFILE_HASH`
    /// override, restores either the durable per-session account file or (for legacy sessions) the
    /// T3 profile directory that owns the mapped Antigravity conversation `.db`, keeping global
    /// `~/.jcode/ag-active.json` untouched for other threads.
    fn restore_and_reconcile_antigravity_session(&mut self, session_id: &str) {
        if session_id.is_empty() {
            return;
        }
        let has_env_pin =
            env_with_fallback("T3CODE_JCODE_AG_PROFILE_HASH", "JCODE_AG_PROFILE_HASH").is_some();
        if self.isolated_socket_enabled
            && !has_env_pin
            && let Some(restored) =
                resolve_stored_session_antigravity_account(&self.paths, session_id)
            && restored.has_identity()
        {
            if !self.session_ag_account.is_same(&restored) {
                self.session_ag_account = restored;
                let _ = write_account_state_file(
                    &self.ag_instance_state_path,
                    &self.session_ag_account,
                );
            }
            self.persist_session_antigravity_account(session_id);
        }

        let _ = prune_mismatched_antigravity_session_mappings(
            &self.paths,
            session_id,
            &self.session_ag_account,
        );
    }

    /// Terminates `agy`/`agy-shim` child processes parented to `self.daemon_pid` so J-Code respawns
    /// `agy` cleanly on the next turn.
    fn kill_daemon_agy_children(&self) {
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

    /// Invalidates cached Antigravity ACP sessions and kills stale `agy` children after an account switch.
    ///
    /// Marks `session_id` in `pending_ag_runtime_respawn_sessions` (enabling one broken-pipe retry on
    /// the next prompt), deletes matching `antigravity-acp-sessions/*.json` files whose
    /// `scope.appSessionId` equals `session_id`, and terminates `agy`/`agy-shim` child processes
    /// parented to `self.daemon_pid` so J-Code respawns `agy` under the newly selected profile.
    fn reset_antigravity_runtime_for_switch(&mut self, session_id: &str) {
        if !session_id.is_empty() {
            self.pending_ag_runtime_respawn_sessions
                .insert(session_id.to_string());
            let _ = delete_antigravity_session_mappings(&self.paths.jcode_dir, session_id);
        }
        self.kill_daemon_agy_children();
    }

    /// Checks before a `session/prompt` whether an external process switched the Antigravity account
    /// or left a cross-profile `antigravity-acp-sessions/*.json` mapping behind.
    ///
    /// If `read_active_ag_account` differs in identity from `self.session_ag_account`, resets the
    /// Antigravity runtime for `session_id`, emits an inline notice chunk into the chat stream, and
    /// updates `self.session_ag_account`. Also prunes mismatched session mappings for the active
    /// Antigravity profile so J-Code does not fail with `-32002 Session not found`.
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
            self.persist_session_antigravity_account(session_id);
        }
        if self
            .current_provider_prefix()
            .eq_ignore_ascii_case("antigravity")
            && prune_mismatched_antigravity_session_mappings(
                &self.paths,
                session_id,
                &self.session_ag_account,
            ) > 0
        {
            self.pending_ag_runtime_respawn_sessions
                .insert(session_id.to_string());
            self.kill_daemon_agy_children();
        }
    }

    /// Reconciles active model/provider state with the current catalog and builds a `configOptions` snapshot.
    ///
    /// Falls back to the catalog's default model (first model of the highest-ranked provider) if the previous model disappeared after a
    /// `/provider` or `/clear` catalog reload, refreshes bounded `model` choices, and updates
    /// `last_rewritten_config_options`.
    fn build_config_options_snapshot(&mut self) -> Vec<Value> {
        let prev_model = self
            .last_requested_exposed_id
            .clone()
            .unwrap_or_else(|| self.current_exposed_model_id.clone());
        let visible_entries = self.visible_exposed_entries();
        let matched = visible_entries
            .iter()
            .find(|e| e.id == prev_model || e.id.eq_ignore_ascii_case(&prev_model))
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
        } else if let Some(fallback_entry) = pick_account_fallback_entry(
            &visible_entries,
            &prev_model,
            &self.current_provider_prefix,
            self.bundle.catalog.default_model_id.as_deref(),
        ) {
            if !fallback_entry
                .providers
                .iter()
                .any(|p| p.provider_id == self.current_provider_prefix)
            {
                self.current_provider_prefix = fallback_entry.primary_provider.clone();
            }
            self.last_requested_exposed_id = Some(fallback_entry.id.clone());
            fallback_entry.id.clone()
        } else {
            prev_model
        };
        self.current_exposed_model_id = active_model.clone();

        let use_sp = self.live_subproviders_enabled();
        let max_models = self.effective_max_models();
        let catalog_entries = self.catalog_exposed_entries();
        let model_options: Vec<Value> = bound_models_for_t3_with_limit(
            catalog_entries
                .iter()
                .map(|e| {
                    let mut item = json!({ "value": e.id, "name": e.name });
                    if use_sp
                        && let Some(sp) = model_subprovider_label(e, &self.bundle.provider_registry)
                        && let Some(obj_m) = item.as_object_mut()
                    {
                        obj_m.insert("_meta".to_string(), json!({ "subProvider": sp }));
                    }
                    item
                })
                .collect(),
            "value",
            &active_model,
            max_models,
        );
        let base: Vec<Value> = self
            .build_fallback_config_options()
            .into_iter()
            .map(|opt| {
                if opt.as_object().is_some_and(is_model_config_option) && !model_options.is_empty()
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

    /// Emits a `session/update` `config_option_update` notification for `session_id` if non-empty.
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

    // -----------------------------------------------------------------------
    // Part 5: Local `account` / `provider` switching (`config_option_update`)
    // -----------------------------------------------------------------------

    /// Handles `session/set_config_option` for `"provider"` (validation) and `"account"`
    /// (Claude/OpenAI OAuth validation or Antigravity local switch).
    ///
    /// Returns `true` when the proxy consumed the request and sent the JSON-RPC response directly;
    /// returns `false` to let `transform_inbound` rewrite and forward the message to `jcode acp`:
    /// - `"provider"`: validates that the requested provider supports the active model and replies
    ///   with JSON-RPC `-32602` if invalid or empty; otherwise returns `false` so `transform_inbound`
    ///   rewrites it into a `model` switch (`<provider>:<model>`).
    /// - `"account"` (`claude` / `openai`): validates `"default"` or `"auto"` or a saved account
    ///   label/email against `discover_jcode_oauth_accounts` (`-32602` if invalid) and returns
    ///   `false` so `transform_inbound` rewrites it into `claude-oauth[@<label>]:<model>` or
    ///   `openai-oauth...`. The unpinned menu advertises `"auto"` when J-Code pool failover is
    ///   enabled or `"default"` when disabled/excluded.
    /// - `"account"` (`antigravity`): matches the requested Antigravity account by value, alias,
    ///   hash, or email, updates `ag_instance_state_path` (plus `antigravity_oauth.json` and
    ///   `ag_active_path` only when `agy_shim_path` does not exist), resets the Antigravity runtime
    ///   if the identity changed, replies with updated `configOptions`, and emits a
    ///   `config_option_update` notification.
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

        // Validate `provider` locally; valid selections pass through to `transform_inbound`.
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

        // Claude/OpenAI J-Code OAuth accounts: validate locally, then return `false` so
        // `transform_inbound` rewrites into `model = claude-oauth@<label>:<model>` / `openai-oauth@...`.
        let active_provider = self.current_provider_prefix().to_ascii_lowercase();
        if jcode_oauth_method_for_provider(&active_provider).is_some() {
            let raw_val = params
                .get("value")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("");
            let list = discover_jcode_oauth_accounts(&active_provider, &self.paths.jcode_dir);
            let is_default = !list.accounts.is_empty()
                && (raw_val.eq_ignore_ascii_case("default")
                    || raw_val.eq_ignore_ascii_case("auto"));
            let matched = !raw_val.is_empty()
                && list.accounts.iter().any(|acc| {
                    acc.label == raw_val
                        || acc.label.eq_ignore_ascii_case(raw_val)
                        || (!acc.email.is_empty() && acc.email.eq_ignore_ascii_case(raw_val))
                });
            if list.accounts.is_empty() || (!is_default && !matched) {
                let avail = if list.accounts.is_empty() {
                    "none".to_string()
                } else {
                    let mut vals = Vec::new();
                    if list.accounts.len() >= 2 {
                        let unpinned = if is_jcode_oauth_pool_failover_enabled(
                            &active_provider,
                            &self.paths.jcode_dir,
                            &list,
                        ) {
                            "auto"
                        } else {
                            "default"
                        };
                        vals.push(unpinned.to_string());
                    }
                    vals.extend(list.accounts.iter().map(|a| a.label.clone()));
                    vals.join(", ")
                };
                let provider_title = if active_provider == "claude" {
                    "Claude"
                } else {
                    "OpenAI"
                };
                self.emit_json(&json!({
                    "jsonrpc": "2.0",
                    "id": msg_id,
                    "error": {
                        "code": JSONRPC_INVALID_PARAMS,
                        "message": format!("Unknown {provider_title} account \"{raw_val}\". Available: {avail}")
                    }
                }));
                return true;
            }
            return false;
        }

        // Match the requested Antigravity account across value, alias, hash, and email.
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
        let accounts = list_selectable_antigravity_accounts(&self.paths);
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

        // Persist per-instance state; also update legacy OAuth/global files when `agy-shim` is absent.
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

        // Reset cached Antigravity runtime sessions when switching identities, persist per-session
        // binding, prune any cross-profile mappings even if the selection matched, then notify T3 Code.
        self.session_ag_account = next_state;
        self.persist_session_antigravity_account(&session_id);
        if changed && !session_id.is_empty() {
            self.reset_antigravity_runtime_for_switch(&session_id);
        } else if !session_id.is_empty()
            && prune_mismatched_antigravity_session_mappings(
                &self.paths,
                &session_id,
                &self.session_ag_account,
            ) > 0
        {
            self.pending_ag_runtime_respawn_sessions
                .insert(session_id.clone());
            self.kill_daemon_agy_children();
        }

        let prev_model = self.current_exposed_model_id.clone();
        let config_options = self.build_config_options_snapshot();
        if !self.current_exposed_model_id.is_empty() && self.current_exposed_model_id != prev_model
        {
            let next_model = self.current_exposed_model_id.clone();
            self.queue_jcode_model_sync(&session_id, &next_model);
        }
        self.sync_antigravity_quota_cache_now();
        self.schedule_quota_refresh(true);
        self.emit_json(&json!({
            "jsonrpc": "2.0",
            "id": msg_id,
            "result": { "configOptions": config_options }
        }));
        if !session_id.is_empty() {
            self.emit_json(&json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": session_id,
                    "update": {
                        "sessionUpdate": "config_option_update",
                        "configOptions": self.last_rewritten_config_options
                    }
                }
            }));
        }
        true
    }

    /// Runs `self.paths.jcode_bin` synchronously with `self.jcode_cli_env` and null stdin.
    ///
    /// Returns trimmed UTF-8 stdout on exit status `0`; on non-zero exit returns trimmed stdout if
    /// non-empty, otherwise trimmed stderr, or a formatted fallback error string.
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

    /// Formats the `/provider` overview showing `acp-config.json` settings, model counts, and auth status.
    ///
    /// Queries `jcode auth status --json --no-update` best-effort to annotate each provider row with
    /// its active `auth_kind`, then appends subcommand usage syntax.
    fn format_provider_summary_lines(&self) -> String {
        let cfg = read_acp_config(&self.paths.jcode_dir);
        /// Deserialization wrapper for `jcode auth status --json --no-update` output.
        #[derive(Deserialize)]
        struct AuthStatusResp {
            /// Per-provider authentication summaries reported by J-Code.
            providers: Option<Vec<AuthProvEntry>>,
        }
        /// Single provider authentication record parsed from `jcode auth status --json`.
        #[derive(Deserialize)]
        struct AuthProvEntry {
            /// Provider identifier matched case-insensitively against catalog provider IDs.
            id: Option<String>,
            /// Human-readable auth method summary (e.g., OAuth vs API key).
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
        lines.push("Usage: /provider enable <id> | disable <id> | only <ids> | reset".to_string());
        lines.join("\n")
    }

    // -----------------------------------------------------------------------
    // Part 4: Local slash commands & leading-space escape
    // -----------------------------------------------------------------------

    /// Intercepts local slash commands inside `session/prompt` without calling J-Code's LLM.
    ///
    /// Handles `/ag`, `/usage`, `/auth`, `/doctor`, `/mcp`, `/version`, `/tokens`, `/close`,
    /// `/status`, `/help`, `/reload`, `/clear`, `/skills`, and `/provider`. Messages starting with
    /// whitespace before `'/'` (such as `" /cmd"`) bypass interception via J-Code's leading-space
    /// escape.
    ///
    /// Return values:
    /// - `None`: not a local slash command (or escaped with leading whitespace); forward normally.
    /// - `Some(false)`: handled locally, emitted reply + `stopReason: "end_turn"`, keep proxy running.
    /// - `Some(true)`: `/close` handled locally; caller should drop child stdin and shut down.
    async fn handle_local_slash_command(&mut self, msg: &Value) -> Option<bool> {
        if msg.get("method").and_then(|v| v.as_str()) != Some("session/prompt") {
            return None;
        }
        let params = msg.get("params")?.as_object()?;
        let raw_text = params
            .get("prompt")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter(|b| b.get("type").and_then(|v| v.as_str()) == Some("text"))
                    .filter_map(|b| b.get("text").and_then(|v| v.as_str()))
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default();
        // Ref: refs/jcode/master/src/cli/acp.rs (leading-space escape: `" /cmd"` sends literal prompt text)
        if raw_text.starts_with(char::is_whitespace) && raw_text.trim_start().starts_with('/') {
            return None;
        }
        let text = raw_text.trim().to_string();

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
        let is_experiments = matches_cmd("/experiments");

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
            || is_provider
            || is_experiments)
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

        // `/close` acknowledges the turn immediately and signals the main loop to shut down.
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
        let mut raw_markdown_output = false;

        // Dispatch each slash command locally and format plain/codeblock output for T3 chat.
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
            let mut status_lines = vec![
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
            ];
            if self.experiments.any_enabled() {
                let tags = self.experiments.active_feature_tags();
                let live = if self.live_patched_caps.is_empty() {
                    "proxy-only / awaiting T3 restart"
                } else {
                    "live-patched"
                };
                status_lines.push(format!("Experiments:    {} ({live})", tags.join(", ")));
            }
            status_lines.push(format!("Workspace:      {ws}"));
            status_lines.push(format!(
                "Skills:         {} project · {} total discovered",
                project_skills.len(),
                total_skills.len()
            ));
            output = status_lines.join("\n");
        } else if is_help {
            let mut all_slash = vec![ag_command(), usage_command()];
            all_slash.extend(extra_slash_commands());
            if self.experiments.any_enabled() {
                all_slash.push(experiments_command());
            }
            let mut lines = vec!["J-Code Slash Commands (/):".to_string()];
            for c in all_slash {
                lines.push(format!("  /{:<10} {}", c.name, c.description));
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
            let cleared_files: Vec<String> = clear_model_caches(&self.paths)
                .into_iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect();
            maybe_background_refresh_models_dev_for_t3(
                &self.bundle.acp_config,
                &self.paths.jcode_dir,
                &self.paths.t3_dir,
            );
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
            // Mutate `acp-config.json`, reload the catalog if changed, and push `config_option_update`.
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
                        enabled_providers: Some(Vec::new()),
                        disabled_providers: Some(Vec::new()),
                        provider_order: Some(Vec::new()),
                        models_dev_sync: None,
                        ..AcpConfigPatch::default()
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
        } else if is_experiments {
            let raw_arg = text.strip_prefix("/experiments").unwrap_or("").trim();
            let parts: Vec<&str> = raw_arg.split_whitespace().collect();
            let sub = parts
                .first()
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_else(|| "status".to_string());
            let rest = if parts.len() > 1 {
                parts[1..].join(",")
            } else {
                String::new()
            };
            if (sub == "enable" || sub == "disable") && !rest.is_empty() {
                let spec = if sub == "disable" {
                    rest.split(',')
                        .map(|t| format!("no-{}", t.trim().trim_start_matches("no-")))
                        .collect::<Vec<_>>()
                        .join(",")
                } else {
                    rest
                };
                let mut exp = read_acp_config(&self.paths.jcode_dir).experiments;
                match exp.apply_spec(&spec) {
                    Ok(()) => {
                        let _ = update_acp_config(
                            AcpConfigPatch {
                                experiments: Some(exp),
                                ..AcpConfigPatch::default()
                            },
                            &self.paths.jcode_dir,
                        );
                        self.experiments = resolve_effective_experiments(
                            &read_acp_config(&self.paths.jcode_dir),
                            None,
                        );
                        output = format!(
                            "Updated experiments ({}). Run `t3code-jcode-acp experiments apply` or restart T3 Code if server.asar changed.",
                            self.experiments.active_feature_tags().join(", ")
                        );
                    }
                    Err(err) => {
                        output = format!("Error: {err}");
                    }
                }
            } else {
                let report = inspect_t3_patch(
                    self.experiments.t3_resources_dir.as_deref(),
                    &self.experiments,
                );
                let live = if self.live_patched_caps.is_empty() {
                    "not loaded (unpatched T3 process)".to_string()
                } else {
                    format!("active [{}]", self.live_patched_caps.join(", "))
                };
                output = format!(
                    "subagents:     {}\nsubProviders:  {}\nacpLimits:     {}\nmcpExposure:   {}\nquota:         {}\nupdates:       {}\nautoPatch:     {}\nautoRestart:   {}\nLive T3:       {}\nT3 server.asar: {}\n\nUsage: /experiments [status | enable <flag|all> | disable <flag|all>]",
                    if self.experiments.subagents {
                        "on"
                    } else {
                        "off"
                    },
                    if self.experiments.sub_providers {
                        "on"
                    } else {
                        "off"
                    },
                    if self.experiments.acp_limits {
                        "on"
                    } else {
                        "off"
                    },
                    if self.experiments.mcp_exposure {
                        "on"
                    } else {
                        "off"
                    },
                    if self.experiments.quota { "on" } else { "off" },
                    if self.experiments.provider_updates {
                        "on"
                    } else {
                        "off"
                    },
                    if self.experiments.auto_patch {
                        "on"
                    } else {
                        "off"
                    },
                    if self.experiments.auto_restart {
                        "on"
                    } else {
                        "off"
                    },
                    live,
                    format_patch_state(&report.state),
                );
            }
        } else if is_tokens {
            let arg = text
                .strip_prefix("/tokens")
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let mut cfg = read_tokens_config(&self.tokens_config_path);
            let usage = "Usage: /tokens on | off | status | preview | context | delta | minimal | billing | legacy";
            if arg.is_empty() || arg == "status" {
                output = format!(
                    "Turn token footer: {} (style: {}, saved globally for all chats)\n{usage}",
                    if cfg.footer { "ON" } else { "OFF" },
                    cfg.style.as_str()
                );
            } else if arg == "preview" || arg == "styles" {
                let mut rendered_html = false;
                if let Some(bridge_state) = self.build_t3_bridge_state()
                    && !bridge_state.endpoint.trim().is_empty()
                {
                    let html = preview_footers_html(cfg.style);
                    let render_args = json!({
                        "title": "Turn Footer Comparison Preview",
                        "height": 720,
                        "html": html
                    });
                    if let Ok(result) =
                        call_t3_mcp_tool(&bridge_state, "html_render", render_args.clone(), 10_000)
                            .await
                        && mcp_result_has_html_render(&result)
                    {
                        let tool_call_id = format!(
                            "t3code-jcode-tokens-preview-{}",
                            Utc::now().timestamp_millis()
                        );
                        self.emit_json(&json!({
                            "jsonrpc": "2.0",
                            "method": "session/update",
                            "params": {
                                "sessionId": session_id,
                                "update": {
                                    "sessionUpdate": "tool_call",
                                    "toolCallId": tool_call_id,
                                    "title": "Turn Footer Comparison Preview",
                                    "kind": "other",
                                    "status": "completed",
                                    "_meta": { "is_mcp_tool_call": true },
                                    "rawInput": {
                                        "server": "t3-code",
                                        "tool": "html_render",
                                        "arguments": render_args
                                    },
                                    "rawOutput": result
                                }
                            }
                        }));
                        rendered_html = true;
                    }
                }
                if rendered_html {
                    raw_markdown_output = true;
                    output = format!(
                        "Active footer style: `{}` (global for all chats) — switch with `/tokens <style>` (`context`, `delta`, `minimal`, `billing`, `legacy`).",
                        cfg.style.as_str()
                    );
                } else {
                    output = preview_footers(cfg.style);
                }
            } else if let Some(style) = FooterStyle::parse(&arg) {
                cfg.style = style;
                cfg.footer = true;
                match write_tokens_config(&self.tokens_config_path, &cfg) {
                    Ok(()) => {
                        output = format!(
                            "Turn token footer: ON (style: {}, saved globally for all chats)\n{}",
                            style.as_str(),
                            preview_footers(style)
                                .lines()
                                .find(|l| l.contains(&format!("`{}`", style.as_str())))
                                .unwrap_or_default()
                        );
                    }
                    Err(err) => {
                        output = format!(
                            "Failed to save `/tokens` preference to {}: {err}",
                            self.tokens_config_path.display()
                        );
                    }
                }
            } else if arg == "on" || arg == "enable" {
                cfg.footer = true;
                output = match write_tokens_config(&self.tokens_config_path, &cfg) {
                    Ok(()) => format!(
                        "Turn token footer: ON (style: {}, saved globally for all chats)",
                        cfg.style.as_str()
                    ),
                    Err(err) => format!(
                        "Failed to save `/tokens` preference to {}: {err}",
                        self.tokens_config_path.display()
                    ),
                };
            } else if arg == "off" || arg == "disable" {
                cfg.footer = false;
                output = match write_tokens_config(&self.tokens_config_path, &cfg) {
                    Ok(()) => "Turn token footer: OFF (saved globally for all chats)".to_string(),
                    Err(err) => format!(
                        "Failed to save `/tokens` preference to {}: {err}",
                        self.tokens_config_path.display()
                    ),
                };
            } else {
                output = usage.to_string();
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
                format!(
                    "t3code-jcode-acp v{}\n{res}\nT3 Code: {}\nJ-Code compat: {}",
                    package_version(),
                    self.compat.format_t3_label(),
                    self.compat.format_jcode_label()
                )
            } else {
                res
            };
        } else if is_ag {
            // Run manual `switch-ag` logic and reset stale Antigravity sessions whenever the
            // active account identity changes.
            let raw_arg = text.strip_prefix("/ag").unwrap_or("").trim();
            let raw_arg = if raw_arg.is_empty() { "list" } else { raw_arg };
            let parts: Vec<String> = raw_arg.split_whitespace().map(str::to_string).collect();
            let before = self.read_active_ag_account();
            let global_before = read_account_state_file(&self.ag_active_path);
            let (code, stdout, stderr) =
                execute_switch_ag(&parts, &self.paths, Some(&self.ag_instance_state_path)).await;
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

            let global_after = read_account_state_file(&self.ag_active_path);
            let global_changed = match (&global_before, &global_after) {
                (Some(gb), Some(ga)) => !gb.is_same(ga) || gb.updated_at != ga.updated_at,
                (None, Some(_)) => true,
                _ => false,
            };
            if code == 0
                && global_changed
                && let Some(ref next_global) = global_after
                && next_global.has_identity()
            {
                self.session_ag_account = next_global.clone();
                if self.isolated_socket_enabled {
                    let _ = write_account_state_file(&self.ag_instance_state_path, next_global);
                }
                self.persist_session_antigravity_account(&session_id);
                if !before.is_same(next_global) {
                    let prev_model = self.current_exposed_model_id.clone();
                    self.reset_antigravity_runtime_for_switch(&session_id);
                    self.sync_antigravity_quota_cache_now();
                    self.emit_config_options_update(&session_id);
                    if !self.current_exposed_model_id.is_empty()
                        && self.current_exposed_model_id != prev_model
                    {
                        let next_model = self.current_exposed_model_id.clone();
                        self.queue_jcode_model_sync(&session_id, &next_model);
                    }
                    self.schedule_quota_refresh(true);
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
                    let ae = if next_global.email.is_empty() {
                        String::new()
                    } else {
                        format!(" ({})", next_global.email)
                    };
                    header = format!(
                        "🔄 **Switched Antigravity:** {from_label}`{}`{ae} · **New Antigravity session**\n\n",
                        next_global.alias
                    );
                }
            }
        } else if is_usage {
            self.schedule_quota_refresh(true);
            // Aggregate Antigravity `limits` (via `switch-ag`) and/or `jcode usage --no-update`
            // (with inverted `% left` progress bars split by provider heading groups).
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

                        /// Single provider section parsed from `jcode usage --no-update` (`<Title>\n---`).
                        struct Group {
                            /// Heading title on the line immediately above the `---` underline.
                            title: String,
                            /// Paragraph blocks belonging to this provider section (`[0]` holds heading).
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
                            if groups.is_empty() {
                                let fallback_txt = normalized.trim();
                                if !fallback_txt.is_empty() {
                                    parts.push(fallback_txt.to_string());
                                }
                            } else {
                                let other: Vec<String> = groups
                                    .into_iter()
                                    .filter(|g| !g.title.eq_ignore_ascii_case("antigravity"))
                                    .map(|g| g.blocks.join("\n\n"))
                                    .collect();
                                if !other.is_empty() {
                                    parts.push(other.join("\n\n"));
                                }
                            }
                        } else {
                            let matched_groups: Vec<Group> = groups
                                .into_iter()
                                .filter(|g| {
                                    matches_usage_heading(
                                        &g.title,
                                        &target_provider,
                                        &self.bundle.provider_registry,
                                    )
                                })
                                .collect();
                            let scoped: Vec<String> = if let Some(pinned) = self
                                .selected_oauth_account_by_provider
                                .get(&target_provider)
                            {
                                let by_acc: Vec<String> = matched_groups
                                    .iter()
                                    .filter(|g| {
                                        crate::core::quota::heading_matches_selected_oauth_account(
                                            &g.title, pinned,
                                        )
                                    })
                                    .map(|g| g.blocks.join("\n\n"))
                                    .collect();
                                if by_acc.is_empty() {
                                    matched_groups
                                        .into_iter()
                                        .map(|g| g.blocks.join("\n\n"))
                                        .collect()
                                } else {
                                    by_acc
                                }
                            } else {
                                matched_groups
                                    .into_iter()
                                    .map(|g| g.blocks.join("\n\n"))
                                    .collect()
                            };
                            if !scoped.is_empty() {
                                parts.push(scoped.join("\n\n"));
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

        if raw_markdown_output {
            self.emit_chat_chunk(&session_id, &format!("{header}{output}"));
        } else {
            self.emit_chat_chunk(&session_id, &format!("{header}```\n{output}\n```"));
        }
        self.emit_json(&json!({
            "jsonrpc": "2.0",
            "id": msg_id,
            "result": { "stopReason": "end_turn" }
        }));
        Some(false)
    }
}

// ---------------------------------------------------------------------------
// Part 7: Main Tokio `select!` loop & isolated daemon startup
// ---------------------------------------------------------------------------

/// Returns `true` when proxy startup should run unpatched-T3 experiment actions
/// (auto-restart, auto-patch, or the one-time Ask UI). Requires explicit CLI `--experiment`
/// or `T3CODE_JCODE_EXPERIMENTS` / `JCODE_EXPERIMENTS` opt-in so stale `acp-config.json`
/// flags never silently patch or restart T3 Code after `--experiment` is removed.
fn should_handle_unpatched_experiments_on_boot(
    experiments: &EffectiveExperiments,
    live_patched_caps: &[String],
    cli_exp_spec: Option<&str>,
    env_exp_spec: Option<&str>,
) -> bool {
    (cli_exp_spec.is_some() || env_exp_spec.is_some())
        && experiments.needs_asar_patch()
        && live_patched_caps.is_empty()
}

/// Launches the bidirectional ACP stdio proxy (spawning an isolated temporary `jcode serve`
/// daemon by default).
///
/// Lifecycle overview:
/// - **Environment & catalog**: injects `JCODE_ANTIGRAVITY_CLI` -> `agy-shim` when present,
///   triggers a background `models.dev` refresh, loads the fingerprinted multi-provider catalog
///   (TTL controlled by `T3CODE_JCODE_CATALOG_CACHE_TTL_MS` / `JCODE_CATALOG_CACHE_TTL_MS`,
///   default `600_000` ms, floor `30_000` ms), and resolves the initial Antigravity account.
/// - **Daemon isolation**: unless `T3CODE_JCODE_SHARED_DAEMON=1` (`JCODE_SHARED_DAEMON=1`),
///   `--socket`, or `JCODE_SOCKET` opts into shared mode, creates per-instance temp paths under
///   `std::env::temp_dir()` (`t3code-jcode-acp-<instance_id>.sock`, bridge state, AG state),
///   launches `jcode serve --temporary-server --owner-pid <pid>` (`JCODE_TEMP_SERVER=1`,
///   `JCODE_SERVER_OWNER_PID`), polls briefly for socket readiness, and connects `jcode acp`.
/// - **Duplex JSON-RPC loop**: runs a `tokio::select!` pump between T3 Code stdin and `jcode acp`
///   stdout handling `$skill` rewrites, local slash commands, local `account`/`provider`
///   switching, MCP stripping/bridging, unsupported `reasoning_effort` suppression, a single
///   broken-pipe retry after an explicit Antigravity account switch (with no automatic 429
///   account switching), plan updates, and inline/turn token counters.
/// - **Teardown**: kills/reaps `jcode acp` and runs `IsolationCleanupGuard::cleanup` on `/close`,
///   stdin EOF, child exit, or `Ctrl+C`, returning the child process exit code (or `1` on early
///   spawn failure).
pub async fn run_cli(raw_extra_args: &[String]) -> i32 {
    let paths = AppPaths::from_env();
    let (cli_exp_spec, extra_args) = parse_experiment_args(raw_extra_args);
    // Inject `agy-shim` via `JCODE_ANTIGRAVITY_CLI` unless the caller already overrode it.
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
    let env_exp_spec = env_with_fallback("T3CODE_JCODE_EXPERIMENTS", "JCODE_EXPERIMENTS");
    let experiments = resolve_effective_experiments(&acp_cfg_boot, cli_exp_spec.as_deref());
    let live_patched_caps = read_live_patched_caps_from_env().unwrap_or_default();
    let mut pending_restart_notice: Option<String> = None;
    let mut pending_experiment_action_prompt = false;

    if should_handle_unpatched_experiments_on_boot(
        &experiments,
        &live_patched_caps,
        cli_exp_spec.as_deref(),
        env_exp_spec.as_deref(),
    ) {
        pending_experiment_action_prompt = true;
        if experiments.auto_restart {
            let report = inspect_t3_patch(experiments.t3_resources_dir.as_deref(), &experiments);
            if matches!(report.state, T3PatchState::NotFound) || report.asar_path.is_none() {
                pending_experiment_action_prompt = false;
                pending_restart_notice = Some(
                    "`--experiment=autorestart` is enabled, but T3 Code's installation (server.asar / standalone t3) was not found (falling back safely)."
                        .to_string(),
                );
            } else if let Some(target_path) = report.asar_path.as_deref() {
                let now_secs = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                let caps = experiments.active_feature_tags();
                if claim_autopatch_restart_slot(&paths.jcode_dir, target_path, &caps, now_secs) {
                    let needs_apply = !matches!(report.state, T3PatchState::Patched(_));
                    match spawn_detached_t3_restart(
                        experiments.t3_resources_dir.as_deref(),
                        needs_apply,
                    ) {
                        Ok(()) => {
                            pending_experiment_action_prompt = false;
                            pending_restart_notice = Some(if needs_apply {
                                "Auto-patching & restarting T3 Code to activate `--experiment=autorestart`...".to_string()
                            } else {
                                "Auto-restarting T3 Code to activate `--experiment=autorestart`..."
                                    .to_string()
                            });
                        }
                        Err(err) => {
                            pending_restart_notice = Some(format!(
                                "Auto-restart failed ({err}) — falling back to prompt."
                            ));
                        }
                    }
                } else {
                    pending_restart_notice = Some(
                        "Auto-restart already attempted for this T3 build — falling back safely until restarted."
                            .to_string(),
                    );
                }
            }
        } else if experiments.auto_patch {
            match apply_t3_patch(experiments.t3_resources_dir.as_deref(), &experiments, false) {
                Ok(report) if report.changed => {
                    pending_restart_notice = Some(format!(
                        "Auto-patched T3 runtime [{}] — restart T3 Code once to activate full UI support (falling back safely until restart).",
                        experiments.active_feature_tags().join(", ")
                    ));
                }
                Ok(report) if matches!(report.state, T3PatchState::Patched(_)) => {
                    pending_restart_notice = Some(
                        "T3 runtime patch is ready on disk — restart T3 Code once to activate full UI support.".to_string(),
                    );
                }
                Ok(_) => {}
                Err(err) => {
                    let is_not_found = err.contains("was not found")
                        || matches!(
                            inspect_t3_patch(experiments.t3_resources_dir.as_deref(), &experiments)
                                .state,
                            T3PatchState::NotFound
                        );
                    if is_not_found {
                        pending_experiment_action_prompt = false;
                        pending_restart_notice = Some(format!(
                            "Experiment auto-patch skipped ({err}). Running in safe fallback mode."
                        ));
                    } else {
                        pending_restart_notice = Some(format!(
                            "Experiment auto-patch deferred ({err}). Close T3 Code and run `t3code-jcode-acp experiments apply` once."
                        ));
                    }
                }
            }
        } else if matches!(
            inspect_t3_patch(experiments.t3_resources_dir.as_deref(), &experiments).state,
            T3PatchState::NotFound
        ) {
            pending_experiment_action_prompt = false;
            pending_restart_notice = Some(
                "`--experiment` is enabled, but T3 Code's installation (server.asar / standalone t3) was not found (falling back safely)."
                    .to_string(),
            );
        } else {
            pending_restart_notice = Some(
                "`--experiment` is enabled, but T3 Code's runtime is not patched in this running server (falling back safely)."
                    .to_string(),
            );
        }
    }

    maybe_background_refresh_models_dev_for_t3(&acp_cfg_boot, &paths.jcode_dir, &paths.t3_dir);
    if experiments.provider_updates && live_patched_caps.iter().any(|c| c == "updates") {
        crate::commands::update::maybe_background_refresh_update_check(
            &paths.jcode_dir,
            &paths.t3_dir,
        );
    }

    // Isolate socket + state files per proxy instance unless shared mode or `--socket` is active.
    let instance_id = format!("{}-{}", std::process::id(), random_hex_8());
    let shared_daemon = env_with_fallback("T3CODE_JCODE_SHARED_DAEMON", "JCODE_SHARED_DAEMON")
        .as_deref()
        == Some("1");
    let has_socket_arg = extra_args
        .iter()
        .any(|a| a == "--socket" || a.starts_with("--socket="))
        || non_empty_env("JCODE_SOCKET").is_some();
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

    // Load initial model catalog and resolve/seed active Antigravity account state.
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
    let default_entry = bundle.catalog.default_entry();
    let current_exposed_model_id = default_entry
        .map(|e| e.id.clone())
        .unwrap_or_else(|| "default".to_string());
    let current_provider_prefix = default_entry
        .map(|e| e.primary_provider.clone())
        .unwrap_or_else(|| "antigravity".to_string());

    let inst_state_opt = if isolated_socket_enabled {
        Some(ag_instance_state_path.as_path())
    } else {
        None
    };
    let session_ag_account = resolve_active_antigravity_account(inst_state_opt, &paths);
    if isolated_socket_enabled && session_ag_account.has_identity() {
        let _ = write_account_state_file(&ag_instance_state_path, &session_ag_account);
    }

    let t3_model_reasoning_map = load_t3_model_reasoning_map(&paths.t3_dir);

    // Export both `T3CODE_JCODE_*` and legacy `JCODE_*` state path env vars to child processes.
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
    // Enable J-Code extended ACP profile by default so all providers emit `_jcode/server_event`
    // (`reasoning_delta` -> `agent_thought_chunk`, `compaction`, `kv_cache_miss`); callers may
    // still override via `JCODE_ACP_PROFILE=standard`.
    if non_empty_env("JCODE_ACP_PROFILE").is_none() {
        child_env.push(("JCODE_ACP_PROFILE".to_string(), "extended".to_string()));
    }

    // In isolated mode, bind an internal IPC listener (Unix socket on Unix so T3 Code's TCP
    // `PortScanner` never surfaces it in the Servers panel; loopback TCP on Windows) so `agy-shim`
    // can stream real `agy acp` updates that J-Code's Antigravity runtime otherwise drops.
    let (tap_tx, mut tap_rx) = tokio::sync::mpsc::unbounded_channel::<Value>();
    let mut tap_listener_task: Option<tokio::task::JoinHandle<()>> = None;
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut ipc_socket_paths: Vec<PathBuf> = Vec::new();
    if isolated_socket_enabled {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let tap_sock_path = std::env::temp_dir().join(format!(
                "t3j-tap-{}-{}.sock",
                std::process::id(),
                random_hex_8()
            ));
            let _ = fs::remove_file(&tap_sock_path);
            if let Ok(listener) = UnixListener::bind(&tap_sock_path) {
                let _ = fs::set_permissions(&tap_sock_path, fs::Permissions::from_mode(0o600));
                let tap_token = format!("{}{}", random_hex_8(), random_hex_8());
                child_env.push((
                    AGY_EVENT_TAP_ENV.to_string(),
                    format!("unix:{}:{tap_token}", tap_sock_path.to_string_lossy()),
                ));
                ipc_socket_paths.push(tap_sock_path);
                let tap_tx_accept = tap_tx.clone();
                tap_listener_task = Some(tokio::spawn(async move {
                    while let Ok((stream, _)) = listener.accept().await {
                        tokio::spawn(handle_tap_connection(
                            stream,
                            tap_token.clone(),
                            tap_tx_accept.clone(),
                        ));
                    }
                }));
            }
        }
        #[cfg(not(unix))]
        if let Ok(listener) = TcpListener::bind("127.0.0.1:0").await
            && let Ok(local_addr) = listener.local_addr()
        {
            let tap_token = format!("{}{}", random_hex_8(), random_hex_8());
            child_env.push((
                AGY_EVENT_TAP_ENV.to_string(),
                format!("{local_addr}:{tap_token}"),
            ));
            let tap_tx_accept = tap_tx.clone();
            tap_listener_task = Some(tokio::spawn(async move {
                while let Ok((stream, _)) = listener.accept().await {
                    tokio::spawn(handle_tap_connection(
                        stream,
                        tap_token.clone(),
                        tap_tx_accept.clone(),
                    ));
                }
            }));
        }
    }

    // In isolated mode, pre-spawn a private temporary `jcode serve` daemon bound to our PID.
    let mut daemon_child_handle: Option<StdChild> = None;
    let mut daemon_pid: Option<u32> = None;
    if isolated_socket_enabled && let Some(ref sock_path) = private_socket_path {
        let owner_pid_str = std::process::id().to_string();
        let mut d_cmd = StdCommand::new(&paths.jcode_bin);
        d_cmd
            .args([
                "--no-update",
                "--provider",
                "auto",
                "--socket",
                &sock_path.to_string_lossy(),
                "serve",
                "--temporary-server",
                "--owner-pid",
                &owner_pid_str,
            ])
            .env("JCODE_TEMP_SERVER", "1")
            .env("JCODE_SERVER_OWNER_PID", &owner_pid_str)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        for (k, v) in &child_env {
            d_cmd.env(k, v);
        }
        if let Ok(mut ch) = d_cmd.spawn() {
            daemon_pid = Some(ch.id());
            // Wait briefly for socket creation so `jcode acp` connects instead of spawning a second daemon.
            for _ in 0..32 {
                if sock_path.exists() {
                    break;
                }
                if let Ok(Some(_)) = ch.try_wait() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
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
        ipc_socket_paths,
        cleaned: false,
    }));

    // Spawn `jcode acp` connected to the private socket (when isolated) with piped JSON-RPC stdio.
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

    // Dedicated writer task serializes all outbound JSON-RPC lines to parent stdout.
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
        "ag",
        "usage",
        "tokens",
        "close",
        "status",
        "help",
        "reload",
        "clear",
        "skills",
        "provider",
        "experiments",
        "swarm",
        "compact",
        "memory",
        "auth",
        "doctor",
        "mcp",
        "version",
    ]
    .into_iter()
    .map(str::to_string)
    .collect();

    let (elicitation_tx, mut elicitation_rx) =
        tokio::sync::mpsc::unbounded_channel::<IncomingElicitation>();
    let elicitation_token_raw = generate_elicitation_token();
    let (elicitation_endpoint, elicitation_token, elicitation_listener_task) =
        match start_elicitation_relay_listener(elicitation_token_raw.clone(), elicitation_tx).await
        {
            Some((ep, sock_path, handle)) => {
                if let Some(path) = sock_path
                    && let Ok(mut guard) = cleanup_guard.lock()
                {
                    guard.ipc_socket_paths.push(path);
                }
                (Some(ep), Some(elicitation_token_raw), Some(handle))
            }
            None => (None, None, None),
        };

    let detected_resources_dir = find_t3_resources_dir(experiments.t3_resources_dir.as_deref());
    let compat = CompatProfile::detect(detected_resources_dir.as_deref(), &paths.t3_dir);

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
        selected_oauth_account_by_provider: HashMap::new(),
        current_effort: "medium".to_string(),
        last_rewritten_config_options: Vec::new(),
        pending_reasoning_effort_reqs: HashMap::new(),
        t3_model_reasoning_map,
        advertised_jcode_effort_options: Vec::new(),
        known_commands,
        last_raw_available_commands: Vec::new(),
        last_emitted_commands_sig_by_session: HashMap::new(),
        pending_commands_sync_session: None,
        current_session_cwd: String::new(),
        session_cwd_by_session_id: HashMap::new(),
        pending_session_new_cwd_by_req_id: HashMap::new(),
        pending_session_setup_sid_by_req_id: HashMap::new(),
        pending_commands_sync_req_ids: HashSet::new(),
        session_ag_account,
        in_flight_prompts: HashMap::new(),
        active_prompt_sessions: Vec::new(),
        pending_ag_runtime_respawn_sessions: HashSet::new(),
        saw_assistant_text_by_session: HashSet::new(),
        plan_tracker: PlanTracker::new(),
        token_tracker: TokenTracker::new(tokens_config_path),
        elicitation_endpoint,
        elicitation_token,
        client_supports_form_elicitation: false,
        active_session_id: String::new(),
        next_elicitation_seq: 0,
        pending_elicitations: HashMap::new(),
        experiments,
        live_patched_caps,
        pending_restart_notice,
        pending_experiment_action_prompt,
        experiment_elicit_id: None,
        held_experiment_prompt: None,
        quota_elicit_id: None,
        held_quota_prompt: None,
        last_quota_refresh: None,
        pending_jcode_model_sync: None,
        last_healed_route_sync: None,
        compat,
        out_tx,
    };

    state.sync_t3_mcp_bridge_state();
    state.schedule_quota_refresh(false);

    let mut stdin_lines = BufReader::new(tokio::io::stdin()).lines();
    let mut child_lines = BufReader::new(child_stdout).lines();
    let mut close_requested = false;
    let mut exit_code: i32 = 0;

    /// Writes a single NDJSON line plus trailing newline to `child_stdin` and flushes immediately.
    ///
    /// Silently no-ops if `stdin` has already been closed or a broken-pipe write error occurs
    /// during shutdown.
    async fn write_to_child(stdin: &mut Option<ChildStdin>, line: &str) {
        if let Some(w) = stdin.as_mut() {
            if w.write_all(line.as_bytes()).await.is_ok() && w.write_all(b"\n").await.is_ok() {
                let _ = w.flush().await;
            }
        }
    }

    // Main bidirectional JSON-RPC pump between T3 Code stdin and `jcode acp` stdout.
    loop {
        tokio::select! {
            // Inbound stream: T3 Code -> proxy -> `jcode acp` stdin.
            res = stdin_lines.next_line() => {
                match res {
                    Ok(Some(line)) => {
                        if line.trim().is_empty() {
                            continue;
                        }
                        if let Ok(raw_msg) = serde_json::from_str::<Value>(&line) {
                            // 0. Resolve responses from T3 Code to reverse `elicitation/create` requests.
                            if let Some(release_prompt) =
                                state.handle_experiment_elicitation_response(&raw_msg)
                            {
                                if let Some(prompt_msg) = release_prompt
                                    && let Ok(serialized) = serde_json::to_string(&prompt_msg)
                                {
                                    write_to_child(&mut child_stdin, &serialized).await;
                                }
                                continue;
                            }
                            if let Some(follow_ups) =
                                state.handle_quota_elicitation_response(&raw_msg).await
                            {
                                for follow_up in follow_ups {
                                    if let Ok(serialized) = serde_json::to_string(&follow_up) {
                                        write_to_child(&mut child_stdin, &serialized).await;
                                    }
                                }
                                continue;
                            }
                            if state.handle_inbound_response(&raw_msg) {
                                continue;
                            }
                            // 1. Refresh commands/skills on prompt if disk state changed, then expand `$skill`.
                            let prompt_sid = raw_msg
                                .get("params")
                                .and_then(|p| p.get("sessionId"))
                                .and_then(|v| v.as_str())
                                .unwrap_or("");
                            let session_cwd = (!prompt_sid.is_empty())
                                .then(|| state.session_cwd_by_session_id.get(prompt_sid))
                                .flatten()
                                .cloned()
                                .unwrap_or_else(|| state.current_session_cwd.clone());
                            if raw_msg.get("method").and_then(Value::as_str)
                                == Some("session/prompt")
                                && !prompt_sid.is_empty()
                            {
                                state.maybe_emit_available_commands_if_changed(
                                    prompt_sid,
                                    &session_cwd,
                                );
                            }
                            let parsed = rewrite_prompt_dollar_skills(
                                &raw_msg,
                                &state.known_commands,
                                &session_cwd,
                                &state.paths,
                            );
                            // 2. Intercept local slash commands (`/ag`, `/usage`, `/close`, etc.).
                            if let Some(should_close) = state.handle_local_slash_command(&parsed).await {
                                if let Some(sync_msg) = state.pending_jcode_model_sync.take()
                                    && let Some(ref mut cin) = child_stdin
                                    && let Ok(s) = serde_json::to_string(&sync_msg)
                                {
                                    let _ = cin.write_all(format!("{s}\n").as_bytes()).await;
                                    let _ = cin.flush().await;
                                }
                                if should_close {
                                    close_requested = true;
                                    drop(child_stdin.take());
                                    break;
                                }
                                continue;
                            }
                            // 3. Handle local `account` switches and invalid `provider` rejections.
                            if state.handle_local_config_option(&parsed) {
                                if let Some(sync_msg) = state.pending_jcode_model_sync.take()
                                    && let Some(ref mut cin) = child_stdin
                                    && let Ok(s) = serde_json::to_string(&sync_msg)
                                {
                                    let _ = cin.write_all(format!("{s}\n").as_bytes()).await;
                                    let _ = cin.flush().await;
                                }
                                continue;
                            }
                            // 4. Warn and reset stale `agy` state if another process switched accounts.
                            state.notify_if_account_switched_externally(&parsed);
                            // 5. Rewrite MCP arrays, `provider`/`model`/`reasoning_effort` requests.
                            let mut transformed = state.transform_inbound(parsed);

                            // 6. Prune per-session state on `session/cancel` and `session/close`.
                            if transformed.get("method").and_then(|v| v.as_str()) == Some("session/cancel")
                                && let Some(cancel_sid) = transformed
                                    .get("params")
                                    .and_then(|p| p.get("sessionId"))
                                    .and_then(|v| v.as_str())
                            {
                                state
                                    .in_flight_prompts
                                    .retain(|_, entry| entry.session_id != cancel_sid);
                                state
                                    .active_prompt_sessions
                                    .retain(|(_, sid)| sid != cancel_sid);
                                state.cancel_pending_elicitations_for_session(cancel_sid);
                            }

                            if transformed.get("method").and_then(|v| v.as_str()) == Some("session/close")
                                && let Some(close_sid) = transformed
                                    .get("params")
                                    .and_then(|p| p.get("sessionId"))
                                    .and_then(|v| v.as_str())
                            {
                                state.session_cwd_by_session_id.remove(close_sid);
                                state
                                    .last_emitted_commands_sig_by_session
                                    .remove(close_sid);
                                state
                                    .in_flight_prompts
                                    .retain(|_, entry| entry.session_id != close_sid);
                                state
                                    .active_prompt_sessions
                                    .retain(|(_, sid)| sid != close_sid);
                                state
                                    .pending_ag_runtime_respawn_sessions
                                    .remove(close_sid);
                                state.cancel_pending_elicitations_for_session(close_sid);
                                if state.active_session_id == close_sid {
                                    state.active_session_id.clear();
                                }
                                state.plan_tracker.clear_session(close_sid);
                                state.token_tracker.clear_session(close_sid);
                                state.saw_assistant_text_by_session.remove(close_sid);
                            }

                            // 7. Buffer prompt for Antigravity respawn / stale session/load recovery and start token timing.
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
                                if !sid.is_empty() {
                                    state.saw_assistant_text_by_session.remove(&sid);
                                    state.active_prompt_sessions.retain(|(k, _)| k != &id_key);
                                    state.active_prompt_sessions.push((id_key.clone(), sid.clone()));
                                }
                                if state.client_supports_form_elicitation
                                    || state.pending_ag_runtime_respawn_sessions.contains(&sid)
                                    || state
                                        .current_provider_prefix()
                                        .eq_ignore_ascii_case("antigravity")
                                {
                                    state.in_flight_prompts.insert(
                                        id_key,
                                        InFlightPrompt {
                                            msg: transformed.clone(),
                                            session_id: sid.clone(),
                                            retried_after_switch: false,
                                        },
                                    );
                                }
                                if !sid.is_empty()
                                    && let Some(notice) = state.pending_restart_notice.take()
                                {
                                    state.emit_chat_chunk(
                                        &sid,
                                        &format!("> ℹ️ **Experiments:** {notice}\n\n"),
                                    );
                                }
                                state.token_tracker.record_prompt_start(id_val, &sid);
                                let Some(ready_prompt) = state.maybe_emit_experiment_ask_ui(
                                    &sid,
                                    id_val.clone(),
                                    transformed,
                                ) else {
                                    continue;
                                };
                                transformed = ready_prompt;
                            }

                            if let Ok(serialized) = serde_json::to_string(&transformed) {
                                write_to_child(&mut child_stdin, &serialized).await;
                            }
                        } else {
                            write_to_child(&mut child_stdin, &line).await;
                        }
                    }
                    // T3 Code closed stdin: close child stdin and wait up to 500ms before force-kill.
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

            // Outbound stream: `jcode acp` stdout -> proxy -> T3 Code stdout.
            res = child_lines.next_line() => {
                match res {
                    Ok(Some(line)) => {
                        if line.trim().is_empty() {
                            continue;
                        }
                        if let Ok(mut parsed) = serde_json::from_str::<Value>(&line) {
                            // Translate J-Code extended-profile `_jcode/server_event` notifications
                            // (`reasoning_delta`, `compaction`, `kv_cache_miss`) and swallow raw frames.
                            if parsed.get("method").and_then(Value::as_str) == Some("_jcode/server_event") {
                                state.handle_jcode_server_event(&parsed);
                                continue;
                            }
                            if ProxyState::is_jcode_extended_noise_chunk(&parsed) {
                                continue;
                            }
                            // Drop J-Code >= 1.6.1 native `sessionUpdate: "plan"` when extended
                            // profile is active so `PlanTracker` (`_jcode/server_event` `todos`)
                            // stays the single titled/removable plan source (avoiding duplicate
                            // `"jcode-plan"` + `"legacy"` cards in T3 Code).
                            if state.compat.jcode_supports_extended_acp_profile()
                                && parsed.get("method").and_then(Value::as_str)
                                    == Some("session/update")
                                && parsed.pointer("/params/update/sessionUpdate").and_then(Value::as_str)
                                    == Some("plan")
                            {
                                continue;
                            }

                            if parsed.get("method").and_then(Value::as_str) == Some("session/update")
                                && let Some(params) = parsed.get("params")
                                && let Some(sid) = params.get("sessionId").and_then(Value::as_str)
                                && let Some(upd) = params.get("update")
                                && upd.get("sessionUpdate").and_then(Value::as_str)
                                    == Some("agent_message_chunk")
                                && upd
                                    .get("content")
                                    .and_then(|c| c.get("text"))
                                    .and_then(Value::as_str)
                                    .is_some_and(|t| !t.trim().is_empty())
                            {
                                state.saw_assistant_text_by_session.insert(sid.to_string());
                            }

                            // Part 6a: Suppress unsupported reasoning_effort errors (restoring prior effort)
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

                            // Swallow responses to internal proxy-synthesized model switches triggered by the quota card.
                            if let Some(id_str) = parsed.get("id").and_then(Value::as_str)
                                && id_str.starts_with("t3code-jcode-quota-model-")
                            {
                                continue;
                            }

                            // Part 6b: Single transparent retry on:
                            // 1) Antigravity subprocess broken pipe after an explicit account switch, or
                            // 2) Stale Antigravity ACP `session/load` missing-session (`-32002`) when a
                            //    persisted `antigravity-acp-sessions/*.json` mapping existed and was pruned
                            //    (stays on the exact same active account; never switches accounts).
                            // Quota/429/rate-limit errors are never retried or auto-switched; instead, when
                            // T3 supports form elicitation, a manual user-confirmed recovery card is offered.
                            if let Some(ref key) = id_key_opt
                                && let Some(mut entry) = state.in_flight_prompts.remove(key)
                            {
                                let sid_for_cleanup = entry.session_id.clone();
                                if let Some(err_obj) = parsed.get("error")
                                    && !entry.retried_after_switch
                                {
                                    let retry_broken_pipe = state
                                        .pending_ag_runtime_respawn_sessions
                                        .contains(&entry.session_id)
                                        && is_antigravity_broken_pipe_error(err_obj);
                                    let retry_stale_session = !retry_broken_pipe
                                        && is_antigravity_session_not_found_error(err_obj);
                                    if retry_stale_session {
                                        let _ = delete_antigravity_session_mappings(
                                            &state.paths.jcode_dir,
                                            &entry.session_id,
                                        );
                                    }
                                    if retry_broken_pipe || retry_stale_session {
                                        state.pending_ag_runtime_respawn_sessions.remove(&entry.session_id);
                                        if retry_stale_session {
                                            state.kill_daemon_agy_children();
                                            state.emit_chat_chunk(
                                                &entry.session_id,
                                                "> ℹ️ **Antigravity session reset:** saved session was not found on the active profile · **New Antigravity session**\n\n",
                                            );
                                        }
                                        entry.retried_after_switch = true;
                                        if let Ok(retry_line) = serde_json::to_string(&entry.msg) {
                                            state.in_flight_prompts.insert(key.clone(), entry);
                                            write_to_child(&mut child_stdin, &retry_line).await;
                                            continue;
                                        }
                                    }
                                    if state
                                        .maybe_prompt_quota_recovery(
                                            entry,
                                            key.clone(),
                                            parsed.clone(),
                                        )
                                        .is_none()
                                    {
                                        state.pending_ag_runtime_respawn_sessions.remove(&sid_for_cleanup);
                                        continue;
                                    }
                                }
                                state.pending_ag_runtime_respawn_sessions.remove(&sid_for_cleanup);
                            }

                            // Drain any queued `agy-shim` sideband events before completing a prompt turn;
                            // on Antigravity `end_turn` without J-Code `result.usage`, wait briefly (<=40ms)
                            // for trailing TCP `prompt_usage` / `usage_update` frames to beat the pipe race.
                            if let Some(ref key) = id_key_opt {
                                while let Ok(tap_msg) = tap_rx.try_recv() {
                                    state.handle_agy_tap_event(tap_msg);
                                }
                                let active_sid = state
                                    .active_prompt_sessions
                                    .iter()
                                    .rev()
                                    .find(|(k, _)| k == key)
                                    .map(|(_, sid)| sid.clone());
                                let is_end_turn_without_usage = parsed
                                    .get("result")
                                    .and_then(|r| r.as_object())
                                    .is_some_and(|r| {
                                        r.get("stopReason").and_then(Value::as_str)
                                            == Some("end_turn")
                                            && r.get("usage")
                                                .and_then(Value::as_object)
                                                .is_none_or(|u| {
                                                    u.get("inputTokens")
                                                        .and_then(Value::as_f64)
                                                        .unwrap_or(0.0)
                                                        <= 0.0
                                                        && u.get("outputTokens")
                                                            .and_then(Value::as_f64)
                                                            .unwrap_or(0.0)
                                                            <= 0.0
                                                })
                                    });
                                if let Some(ref sid) = active_sid
                                    && tap_listener_task.is_some()
                                    && is_end_turn_without_usage
                                    && state
                                        .current_provider_prefix()
                                        .eq_ignore_ascii_case("antigravity")
                                    && !state.token_tracker.has_sideband_prompt_usage(sid)
                                {
                                    let deadline =
                                        tokio::time::Instant::now() + Duration::from_millis(40);
                                    while !state.token_tracker.has_sideband_prompt_usage(sid) {
                                        match tokio::time::timeout_at(deadline, tap_rx.recv()).await
                                        {
                                            Ok(Some(tap_msg)) => {
                                                state.handle_agy_tap_event(tap_msg);
                                            }
                                            _ => break,
                                        }
                                    }
                                }
                                // Inject `agy-shim` sideband `result.usage` onto `session/prompt` replies when
                                // J-Code omitted billable usage so patched T3 (`reportsPerTurnPromptUsage`) records
                                // structured `turnTokenUsage` for Antigravity turns too.
                                if let Some(ref sid) = active_sid
                                    && is_end_turn_without_usage
                                    && let Some(sideband_usage) =
                                        state.token_tracker.peek_sideband_prompt_usage(sid)
                                    && let Some(res_obj) =
                                        parsed.get_mut("result").and_then(Value::as_object_mut)
                                {
                                    res_obj.insert("usage".to_string(), sideband_usage);
                                }
                                state.active_prompt_sessions.retain(|(k, _)| k != key);
                                if let Some((sid, footer)) = state.token_tracker.handle_prompt_completion(&parsed)
                                    && state.saw_assistant_text_by_session.remove(&sid)
                                {
                                    state.emit_chat_chunk(&sid, &footer);
                                }
                            }

                            let mut transformed = state.transform_outbound(parsed);
                            if state.live_subagents_enabled() {
                                annotate_subagent_tool_call(&mut transformed);
                            }
                            let plan_msgs = state.plan_tracker.maybe_emit_plan_update(&transformed);
                            let (out_msg, extras) = state.token_tracker.apply_tool_inline_tokens(transformed);
                            state.emit_json(&out_msg);
                            if let Some(sync_msg) = state.pending_jcode_model_sync.take()
                                && let Ok(s) = serde_json::to_string(&sync_msg)
                            {
                                write_to_child(&mut child_stdin, &s).await;
                            }
                            if let Some(sync_sid) = state.pending_commands_sync_session.take() {
                                let sync_cwd = state
                                    .session_cwd_by_session_id
                                    .get(&sync_sid)
                                    .cloned()
                                    .unwrap_or_else(|| state.current_session_cwd.clone());
                                state.maybe_emit_available_commands_if_changed(
                                    &sync_sid,
                                    &sync_cwd,
                                );
                            }
                            for extra in extras {
                                state.emit_json(&extra);
                            }
                            for plan_msg in plan_msgs {
                                state.emit_json(&plan_msg);
                            }
                        } else {
                            let _ = state.out_tx.send(line);
                        }
                    }
                    // Child `jcode acp` exited or closed stdout: fail pending prompts cleanly before exiting.
                    Ok(None) | Err(_) => {
                        exit_code = child.wait().await.ok().and_then(|s| s.code()).unwrap_or(0);
                        if !close_requested {
                            state.fail_in_flight_prompts_on_child_exit(exit_code);
                        }
                        break;
                    }
                }
            }

            // Loopback elicitation relay: `mcp-bridge` / `agy-shim` -> proxy -> T3 Code UI.
            Some(incoming) = elicitation_rx.recv() => {
                state.dispatch_elicitation_request(incoming);
            }

            // Sideband stream: `agy-shim` -> proxy -> T3 Code stdout (real thinking, tools, plans, usage).
            Some(tap_msg) = tap_rx.recv() => {
                state.handle_agy_tap_event(tap_msg);
            }

            // Interrupt / terminate signal: kill `jcode acp` before running guard cleanup below.
            _ = shutdown_signal() => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                break;
            }
        }
    }

    // Give `jcode acp` a brief grace window after `/close` before killing it, flush stdout, and
    // run `IsolationCleanupGuard::cleanup` to terminate the private daemon and remove temp files.
    if close_requested {
        tokio::time::sleep(Duration::from_millis(150)).await;
        let _ = child.kill().await;
        let _ = child.wait().await;
    }

    if let Some(handle) = elicitation_listener_task {
        handle.abort();
    }
    if let Some(task) = tap_listener_task {
        task.abort();
    }
    drop(tap_tx);
    drop(state);
    let _ = tokio::time::timeout(Duration::from_millis(200), stdout_writer_task).await;
    if let Ok(mut g) = cleanup_guard.lock() {
        g.cleanup();
    }
    exit_code
}

/// Resolves on `SIGINT` (`Ctrl+C`) or Unix `SIGTERM` so the proxy always terminates its isolated
/// `jcode` daemon and cleans up temporary sockets/state files on graceful supervisor shutdown.
async fn shutdown_signal() {
    #[cfg(unix)]
    {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut sigterm) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = sigterm.recv() => {}
                }
            }
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

/// Picks the best fallback entry when `prev_model` is unavailable on the active account.
///
/// Prefers the same model family (`<seg0>-<seg1>-`, then `<seg0>-`) within `provider_prefix`,
/// then `default_model_id`, then the first entry on `provider_prefix`, before falling back across
/// all visible entries.
fn pick_account_fallback_entry<'a>(
    visible_entries: &'a [UnifiedModelEntry],
    prev_model: &str,
    provider_prefix: &str,
    default_model_id: Option<&str>,
) -> Option<&'a UnifiedModelEntry> {
    let matches_provider = |e: &&UnifiedModelEntry| {
        !provider_prefix.is_empty() && e.providers.iter().any(|p| p.provider_id == provider_prefix)
    };
    let prev_lower = prev_model.to_ascii_lowercase();
    let parts: Vec<&str> = prev_lower.split('-').filter(|s| !s.is_empty()).collect();

    if !provider_prefix.is_empty() {
        if parts.len() >= 2 {
            let p2 = format!("{}-{}-", parts[0], parts[1]);
            if let Some(hit) = visible_entries
                .iter()
                .find(|e| matches_provider(e) && e.id.to_ascii_lowercase().starts_with(&p2))
            {
                return Some(hit);
            }
        }
        if let Some(first) = parts.first() {
            let p1 = format!("{first}-");
            if let Some(hit) = visible_entries
                .iter()
                .find(|e| matches_provider(e) && e.id.to_ascii_lowercase().starts_with(&p1))
            {
                return Some(hit);
            }
        }
        if let Some(def_id) = default_model_id
            && let Some(hit) = visible_entries
                .iter()
                .find(|e| matches_provider(e) && e.id == def_id)
        {
            return Some(hit);
        }
        if let Some(hit) = visible_entries.iter().find(|e| matches_provider(e)) {
            return Some(hit);
        }
    }

    default_model_id
        .and_then(|id| visible_entries.iter().find(|e| e.id == id))
        .or_else(|| visible_entries.first())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_entry(id: &str, provider: &str) -> UnifiedModelEntry {
        UnifiedModelEntry {
            id: id.to_string(),
            name: id.to_string(),
            primary_provider: provider.to_string(),
            providers: vec![ProviderRoute {
                provider_id: provider.to_string(),
                provider_label: provider.to_string(),
                default_raw: id.to_string(),
                jcode_target: format!("{provider}:{id}"),
                raw_slugs: vec![id.to_string()],
                variants: None,
            }],
            entry_key: id.to_string(),
        }
    }

    #[test]
    fn account_fallback_prefers_same_family_then_default_over_first_alphabetical() {
        let entries = vec![
            mk_entry("beam-contributor", "antigravity"),
            mk_entry("claude-sonnet-4.6", "antigravity"),
            mk_entry("gemini-3.1-pro", "antigravity"),
            mk_entry("gemini-4-hydrogen", "antigravity"),
        ];
        // Same 2-segment family (`gemini-4-*`) beats `beam-contributor` and `gemini-3.1-pro`.
        assert_eq!(
            pick_account_fallback_entry(
                &entries,
                "gemini-4-neon",
                "antigravity",
                Some("claude-sonnet-4.6"),
            )
            .map(|e| e.id.as_str()),
            Some("gemini-4-hydrogen")
        );
        // Same 1-segment family (`claude-*`) beats `beam-contributor`.
        assert_eq!(
            pick_account_fallback_entry(
                &entries,
                "claude-opus-4.6",
                "antigravity",
                Some("gemini-3.1-pro"),
            )
            .map(|e| e.id.as_str()),
            Some("claude-sonnet-4.6")
        );
        // Unrelated family falls back to default model, not `beam-contributor`.
        assert_eq!(
            pick_account_fallback_entry(
                &entries,
                "gpt-5.4",
                "antigravity",
                Some("gemini-3.1-pro"),
            )
            .map(|e| e.id.as_str()),
            Some("gemini-3.1-pro")
        );
    }

    #[test]
    fn unpatched_experiment_boot_actions_require_explicit_cli_or_env() {
        let mut stale = EffectiveExperiments::default();
        stale.set_all(true);
        stale.auto_restart = true;

        // Stale acp-config.json without --experiment or env must not auto-patch/restart/prompt.
        assert!(!should_handle_unpatched_experiments_on_boot(
            &stale,
            &[],
            None,
            None
        ));
        // Explicit CLI --experiment or env enables unpatched boot handling.
        assert!(should_handle_unpatched_experiments_on_boot(
            &stale,
            &[],
            Some("all"),
            None
        ));
        assert!(should_handle_unpatched_experiments_on_boot(
            &stale,
            &[],
            None,
            Some("all")
        ));
        // Already patched live T3 server skips boot actions.
        assert!(!should_handle_unpatched_experiments_on_boot(
            &stale,
            &["subagents".to_string()],
            Some("all"),
            None
        ));
        // Explicit `--experiment=off` disables needs_asar_patch, so boot actions stay off.
        let off = EffectiveExperiments::default();
        assert!(!should_handle_unpatched_experiments_on_boot(
            &off,
            &[],
            Some("off"),
            None
        ));
    }
}

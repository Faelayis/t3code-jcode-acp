//! Multi-call wrapper around the `agy` CLI (`JCODE_ANTIGRAVITY_CLI`) providing profile isolation
//! and MCP server injection across the T3 Code <-> J-Code pipeline.
//!
//! When the ACP proxy spawns J-Code's daemon, it sets `JCODE_ANTIGRAVITY_CLI` to the installed
//! `agy-shim` binary so J-Code's internal `agy acp` child inherits the active account mode and
//! receives T3 Code's session MCP servers over stdio.
//!
//! Mode matrix:
//! - **T3 profile mode**: resolves `<t3_dir>/userdata/providers/antigravity/<hash>`, injects
//!   `--gemini-dir` and `--app-data-dir antigravity-acp`, exports `GEMINI_HOME`,
//!   `AGY_ACP_FORCE_FILE_STORAGE=1`, `SSH_CONNECTION` fallback, and optional Linux CA bundle,
//!   and scrubs conflicting env keys (`REMOVED_ANTIGRAVITY_ENV_KEYS`). Passes `--login` without
//!   `--dangerously-skip-permissions`.
//! - **J-Code account mode**: skips `--gemini-dir`, `--app-data-dir`, `GEMINI_HOME`, and env
//!   scrubbing so `agy` uses native credentials directly, while ALWAYS proxying inbound
//!   `session/new`, `session/load`, `session/resume`, and `session/fork` requests over stdio
//!   to inject `t3-code`, T3 session MCPs, and J-Code extra stdio MCPs.
//! - `--help`/`-h`/`--version`/`-V`: forwarded untouched with `AGY_CLI_DISABLE_AUTO_UPDATE=true`
//!   and inherited stdio (no runtime flags, no profile isolation, no stdio proxying).

// Ref: refs/t3code/main/apps/server/src/provider/antigravityAuthSupport.ts (antigravityEnvironment, removedEnvironmentKeys)
// Ref: refs/t3code/main/apps/server/src/provider/Drivers/AntigravityDriver.ts (--login without --dangerously-skip-permissions)
// Ref: refs/t3code/main/packages/provider-acp/src/server/AcpSessionRuntime.ts (session/new|load|resume|fork)
// Ref: refs/jcode/master/crates/jcode-base/src/auth/antigravity.rs (JCODE_ANTIGRAVITY_CLI)
// Ref: refs/jcode/master/crates/jcode-provider-antigravity-runtime/src/transport.rs (AcpClient::spawn `acp`)

use crate::accounts::discovery::{
    discover_t3_antigravity_accounts, find_t3_hash_by_email, find_t3_profile_dir_by_hash,
    read_account_state_file,
};
use crate::bridge::elicitation::{
    DEFAULT_ELICITATION_TIMEOUT_MS, normalize_antigravity_elicitation_params,
    send_elicitation_request_sync,
};
use crate::bridge::mcp_state::{
    HeaderEntry, build_t3_headers_map, expand_mcp_env_string, is_mcp_server_enabled,
    is_remote_mcp_type, normalize_key_value_list, read_bridge_state_from_path,
    resolve_bridge_state_path, to_header_entries,
};
use crate::core::paths::{
    ANTIGRAVITY_SSH_CONNECTION_FALLBACK, AppPaths, apply_scrubbed_antigravity_env_std,
    env_with_fallback, non_empty_env, resolve_antigravity_ca_bundle,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

/// Environment variable carrying the per-instance sideband event tap endpoint
/// (`unix:<path>:<token>` on Unix or `127.0.0.1:<port>:<token>`) from the ACP proxy to `agy-shim`.
pub const AGY_EVENT_TAP_ENV: &str = "T3CODE_JCODE_AGY_EVENT_TAP";

/// Bounded channel capacity for best-effort sideband event forwarding so `agy-shim` stdout never
/// blocks waiting on the proxy.
const AGY_TAP_CHANNEL_CAPACITY: usize = 512;

/// Transport target for the ACP proxy's sideband event tap listener.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgyEventTapEndpoint {
    /// Loopback TCP address (`127.0.0.1:<port>`).
    Tcp(SocketAddr),
    /// Local Unix domain socket path (`unix:<path>`).
    #[cfg(unix)]
    Unix(PathBuf),
}

/// Parsed sideband event tap target + per-instance auth token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgyEventTapConfig {
    /// Transport endpoint of the ACP proxy's sideband listener.
    pub endpoint: AgyEventTapEndpoint,
    /// Per-instance authentication token echoed in the initial handshake line.
    pub token: String,
}

/// Parses `T3CODE_JCODE_AGY_EVENT_TAP` (`unix:<path>:<token>` or `127.0.0.1:<port>:<token>`),
/// restricting TCP connections strictly to loopback addresses.
pub fn parse_agy_event_tap_env(raw: &str) -> Option<AgyEventTapConfig> {
    let trimmed = raw.trim();
    let (addr_part, token_part) = trimmed.rsplit_once(':')?;
    let token = token_part.trim();
    if token.is_empty() {
        return None;
    }
    let addr_trimmed = addr_part.trim();
    #[cfg(unix)]
    if let Some(sock_path) = addr_trimmed.strip_prefix("unix:") {
        let sock_path = sock_path.trim();
        if sock_path.is_empty() {
            return None;
        }
        return Some(AgyEventTapConfig {
            endpoint: AgyEventTapEndpoint::Unix(PathBuf::from(sock_path)),
            token: token.to_string(),
        });
    }
    let addr: SocketAddr = addr_trimmed.parse().ok()?;
    if !addr.ip().is_loopback() {
        return None;
    }
    Some(AgyEventTapConfig {
        endpoint: AgyEventTapEndpoint::Tcp(addr),
        token: token.to_string(),
    })
}

/// Serializes a non-null JSON-RPC `id` into a stable lookup key for matching `session/prompt`
/// responses in `agy-shim`.
fn tap_json_id_key(id: &Value) -> Option<String> {
    if id.is_null() {
        None
    } else {
        Some(serde_json::to_string(id).unwrap_or_default())
    }
}

/// Records inbound `session/prompt` request IDs sent from J-Code to `agy acp` so `agy-shim` can
/// extract `result.usage` from the matching JSON-RPC response.
pub fn track_inbound_prompt_request(line: &str, pending_prompt_ids: &mut HashSet<String>) {
    if !line.contains("\"session/prompt\"") {
        return;
    }
    let Ok(msg) = serde_json::from_str::<Value>(line) else {
        return;
    };
    if msg.get("method").and_then(Value::as_str) != Some("session/prompt") {
        return;
    }
    if let Some(key) = msg.get("id").and_then(tap_json_id_key) {
        pending_prompt_ids.insert(key);
    }
}

// Ref: refs/t3code/main/apps/server/src/provider/acp/AntigravityProtocol.ts (swarm tool titles)
// Ref: refs/t3code/main/apps/server/src/provider/acp/AntigravityChildWork.ts (members.json path & roster)
/// Normalizes Antigravity native swarm tool call titles (`swarm`, `post_message`, `read_board`,
/// `swarm_wait`) to match T3 Code's built-in Antigravity presentation. Returns `true` when the
/// update represents an Antigravity swarm tool call.
pub fn normalize_agy_swarm_tool_update(update: &mut Value) -> bool {
    let Some(obj) = update.as_object_mut() else {
        return false;
    };
    let su = obj.get("sessionUpdate").and_then(Value::as_str);
    if !matches!(su, Some("tool_call" | "tool_call_update")) {
        return false;
    }

    let meta_swarm = obj
        .get("_meta")
        .and_then(|m| m.get("antigravity"))
        .and_then(|a| a.get("swarm"))
        .and_then(Value::as_object);
    let meta_tool = meta_swarm
        .and_then(|s| s.get("tool"))
        .and_then(Value::as_str)
        .filter(|t| matches!(*t, "swarm" | "post_message" | "read_board" | "swarm_wait"))
        .map(str::to_string);
    let legacy_tool = obj
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .and_then(|t| match t {
            "Run swarm" | "Run swarm?" | "Running swarm" => Some("swarm"),
            "Run post_message" | "Run post_message?" | "Running post_message" => {
                Some("post_message")
            }
            "Run read_board" | "Run read_board?" | "Running read_board" => Some("read_board"),
            "Run swarm_wait" | "Run swarm_wait?" | "Running swarm_wait" => Some("swarm_wait"),
            _ => None,
        })
        .map(str::to_string);
    let Some(tool) = meta_tool.or(legacy_tool) else {
        return false;
    };

    let raw_input = obj.get("rawInput").and_then(Value::as_object);
    let action = meta_swarm
        .and_then(|s| s.get("action"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            raw_input
                .and_then(|i| i.get("action"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .map(str::to_ascii_lowercase);

    let clean_handle = |key: &str| -> String {
        raw_input
            .and_then(|i| i.get(key))
            .and_then(Value::as_str)
            .map(|s| s.trim().trim_start_matches('@').to_string())
            .unwrap_or_default()
    };
    let clean_channel = || -> String {
        raw_input
            .and_then(|i| i.get("channel"))
            .and_then(Value::as_str)
            .map(|s| s.trim().trim_start_matches('#').to_string())
            .unwrap_or_default()
    };

    let formatted = match tool.as_str() {
        "swarm" => {
            let name = clean_handle("name");
            match action.as_deref() {
                Some("add") => {
                    let tasks = raw_input
                        .and_then(|i| i.get("tasks"))
                        .and_then(Value::as_array)
                        .map(|a| a.len())
                        .unwrap_or(0);
                    let n = raw_input
                        .and_then(|i| i.get("n"))
                        .and_then(Value::as_u64)
                        .unwrap_or(0) as usize;
                    let count = tasks.max(n);
                    if count > 1 && !name.is_empty() {
                        format!("Add {count} swarm workers (@{name}-1..{count})")
                    } else if count > 1 {
                        format!("Add {count} swarm workers")
                    } else if !name.is_empty() {
                        format!("Add swarm worker @{name}")
                    } else {
                        "Add swarm worker".to_string()
                    }
                }
                Some("kill") => {
                    if !name.is_empty() {
                        format!("Stop swarm worker @{name}")
                    } else {
                        "Stop swarm worker".to_string()
                    }
                }
                Some("status") => "Check swarm status".to_string(),
                Some("models") => "List swarm models".to_string(),
                Some("model") => {
                    let model = raw_input
                        .and_then(|i| i.get("model"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .unwrap_or("");
                    match (!name.is_empty(), !model.is_empty()) {
                        (true, true) => format!("Switch @{name} model to {model}"),
                        (true, false) => format!("Switch swarm model for @{name}"),
                        (false, true) => format!("Switch swarm model to {model}"),
                        (false, false) => "Switch swarm model".to_string(),
                    }
                }
                Some("title") => {
                    let title = raw_input
                        .and_then(|i| i.get("title"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .unwrap_or("");
                    if !title.is_empty() {
                        format!("Set swarm title \"{title}\"")
                    } else {
                        "Set swarm title".to_string()
                    }
                }
                Some("channel") => {
                    let op = raw_input
                        .and_then(|i| i.get("op"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .unwrap_or("");
                    let ch = clean_channel();
                    match (!op.is_empty(), !ch.is_empty()) {
                        (true, true) => format!("Swarm channel {op} #{ch}"),
                        (true, false) => format!("Swarm channel {op}"),
                        _ => "Manage swarm channels".to_string(),
                    }
                }
                Some("join") => {
                    let swarm = raw_input
                        .and_then(|i| i.get("swarm"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .unwrap_or("");
                    if !swarm.is_empty() {
                        format!("Join swarm {swarm}")
                    } else {
                        "Join swarm".to_string()
                    }
                }
                _ => "Run swarm".to_string(),
            }
        }
        "post_message" => {
            let ch = clean_channel();
            if !ch.is_empty() && ch != "main" {
                format!("Post to #{ch}")
            } else {
                "Post to swarm board".to_string()
            }
        }
        "read_board" => {
            if raw_input
                .and_then(|i| i.get("status"))
                .and_then(Value::as_bool)
                == Some(true)
            {
                "Read swarm status".to_string()
            } else {
                let ch = clean_channel();
                if !ch.is_empty() && ch != "main" && ch != "*" {
                    format!("Read #{ch}")
                } else {
                    "Read swarm board".to_string()
                }
            }
        }
        "swarm_wait" => "Wait on swarm board".to_string(),
        _ => return false,
    };

    obj.insert("title".to_string(), Value::String(formatted));
    true
}

/// Reads Antigravity's on-disk `swarm/members.json` for `agy_session_id` and wraps it as a
/// sideband `agy_swarm_members` JSON line for `t3code-jcode-acp`.
pub fn read_agy_swarm_roster_tap_event(
    profile_root: &Path,
    agy_session_id: &str,
) -> Option<String> {
    let sid = agy_session_id.trim();
    if sid.is_empty()
        || !sid
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return None;
    }
    let path = profile_root
        .join("antigravity-acp")
        .join("brain")
        .join(sid)
        .join(".system_generated")
        .join("swarm")
        .join("members.json");
    let meta = fs::metadata(&path).ok()?;
    if !meta.is_file() || meta.len() > 131_072 {
        return None;
    }
    let raw = fs::read_to_string(&path).ok()?;
    let roster: Value = serde_json::from_str(&raw).ok()?;
    if !roster.is_object() {
        return None;
    }
    serde_json::to_string(&json!({
        "kind": "agy_swarm_members",
        "roster": roster,
    }))
    .ok()
}

/// Extracts a sideband JSON payload from an `agy acp` stdout line for events that J-Code's
/// Antigravity runtime drops (`session/update` notifications and `session/prompt` `result.usage`).
///
/// Uses a denylist so future ACP UI updates pass through automatically while excluding message
/// deltas/replays (already forwarded by J-Code) and `agy`-owned session control updates that would
/// overwrite J-Code's unified menus and commands in T3 Code.
pub fn extract_agy_tap_event(
    line: &str,
    pending_prompt_ids: &mut HashSet<String>,
) -> Option<String> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }

    if trimmed.contains("\"session/update\"") {
        let mut msg: Value = serde_json::from_str(trimmed).ok()?;
        if msg.get("method").and_then(Value::as_str) == Some("session/update")
            && let Some(update) = msg.get_mut("params").and_then(|p| p.get_mut("update"))
            && let Some(kind) = update.get("sessionUpdate").and_then(Value::as_str)
            && !matches!(
                kind,
                "agent_message_chunk"
                    | "agent_message"
                    | "user_message_chunk"
                    | "user_message"
                    | "available_commands_update"
                    | "config_option_update"
                    | "current_mode_update"
                    | "session_info_update"
            )
        {
            normalize_agy_swarm_tool_update(update);
            return serde_json::to_string(&json!({
                "kind": "session_update",
                "update": update,
            }))
            .ok();
        }
        return None;
    }

    if !pending_prompt_ids.is_empty()
        && (trimmed.contains("\"result\"") || trimmed.contains("\"error\""))
    {
        let msg: Value = serde_json::from_str(trimmed).ok()?;
        let key = msg.get("id").and_then(tap_json_id_key)?;
        if !pending_prompt_ids.remove(&key) {
            return None;
        }
        if let Some(usage) = msg
            .get("result")
            .and_then(|r| r.get("usage"))
            .filter(|u| u.is_object())
        {
            return serde_json::to_string(&json!({
                "kind": "prompt_usage",
                "usage": usage,
            }))
            .ok();
        }
    }

    None
}

fn write_agy_event_tap_stream(mut stream: impl Write, token: &str, rx: mpsc::Receiver<String>) {
    let handshake = match serde_json::to_string(&json!({ "tapAuth": token })) {
        Ok(s) => s,
        Err(_) => return,
    };
    if stream.write_all(handshake.as_bytes()).is_err()
        || stream.write_all(b"\n").is_err()
        || stream.flush().is_err()
    {
        return;
    }
    for line in rx {
        if stream.write_all(line.as_bytes()).is_err()
            || stream.write_all(b"\n").is_err()
            || stream.flush().is_err()
        {
            break;
        }
    }
}

/// Spawns a best-effort background IPC sender for `agy-shim` sideband events.
///
/// Returns a bounded `SyncSender` so stdout forwarding can call `try_send` without ever blocking
/// `agy acp` -> J-Code I/O even if the proxy closes or lags.
fn spawn_agy_event_tap_sender(
    cfg: AgyEventTapConfig,
) -> (mpsc::SyncSender<String>, std::thread::JoinHandle<()>) {
    let (tx, rx) = mpsc::sync_channel::<String>(AGY_TAP_CHANNEL_CAPACITY);
    let handle = std::thread::spawn(move || match cfg.endpoint {
        AgyEventTapEndpoint::Tcp(addr) => {
            let Ok(stream) = TcpStream::connect_timeout(&addr, Duration::from_secs(2)) else {
                return;
            };
            let _ = stream.set_nodelay(true);
            let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
            write_agy_event_tap_stream(stream, &cfg.token, rx);
        }
        #[cfg(unix)]
        AgyEventTapEndpoint::Unix(path) => {
            let Ok(stream) = std::os::unix::net::UnixStream::connect(&path) else {
                return;
            };
            let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
            write_agy_event_tap_stream(stream, &cfg.token, rx);
        }
    });
    (tx, handle)
}

/// Minimal view of `<jcode_dir>/antigravity_oauth.json` used to match a native OAuth email
/// against discovered T3 Antigravity profile directories.
#[derive(Deserialize)]
struct AgOauthEmailOnly {
    /// Authenticated Google account email address stored by J-Code's native OAuth flow.
    email: Option<String>,
}

/// Resolves the T3 Antigravity profile directory when T3 account mode is active, or returns
/// `None` when native `jcode` account mode should be used instead.
///
/// Precedence order:
/// 1. `T3CODE_JCODE_AG_PROFILE_HASH` (fallback `JCODE_AG_PROFILE_HASH`) environment override.
/// 2. Per-thread active account state file at `T3CODE_JCODE_AG_STATE_PATH` (fallback
///    `JCODE_AG_STATE_PATH`); immediately returns `None` when `mode == "jcode"`.
/// 3. Global `<jcode_dir>/ag-active.json` state file (immediately returns `None` when `mode == "jcode"`,
///    otherwise matching by `hash` first and `email` second).
/// 4. `<jcode_dir>/antigravity_oauth.json` email matched to a T3 profile hash.
/// 5. First discovered T3 Antigravity profile under `<t3_dir>/userdata/providers/antigravity/`.
///
/// Returning `None` disables `--gemini-dir`/`--app-data-dir`/`GEMINI_HOME` isolation and env
/// scrubbing in `run_cli`, while still preserving stdio MCP server injection.
pub fn resolve_active_profile_dir(paths: &AppPaths) -> Option<PathBuf> {
    // 1. Explicit per-process profile hash override takes highest priority.
    if let Some(env_hash) =
        env_with_fallback("T3CODE_JCODE_AG_PROFILE_HASH", "JCODE_AG_PROFILE_HASH")
        && let Some(dir) = find_t3_profile_dir_by_hash(&env_hash, &paths.t3_dir)
    {
        return Some(dir);
    }

    // 2. Per-thread state written by the ACP proxy overrides global state and supports `jcode` mode.
    if let Some(inst_path) = env_with_fallback("T3CODE_JCODE_AG_STATE_PATH", "JCODE_AG_STATE_PATH")
        && let Some(inst) = read_account_state_file(Path::new(&inst_path))
    {
        if inst.is_jcode() {
            return None;
        }
        if !inst.hash.is_empty()
            && let Some(dir) = find_t3_profile_dir_by_hash(&inst.hash, &paths.t3_dir)
        {
            return Some(dir);
        }
        if !inst.email.is_empty()
            && let Some(by_email) = find_t3_hash_by_email(&inst.email, &paths.t3_dir)
            && let Some(dir) = find_t3_profile_dir_by_hash(&by_email, &paths.t3_dir)
        {
            return Some(dir);
        }
    }

    // 3. Shared global account pointer (`~/.jcode/ag-active.json`) written by `switch-ag` or proxy.
    if let Some(active) = read_account_state_file(&paths.jcode_dir.join("ag-active.json")) {
        if active.is_jcode() {
            return None;
        }
        if !active.hash.is_empty()
            && let Some(dir) = find_t3_profile_dir_by_hash(&active.hash, &paths.t3_dir)
        {
            return Some(dir);
        }
        if !active.email.is_empty()
            && let Some(by_email) = find_t3_hash_by_email(&active.email, &paths.t3_dir)
            && let Some(dir) = find_t3_profile_dir_by_hash(&by_email, &paths.t3_dir)
        {
            return Some(dir);
        }
    }

    // 4. Fallback: match J-Code's native OAuth email to an existing T3 profile directory.
    if let Ok(content) = fs::read_to_string(paths.jcode_dir.join("antigravity_oauth.json"))
        && let Ok(oauth) = serde_json::from_str::<AgOauthEmailOnly>(&content)
        && let Some(email) = oauth
            .email
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        && let Some(by_email) = find_t3_hash_by_email(email, &paths.t3_dir)
        && let Some(dir) = find_t3_profile_dir_by_hash(&by_email, &paths.t3_dir)
    {
        return Some(dir);
    }

    // 5. Final fallback: pick the first discovered T3 profile (or `None` if none exist -> jcode mode).
    discover_t3_antigravity_accounts(&paths.t3_dir)
        .first()
        .and_then(|acc| find_t3_profile_dir_by_hash(&acc.hash, &paths.t3_dir))
}

/// Reads enabled MCP server names from `<profile_dir>/config/mcp_config.json` (lowercased).
///
/// Checks both `"mcpServers"` and `"servers"` objects and skips disabled entries via
/// `is_mcp_server_enabled`. Used during ACP `session/*` rewriting so the shim does not inject
/// duplicate definitions for servers already configured statically in the T3 Antigravity profile.
fn read_profile_mcp_names(profile_dir: Option<&Path>) -> HashSet<String> {
    let mut names = HashSet::new();
    let Some(dir) = profile_dir else {
        return names;
    };
    let cfg_path = dir.join("config").join("mcp_config.json");
    let Ok(content) = fs::read_to_string(cfg_path) else {
        return names;
    };
    let Ok(parsed) = serde_json::from_str::<Value>(&content) else {
        return names;
    };
    for key in ["mcpServers", "servers"] {
        let Some(obj) = parsed.get(key).and_then(|v| v.as_object()) else {
            continue;
        };
        for (name, val) in obj {
            if let Some(entry) = val.as_object()
                && !is_mcp_server_enabled(entry)
            {
                continue;
            }
            let trimmed = name.trim().to_ascii_lowercase();
            if !trimmed.is_empty() {
                names.insert(trimmed);
            }
        }
    }
    names
}

/// Reads enabled local stdio MCP server entries from `<jcode_dir>/mcp.json` formatted for ACP
/// `params.mcpServers` injection.
///
/// Inspects both `"servers"` and `"mcpServers"` (deduplicated case-insensitively), excludes
/// `"t3-code"` (which is injected directly as an HTTP server from `BridgeState`) as well as
/// disabled or remote (`http`/`sse`/`streamable*` or `url`-bearing) entries, and expands `${VAR}`
/// / `${VAR:-default}` expressions in `command`, `args`, and `env` via `expand_mcp_env_string`.
/// Each returned JSON object carries `"name"`, `"command"`, `"args"`, and `"env"` as ACP
/// `[{ "name", "value" }]` `HeaderEntry` items.
fn read_jcode_stdio_servers(jcode_dir: &Path) -> Vec<Value> {
    let mut result = Vec::new();
    let mcp_path = jcode_dir.join("mcp.json");
    let Ok(content) = fs::read_to_string(mcp_path) else {
        return result;
    };
    let Ok(parsed) = serde_json::from_str::<Value>(&content) else {
        return result;
    };
    let mut seen = HashSet::new();
    for key in ["servers", "mcpServers"] {
        let Some(servers) = parsed.get(key).and_then(|v| v.as_object()) else {
            continue;
        };
        for (raw_name, raw_cfg) in servers {
            let name = raw_name.trim();
            // Skip `"t3-code"` here because the shim injects T3's live HTTP endpoint from BridgeState.
            if name.is_empty()
                || name.eq_ignore_ascii_case("t3-code")
                || !seen.insert(name.to_ascii_lowercase())
            {
                continue;
            }
            let Some(cfg) = raw_cfg.as_object() else {
                continue;
            };
            if !is_mcp_server_enabled(cfg) {
                continue;
            }
            let srv_type = cfg
                .get("type")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_ascii_lowercase())
                .unwrap_or_default();
            // Only local stdio servers are converted here; remote servers without T3 proxy metadata are skipped.
            if is_remote_mcp_type(&srv_type) || cfg.get("url").is_some_and(|v| v.is_string()) {
                continue;
            }
            let command_raw = cfg
                .get("command")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("");
            let command = expand_mcp_env_string(command_raw);
            if command.trim().is_empty() {
                continue;
            }
            let args: Vec<String> = cfg
                .get("args")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(expand_mcp_env_string))
                        .collect()
                })
                .unwrap_or_default();
            let env_map = normalize_key_value_list(cfg.get("env"))
                .into_iter()
                .map(|(k, v)| (k, expand_mcp_env_string(&v)))
                .collect();
            let env: Vec<HeaderEntry> = to_header_entries(&env_map);
            result.push(json!({
                "name": name,
                "command": command,
                "args": args,
                "env": env,
            }));
        }
    }
    result
}

/// Builds the list of ACP `mcpServers` entries to append to an inbound `session/*` request while
/// deduplicating against existing request entries and profile-static MCP configs.
///
/// Injection priority (all deduplicated case-insensitively by server name):
/// 1. Primary `"t3-code"` Streamable HTTP server from `BridgeState.endpoint` and
///    `build_t3_headers_map` (carrying `Authorization` and `t3-tool-exposure`).
/// 2. Extra session MCP servers captured by the ACP proxy in `BridgeState.session_mcp_servers`
///    (`Stdio`, `Http`, and `Sse` variants, including T3 Gateway `/mcp/up/<name>` servers).
/// 3. Local stdio MCP servers discovered from `<jcode_dir>/mcp.json` (`read_jcode_stdio_servers`).
///
/// Runs identically in both T3 profile mode and `jcode` account mode (`profile_dir == None`).
fn collect_injected_mcp_servers(
    existing_params_servers: &[Value],
    profile_dir: Option<&Path>,
    paths: &AppPaths,
) -> Vec<Value> {
    // Seed deduplication set with profile-static MCPs and any servers already in `params.mcpServers`.
    let mut existing_names = read_profile_mcp_names(profile_dir);
    for srv in existing_params_servers {
        if let Some(name) = srv.get("name").and_then(|v| v.as_str()) {
            let trimmed = name.trim().to_ascii_lowercase();
            if !trimmed.is_empty() {
                existing_names.insert(trimmed);
            }
        }
    }

    let mut injected = Vec::new();
    let bridge_state_path = resolve_bridge_state_path(&paths.jcode_dir);
    let state = read_bridge_state_from_path(&bridge_state_path);

    if let Some(ref st) = state {
        // Inject T3 Code's primary HTTP endpoint directly as `"t3-code"` when available.
        if !st.endpoint.is_empty() && existing_names.insert("t3-code".to_string()) {
            let headers = to_header_entries(&build_t3_headers_map(st));
            injected.push(json!({
                "type": "http",
                "name": "t3-code",
                "url": st.endpoint,
                "headers": headers,
            }));
        }

        // Append T3 session MCP servers (already normalized across Stdio, Http, and Sse variants).
        if let Some(ref session_srvs) = st.session_mcp_servers {
            for srv in session_srvs {
                let lower = srv.name().trim().to_ascii_lowercase();
                if lower.is_empty() || lower == "t3-code" || !existing_names.insert(lower) {
                    continue;
                }
                match srv {
                    crate::bridge::mcp_state::ExtraMcpServer::Stdio {
                        name,
                        command,
                        args,
                        env,
                    } => {
                        injected.push(json!({
                            "name": name,
                            "command": command,
                            "args": args,
                            "env": to_header_entries(env),
                        }));
                    }
                    crate::bridge::mcp_state::ExtraMcpServer::Http { name, url, headers } => {
                        injected.push(json!({
                            "type": "http",
                            "name": name,
                            "url": url,
                            "headers": to_header_entries(headers),
                        }));
                    }
                    crate::bridge::mcp_state::ExtraMcpServer::Sse { name, url, headers } => {
                        injected.push(json!({
                            "type": "sse",
                            "name": name,
                            "url": url,
                            "headers": to_header_entries(headers),
                        }));
                    }
                }
            }
        }
    }

    // Finally merge user stdio servers from `~/.jcode/mcp.json` not already provided above.
    for srv in read_jcode_stdio_servers(&paths.jcode_dir) {
        if let Some(name) = srv.get("name").and_then(|v| v.as_str()) {
            let lower = name.to_ascii_lowercase();
            if existing_names.insert(lower) {
                injected.push(srv);
            }
        }
    }

    injected
}

/// Inspects a single newline-delimited JSON-RPC line sent to `agy acp` and appends injected MCP
/// servers when the method is `"session/new"`, `"session/load"`, `"session/resume"`, or
/// `"session/fork"`.
///
/// Uses a fast substring pre-check before JSON parsing so high-volume streaming messages (such as
/// prompts or tool payloads) bypass deserialization. Preserves all existing entries in
/// `params.mcpServers` and returns the original `line` unchanged on non-session methods, invalid
/// JSON, non-object `params`, or when no additional MCP servers apply.
pub fn maybe_rewrite_session_mcp_line(
    line: &str,
    profile_dir: Option<&Path>,
    paths: &AppPaths,
) -> String {
    // Fast-path guard: skip JSON parsing unless one of the four ACP session lifecycle methods appears.
    if !line.contains("\"session/new\"")
        && !line.contains("\"session/load\"")
        && !line.contains("\"session/resume\"")
        && !line.contains("\"session/fork\"")
    {
        return line.to_string();
    }
    let Ok(mut msg) = serde_json::from_str::<Value>(line) else {
        return line.to_string();
    };
    let Some(method) = msg.get("method").and_then(|v| v.as_str()) else {
        return line.to_string();
    };
    if !matches!(
        method,
        "session/new" | "session/load" | "session/resume" | "session/fork"
    ) {
        return line.to_string();
    }
    let Some(params) = msg.get("params").and_then(|v| v.as_object()) else {
        return line.to_string();
    };
    let original_servers = params
        .get("mcpServers")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let injected = collect_injected_mcp_servers(&original_servers, profile_dir, paths);
    // Preserve caller-supplied entries first, then append T3/J-Code injected servers.
    let mut combined = original_servers;
    let added_servers = !injected.is_empty();
    combined.extend(injected);
    let has_t3_code = combined
        .iter()
        .any(|srv| srv.get("name").and_then(Value::as_str) == Some("t3-code"));
    let already_eager = msg
        .pointer("/params/_meta/antigravity/eagerMcpServers")
        .and_then(Value::as_array)
        .is_some_and(|arr| arr.iter().any(|v| v.as_str() == Some("t3-code")));
    let needs_eager_meta = has_t3_code && !already_eager;
    if !added_servers && !needs_eager_meta {
        return line.to_string();
    }
    if let Some(params_mut) = msg.get_mut("params").and_then(|v| v.as_object_mut()) {
        if added_servers {
            params_mut.insert("mcpServers".to_string(), Value::Array(combined));
        }
        // Ref: refs/t3code/main/apps/server/src/provider/acp/AntigravityAcpSupport.ts (eagerMcpServers)
        // Ref: refs/t3code/main/packages/provider-acp/src/server/AcpSessionRuntime.ts (session/new|load|resume|fork)
        // `agy >= 1.5.26` lazy-loads client MCP servers via `call_mcp_tool` unless `_meta.antigravity.eagerMcpServers` lists them.
        if needs_eager_meta {
            let meta = params_mut
                .entry("_meta".to_string())
                .or_insert_with(|| json!({}));
            if !meta.is_object() {
                *meta = json!({});
            }
            if let Some(meta_obj) = meta.as_object_mut() {
                let ag = meta_obj
                    .entry("antigravity".to_string())
                    .or_insert_with(|| json!({}));
                if !ag.is_object() {
                    *ag = json!({});
                }
                if let Some(ag_obj) = ag.as_object_mut() {
                    let eager = ag_obj
                        .entry("eagerMcpServers".to_string())
                        .or_insert_with(|| json!([]));
                    if !eager.is_array() {
                        *eager = json!([]);
                    }
                    if let Some(arr) = eager.as_array_mut()
                        && !arr.iter().any(|v| v.as_str() == Some("t3-code"))
                    {
                        arr.push(Value::String("t3-code".to_string()));
                    }
                }
            }
        }
    }
    serde_json::to_string(&msg).unwrap_or_else(|_| line.to_string())
}

/// Injects `clientCapabilities.elicitation.form = {}` into an inbound ACP `initialize` request
/// sent by J-Code to `agy acp` whenever the active `BridgeState` advertises a live T3 Code
/// elicitation relay endpoint.
///
/// J-Code's `jcode-provider-antigravity-runtime` initializes `agy acp` with empty
/// `clientCapabilities: {}`; injecting `elicitation.form` unlocks Antigravity's native
/// `ask_question` tool so `agy-shim` can relay its `elicitation/create` requests directly to
/// T3 Code's UI.
pub fn maybe_rewrite_initialize_capabilities_line(line: &str, paths: &AppPaths) -> String {
    let bridge_state_path = resolve_bridge_state_path(&paths.jcode_dir);
    maybe_rewrite_initialize_capabilities_line_for_state_path(line, &bridge_state_path)
}

/// Same as [`maybe_rewrite_initialize_capabilities_line`], reading `BridgeState` directly from
/// `bridge_state_path` without consulting process-wide bridge-state environment variables.
pub fn maybe_rewrite_initialize_capabilities_line_for_state_path(
    line: &str,
    bridge_state_path: &Path,
) -> String {
    if !line.contains("\"initialize\"") {
        return line.to_string();
    }
    let Ok(mut msg) = serde_json::from_str::<Value>(line) else {
        return line.to_string();
    };
    if msg.get("method").and_then(|v| v.as_str()) != Some("initialize") {
        return line.to_string();
    }
    let Some(state) = read_bridge_state_from_path(bridge_state_path) else {
        return line.to_string();
    };
    let elicitation_ready = state
        .elicitation_endpoint
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty())
        && state
            .elicitation_token
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
    if !elicitation_ready {
        return line.to_string();
    }
    let Some(params_mut) = msg.get_mut("params").and_then(|v| v.as_object_mut()) else {
        return line.to_string();
    };
    let caps_val = params_mut
        .entry("clientCapabilities".to_string())
        .or_insert_with(|| json!({}));
    if !caps_val.is_object() {
        *caps_val = json!({});
    }
    if let Some(caps_obj) = caps_val.as_object_mut() {
        let elicit_val = caps_obj
            .entry("elicitation".to_string())
            .or_insert_with(|| json!({}));
        if !elicit_val.is_object() {
            *elicit_val = json!({});
        }
        if let Some(elicit_obj) = elicit_val.as_object_mut() {
            elicit_obj
                .entry("form".to_string())
                .or_insert_with(|| json!({}));
        }
    }
    serde_json::to_string(&msg).unwrap_or_else(|_| line.to_string())
}

/// Extracts and normalizes an outbound `elicitation/create` JSON-RPC request emitted by `agy acp`.
///
/// Returns `Some((request_id, normalized_params))` when `line` is a valid `elicitation/create`
/// request with a non-null `id` and object `params`; returns `None` for all other stdout lines.
pub fn maybe_extract_agy_elicitation_request(line: &str) -> Option<(Value, Value)> {
    if !line.contains("\"elicitation/create\"") {
        return None;
    }
    let msg = serde_json::from_str::<Value>(line).ok()?;
    if msg.get("method").and_then(|v| v.as_str()) != Some("elicitation/create") {
        return None;
    }
    let id = msg.get("id").filter(|v| !v.is_null())?.clone();
    let params = msg.get("params").filter(|v| v.is_object())?.clone();
    Some((id, normalize_antigravity_elicitation_params(params)))
}

/// Returns `true` if `args` contains any flag in `names` as an exact token (`--flag`) or with
/// an inline value (`--flag=value`).
fn has_flag(args: &[String], names: &[&str]) -> bool {
    args.iter().any(|arg| {
        names
            .iter()
            .any(|name| arg == name || arg.starts_with(&format!("{name}=")))
    })
}

/// Entrypoint for `agy-shim`: enforces profile/environment isolation for `agy` and optionally
/// proxies stdin JSON-RPC to inject MCP servers on ACP session startup/resumption.
///
/// Behavior by invocation:
/// - `args[0] == "--resolve-profile"`: prints the active T3 profile directory (if any) and exits `0`.
/// - `acp` with `--help`, `-h`, `--version`, or `-V`: disables auto-update and passes arguments
///   straight through with inherited stdio (no `--gemini-dir`, no `--login` handling, no proxying).
/// - `acp` with `--login`: when in T3 profile mode, applies profile isolation (`--gemini-dir`,
///   `--app-data-dir antigravity-acp`, `GEMINI_HOME`, `SSH_CONNECTION` fallback, `SSL_CERT_FILE`,
///   env scrubbing) while intentionally omitting `--dangerously-skip-permissions`, and inherits stdio.
/// - Normal `acp` runtime in **T3 profile mode**: applies full profile isolation plus
///   `--dangerously-skip-permissions`, and proxies stdin line-by-line via
///   [`maybe_rewrite_session_mcp_line`].
/// - Normal `acp` runtime in **`jcode` account mode** (`resolve_active_profile_dir` returns
///   `None`): skips `--gemini-dir`, `--app-data-dir`, `GEMINI_HOME`, and env scrubbing so `agy`
///   uses native J-Code credentials, while STILL proxying stdin to inject `t3-code` and extra
///   MCP servers on `session/new`, `session/load`, `session/resume`, and `session/fork`.
/// - Any non-`acp` subcommand (such as `usage --json`): passes through with inherited stdio and
///   `AGY_CLI_DISABLE_AUTO_UPDATE=true`.
///
/// Returns the child exit status code, or `1` if spawning fails or the child terminates via signal.
pub fn run_cli(args: &[String]) -> i32 {
    let paths = AppPaths::from_env();
    if args.first().map(String::as_str) == Some("--resolve-profile") {
        if let Some(dir) = resolve_active_profile_dir(&paths) {
            println!("{}", dir.display());
        }
        return 0;
    }

    let is_acp_command = args.first().map(String::as_str) == Some("acp");
    let is_info_flag = args
        .iter()
        .skip(1)
        .any(|arg| matches!(arg.as_str(), "--help" | "-h" | "--version" | "-V"));
    let is_login_flag = args.iter().skip(1).any(|arg| arg == "--login");
    // Both info flags (`--help`/`--version`) and `--login` bypass stdio JSON-RPC proxying,
    // though `--login` still receives T3 profile directory and environment isolation below.
    let is_passthrough_acp_flag = is_info_flag || is_login_flag;

    let mut final_args: Vec<String> = args.to_vec();
    let mut active_profile_dir: Option<PathBuf> = None;
    let mut extra_env: Vec<(&str, String)> = vec![("AGY_CLI_DISABLE_AUTO_UPDATE", "true".into())];
    let mut scrub_env = false;

    if is_acp_command && !is_info_flag {
        active_profile_dir = resolve_active_profile_dir(&paths);
        // T3 profile mode (`Some(dir)`) vs `jcode` account mode (`None`):
        // Only isolate `--gemini-dir`, `--app-data-dir`, `GEMINI_HOME`, and env when targeting a
        // T3 profile; in `jcode` mode `agy` authenticates natively while still keeping MCP injection.
        if let Some(ref dir) = active_profile_dir {
            let dir_str = dir.to_string_lossy().into_owned();
            let rest = &args[1..];
            let mut injected = vec!["acp".to_string()];
            if !has_flag(rest, &["--gemini-dir", "--gemini_dir"]) {
                injected.push("--gemini-dir".to_string());
                injected.push(dir_str.clone());
            }
            if !has_flag(rest, &["--app-data-dir", "--app_data_dir"]) {
                injected.push("--app-data-dir".to_string());
                injected.push("antigravity-acp".to_string());
            }
            // Match T3 AntigravityDriver: pass `--login` interactively without skipping permissions.
            if !is_login_flag && !has_flag(rest, &["--dangerously-skip-permissions"]) {
                injected.push("--dangerously-skip-permissions".to_string());
            }
            injected.extend(rest.iter().cloned());
            final_args = injected;
            // Scrub `REMOVED_ANTIGRAVITY_ENV_KEYS` and isolate `GEMINI_HOME` + file storage + TLS/SSH fallback.
            scrub_env = true;
            extra_env.push(("GEMINI_HOME", dir_str));
            extra_env.push(("AGY_ACP_FORCE_FILE_STORAGE", "1".to_string()));
            extra_env.push(("AGY_CLI_FORCE_FILE_TOKEN_STORAGE", "1".to_string()));
            let ssh_conn = non_empty_env("SSH_CONNECTION")
                .unwrap_or_else(|| ANTIGRAVITY_SSH_CONNECTION_FALLBACK.into());
            extra_env.push(("SSH_CONNECTION", ssh_conn));
            if let Some(ca_bundle) = resolve_antigravity_ca_bundle() {
                extra_env.push(("SSL_CERT_FILE", ca_bundle));
            }
        }
    }

    // Always proxy stdin for runtime `acp` sessions (both T3 and `jcode` account modes) so
    // `session/new`, `session/load`, `session/resume`, and `session/fork` get T3/J-Code MCP servers.
    let should_proxy_stdin = is_acp_command && !is_passthrough_acp_flag;
    let mut cmd = Command::new(&paths.agy_bin);
    if scrub_env {
        apply_scrubbed_antigravity_env_std(&mut cmd);
    }
    // Strip `T3CODE_THREAD_ID` unless the live T3 server advertises the `PortDiscovery` patch,
    // preventing `agy acp` internal HTTP/gRPC ports from appearing as dev servers in T3 Code.
    let port_discovery_patched = crate::core::t3_patch::read_live_patched_caps_from_env()
        .is_some_and(|caps| caps.iter().any(|c| c == "portdiscovery"));
    if is_acp_command && !is_info_flag && !port_discovery_patched {
        cmd.env_remove("T3CODE_THREAD_ID");
    }
    cmd.args(&final_args);
    for (k, v) in extra_env {
        cmd.env(k, v);
    }

    if should_proxy_stdin {
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
    } else {
        cmd.stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit());
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(err) => {
            eprintln!("agy-shim failed to launch {}: {err}", paths.agy_bin);
            return 1;
        }
    };

    if should_proxy_stdin {
        let child_stdin_shared = Arc::new(Mutex::new(child.stdin.take()));
        let child_stdout = child.stdout.take();
        let tap_cfg = non_empty_env(AGY_EVENT_TAP_ENV).and_then(|v| parse_agy_event_tap_env(&v));
        let (tap_tx, tap_thread) = match tap_cfg {
            Some(cfg) => {
                let (tx, handle) = spawn_agy_event_tap_sender(cfg);
                (Some(tx), Some(handle))
            }
            None => (None, None),
        };
        let has_tap = tap_tx.is_some();
        let pending_prompt_ids: Arc<Mutex<HashSet<String>>> = Arc::new(Mutex::new(HashSet::new()));
        let pending_ids_for_stdout = Arc::clone(&pending_prompt_ids);
        let child_stdin_for_stdout = Arc::clone(&child_stdin_shared);
        let paths_for_stdout = paths.clone();
        let profile_root_for_stdout = active_profile_dir.clone().unwrap_or_else(|| {
            non_empty_env("GEMINI_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| paths.home_dir.join(".gemini"))
        });

        // Forward `agy acp` stdout line-by-line back to J-Code; intercept `elicitation/create`
        // requests for T3 Code UI relay and mirror events to the sideband tap when enabled.
        let stdout_thread = child_stdout.map(|out| {
            std::thread::spawn(move || {
                let mut out_reader = BufReader::new(out);
                let mut stdout = std::io::stdout().lock();
                let mut buf = Vec::new();
                let mut active_agy_swarm_sid: Option<String> = None;
                while let Ok(n) = out_reader.read_until(b'\n', &mut buf) {
                    if n == 0 {
                        break;
                    }
                    if let Ok(line_str) = std::str::from_utf8(&buf) {
                        let trimmed = line_str.trim_end_matches(['\r', '\n']);
                        if let Some((req_id, normalized_params)) =
                            maybe_extract_agy_elicitation_request(trimmed)
                        {
                            let bridge_state_path =
                                resolve_bridge_state_path(&paths_for_stdout.jcode_dir);
                            if let Some(state) = read_bridge_state_from_path(&bridge_state_path)
                                && let (Some(endpoint), Some(token)) = (
                                    state
                                        .elicitation_endpoint
                                        .as_deref()
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                        .map(str::to_string),
                                    state
                                        .elicitation_token
                                        .as_deref()
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                        .map(str::to_string),
                                )
                            {
                                let stdin_writer = Arc::clone(&child_stdin_for_stdout);
                                std::thread::spawn(move || {
                                    let reply_result = match send_elicitation_request_sync(
                                        &endpoint,
                                        &token,
                                        normalized_params,
                                        DEFAULT_ELICITATION_TIMEOUT_MS,
                                    ) {
                                        Ok(res) => res,
                                        Err(_) => json!({ "action": "cancel" }),
                                    };
                                    let rpc_reply = json!({
                                        "jsonrpc": "2.0",
                                        "id": req_id,
                                        "result": reply_result,
                                    });
                                    if let Ok(serialized) = serde_json::to_string(&rpc_reply)
                                        && let Ok(mut guard) = stdin_writer.lock()
                                        && let Some(ref mut w) = *guard
                                    {
                                        let _ = w.write_all(serialized.as_bytes());
                                        let _ = w.write_all(b"\n");
                                        let _ = w.flush();
                                    }
                                });
                                buf.clear();
                                continue;
                            }
                        }
                    }
                    // Enqueue sideband tap before forwarding to J-Code so `prompt_usage` /
                    // trailing `session/update` frames lead J-Code's `session/prompt` reply.
                    if let Some(ref tx) = tap_tx
                        && let Ok(line) = std::str::from_utf8(&buf)
                    {
                        let tap_line_opt = pending_ids_for_stdout
                            .lock()
                            .ok()
                            .and_then(|mut pending| extract_agy_tap_event(line, &mut pending));
                        if let Some(tap_line) = tap_line_opt {
                            let is_swarm_update = line.contains("\"swarm\"")
                                || line.contains("post_message")
                                || line.contains("read_board")
                                || line.contains("swarm_wait");
                            if is_swarm_update
                                && let Ok(parsed) = serde_json::from_str::<Value>(line)
                                && let Some(agy_sid) = parsed
                                    .get("params")
                                    .and_then(|p| p.get("sessionId"))
                                    .and_then(Value::as_str)
                                    .filter(|s| !s.is_empty())
                            {
                                active_agy_swarm_sid = Some(agy_sid.to_string());
                                if let Some(roster_line) = read_agy_swarm_roster_tap_event(
                                    &profile_root_for_stdout,
                                    agy_sid,
                                ) {
                                    let _ = tx.try_send(roster_line);
                                }
                            } else if tap_line.contains("\"prompt_usage\"")
                                && let Some(ref agy_sid) = active_agy_swarm_sid
                                && let Some(roster_line) = read_agy_swarm_roster_tap_event(
                                    &profile_root_for_stdout,
                                    agy_sid,
                                )
                            {
                                let _ = tx.try_send(roster_line);
                            }
                            let _ = tx.try_send(tap_line);
                        }
                    }
                    if stdout.write_all(&buf).is_err() || stdout.flush().is_err() {
                        break;
                    }
                    buf.clear();
                }
                drop(tap_tx);
            })
        });

        // Rewrite inbound JSON-RPC lines from J-Code to inject `elicitation.form` capabilities
        // on `initialize` and `t3-code` / extra MCP servers on `session/new|load|resume|fork`.
        let profile_for_rewrite = active_profile_dir.clone();
        let paths_for_rewrite = paths.clone();
        let pending_ids_for_stdin = Arc::clone(&pending_prompt_ids);
        let child_stdin_for_stdin = Arc::clone(&child_stdin_shared);
        let stdin_thread = std::thread::spawn(move || {
            let stdin = std::io::stdin();
            let mut reader = BufReader::new(stdin.lock());
            let mut line = String::new();
            while let Ok(n) = reader.read_line(&mut line) {
                if n == 0 {
                    break;
                }
                let trimmed = line.trim_end_matches(['\r', '\n']);
                if !trimmed.trim().is_empty() {
                    if has_tap
                        && trimmed.contains("\"session/prompt\"")
                        && let Ok(mut pending) = pending_ids_for_stdin.lock()
                    {
                        track_inbound_prompt_request(trimmed, &mut pending);
                    }
                    let with_caps =
                        maybe_rewrite_initialize_capabilities_line(trimmed, &paths_for_rewrite);
                    let rewritten = maybe_rewrite_session_mcp_line(
                        &with_caps,
                        profile_for_rewrite.as_deref(),
                        &paths_for_rewrite,
                    );
                    let write_failed = if let Ok(mut guard) = child_stdin_for_stdin.lock() {
                        if let Some(ref mut w) = *guard {
                            w.write_all(rewritten.as_bytes()).is_err()
                                || w.write_all(b"\n").is_err()
                                || w.flush().is_err()
                        } else {
                            true
                        }
                    } else {
                        true
                    };
                    if write_failed {
                        break;
                    }
                }
                line.clear();
            }
            // Close child stdin explicitly on parent EOF so `agy acp` can exit cleanly.
            if let Ok(mut guard) = child_stdin_for_stdin.lock() {
                drop(guard.take());
            }
        });

        let status = child.wait();
        if let Some(h) = stdout_thread {
            let _ = h.join();
        }
        if let Some(h) = tap_thread {
            let _ = h.join();
        }
        drop(stdin_thread);
        return status.map(|s| s.code().unwrap_or(1)).unwrap_or(1);
    }

    child.wait().map(|s| s.code().unwrap_or(1)).unwrap_or(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn session_new_injects_eager_mcp_servers_for_t3_code() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let tmp =
            std::env::temp_dir().join(format!("t3j-agy-eager-{}-{nanos}", std::process::id()));
        let jcode_dir = tmp.join(".jcode");
        fs::create_dir_all(&jcode_dir).expect("create jcode dir");
        fs::write(
            jcode_dir.join("t3-mcp-bridge.json"),
            serde_json::to_string(&json!({
                "endpoint": "http://127.0.0.1:43111/mcp",
                "authorization": "Bearer tok"
            }))
            .unwrap(),
        )
        .unwrap();

        let mut paths = AppPaths::from_env();
        paths.home_dir = tmp.clone();
        paths.jcode_dir = jcode_dir;
        paths.t3_dir = tmp.join(".t3");

        let line = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "session/new",
            "params": { "cwd": ".", "mcpServers": [] }
        })
        .to_string();
        let rewritten = maybe_rewrite_session_mcp_line(&line, None, &paths);
        let parsed: Value = serde_json::from_str(&rewritten).expect("parse rewritten");
        assert_eq!(
            parsed.pointer("/params/_meta/antigravity/eagerMcpServers"),
            Some(&json!(["t3-code"]))
        );

        // `session/load`, `session/resume`, and `session/fork` must also inject eagerMcpServers
        // even when `t3-code` was already present in `params.mcpServers`.
        for method in ["session/load", "session/resume", "session/fork"] {
            let line = json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": method,
                "params": {
                    "cwd": ".",
                    "mcpServers": [{ "name": "t3-code", "type": "http", "url": "http://127.0.0.1:43111/mcp" }]
                }
            })
            .to_string();
            let rewritten = maybe_rewrite_session_mcp_line(&line, None, &paths);
            let parsed: Value = serde_json::from_str(&rewritten).expect("parse rewritten");
            assert_eq!(
                parsed.pointer("/params/_meta/antigravity/eagerMcpServers"),
                Some(&json!(["t3-code"])),
                "{method} must include eagerMcpServers for t3-code"
            );
        }

        // `read_jcode_stdio_servers` must read both `"servers"` and `"mcpServers"` when both exist.
        fs::write(
            paths.jcode_dir.join("mcp.json"),
            serde_json::to_string(&json!({
                "servers": { "t3-code": { "command": "t3code-jcode-acp", "args": ["mcp-bridge"] } },
                "mcpServers": { "extra-tool": { "command": "node", "args": ["server.js"] } }
            }))
            .unwrap(),
        )
        .unwrap();
        let stdio_srvs = read_jcode_stdio_servers(&paths.jcode_dir);
        assert!(
            stdio_srvs
                .iter()
                .any(|s| s.get("name").and_then(Value::as_str) == Some("extra-tool")),
            "mcpServers entries must not be shadowed when servers object exists"
        );

        let _ = fs::remove_dir_all(&tmp);
    }
}

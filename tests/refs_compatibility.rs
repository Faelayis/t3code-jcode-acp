use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use t3code_jcode_acp::accounts::discovery::{
    AccountMode, discover_jcode_oauth_accounts, discover_t3_antigravity_accounts,
    get_t3_acp_auth_cache_path, get_t3_acp_model_options_cache_path,
    load_t3_antigravity_cache_meta,
};
use t3code_jcode_acp::accounts::switch_ag::parse_agy_usage_json;
use t3code_jcode_acp::acp::catalog::bound_models_for_t3;
use t3code_jcode_acp::acp::plan::PlanTracker;
use t3code_jcode_acp::acp::skills::{build_normalized_available_commands, parse_skill_frontmatter};
use t3code_jcode_acp::acp::types::{ModelReasoningMeta, ReasoningOptionInfo, T3_ACP_MAX_MODELS};
use t3code_jcode_acp::bridge::elicitation::{
    build_ask_question_elicitation_params, client_supports_form_elicitation,
    normalize_antigravity_elicitation_params,
};
use t3code_jcode_acp::bridge::mcp_state::{
    BridgeState, ExtraMcpServer, MCP_PROTOCOL_VERSION_DEFAULT, T3_MCP_GATEWAY_PATH_SEGMENT,
    build_t3_headers_map, expand_mcp_env_string, find_header_ignore_case, is_mcp_server_enabled,
    is_remote_mcp_type, parse_acp_mcp_servers,
};
use t3code_jcode_acp::core::compat::{
    AGY_MIN_VERSION, AGY_TESTED_VERSION, JCODE_MIN_VERSION, JCODE_TESTED_VERSION, SemVer,
    T3CODE_MIN_VERSION, T3CODE_TESTED_VERSION,
};
use t3code_jcode_acp::core::config::EffectiveExperiments;
use t3code_jcode_acp::core::paths::{
    AppPaths, REMOVED_ANTIGRAVITY_ENV_KEYS, expand_home_path, is_windows_batch_shim,
    resolve_windows_path_extensions,
};
use t3code_jcode_acp::core::providers::{build_provider_registry, resolve_provider_id};
use t3code_jcode_acp::core::t3_patch::{
    T3PatchState, apply_t3_patch, find_t3_resources_dir, find_t3_standalone_binary,
};

// Note: `pingdotgg/t3code` bumps `apps/server/package.json` after tagging (release builds stamp
// the tag version in CI), so source checkouts of `v0.1.14`..`v0.1.18` carry `0.1.13`..`0.1.17`.
const T3CODE_REF_ROOTS: &[(&str, SemVer)] = &[
    ("refs/t3code/v0.1.14", SemVer::new(0, 1, 13)),
    ("refs/t3code/v0.1.15", SemVer::new(0, 1, 14)),
    ("refs/t3code/v0.1.16", SemVer::new(0, 1, 15)),
    ("refs/t3code/v0.1.17", SemVer::new(0, 1, 16)),
    ("refs/t3code/v0.1.18", SemVer::new(0, 1, 17)),
    ("refs/t3code/main", SemVer::new(0, 1, 18)),
];

const JCODE_REF_ROOTS: &[(&str, SemVer)] = &[
    ("refs/jcode/v1.4.0", SemVer::new(1, 4, 0)),
    ("refs/jcode/v1.5.0", SemVer::new(1, 5, 0)),
    ("refs/jcode/v1.6.1", SemVer::new(1, 6, 1)),
    ("refs/jcode/v1.11.8", SemVer::new(1, 11, 8)),
    ("refs/jcode/v1.12.0", SemVer::new(1, 12, 0)),
    ("refs/jcode/master", SemVer::new(1, 12, 0)),
];

fn read_ref_optional(rel_path: &str) -> Option<String> {
    let full = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(rel_path);
    match fs::read_to_string(&full) {
        Ok(content) => Some(content),
        Err(err) => {
            if std::env::var("T3CODE_JCODE_REQUIRE_REFS").as_deref() == Ok("1") {
                panic!("T3CODE_JCODE_REQUIRE_REFS=1 requires {rel_path}: {err}");
            }
            None
        }
    }
}

fn parse_semver_triplet(ver: &str) -> (u64, u64, u64) {
    let core = ver
        .trim()
        .trim_start_matches('v')
        .split(['-', '+'])
        .next()
        .unwrap_or("0.0.0");
    let mut parts = core.split('.');
    let major = parts
        .next()
        .and_then(|p| p.parse::<u64>().ok())
        .unwrap_or(0);
    let minor = parts
        .next()
        .and_then(|p| p.parse::<u64>().ok())
        .unwrap_or(0);
    let patch = parts
        .next()
        .and_then(|p| p.parse::<u64>().ok())
        .unwrap_or(0);
    (major, minor, patch)
}

fn make_temp_dir(prefix: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("{prefix}-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            collect_rs_files(&p, out);
        } else if p.extension().and_then(|e| e.to_str()) == Some("rs") {
            out.push(p);
        }
    }
}

#[test]
fn t3code_windows_local_executable_validation_contract() {
    for (root, _) in T3CODE_REF_ROOTS {
        if let Some(support_ts) = read_ref_optional(&format!(
            "{root}/packages/provider-acp-registry/src/server/AcpRegistrySupport.ts"
        )) {
            assert!(support_ts.contains("validateLocalExecutable"));
            assert!(support_ts.contains("cmd|bat"));
        }
        if let Some(shell_ts) = read_ref_optional(&format!("{root}/packages/shared/src/shell.ts")) {
            assert!(shell_ts.contains("resolveWindowsPathExtensions"));
            assert!(shell_ts.contains("PATHEXT"));
        }
        if let Some(cfg_ts) = read_ref_optional(&format!("{root}/apps/server/src/cli/config.ts")) {
            assert!(cfg_ts.contains("T3CODE_HOME"));
        }
    }

    assert!(is_windows_batch_shim("C:\\bin\\wrapper.cmd", true));
    assert!(is_windows_batch_shim("C:\\bin\\wrapper.CMD", true));
    assert!(is_windows_batch_shim("C:\\bin\\wrapper.bat", true));
    assert!(is_windows_batch_shim("C:\\bin\\wrapper.BAT", true));
    assert!(!is_windows_batch_shim(
        "C:\\bin\\t3code-jcode-acp.exe",
        true
    ));
    assert!(!is_windows_batch_shim("/usr/local/bin/wrapper.cmd", false));

    let exts = resolve_windows_path_extensions(Some(".EXE;.CMD"));
    assert_eq!(exts, vec![".EXE".to_string(), ".CMD".to_string()]);
    assert!(!exts.iter().any(|e| e.is_empty()));
    let home = Path::new("/tmp/test-home");
    assert_eq!(expand_home_path("~/t3", home), home.join("t3"));
}

#[test]
fn t3code_mcp_bridge_headers_and_env_contract() {
    for (root, _) in T3CODE_REF_ROOTS {
        if let Some(bridge_ts) =
            read_ref_optional(&format!("{root}/apps/server/src/mcp/AcpMcpStdioBridge.ts"))
        {
            assert!(bridge_ts.contains("T3_ACP_MCP_ENDPOINT"));
            assert!(bridge_ts.contains("T3_ACP_MCP_AUTHORIZATION"));
            assert!(bridge_ts.contains("2025-06-18"));
            assert!(bridge_ts.contains("DELETE"));
            if matches!(
                *root,
                "refs/t3code/v0.1.17" | "refs/t3code/v0.1.18" | "refs/t3code/main"
            ) {
                assert!(bridge_ts.contains("mcp-method"));
                assert!(bridge_ts.contains("io.modelcontextprotocol/protocolVersion"));
            }
            if matches!(*root, "refs/t3code/v0.1.18" | "refs/t3code/main") {
                assert!(bridge_ts.contains("sessionGeneration"));
            }
        }
        if let Some(ctx_ts) = read_ref_optional(&format!(
            "{root}/apps/server/src/mcp/McpInvocationContext.ts"
        )) {
            assert!(ctx_ts.contains("t3-tool-exposure"));
            if *root != "refs/t3code/v0.1.14" {
                assert!(ctx_ts.contains("t3-link-label"));
            }
            if matches!(
                *root,
                "refs/t3code/v0.1.16"
                    | "refs/t3code/v0.1.17"
                    | "refs/t3code/v0.1.18"
                    | "refs/t3code/main"
            ) {
                assert!(ctx_ts.contains("threadGroups"));
            }
        }
        if let Some(gw_ts) = read_ref_optional(&format!("{root}/apps/server/src/mcp/McpGateway.ts"))
        {
            assert!(gw_ts.contains("/mcp/up"));
        }
        if let Some(adapter_ts) = read_ref_optional(&format!(
            "{root}/packages/provider-acp/src/server/adapter.ts"
        )) {
            assert!(adapter_ts.contains("T3_ACP_MCP_ENDPOINT"));
        }
    }

    assert_eq!(MCP_PROTOCOL_VERSION_DEFAULT, "2025-06-18");
    assert_eq!(T3_MCP_GATEWAY_PATH_SEGMENT, "/mcp/up/");
    assert!(is_remote_mcp_type("streamable_http"));
    assert!(is_remote_mcp_type("sse"));
    assert!(!is_mcp_server_enabled(
        json!({ "disabled": true }).as_object().unwrap()
    ));
    assert!(!is_mcp_server_enabled(
        json!({ "enabled": false }).as_object().unwrap()
    ));
    assert_eq!(
        expand_mcp_env_string("tok:${CARGO_PKG_NAME:-fallback}"),
        "tok:t3code-jcode-acp"
    );
    assert_eq!(
        expand_mcp_env_string("tok:${T3J_REFS_MISSING:-fallback}"),
        "tok:fallback"
    );

    let mcp_servers = json!([
        {
            "name": "t3-code",
            "type": "stdio",
            "command": "node",
            "args": ["acp-mcp-bridge"],
            "env": [
                { "name": "T3_ACP_MCP_ENDPOINT", "value": "http://127.0.0.1:43111/mcp" },
                { "name": "T3_ACP_MCP_AUTHORIZATION", "value": "Bearer t3-secret-token" }
            ],
            "headers": [
                { "name": "t3-tool-exposure", "value": "deferred" },
                { "name": "X-Custom-Header", "value": "t3-val" }
            ]
        },
        {
            "name": "github",
            "type": "stdio",
            "command": "node",
            "args": ["acp-mcp-bridge"],
            "env": [
                { "name": "T3_ACP_MCP_ENDPOINT", "value": "http://127.0.0.1:43111/mcp/up/github" },
                { "name": "T3_ACP_MCP_AUTHORIZATION", "value": "Bearer gw-token" }
            ]
        }
    ]);

    let parsed = parse_acp_mcp_servers(Some(&mcp_servers));
    assert_eq!(parsed.t3_endpoint, "http://127.0.0.1:43111/mcp");
    assert_eq!(parsed.t3_authorization, "Bearer t3-secret-token");
    assert_eq!(parsed.t3_tool_exposure, "deferred");
    assert_eq!(parsed.other_servers.len(), 1);
    match &parsed.other_servers[0] {
        ExtraMcpServer::Http { name, url, headers } => {
            assert_eq!(name, "github");
            assert_eq!(url, "http://127.0.0.1:43111/mcp/up/github");
            assert!(
                headers
                    .iter()
                    .any(|(k, v)| k.eq_ignore_ascii_case("authorization") && v == "Bearer gw-token")
            );
        }
        other => panic!("expected gateway server to become Http, got {other:?}"),
    }
    assert_eq!(
        find_header_ignore_case(&parsed.t3_headers, "Authorization"),
        "Bearer t3-secret-token"
    );
    assert_eq!(
        find_header_ignore_case(&parsed.t3_headers, "T3-Tool-Exposure"),
        "deferred"
    );

    let mut overrides = BTreeMap::new();
    overrides.insert(
        "authorization".to_string(),
        "Bearer override-token".to_string(),
    );
    let state = BridgeState {
        endpoint: parsed.t3_endpoint,
        authorization: Some(parsed.t3_authorization),
        tool_exposure: Some(parsed.t3_tool_exposure),
        headers: Some(overrides),
        ..BridgeState::default()
    };
    let merged = build_t3_headers_map(&state);
    assert_eq!(
        find_header_ignore_case(&merged, "Authorization"),
        "Bearer override-token"
    );
    assert_eq!(
        find_header_ignore_case(&merged, "t3-tool-exposure"),
        "deferred"
    );
}

#[test]
fn t3code_probe_catalog_and_command_contract() {
    for (root, _) in T3CODE_REF_ROOTS {
        if let Some(probe_ts) = read_ref_optional(&format!(
            "{root}/packages/provider-acp-registry/src/server/probe.ts"
        )) {
            if matches!(*root, "refs/t3code/v0.1.18" | "refs/t3code/main") {
                // T3 Code >= 0.1.18 (#60243) removed the 256-model cap in probe.ts.
                assert!(!probe_ts.contains("MAX_MODELS"));
            } else {
                assert!(probe_ts.contains("MAX_MODELS"));
            }
            assert!(probe_ts.contains("supportsReasoningEffort"));
            assert!(probe_ts.contains("reasoningEfforts"));
        }
        if let Some(testing_ts) = read_ref_optional(&format!(
            "{root}/packages/provider-acp-registry/src/testing.ts"
        )) {
            assert!(testing_ts.contains("normalizeAcpRegistryCommands"));
        }
        if let Some(schema_v1) = read_ref_optional(&format!(
            "{root}/packages/effect-acp/src/_generated/schema-v1.gen.ts"
        )) {
            assert!(schema_v1.contains("PlanEntry"));
            assert!(schema_v1.contains("priority"));
        }
        if let Some(schema_cur) = read_ref_optional(&format!(
            "{root}/packages/effect-acp/src/_generated/schema.gen.ts"
        )) {
            assert!(schema_cur.contains("AvailableCommand"));
        }
        if let Some(auth_state) = read_ref_optional(&format!(
            "{root}/packages/provider-acp-registry/src/server/authenticationState.ts"
        )) {
            assert!(auth_state.contains("acp-auth-"));
        }
    }

    assert_eq!(T3_ACP_MAX_MODELS, 256);
    let models_input: Vec<Value> = (0..(T3_ACP_MAX_MODELS + 5))
        .map(|i| json!({ "modelId": format!("m-{i}") }))
        .collect();
    let bounded = bound_models_for_t3(
        models_input,
        "modelId",
        &format!("m-{}", T3_ACP_MAX_MODELS + 2),
    );
    assert_eq!(bounded.len(), T3_ACP_MAX_MODELS);
    assert!(
        bounded
            .iter()
            .any(|m| m["modelId"] == format!("m-{}", T3_ACP_MAX_MODELS + 2))
    );

    let meta = ModelReasoningMeta {
        supports_reasoning_effort: true,
        reasoning_effort: Some("high".to_string()),
        reasoning_efforts: Some(vec![
            ReasoningOptionInfo {
                value: "medium".to_string(),
                label: "Medium".to_string(),
            },
            ReasoningOptionInfo {
                value: "high".to_string(),
                label: "High".to_string(),
            },
        ]),
    };
    let meta_val = serde_json::to_value(&meta).expect("serialize ModelReasoningMeta");
    assert_eq!(meta_val.get("supportsReasoningEffort"), Some(&json!(true)));
    assert_eq!(meta_val.get("reasoningEffort"), Some(&json!("high")));
    assert_eq!(
        meta_val
            .get("reasoningEfforts")
            .and_then(|v| v.as_array())
            .map(Vec::len),
        Some(2)
    );

    let tmp = make_temp_dir("t3j-refs-skills");
    let home = tmp.join("home");
    let project = tmp.join("project");
    fs::create_dir_all(&home).expect("create home dir");
    fs::create_dir_all(&project).expect("create project dir");

    let mut paths = AppPaths::from_env();
    paths.home_dir = home.clone();
    paths.t3_dir = home.join(".t3");
    paths.jcode_dir = home.join(".jcode");
    paths.appdata = home.join("appdata");
    paths.local_appdata = home.join("localappdata");

    assert!(
        get_t3_acp_auth_cache_path(&paths.t3_dir, "jcode")
            .to_string_lossy()
            .contains("acp-auth-")
    );
    assert!(
        get_t3_acp_model_options_cache_path(&paths.t3_dir, "jcode")
            .to_string_lossy()
            .contains("acp-model-options-")
    );

    let raw_cmds = vec![
        json!({ "name": "compact", "description": "Compact context" }),
        json!({ "name": "$brainstorming", "description": "Brainstorm feature design" }),
    ];
    let mut known = HashSet::new();
    let normalized = build_normalized_available_commands(
        Some(&raw_cmds),
        &mut known,
        project.to_string_lossy().as_ref(),
        &paths,
        false,
        true,
    );

    let names: Vec<String> = normalized
        .iter()
        .filter_map(|v| v.get("name").and_then(Value::as_str).map(str::to_string))
        .collect();
    assert!(names.iter().any(|n| n == "compact"));
    assert!(names.iter().any(|n| n == "$brainstorming"));
    assert!(names.iter().any(|n| n == "ag"));
    assert!(names.iter().any(|n| n == "usage"));
    for entry in &normalized {
        let name = entry.get("name").and_then(Value::as_str).unwrap_or("");
        assert!(
            entry.get("description").and_then(Value::as_str).is_some(),
            "command entry description for {name} must be present"
        );
    }

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn t3code_antigravity_profile_layout_and_usage_contract() {
    for (root, _) in T3CODE_REF_ROOTS {
        if let Some(usage_ts) = read_ref_optional(&format!(
            "{root}/apps/server/src/provider/antigravityUsageLimits.ts"
        )) {
            assert!(usage_ts.contains("antigravity-acp"));
            assert!(usage_ts.contains("antigravity-oauth-token"));
            assert!(usage_ts.contains("usage-home"));
        }
        if let Some(install_ts) = read_ref_optional(&format!(
            "{root}/apps/server/src/provider/AntigravityInstallation.ts"
        )) {
            assert!(install_ts.contains(".install-complete.json"));
        }
        if let Some(auth_sup_ts) = read_ref_optional(&format!(
            "{root}/apps/server/src/provider/antigravityAuthSupport.ts"
        )) {
            assert!(auth_sup_ts.contains("GEMINI_API_KEY"));
        }
        if matches!(
            *root,
            "refs/t3code/v0.1.17" | "refs/t3code/v0.1.18" | "refs/t3code/main"
        ) && let Some(ag_sup_ts) = read_ref_optional(&format!(
            "{root}/apps/server/src/provider/acp/AntigravityAcpSupport.ts"
        )) {
            assert!(ag_sup_ts.contains("eagerMcpServers"));
        }
    }

    assert!(REMOVED_ANTIGRAVITY_ENV_KEYS.contains(&"GEMINI_API_KEY"));

    let tmp = make_temp_dir("t3j-refs-ag-profile");
    fs::create_dir_all(tmp.join("caches")).expect("create caches dir");
    let meta = load_t3_antigravity_cache_meta(&tmp);
    assert!(!meta.is_empty());

    let hash = "abc123def456";
    let token_dir = tmp
        .join("userdata")
        .join("providers")
        .join("antigravity")
        .join(hash)
        .join("antigravity-acp");
    fs::create_dir_all(&token_dir).expect("create token dir");
    fs::write(
        token_dir.join("antigravity-oauth-token"),
        serde_json::to_string(&json!({
            "id_token_email": "alice@example.com",
            "token": {
                "access_token": "tok-access",
                "refresh_token": "tok-refresh",
                "expiry_timestamp": 1_893_456_000_u64
            }
        }))
        .expect("serialize oauth token"),
    )
    .expect("write oauth token");

    let discovered = discover_t3_antigravity_accounts(&tmp);
    assert_eq!(discovered.len(), 1);
    assert_eq!(discovered[0].mode, AccountMode::T3);
    assert_eq!(discovered[0].hash, hash);
    assert_eq!(discovered[0].email, "alice@example.com");
    assert_eq!(discovered[0].expires_at, 1_893_456_000_000_u64);

    let usage = parse_agy_usage_json(
        &json!({
            "status": "SUCCESS",
            "command": {
                "name": "usage",
                "data": {
                    "groups": [{
                        "name": "Gemini",
                        "buckets": [{
                            "id": "g-5h",
                            "window": "5h",
                            "remaining_fraction": 0.75
                        }]
                    }]
                }
            }
        })
        .to_string(),
    )
    .expect("parse_agy_usage_json");
    assert_eq!(usage.windows[0].kind.as_deref(), Some("session"));
    assert_eq!(usage.windows[0].window_duration_mins, Some(300));

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn jcode_acp_protocol_and_mcp_validation_contract() {
    for (root, _) in JCODE_REF_ROOTS {
        if let Some(acp_rs) = read_ref_optional(&format!("{root}/src/cli/acp.rs")) {
            assert!(acp_rs.contains("\"session/set_config_option\""));
            assert!(acp_rs.contains("\"session/set_model\""));
            assert!(acp_rs.contains("\"session/set_reasoning_effort\""));
            assert!(acp_rs.contains("\"session/fork\""));
            assert!(acp_rs.contains("\"session/close\""));
            assert!(acp_rs.contains("\"available_commands_update\""));
            assert!(acp_rs.contains("\"usage_update\""));
            assert!(acp_rs.contains("\"todo\" => \"Updating plan\""));
        }
        if let Some(validation_rs) =
            read_ref_optional(&format!("{root}/src/cli/acp_parameter_validation.rs"))
        {
            assert!(validation_rs.contains("ACP session-scoped MCP servers are not supported"));
        }
        if let Some(skill_rs) = read_ref_optional(&format!("{root}/crates/jcode-base/src/skill.rs"))
        {
            assert!(skill_rs.contains("parse_frontmatter_lenient"));
        }
        if let Some(mcp_proto_rs) =
            read_ref_optional(&format!("{root}/crates/jcode-base/src/mcp/protocol.rs"))
        {
            assert!(mcp_proto_rs.contains("JCODE_DISABLE_CLAUDE_MCP"));
        }
        if let Some(lifecycle_rs) = read_ref_optional(&format!(
            "{root}/crates/jcode-app-core/src/server/lifecycle.rs"
        )) {
            assert!(lifecycle_rs.contains("JCODE_TEMP_SERVER"));
            assert!(lifecycle_rs.contains("JCODE_SERVER_OWNER_PID"));
        }
        if let Some(socket_rs) = read_ref_optional(&format!(
            "{root}/crates/jcode-app-core/src/server/socket.rs"
        )) {
            assert!(socket_rs.contains("debug.sock"));
        }
    }
    for (root, _) in T3CODE_REF_ROOTS {
        if let Some(session_rt) = read_ref_optional(&format!(
            "{root}/packages/provider-acp/src/server/AcpSessionRuntime.ts"
        )) {
            assert!(session_rt.contains("session/fork"));
            if matches!(
                *root,
                "refs/t3code/v0.1.16"
                    | "refs/t3code/v0.1.17"
                    | "refs/t3code/v0.1.18"
                    | "refs/t3code/main"
            ) {
                assert!(session_rt.contains("readonly newSession:"));
            }
        }
        if *root != "refs/t3code/v0.1.14" {
            if let Some(auth_ts) = read_ref_optional(&format!(
                "{root}/packages/provider-acp-registry/src/server/auth.ts"
            )) {
                assert!(auth_ts.contains("describeFailure"));
            }
            if let Some(tg_ts) = read_ref_optional(&format!(
                "{root}/packages/provider-acp-registry/src/server/textGeneration.ts"
            )) {
                assert!(tg_ts.contains("timesResponse: true"));
            }
        }
        if matches!(
            *root,
            "refs/t3code/v0.1.16"
                | "refs/t3code/v0.1.17"
                | "refs/t3code/v0.1.18"
                | "refs/t3code/main"
        ) && let Some(adapter_ts) = read_ref_optional(&format!(
            "{root}/packages/provider-acp/src/server/adapter.ts"
        )) {
            assert!(adapter_ts.contains("startFreshSession"));
        }
        if matches!(
            *root,
            "refs/t3code/v0.1.17" | "refs/t3code/v0.1.18" | "refs/t3code/main"
        ) && let Some(reg_adapter_ts) = read_ref_optional(&format!(
            "{root}/packages/provider-acp-registry/src/server/adapter.ts"
        )) {
            assert!(reg_adapter_ts.contains("export const makeAcpRegistryAdapter ="));
        }
    }
    for (root, min_ver) in JCODE_REF_ROOTS {
        if *min_ver >= SemVer::new(1, 5, 0)
            && let Some(catalog_rs) = read_ref_optional(&format!(
                "{root}/crates/jcode-provider-metadata/src/catalog.rs"
            ))
        {
            assert!(catalog_rs.contains("moonshotai"));
            assert!(catalog_rs.contains("302ai"));
            assert!(catalog_rs.contains("celeris"));
        }
        if *min_ver >= SemVer::new(1, 6, 1) {
            if let Some(sub_rs) = read_ref_optional(&format!("{root}/src/cli/acp/subagents.rs")) {
                assert!(sub_rs.contains("subagent_update"));
            }
            if let Some(notice_rs) = read_ref_optional(&format!("{root}/src/cli/acp/notices.rs")) {
                assert!(notice_rs.contains("notice"));
            }
        }
        if *min_ver >= SemVer::new(1, 11, 8)
            && let Some(usage_rs) = read_ref_optional(&format!("{root}/src/cli/acp/usage.rs"))
        {
            assert!(!usage_rs.is_empty());
        }
    }

    let reg = build_provider_registry(&[]);
    assert_eq!(resolve_provider_id("moonshot", &reg), "moonshotai");
    assert_eq!(resolve_provider_id("302ai", &reg), "302ai");
    assert_eq!(resolve_provider_id("celeris", &reg), "celeris");

    let tmp = make_temp_dir("t3j-refs-skill-fm");
    let skill_md = tmp.join("SKILL.md");
    fs::write(
        &skill_md,
        "---\nname: test\ndescription: |\n  line1\n  line2\n---\n",
    )
    .unwrap();
    let fm = parse_skill_frontmatter(&skill_md);
    assert_eq!(
        fm.get("description").map(String::as_str),
        Some("line1 line2")
    );
    let _ = fs::remove_dir_all(&tmp);

    let mut tracker = PlanTracker::new();
    let msg = json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": "sess-1",
            "update": {
                "sessionUpdate": "tool_call",
                "toolCallId": "tc-todo-1",
                "title": "Updating plan",
                "rawInput": {
                    "plan": { "title": "Release checklist" },
                    "todos": [
                        { "content": "Clean root layout", "status": "completed", "priority": "high" },
                        { "content": "Run contract tests", "status": "in_progress" }
                    ]
                }
            }
        }
    });

    let emitted = tracker.maybe_emit_plan_update(&msg);
    assert_eq!(emitted.len(), 1);
    let update = emitted[0]
        .pointer("/params/update")
        .expect("plan_update update payload");
    assert_eq!(update.get("sessionUpdate"), Some(&json!("plan_update")));
    assert_eq!(
        update.pointer("/plan/planId"),
        Some(&json!("Release checklist"))
    );
    assert_eq!(
        update
            .pointer("/plan/entries")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(2)
    );
    assert_eq!(
        update.pointer("/plan/entries/1/priority"),
        Some(&json!("medium"))
    );

    for (root, _) in JCODE_REF_ROOTS {
        if let Some(provider_mod_rs) =
            read_ref_optional(&format!("{root}/crates/jcode-base/src/provider/mod.rs"))
        {
            assert!(provider_mod_rs.contains("\"claude-oauth\""));
            assert!(provider_mod_rs.contains("\"openai-oauth\""));
            assert!(provider_mod_rs.contains("set_model_on_saved_account"));
        }
        if let Some(acct_sel_rs) = read_ref_optional(&format!(
            "{root}/crates/jcode-base/src/provider/account_selection.rs"
        )) {
            assert!(acct_sel_rs.contains("fn set_model_on_saved_account"));
        }
        if let Some(claude_auth_rs) =
            read_ref_optional(&format!("{root}/crates/jcode-base/src/auth/claude.rs"))
        {
            assert!(claude_auth_rs.contains("anthropic_accounts"));
            assert!(claude_auth_rs.contains("active_anthropic_account"));
        }
        if let Some(codex_auth_rs) =
            read_ref_optional(&format!("{root}/crates/jcode-base/src/auth/codex.rs"))
        {
            assert!(codex_auth_rs.contains("openai_accounts"));
            assert!(codex_auth_rs.contains("active_openai_account"));
        }
        if let Some(env_overrides_rs) = read_ref_optional(&format!(
            "{root}/crates/jcode-base/src/config/env_overrides.rs"
        )) {
            assert!(env_overrides_rs.contains("JCODE_CROSS_PROVIDER_FAILOVER"));
            assert!(env_overrides_rs.contains("JCODE_SAME_PROVIDER_ACCOUNT_FAILOVER"));
        }
        if let Some(account_pool_rs) = read_ref_optional(&format!(
            "{root}/crates/jcode-base/src/auth/account_pool.rs"
        )) {
            assert!(account_pool_rs.contains("account-pool.json"));
            assert!(account_pool_rs.contains("excluded"));
        }
    }

    let oauth_tmp = make_temp_dir("t3j-refs-oauth");
    fs::write(
        oauth_tmp.join("auth.json"),
        serde_json::to_string(&json!({
            "anthropic_accounts": [
                { "label": "claude-1", "email": "alice@example.com" },
                { "label": "claude-2", "email": "bob@example.com" }
            ],
            "active_anthropic_account": "claude-2"
        }))
        .unwrap(),
    )
    .unwrap();
    let discovered_oauth = discover_jcode_oauth_accounts("claude", &oauth_tmp);
    assert_eq!(discovered_oauth.active_label.as_deref(), Some("claude-2"));
    assert_eq!(discovered_oauth.accounts.len(), 2);
    assert!(
        discover_jcode_oauth_accounts("anthropic-api", &oauth_tmp)
            .accounts
            .is_empty()
    );
    let _ = fs::remove_dir_all(&oauth_tmp);
}

#[test]
fn jcode_antigravity_cli_shim_and_version_contract() {
    assert_eq!(parse_semver_triplet("v0.1.14"), (0, 1, 14));
    assert_eq!(parse_semver_triplet("1.4.9-beta.1"), (1, 4, 9));

    for (root, min_ver) in JCODE_REF_ROOTS {
        if let Some(auth_rs) =
            read_ref_optional(&format!("{root}/crates/jcode-base/src/auth/antigravity.rs"))
        {
            assert!(auth_rs.contains("JCODE_ANTIGRAVITY_CLI"));
        }
        if let Some(transport_rs) = read_ref_optional(&format!(
            "{root}/crates/jcode-provider-antigravity-runtime/src/transport.rs"
        )) {
            assert!(transport_rs.contains(".arg(\"acp\")"));
            if *min_ver >= SemVer::new(1, 5, 0) {
                assert!(transport_rs.contains("Antigravity context:"));
            }
        }
        if let Some(jcode_cargo) = read_ref_optional(&format!("{root}/Cargo.toml")) {
            let mut in_package = false;
            let mut jcode_ver_str = None;
            for line in jcode_cargo.lines() {
                let trimmed = line.trim();
                if trimmed.starts_with('[') && trimmed.ends_with(']') {
                    in_package = trimmed == "[package]";
                    continue;
                }
                if in_package
                    && trimmed.starts_with("version")
                    && let Some((_, rhs)) = trimmed.split_once('=')
                {
                    jcode_ver_str = Some(rhs.trim().trim_matches('"').to_string());
                    break;
                }
            }
            let jcode_ver_str = jcode_ver_str.expect("jcode Cargo.toml [package] version");
            let jcode_ver = SemVer::parse(&jcode_ver_str).expect("parse jcode semver");
            assert!(
                jcode_ver >= *min_ver,
                "expected {root} >= {min_ver}, got {jcode_ver_str}"
            );
        }
    }
    for (root, min_ver) in T3CODE_REF_ROOTS {
        if let Some(t3_pkg_json) = read_ref_optional(&format!("{root}/apps/server/package.json")) {
            let t3_pkg: Value = serde_json::from_str(&t3_pkg_json)
                .unwrap_or_else(|e| panic!("parse {root}/apps/server/package.json: {e}"));
            let t3_ver_str = t3_pkg
                .get("version")
                .and_then(Value::as_str)
                .expect("t3code version string");
            let t3_ver = SemVer::parse(t3_ver_str).expect("parse t3code semver");
            assert!(
                t3_ver >= *min_ver,
                "expected {root} >= {min_ver}, got {t3_ver_str}"
            );
        }
    }
}

#[test]
fn t3code_elicitation_form_and_antigravity_contract() {
    for (root, _) in T3CODE_REF_ROOTS {
        if let Some(adapter_ts) = read_ref_optional(&format!(
            "{root}/packages/provider-acp/src/server/adapter.ts"
        )) {
            assert!(adapter_ts.contains("handleElicitation"));
            assert!(adapter_ts.contains("cognition.ai/allowOther"));
            assert!(adapter_ts.contains("elicitation: { form: {}"));
        }
        if let Some(form_ts) = read_ref_optional(&format!(
            "{root}/packages/provider-acp/src/server/elicitationForm.ts"
        )) {
            assert!(form_ts.contains("export function parseElicitationForm"));
            assert!(form_ts.contains("multiChoice"));
        }
        if let Some(ag_proto_ts) = read_ref_optional(&format!(
            "{root}/apps/server/src/provider/acp/AntigravityProtocol.ts"
        )) {
            assert!(ag_proto_ts.contains("extractAntigravityElicitationForm"));
        }
    }
    for (root, _) in JCODE_REF_ROOTS {
        if let Some(transport_rs) = read_ref_optional(&format!(
            "{root}/crates/jcode-provider-antigravity-runtime/src/transport.rs"
        )) {
            assert!(transport_rs.contains("clientCapabilities"));
            assert!(transport_rs.contains("session/request_permission"));
        }
    }

    assert!(client_supports_form_elicitation(&json!({
        "clientCapabilities": { "elicitation": { "form": {} } }
    })));
    let (params, _) = build_ask_question_elicitation_params(&json!({
        "questions": [{
            "header": "Mode",
            "question": "Pick mode?",
            "options": ["fast", "thorough"]
        }]
    }))
    .unwrap();
    assert_eq!(params["mode"], "form");
    assert_eq!(params["_meta"]["cognition.ai/allowOther"], true);

    let normalized = normalize_antigravity_elicitation_params(json!({
        "mode": "form",
        "message": "The agent has 1 question.",
        "requestedSchema": {
            "type": "object",
            "properties": {
                "q1": {
                    "type": "string",
                    "title": "Proceed?",
                    "oneOf": [{ "const": "1", "title": "Yes" }]
                }
            }
        }
    }));
    assert_eq!(
        normalized["requestedSchema"]["properties"]["q1"]["description"],
        "Proceed?"
    );
}

#[test]
fn src_ref_comments_point_to_valid_upstream_paths() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let mut rs_files = Vec::new();
    collect_rs_files(&manifest_dir.join("src"), &mut rs_files);
    assert!(!rs_files.is_empty());

    let mut ref_paths = Vec::new();
    for file in rs_files {
        let content = fs::read_to_string(&file).expect("read src file");
        for line in content.lines() {
            if let Some(idx) = line.find("// Ref:") {
                let tail = line[idx + 7..].trim();
                for token in tail.split_whitespace() {
                    let cleaned = token.trim_matches(|c| matches!(c, '(' | ')' | ',' | ';'));
                    if cleaned.starts_with("refs/") {
                        let valid_prefix = T3CODE_REF_ROOTS
                            .iter()
                            .chain(JCODE_REF_ROOTS.iter())
                            .any(|(root, _)| cleaned.starts_with(&format!("{root}/")));
                        assert!(
                            valid_prefix,
                            "unexpected Ref target {cleaned} in {}",
                            file.display()
                        );
                        ref_paths.push((file.clone(), cleaned.to_string()));
                    }
                }
            }
        }
    }
    assert!(
        !ref_paths.is_empty(),
        "expected // Ref: comments under src/"
    );

    let refs_populated = read_ref_optional("refs/t3code/main/apps/server/package.json").is_some()
        && read_ref_optional("refs/jcode/master/Cargo.toml").is_some();
    if refs_populated {
        for (src_file, rel_ref) in ref_paths {
            let target = manifest_dir.join(&rel_ref);
            assert!(
                target.is_file(),
                "{} cites missing upstream file {}",
                src_file.display(),
                rel_ref
            );
        }
    }
}

#[test]
fn cargo_toml_compatibility_metadata_matches_runtime_constants() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let cargo_toml = fs::read_to_string(manifest_dir.join("Cargo.toml")).expect("read Cargo.toml");
    let mut in_compat = false;
    let mut map = BTreeMap::new();
    for line in cargo_toml.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_compat = trimmed == "[package.metadata.compatibility]";
            continue;
        }
        if in_compat && let Some((k, v)) = trimmed.split_once('=') {
            map.insert(k.trim().to_string(), v.trim().trim_matches('"').to_string());
        }
    }
    assert_eq!(
        map.get("t3code_min").map(String::as_str),
        Some(T3CODE_MIN_VERSION.to_string().as_str())
    );
    assert_eq!(
        map.get("t3code_tested").map(String::as_str),
        Some(T3CODE_TESTED_VERSION.to_string().as_str())
    );
    assert_eq!(
        map.get("jcode_min").map(String::as_str),
        Some(JCODE_MIN_VERSION.to_string().as_str())
    );
    assert_eq!(
        map.get("jcode_tested").map(String::as_str),
        Some(JCODE_TESTED_VERSION.to_string().as_str())
    );
    assert_eq!(
        map.get("agy_min").map(String::as_str),
        Some(AGY_MIN_VERSION.to_string().as_str())
    );
    assert_eq!(
        map.get("agy_tested").map(String::as_str),
        Some(AGY_TESTED_VERSION.to_string().as_str())
    );
}

#[test]
fn t3_installed_server_asar_dry_run_patch_contract() {
    let target_path = find_t3_resources_dir(None).or_else(|| find_t3_standalone_binary(None));
    let Some(target) = target_path else {
        if std::env::var("T3CODE_JCODE_REQUIRE_ASAR").as_deref() == Ok("1") {
            panic!(
                "T3CODE_JCODE_REQUIRE_ASAR=1 requires an installed T3 Code server.asar or standalone t3 binary"
            );
        }
        return;
    };
    let mut all = EffectiveExperiments::default();
    all.set_all(true);
    let target_str = target.to_string_lossy().into_owned();
    let report = apply_t3_patch(Some(&target_str), &all, true)
        .unwrap_or_else(|e| panic!("T3 dry-run patch failed for {target_str}: {e}"));
    assert!(
        matches!(report.state, T3PatchState::Patched(_)),
        "expected Patched dry-run state, got {:?}",
        report.state
    );
    assert!(
        report.warnings.is_empty(),
        "expected zero dry-run patch warnings for {target_str}, got {:?}",
        report.warnings
    );
}

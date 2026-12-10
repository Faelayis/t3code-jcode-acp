use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use t3code_jcode_acp::accounts::discovery::{
    AntigravityUsageWindow, discover_jcode_oauth_accounts, discover_t3_antigravity_accounts,
    is_jcode_oauth_pool_failover_enabled_with_env, load_t3_antigravity_cache_meta,
};
use t3code_jcode_acp::accounts::switch_ag::{parse_agy_usage_json, sort_antigravity_usage_windows};
use t3code_jcode_acp::acp::catalog::{
    bound_models_for_t3, bound_models_for_t3_with_limit, build_model_reasoning_meta, load_catalog,
};
use t3code_jcode_acp::acp::labels::{
    compare_model_names, extract_effort_from_raw_model, format_effort_label,
    is_antigravity_broken_pipe_error, is_likely_auth_error_message,
    is_unsupported_reasoning_effort_error, normalize_merge_key, to_title_case_label,
};
use t3code_jcode_acp::acp::plan::{
    PlanTracker, annotate_subagent_tool_call, extract_plan_title, normalize_plan_priority,
};
use t3code_jcode_acp::acp::proxy::parse_experiment_ask_action;
use t3code_jcode_acp::acp::skills::{
    build_normalized_available_commands, parse_skill_frontmatter, rewrite_dollar_skills_in_text,
};
use t3code_jcode_acp::acp::tokens::TokenTracker;
use t3code_jcode_acp::acp::types::{
    CatalogCachePayload, JcodeModelRoute, ModelCatalog, ProviderRoute, T3_ACP_MAX_MODELS,
    T3_EXP_MAX_MODELS, UnifiedModelEntry,
};
use t3code_jcode_acp::commands::experiments::{
    disable_experiments_completely, find_windows_t3_executable, macos_app_name_from_resources_dir,
    parse_yes_no,
};
use t3code_jcode_acp::core::asar::{AsarArchive, write_minimal_asar};
use t3code_jcode_acp::core::config::{
    AcpConfig, CatalogFingerprintParams, EffectiveExperiments, ExperimentsConfig,
    compute_catalog_fingerprint, parse_experiment_args, read_acp_config,
};
use t3code_jcode_acp::core::model_names::{
    clean_registry_display_name, create_model_name_resolver, format_model_display_name,
    format_model_with_provider_label, get_models_dev_cache_path, parse_models_dev_payload,
};
use t3code_jcode_acp::core::paths::{
    AppPaths, expand_home_path, resolve_t3_managed_agy_bin, sha256_hex, unix_millis_now,
};
use t3code_jcode_acp::core::providers::{
    JcodeProviderInfo, build_provider_registry, filter_and_order_providers, matches_usage_heading,
    resolve_provider_id, resolve_usage_target_provider,
};
use t3code_jcode_acp::core::sea::{SeaArchive, fit_exact_byte_len, write_minimal_sea_elf};
use t3code_jcode_acp::core::t3_patch::{
    ProviderUpdatesPatchContext, QuotaPatchContext, T3PatchState, apply_t3_patch, inspect_t3_patch,
    parse_patch_marker, patch_model_picker_model_icons, patch_runtime_layer_js,
    patch_runtime_layer_js_with_updates, revert_t3_patch,
};

fn make_temp_dir(prefix: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("{prefix}-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn model_names_3_layers_and_dynamic_casing() {
    let tmp = make_temp_dir("t3j-model-names");
    let t3_dir = tmp.join("t3");
    let jcode_dir = tmp.join("jcode");
    fs::create_dir_all(t3_dir.join("userdata")).unwrap();
    fs::create_dir_all(t3_dir.join("caches")).unwrap();
    fs::create_dir_all(jcode_dir.join("cache")).unwrap();

    fs::write(
        t3_dir.join("caches").join("antigravity.json"),
        serde_json::to_string(&json!({
            "models": [
                { "slug": "gemini-4-neon", "name": "Gemini 4 Neon" },
                { "slug": "gemini-pro-orchestrator-argon", "name": "Orchestrator (Argon)" }
            ]
        }))
        .unwrap(),
    )
    .unwrap();

    fs::write(
        t3_dir.join("userdata").join("model-manifest.json"),
        serde_json::to_string(&json!({
            "manifest": {
                "providers": {
                    "openai": { "models": [{ "slug": "gpt-5.6-luna", "name": "GPT-5.6 Luna" }] }
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let (names, token_casing) = parse_models_dev_payload(&json!({
        "zai/glm-5": { "id": "zai/glm-5", "name": "Zhipu: GLM-5 (latest)" },
        "openrouter/deepseek-v3.2": { "id": "openrouter/deepseek-v3.2", "name": "DeepSeek V3.2" }
    }));
    assert_eq!(names.get("glm-5").map(String::as_str), Some("GLM-5"));
    assert_eq!(
        names.get("deepseek-v3.2").map(String::as_str),
        Some("DeepSeek V3.2")
    );
    assert_eq!(token_casing.get("glm").map(String::as_str), Some("GLM"));

    fs::write(
        jcode_dir.join("models-dev-names-cache.json"),
        serde_json::to_string(&json!({
            "fetchedAt": 9999999999999u64,
            "names": names,
            "tokenCasing": token_casing
        }))
        .unwrap(),
    )
    .unwrap();

    let resolver = create_model_name_resolver(&jcode_dir, &t3_dir, None);
    assert_eq!(
        format_model_display_name("gpt-5.6-luna", Some(&resolver)),
        "GPT-5.6 Luna"
    );
    assert_eq!(
        format_model_display_name("gemini-4-neon", Some(&resolver)),
        "Gemini 4 Neon"
    );
    assert_eq!(
        format_model_display_name("gemini-pro-orchestrator-argon", Some(&resolver)),
        "Gemini Orchestrator (Argon)"
    );
    assert_eq!(
        format_model_display_name("antigravity/gemini-pro-orchestrator-argon", Some(&resolver)),
        "Gemini Orchestrator (Argon)"
    );
    assert_eq!(format_model_display_name("glm-5", Some(&resolver)), "GLM-5");
    assert_eq!(
        format_model_display_name("glm-4.7-flash", Some(&resolver)),
        "GLM 4.7 Flash"
    );
    assert_eq!(
        format_model_display_name("qwen3:32b", Some(&resolver)),
        "Qwen3:32B"
    );
    assert_eq!(
        format_model_with_provider_label("Claude Sonnet 4.6 (Copilot)", "OC Go"),
        "Claude Sonnet 4.6 Copilot (OC Go)"
    );
    assert_eq!(clean_registry_display_name("gpt-5.2"), "");
    assert_eq!(clean_registry_display_name("o3-mini"), "o3-mini");

    let _ = fs::remove_dir_all(tmp);
}

#[test]
fn providers_resolution_filtering_and_usage_matching() {
    let reg = build_provider_registry(&[JcodeProviderInfo {
        id: "custom-prov".to_string(),
        display_name: "Custom Prov".to_string(),
        auth_kind: "API key".to_string(),
        aliases: vec!["cp".to_string()],
    }]);

    assert_eq!(resolve_provider_id("Z.AI", &reg), "zai");
    assert_eq!(resolve_provider_id("cp", &reg), "custom-prov");
    assert_eq!(
        resolve_usage_target_provider("oc", "openai", &reg),
        "opencode-go"
    );
    assert!(matches_usage_heading("OpenAI", "openai", &reg));
    assert!(matches_usage_heading("GitHub Copilot", "copilot", &reg));

    let cfg = AcpConfig {
        enabled_providers: vec!["openai".to_string(), "zai".to_string()],
        disabled_providers: vec!["zai".to_string()],
        provider_order: vec!["zai".to_string(), "openai".to_string()],
        models_dev_sync: true,
        ..AcpConfig::default()
    };
    let ordered = filter_and_order_providers(
        &[
            "copilot".to_string(),
            "openai".to_string(),
            "zai".to_string(),
        ],
        &cfg,
    );
    assert_eq!(ordered, vec!["openai".to_string()]);
}

#[test]
fn labels_sorting_efforts_and_error_classifiers() {
    assert_eq!(
        compare_model_names("gpt-5.6", "gpt-5.4"),
        std::cmp::Ordering::Less
    );
    assert_eq!(
        compare_model_names("Claude Opus 5.5", "Claude Opus 4.6"),
        std::cmp::Ordering::Less
    );
    assert_eq!(
        compare_model_names("Claude Opus 4.6", "Claude Opus 4.6 Fast"),
        std::cmp::Ordering::Less
    );
    assert_eq!(
        compare_model_names("Claude Opus 4.6 Fast", "Claude Sonnet 4"),
        std::cmp::Ordering::Less
    );
    assert_eq!(
        compare_model_names("GPT-6 Luna", "GPT-5.6 Luna"),
        std::cmp::Ordering::Less
    );
    assert_eq!(
        compare_model_names("GPT-5.6 Luna", "GPT 5.6 Pro [web]"),
        std::cmp::Ordering::Less
    );
    assert_eq!(
        compare_model_names("GPT-5.4", "GPT-5.4 Pro"),
        std::cmp::Ordering::Less
    );
    assert_eq!(
        compare_model_names("GPT-5.4 Pro", "GPT Reserve"),
        std::cmp::Ordering::Less
    );
    assert_eq!(
        compare_model_names("MiniMax M4", "MiniMax M3.1 Flash"),
        std::cmp::Ordering::Less
    );
    assert_eq!(
        compare_model_names("MiniMax M3.1 Flash", "MiniMax-M3"),
        std::cmp::Ordering::Less
    );
    assert_eq!(
        compare_model_names("Qwen4 Max", "Qwen3.8 Flash"),
        std::cmp::Ordering::Less
    );
    assert_eq!(
        normalize_merge_key("claude-sonnet-4.6"),
        "claude-sonnet-4-6"
    );
    assert_eq!(
        extract_effort_from_raw_model("antigravity:gemini-4-neon-xhigh").as_deref(),
        Some("xhigh")
    );
    assert_eq!(format_effort_label("xhigh", None), "Extra High");
    assert_eq!(to_title_case_label("reasoningEffort"), "Reasoning Effort");
    assert!(is_unsupported_reasoning_effort_error(&json!({
        "message": "reasoning_effort is not supported"
    })));
    assert!(is_likely_auth_error_message("401 unauthorized token"));
    assert!(is_antigravity_broken_pipe_error(&json!({
        "message": "ACP subprocess closed stdout (broken pipe)"
    })));
}

#[test]
fn catalog_omits_static_meta_when_providers_present() {
    let entry = UnifiedModelEntry {
        id: "claude-sonnet-4.6".to_string(),
        name: "Claude Sonnet 4.6".to_string(),
        primary_provider: "antigravity".to_string(),
        providers: vec![ProviderRoute {
            provider_id: "antigravity".to_string(),
            provider_label: "Antigravity".to_string(),
            default_raw: "claude-sonnet-4.6".to_string(),
            jcode_target: "antigravity:claude-sonnet-4.6".to_string(),
            variants: None,
            raw_slugs: vec!["claude-sonnet-4.6".to_string()],
        }],
        entry_key: "claude-sonnet-4-6".to_string(),
    };
    assert!(
        build_model_reasoning_meta(&entry, &HashMap::new(), &[], "medium").is_none(),
        "must omit static _meta so T3 probes Provider & Account"
    );

    // Also test catalog loading when binary missing gracefully yields empty
    let tmp = make_temp_dir("t3j-cat-empty");
    let mut paths = AppPaths::from_env();
    paths.t3_dir = tmp.join("t3");
    paths.jcode_dir = tmp.join("jcode");
    paths.jcode_bin = tmp.join("nonexistent-jcode").to_string_lossy().into_owned();
    let cache = paths.jcode_dir.join("cat.json");
    let bundle = load_catalog(&paths, true, &[], &cache, 60_000);
    assert!(bundle.catalog.exposed_list.is_empty());
    let _ = fs::remove_dir_all(tmp);
}

#[test]
fn skills_discovery_and_dollar_rewrites() {
    let tmp = make_temp_dir("t3j-skills");
    let mut paths = AppPaths::from_env();
    paths.home_dir = tmp.join("home");
    paths.appdata = tmp.join("appdata");
    paths.jcode_dir = tmp.join("jcode");
    let ws = tmp.join("repo");
    let skill_dir = ws.join(".jcode").join("skills").join("brainstorming");
    fs::create_dir_all(&skill_dir).unwrap();
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: brainstorming\ndescription: Explore design first\n---\nBody\n",
    )
    .unwrap();

    let mut known = HashSet::new();
    let raw = vec![json!({ "name": "brainstorming", "description": "Explore" })];
    let cmds = build_normalized_available_commands(
        Some(&raw),
        &mut known,
        &ws.to_string_lossy(),
        &paths,
        false,
        true,
    );
    assert!(cmds.iter().any(|c| c["name"] == "$brainstorming"));
    assert!(cmds.iter().any(|c| c["name"] == "ag"));

    let rewritten = rewrite_dollar_skills_in_text(
        "<user_request>\nContext line\nUser message:\n$brainstorming design API\n</user_request>",
        &known,
        &ws.to_string_lossy(),
        &paths,
    );
    assert!(rewritten.contains("Load and use the \"brainstorming\" skill"));
    assert!(rewritten.contains("design API"));

    let untouched =
        rewrite_dollar_skills_in_text("echo $PATH and $100", &known, &ws.to_string_lossy(), &paths);
    assert_eq!(untouched, "echo $PATH and $100");

    let _ = fs::remove_dir_all(tmp);
}

#[test]
fn plan_and_token_trackers_emit_expected_updates() {
    let mut plan = PlanTracker::new();
    let msg1 = json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": "s1",
            "update": {
                "sessionUpdate": "tool_call",
                "toolCallId": "t1",
                "title": "Updating plan",
                "rawInput": {
                    "plan": { "title": "Plan A" },
                    "todos": [{ "content": "Task 1", "status": "completed" }]
                }
            }
        }
    });
    let out1 = plan.maybe_emit_plan_update(&msg1);
    assert_eq!(out1.len(), 1);
    assert_eq!(out1[0]["params"]["update"]["sessionUpdate"], "plan_update");

    let msg2 = json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": "s1",
            "update": {
                "sessionUpdate": "tool_call",
                "toolCallId": "t2",
                "title": "Updating plan",
                "rawInput": {
                    "plan": { "title": "Plan B" },
                    "todos": [{ "content": "Task 2", "status": "in_progress" }]
                }
            }
        }
    });
    let out2 = plan.maybe_emit_plan_update(&msg2);
    assert_eq!(out2.len(), 2);
    assert_eq!(out2[0]["params"]["update"]["sessionUpdate"], "plan_removed");
    assert_eq!(out2[1]["params"]["update"]["sessionUpdate"], "plan_update");

    let tmp = make_temp_dir("t3j-tokens");
    let cfg_path = tmp.join("tokens-config.json");
    let mut tok = TokenTracker::new(cfg_path);
    tok.record_prompt_start(&json!(1), "s1");

    // Baseline usage
    let (_, _) = tok.apply_tool_inline_tokens(json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": { "sessionId": "s1", "update": { "sessionUpdate": "usage_update", "used": 40000 } }
    }));
    // Two parallel tools
    for tid in ["call1", "call2"] {
        let (out, _) = tok.apply_tool_inline_tokens(json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "s1",
                "update": {
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": tid,
                    "title": "Read file",
                    "status": "completed",
                    "content": [{ "type": "text", "text": "hello world" }]
                }
            }
        }));
        assert!(
            out["params"]["update"]["title"]
                .as_str()
                .unwrap()
                .contains("~")
        );
    }
    let (_, split_extras) = tok.apply_tool_inline_tokens(json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": { "sessionId": "s1", "update": { "sessionUpdate": "usage_update", "used": 41000 } }
    }));
    assert_eq!(split_extras.len(), 2);
    assert!(
        split_extras[0]["params"]["update"]["title"]
            .as_str()
            .unwrap()
            .contains("≈+")
    );

    // Compaction drop >= 35% from >= 30k: `compaction_update` first, then the new `usage_update`
    let (compact_first, compact_extras) = tok.apply_tool_inline_tokens(json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": { "sessionId": "s1", "update": { "sessionUpdate": "usage_update", "used": 10000 } }
    }));
    assert_eq!(
        compact_first["params"]["update"]["sessionUpdate"],
        "compaction_update"
    );
    assert_eq!(compact_extras.len(), 1);
    assert_eq!(
        compact_extras[0]["params"]["update"]["sessionUpdate"],
        "usage_update"
    );

    let footer: Option<(String, String)> = tok.handle_prompt_completion(&json!({
        "jsonrpc": "2.0",
        "id": 1,
        "result": {
            "stopReason": "end_turn",
            "usage": { "inputTokens": 2000, "outputTokens": 150, "cachedReadTokens": 1200 }
        }
    }));
    let (_sid, txt): (String, String) = footer.unwrap();
    assert!(txt.contains("2.0k in (60% cached) · 150 out"));

    let _ = fs::remove_dir_all(tmp);
}

#[test]
fn paths_t3code_home_tilde_expansion_managed_agy_and_manifest_aliases() {
    let tmp = make_temp_dir("t3j-paths-manifest");
    let home = tmp.join("home");
    let jcode_dir = tmp.join("jcode");
    let wrong_t3 = tmp.join("wrong-t3");
    let expected_t3 = home.join("t3-override");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&jcode_dir).unwrap();

    assert_eq!(expand_home_path("~", &home), home);
    assert_eq!(
        expand_home_path("~/sub/dir", &home),
        home.join("sub").join("dir")
    );
    assert_eq!(expand_home_path("~\\win", &home), home.join("win"));
    #[cfg(windows)]
    assert_eq!(
        expand_home_path("~\\win\\dir", &home),
        home.join("win").join("dir")
    );
    #[cfg(not(windows))]
    assert_eq!(
        expand_home_path("~\\win\\dir", &home),
        home.join("win\\dir")
    );

    // T3CODE_HOME (~-prefixed) takes precedence over T3_HOME in subprocess execution
    let inst = Command::new(env!("CARGO_BIN_EXE_t3code-jcode-acp"))
        .args(["install", "--no-models-dev", "--use-binary-path"])
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("T3CODE_HOME", "~/t3-override")
        .env("T3_HOME", &wrong_t3)
        .env("JCODE_HOME", &jcode_dir)
        .output()
        .unwrap();
    assert!(
        inst.status.success(),
        "{}",
        String::from_utf8_lossy(&inst.stderr)
    );
    assert!(expected_t3.join("userdata").join("settings.json").is_file());
    assert!(!wrong_t3.exists());

    // T3-managed Antigravity runtime resolution (active.json + .install-complete.json)
    let platform = match std::env::consts::OS {
        "windows" => "win32",
        "macos" => "darwin",
        "linux" => "linux",
        other => other,
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => other,
    };
    let runtime_root = expected_t3
        .join("tools")
        .join("antigravity-acp")
        .join(format!("{platform}-{arch}"));
    let release_dir = runtime_root.join("versions").join("rel-1522");
    fs::create_dir_all(&release_dir).unwrap();
    let custom_exe = release_dir.join("custom-agy");
    fs::write(&custom_exe, "bin").unwrap();
    fs::write(
        runtime_root.join("active.json"),
        serde_json::to_string(&json!({ "releaseId": "rel-1522" })).unwrap(),
    )
    .unwrap();
    fs::write(
        release_dir.join(".install-complete.json"),
        serde_json::to_string(&json!({ "executable": { "name": "custom-agy" } })).unwrap(),
    )
    .unwrap();
    assert_eq!(
        resolve_t3_managed_agy_bin(&expected_t3).as_deref(),
        Some(custom_exe.as_path())
    );

    // model-manifest.json aliases indexed into layer 1 resolver
    fs::create_dir_all(expected_t3.join("userdata")).unwrap();
    fs::write(
        expected_t3.join("userdata").join("model-manifest.json"),
        serde_json::to_string(&json!({
            "manifest": {
                "providers": {
                    "anthropic": {
                        "models": [{
                            "slug": "claude-sonnet-4-6-primary",
                            "name": "Claude 4.6 Sonnet Custom",
                            "aliases": ["sonnet-46-alias"]
                        }]
                    }
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let resolver = create_model_name_resolver(&jcode_dir, &expected_t3, None);
    assert_eq!(
        format_model_display_name("sonnet-46-alias", Some(&resolver)),
        "Claude 4.6 Sonnet Custom"
    );

    let _ = fs::remove_dir_all(tmp);
}

#[test]
fn accounts_cache_meta_expiry_normalization_and_usage_sorting() {
    let tmp = make_temp_dir("t3j-accounts-meta");
    let t3_dir = tmp.join("t3");
    fs::create_dir_all(t3_dir.join("caches")).unwrap();
    fs::create_dir_all(t3_dir.join("userdata")).unwrap();

    // Default "antigravity" is seeded even when caches/antigravity.json is absent;
    // custom instance caches with arbitrary filenames (e.g. work-ag.json) are also scanned.
    fs::write(
        t3_dir.join("caches").join("work-ag.json"),
        serde_json::to_string(&json!({
            "driver": "antigravity",
            "instanceId": "work-ag",
            "displayName": "Work AG (work)",
            "usageLimits": {
                "needsUsageAccess": true,
                "unavailable": { "reason": "permission", "message": "Usage access disabled" },
                "windows": []
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let meta_map = load_t3_antigravity_cache_meta(&t3_dir);
    assert!(meta_map.contains_key(&sha256_hex(b"antigravity")));
    let work_hash = sha256_hex(b"work-ag");
    let work_meta = meta_map.get(&work_hash).expect("missing work-ag meta");
    assert_eq!(work_meta.instance_id, "work-ag");
    let lim = work_meta.usage_limits.as_ref().unwrap();
    assert_eq!(lim.needs_usage_access, Some(true));
    assert_eq!(lim.unavailable.as_ref().unwrap().reason, "permission");

    // Epoch-second expiry_timestamp (< 1e12) normalizes to milliseconds
    let prof_dir = t3_dir
        .join("userdata")
        .join("providers")
        .join("antigravity")
        .join(&work_hash)
        .join("antigravity-acp");
    fs::create_dir_all(&prof_dir).unwrap();
    fs::write(
        prof_dir.join("antigravity-oauth-token"),
        serde_json::to_string(&json!({
            "id_token_email": "work@example.com",
            "token": { "expiry_timestamp": 1_800_000_123_u64 }
        }))
        .unwrap(),
    )
    .unwrap();
    let discovered = discover_t3_antigravity_accounts(&t3_dir);
    assert_eq!(discovered.len(), 1);
    assert_eq!(discovered[0].expires_at, 1_800_000_123_000_u64);

    // agy usage --json parsing & window sorting (Gemini before Claude/GPT, 5h before weekly)
    let usage_json = json!({
        "status": "SUCCESS",
        "command": {
            "name": "usage",
            "data": {
                "groups": [
                    {
                        "name": "Claude/GPT",
                        "buckets": [{
                            "id": "b-wk",
                            "name": "WeeklyQuota",
                            "window": "weekly",
                            "remaining_fraction": 0.25
                        }]
                    },
                    {
                        "name": "Gemini",
                        "buckets": [
                            { "id": "b-wk-g", "window": "weekly", "remaining_fraction": 0.9 },
                            { "id": "b-5h-g", "window": "5h", "remaining_fraction": 0.6 }
                        ]
                    }
                ]
            }
        }
    });
    let parsed_usage = parse_agy_usage_json(&usage_json.to_string()).unwrap();
    assert_eq!(parsed_usage.windows.len(), 3);
    let mut windows = parsed_usage.windows;
    sort_antigravity_usage_windows(&mut windows);
    assert_eq!(windows[0].id, "b-5h-g");
    assert_eq!(windows[0].kind.as_deref(), Some("session"));
    assert_eq!(windows[0].window_duration_mins, Some(300));
    assert_eq!(windows[1].id, "b-wk-g");
    assert_eq!(windows[2].id, "b-wk");
    assert_eq!(windows[2].window_duration_mins, Some(10_080));

    // Also sort_antigravity_usage_windows handles arbitrary custom labels directly
    let mut direct_wins = vec![
        AntigravityUsageWindow {
            id: "w2".into(),
            kind: Some("weekly".into()),
            label: Some("Claude/GPT · Weekly".into()),
            used_percent: 10.0,
            resets_at: None,
            window_duration_mins: Some(10_080),
        },
        AntigravityUsageWindow {
            id: "w1".into(),
            kind: Some("5h".into()),
            label: Some("Gemini · 5h".into()),
            used_percent: 20.0,
            resets_at: None,
            window_duration_mins: Some(300),
        },
    ];
    sort_antigravity_usage_windows(&mut direct_wins);
    assert_eq!(direct_wins[0].id, "w1");

    let _ = fs::remove_dir_all(tmp);
}

#[test]
fn providers_and_catalog_openrouter_pin_dual_auth_gpt_oss_and_256_cap() {
    let reg = build_provider_registry(&[]);
    assert_eq!(resolve_provider_id("moonshot", &reg), "moonshotai");
    assert_eq!(resolve_provider_id("302ai", &reg), "302ai");
    assert_eq!(resolve_provider_id("fpt", &reg), "fpt");
    assert_eq!(resolve_provider_id("celeris", &reg), "celeris");

    let tmp = make_temp_dir("t3j-cat-compat");
    let mut paths = AppPaths::from_env();
    paths.t3_dir = tmp.join("t3");
    paths.jcode_dir = tmp.join("jcode");
    paths.appdata = tmp.join("appdata");
    paths.local_appdata = tmp.join("localappdata");
    fs::create_dir_all(&paths.t3_dir).unwrap();
    fs::create_dir_all(&paths.jcode_dir).unwrap();

    let cache_path = paths.jcode_dir.join("cat-cache.json");
    let fp = compute_catalog_fingerprint(&CatalogFingerprintParams {
        jcode_bin: std::path::Path::new(&paths.jcode_bin),
        jcode_dir: &paths.jcode_dir,
        t3_dir: &paths.t3_dir,
        models_dev_cache_path: &get_models_dev_cache_path(&paths.jcode_dir),
    });
    let payload = CatalogCachePayload {
        fingerprint: fp,
        cached_at: unix_millis_now(),
        providers: vec![],
        routes: vec![
            JcodeModelRoute {
                provider: Some("OpenRouter/Anthropic".to_string()),
                model: Some("anthropic/claude-sonnet-4.6".to_string()),
                method: None,
                available: Some(true),
            },
            JcodeModelRoute {
                provider: Some("claude".to_string()),
                model: Some("claude-opus-4-6".to_string()),
                method: Some("api".to_string()),
                available: Some(true),
            },
            JcodeModelRoute {
                provider: Some("openai".to_string()),
                model: Some("gpt-5.4".to_string()),
                method: Some("api_key".to_string()),
                available: Some(true),
            },
            JcodeModelRoute {
                provider: Some("antigravity".to_string()),
                model: Some("gpt-oss-120b-medium".to_string()),
                method: None,
                available: Some(true),
            },
        ],
    };
    fs::write(&cache_path, serde_json::to_string(&payload).unwrap()).unwrap();

    let bundle = load_catalog(&paths, false, &[], &cache_path, 300_000);
    let openrouter_route = bundle
        .catalog
        .exposed_list
        .iter()
        .flat_map(|m| m.providers.iter())
        .find(|p| p.provider_id == "openrouter")
        .expect("missing openrouter route");
    assert_eq!(
        openrouter_route.jcode_target,
        "openrouter:anthropic/claude-sonnet-4.6@Anthropic"
    );
    assert!(bundle.catalog.provider_prefixes.contains("anthropic-api"));
    assert!(bundle.catalog.provider_prefixes.contains("openai-api"));
    // gpt-oss-120b-medium stays standalone (full slug preserved, not collapsed to gpt-oss-120b)
    let gpt_oss = bundle
        .catalog
        .model_by_id
        .get("gpt-oss-120b-medium")
        .expect("gpt-oss-120b-medium should remain standalone");
    assert!(gpt_oss.providers[0].variants.is_none());

    // bound_models_for_t3 caps >256 models while keeping current_model_id past index 255
    let oversized: Vec<_> = (0..(T3_ACP_MAX_MODELS + 20))
        .map(|i| json!({ "modelId": format!("model-{i}"), "name": format!("Model {i}") }))
        .collect();
    let tail_id = format!("model-{}", T3_ACP_MAX_MODELS + 10);
    let bounded = bound_models_for_t3(oversized, "modelId", &tail_id);
    assert_eq!(bounded.len(), T3_ACP_MAX_MODELS);
    assert!(bounded.iter().any(|m| m["modelId"] == tail_id));

    let _ = fs::remove_dir_all(tmp);
}

#[test]
fn plan_skills_and_labels_protocol_edges() {
    assert_eq!(normalize_plan_priority(None), "medium");
    assert_eq!(normalize_plan_priority(Some("p0")), "high");
    assert_eq!(normalize_plan_priority(Some("low")), "low");

    let mut update_map = serde_json::Map::new();
    update_map.insert(
        "content".to_string(),
        json!([{
            "type": "text",
            "text": "Summary\nPlan:\n{\"title\":\"Tighten Spec\"}\nGoals:\n- Ship cleanly\nPlan change:\n- None"
        }]),
    );
    assert_eq!(
        extract_plan_title(&update_map).as_deref(),
        Some("Tighten Spec")
    );

    let mut plan = PlanTracker::new();
    let emitted = plan.maybe_emit_plan_update(&json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": "s1",
            "update": {
                "sessionUpdate": "tool_call",
                "toolCallId": "tc1",
                "title": "Updating plan",
                "rawInput": {
                    "plan": { "title": "Active Plan" },
                    "todos": [{ "content": "First step", "status": "pending" }]
                }
            }
        }
    }));
    assert_eq!(
        emitted[0]["params"]["update"]["plan"]["entries"][0]["priority"],
        "medium"
    );

    let cleared = plan.maybe_emit_plan_update(&json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": "s1",
            "update": {
                "sessionUpdate": "tool_call",
                "toolCallId": "tc2",
                "title": "Updating plan",
                "rawInput": { "todos": [] }
            }
        }
    }));
    assert_eq!(
        cleared[0]["params"]["update"]["sessionUpdate"],
        "plan_removed"
    );

    // Skills: multiline frontmatter, non-empty descriptions, leading-space escape, non-ACP $compact
    let tmp = make_temp_dir("t3j-skills-compat");
    let mut paths = AppPaths::from_env();
    paths.home_dir = tmp.join("home");
    paths.appdata = tmp.join("appdata");
    paths.jcode_dir = tmp.join("jcode");
    let ws = tmp.join("repo");
    let skill_dir = ws.join(".jcode").join("skills").join("multi");
    fs::create_dir_all(&skill_dir).unwrap();
    let skill_md = skill_dir.join("SKILL.md");
    fs::write(
        &skill_md,
        "---\nname: multi\ndescription: >\n  First line\n  second line\n---\nBody\n",
    )
    .unwrap();
    let fm = parse_skill_frontmatter(&skill_md);
    assert_eq!(
        fm.get("description").map(String::as_str),
        Some("First line second line")
    );

    let mut known = HashSet::new();
    let cmds = build_normalized_available_commands(
        Some(&[json!({ "name": "multi" })]),
        &mut known,
        &ws.to_string_lossy(),
        &paths,
        false,
        true,
    );
    for cmd in &cmds {
        assert!(
            !cmd["description"].as_str().unwrap_or("").is_empty(),
            "missing description on {cmd}"
        );
    }

    assert_eq!(
        rewrite_dollar_skills_in_text(" $multi run", &known, &ws.to_string_lossy(), &paths),
        " $multi run"
    );
    assert_eq!(
        rewrite_dollar_skills_in_text("$compact now", &known, &ws.to_string_lossy(), &paths),
        "/compact now"
    );
    assert_eq!(
        rewrite_dollar_skills_in_text("$unknown_cmd now", &known, &ws.to_string_lossy(), &paths),
        "$unknown_cmd now"
    );

    // Labels: auth error vs context token limit vs generic agy hint, and all 6 reasoning error variants
    assert!(!is_likely_auth_error_message(
        "Request failed; check agy authentication and configuration"
    ));
    assert!(!is_likely_auth_error_message(
        "Exceeded context token limit"
    ));
    assert!(is_likely_auth_error_message("User is not signed in"));

    for msg in [
        "reasoning_effort is not supported for this model",
        "Model does not support reasoning effort",
        "reasoning effort is unsupported here",
        "Reasoning effort is only supported for OpenAI, Anthropic, Antigravity, and compatible reasoning models",
        "effort is not supported on this provider",
        "effort must be one of low, medium, high",
    ] {
        assert!(
            is_unsupported_reasoning_effort_error(&json!({ "message": msg })),
            "expected reasoning error match for: {msg}"
        );
    }

    let _ = fs::remove_dir_all(tmp);
}

#[test]
fn catalog_sorts_across_providers_by_display_name_while_preserving_provider_order() {
    let tmp = make_temp_dir("t3j-cat-sort");
    let mut paths = AppPaths::from_env();
    paths.t3_dir = tmp.join("t3");
    paths.jcode_dir = tmp.join("jcode");
    paths.appdata = tmp.join("appdata");
    paths.local_appdata = tmp.join("localappdata");
    fs::create_dir_all(paths.t3_dir.join("userdata")).unwrap();
    fs::create_dir_all(&paths.jcode_dir).unwrap();

    fs::write(
        paths.t3_dir.join("userdata").join("model-manifest.json"),
        serde_json::to_string(&json!({
            "manifest": {
                "providers": {
                    "antigravity": {
                        "models": [
                            { "slug": "gemini-pro-orchestrator-neon", "name": "Orchestrator (Neon)" }
                        ]
                    },
                    "openai": {
                        "models": [
                            { "slug": "gpt-5.6-luna", "name": "GPT-5.6 Luna" }
                        ]
                    }
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    fs::write(
        paths.jcode_dir.join("acp-config.json"),
        serde_json::to_string(&json!({
            "providerOrder": ["openai", "antigravity", "claude", "zai"]
        }))
        .unwrap(),
    )
    .unwrap();

    let cache_path = paths.jcode_dir.join("cat-sort-cache.json");
    let fp = compute_catalog_fingerprint(&CatalogFingerprintParams {
        jcode_bin: std::path::Path::new(&paths.jcode_bin),
        jcode_dir: &paths.jcode_dir,
        t3_dir: &paths.t3_dir,
        models_dev_cache_path: &get_models_dev_cache_path(&paths.jcode_dir),
    });
    let payload = CatalogCachePayload {
        fingerprint: fp,
        cached_at: unix_millis_now(),
        providers: vec![],
        routes: vec![
            JcodeModelRoute {
                provider: Some("zai".to_string()),
                model: Some("glm-5".to_string()),
                method: None,
                available: Some(true),
            },
            JcodeModelRoute {
                provider: Some("antigravity".to_string()),
                model: Some("gemini-pro-orchestrator-neon".to_string()),
                method: None,
                available: Some(true),
            },
            JcodeModelRoute {
                provider: Some("openai".to_string()),
                model: Some("gpt-5.6-luna".to_string()),
                method: None,
                available: Some(true),
            },
            JcodeModelRoute {
                provider: Some("claude".to_string()),
                model: Some("claude-opus-4.6".to_string()),
                method: None,
                available: Some(true),
            },
            JcodeModelRoute {
                provider: Some("antigravity".to_string()),
                model: Some("claude-opus-4.6".to_string()),
                method: None,
                available: Some(true),
            },
            JcodeModelRoute {
                provider: Some("openai".to_string()),
                model: Some("claude-sonnet-4.6".to_string()),
                method: None,
                available: Some(true),
            },
            JcodeModelRoute {
                provider: Some("claude".to_string()),
                model: Some("claude-haiku-4.5".to_string()),
                method: None,
                available: Some(true),
            },
        ],
    };
    fs::write(&cache_path, serde_json::to_string(&payload).unwrap()).unwrap();

    let bundle = load_catalog(&paths, false, &[], &cache_path, 300_000);
    let names: Vec<&str> = bundle
        .catalog
        .exposed_list
        .iter()
        .map(|e| e.name.as_str())
        .collect();
    assert_eq!(
        names,
        vec![
            "Claude Opus 4.6",
            "Claude Sonnet 4.6",
            "Claude Haiku 4.5",
            "Gemini Orchestrator (Neon)",
            "GLM 5",
            "GPT-5.6 Luna",
        ]
    );

    // `provider_order` still governs `primary_provider` and `Provider` dropdown ordering.
    let claude_opus = bundle
        .catalog
        .model_by_id
        .get("claude-opus-4.6")
        .expect("missing claude-opus-4.6");
    assert_eq!(claude_opus.primary_provider, "antigravity");
    let prov_ids: Vec<&str> = claude_opus
        .providers
        .iter()
        .map(|p| p.provider_id.as_str())
        .collect();
    assert_eq!(prov_ids, vec!["antigravity", "claude"]);

    let _ = fs::remove_dir_all(tmp);
}

#[test]
fn discover_jcode_oauth_accounts_reads_claude_and_openai_and_ignores_api_providers() {
    let tmp = make_temp_dir("t3j-oauth-discovery");
    let jcode_dir = tmp.join("jcode");
    fs::create_dir_all(&jcode_dir).unwrap();

    // 1. Legacy single-account Claude fallback synthesizes `claude-1`.
    fs::write(
        jcode_dir.join("auth.json"),
        serde_json::to_string(&json!({
            "anthropic": { "access": "tok-legacy" }
        }))
        .unwrap(),
    )
    .unwrap();
    let legacy = discover_jcode_oauth_accounts("claude", &jcode_dir);
    assert_eq!(legacy.active_label.as_deref(), Some("claude-1"));
    assert_eq!(legacy.accounts.len(), 1);
    assert_eq!(legacy.accounts[0].label, "claude-1");
    assert!(legacy.accounts[0].is_active);

    // 2. Multi-account Claude auth.json with active label.
    fs::write(
        jcode_dir.join("auth.json"),
        serde_json::to_string(&json!({
            "anthropic_accounts": [
                { "label": "claude-1", "email": "alice@example.com", "subscription_type": "max" },
                { "label": "claude-2", "email": "bob@example.com" }
            ],
            "active_anthropic_account": "claude-2"
        }))
        .unwrap(),
    )
    .unwrap();
    let claude = discover_jcode_oauth_accounts("claude", &jcode_dir);
    assert_eq!(claude.active_label.as_deref(), Some("claude-2"));
    assert_eq!(claude.accounts.len(), 2);
    assert_eq!(claude.accounts[0].name, "alice@example.com");
    assert_eq!(claude.accounts[0].description, "claude-1 · max");
    assert!(!claude.accounts[0].is_active);
    assert_eq!(claude.accounts[1].name, "bob@example.com");
    assert!(claude.accounts[1].is_active);

    // 3. Multi-account OpenAI with direct email + JWT `id_token` email extraction and fallback active label.
    fs::write(
        jcode_dir.join("openai-auth.json"),
        serde_json::to_string(&json!({
            "openai_accounts": [
                { "label": "openai-1", "email": "alice@example.com" },
                { "label": "openai-2", "id_token": "hdr.eyJlbWFpbCI6ImJvYkBleGFtcGxlLmNvbSJ9.sig" }
            ],
            "active_openai_account": "nonexistent-label"
        }))
        .unwrap(),
    )
    .unwrap();
    let openai = discover_jcode_oauth_accounts("openai", &jcode_dir);
    assert_eq!(openai.active_label.as_deref(), Some("openai-1"));
    assert_eq!(openai.accounts.len(), 2);
    assert_eq!(openai.accounts[0].email, "alice@example.com");
    assert!(openai.accounts[0].is_active);
    assert_eq!(openai.accounts[1].email, "bob@example.com");
    assert_eq!(openai.accounts[1].name, "bob@example.com");
    assert!(!openai.accounts[1].is_active);

    // 4. API-key and non-Jcode-OAuth providers must never surface the Jcode OAuth Account menu.
    for non_oauth in ["anthropic-api", "openai-api", "antigravity", "zai"] {
        let empty = discover_jcode_oauth_accounts(non_oauth, &jcode_dir);
        assert!(empty.accounts.is_empty(), "{non_oauth} should be empty");
        assert!(empty.active_label.is_none());
    }

    let _ = fs::remove_dir_all(tmp);
}

#[test]
fn read_acp_config_ignores_legacy_account_source_field() {
    let tmp = make_temp_dir("t3j-legacy-cfg");
    let jcode_dir = tmp.join("jcode");
    fs::create_dir_all(&jcode_dir).unwrap();
    fs::write(
        jcode_dir.join("acp-config.json"),
        serde_json::to_string(&json!({
            "accountSource": "t3",
            "disabledProviders": ["zai"],
            "modelsDevSync": false
        }))
        .unwrap(),
    )
    .unwrap();

    let cfg = read_acp_config(&jcode_dir);
    assert_eq!(cfg.disabled_providers, vec!["zai".to_string()]);
    assert!(!cfg.models_dev_sync);

    let _ = fs::remove_dir_all(tmp);
}

#[test]
fn catalog_default_entry_prefers_highest_ranked_provider_over_alphabetical_first() {
    let tmp = make_temp_dir("t3j-cat-default-entry");
    let mut paths = AppPaths::from_env();
    paths.t3_dir = tmp.join("t3");
    paths.jcode_dir = tmp.join("jcode");
    paths.appdata = tmp.join("appdata");
    paths.local_appdata = tmp.join("localappdata");
    fs::create_dir_all(&paths.t3_dir).unwrap();
    fs::create_dir_all(&paths.jcode_dir).unwrap();

    let write_cache = |paths: &AppPaths, cache_path: &PathBuf| {
        let fp = compute_catalog_fingerprint(&CatalogFingerprintParams {
            jcode_bin: std::path::Path::new(&paths.jcode_bin),
            jcode_dir: &paths.jcode_dir,
            t3_dir: &paths.t3_dir,
            models_dev_cache_path: &get_models_dev_cache_path(&paths.jcode_dir),
        });
        let payload = CatalogCachePayload {
            fingerprint: fp,
            cached_at: unix_millis_now(),
            providers: vec![],
            routes: vec![
                JcodeModelRoute {
                    provider: Some("openrouter".to_string()),
                    model: Some("beam-contributor".to_string()),
                    method: None,
                    available: Some(true),
                },
                JcodeModelRoute {
                    provider: Some("claude".to_string()),
                    model: Some("claude-haiku-4.5".to_string()),
                    method: None,
                    available: Some(true),
                },
                JcodeModelRoute {
                    provider: Some("antigravity".to_string()),
                    model: Some("gemini-4-neon".to_string()),
                    method: None,
                    available: Some(true),
                },
                JcodeModelRoute {
                    provider: Some("antigravity".to_string()),
                    model: Some("claude-sonnet-4.6".to_string()),
                    method: None,
                    available: Some(true),
                },
                JcodeModelRoute {
                    provider: Some("openai".to_string()),
                    model: Some("gpt-5.6-luna".to_string()),
                    method: None,
                    available: Some(true),
                },
            ],
        };
        fs::write(cache_path, serde_json::to_string(&payload).unwrap()).unwrap();
    };

    let cache_path = paths.jcode_dir.join("cat-cache.json");
    write_cache(&paths, &cache_path);

    let bundle = load_catalog(&paths, false, &[], &cache_path, 300_000);
    assert_eq!(bundle.catalog.exposed_list[0].id, "beam-contributor");
    assert_eq!(
        bundle.catalog.default_model_id.as_deref(),
        Some("claude-sonnet-4.6")
    );
    let default_entry = bundle
        .catalog
        .default_entry()
        .expect("missing default entry");
    assert_eq!(default_entry.id, "claude-sonnet-4.6");
    assert_eq!(default_entry.primary_provider, "antigravity");

    fs::write(
        paths.jcode_dir.join("acp-config.json"),
        serde_json::to_string(&json!({ "providerOrder": ["openai", "antigravity"] })).unwrap(),
    )
    .unwrap();
    write_cache(&paths, &cache_path);

    let reordered = load_catalog(&paths, false, &[], &cache_path, 300_000);
    assert_eq!(reordered.catalog.exposed_list[0].id, "beam-contributor");
    let reordered_default = reordered
        .catalog
        .default_entry()
        .expect("missing reordered default entry");
    assert_eq!(reordered_default.id, "gpt-5.6-luna");
    assert_eq!(reordered_default.primary_provider, "openai");

    assert!(ModelCatalog::default().default_entry().is_none());

    let _ = fs::remove_dir_all(tmp);
}

#[test]
fn jcode_oauth_pool_failover_detection_respects_config_env_and_pool_exclusions() {
    let tmp = make_temp_dir("t3j-oauth-failover");
    let jcode_dir = tmp.join("jcode");
    fs::create_dir_all(&jcode_dir).unwrap();

    // Single account never uses multi-account pool failover.
    fs::write(
        jcode_dir.join("auth.json"),
        serde_json::to_string(&json!({
            "anthropic_accounts": [
                { "label": "claude-1", "email": "alice@example.com" }
            ],
            "active_anthropic_account": "claude-1"
        }))
        .unwrap(),
    )
    .unwrap();
    let single = discover_jcode_oauth_accounts("claude", &jcode_dir);
    assert!(!is_jcode_oauth_pool_failover_enabled_with_env(
        "claude", &jcode_dir, &single, None, None
    ));

    // Two accounts with default J-Code settings -> enabled.
    fs::write(
        jcode_dir.join("auth.json"),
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
    let claude = discover_jcode_oauth_accounts("claude", &jcode_dir);
    assert!(is_jcode_oauth_pool_failover_enabled_with_env(
        "claude", &jcode_dir, &claude, None, None
    ));
    assert!(!is_jcode_oauth_pool_failover_enabled_with_env(
        "antigravity",
        &jcode_dir,
        &claude,
        None,
        None
    ));

    // `config.toml`: commented value or non-[provider] section is ignored.
    fs::write(
        jcode_dir.join("config.toml"),
        "[display]\ncross_provider_failover = \"manual\"\n[provider]\n# cross_provider_failover = \"manual\"\n",
    )
    .unwrap();
    assert!(is_jcode_oauth_pool_failover_enabled_with_env(
        "claude", &jcode_dir, &claude, None, None
    ));

    // `[provider] cross_provider_failover = "manual"` disables failover; inline comment stripped.
    fs::write(
        jcode_dir.join("config.toml"),
        "[provider]\ncross_provider_failover = \"manual\" # stay on chosen route\n",
    )
    .unwrap();
    assert!(!is_jcode_oauth_pool_failover_enabled_with_env(
        "claude", &jcode_dir, &claude, None, None
    ));
    // Env override `countdown` re-enables despite `config.toml` manual setting.
    assert!(is_jcode_oauth_pool_failover_enabled_with_env(
        "claude",
        &jcode_dir,
        &claude,
        Some("countdown"),
        None,
    ));

    // `[provider] same_provider_account_failover = false` disables failover; env override re-enables.
    fs::write(
        jcode_dir.join("config.toml"),
        "[provider]\ncross_provider_failover = \"countdown\"\nsame_provider_account_failover = false\n",
    )
    .unwrap();
    assert!(!is_jcode_oauth_pool_failover_enabled_with_env(
        "claude", &jcode_dir, &claude, None, None
    ));
    assert!(is_jcode_oauth_pool_failover_enabled_with_env(
        "claude",
        &jcode_dir,
        &claude,
        None,
        Some("true"),
    ));

    // Reset config.toml to enabled; test env disables (`manual` or `false`).
    fs::write(
        jcode_dir.join("config.toml"),
        "[provider]\ncross_provider_failover = \"countdown\"\nsame_provider_account_failover = true\n",
    )
    .unwrap();
    assert!(!is_jcode_oauth_pool_failover_enabled_with_env(
        "claude",
        &jcode_dir,
        &claude,
        Some("manual"),
        None,
    ));
    assert!(!is_jcode_oauth_pool_failover_enabled_with_env(
        "claude",
        &jcode_dir,
        &claude,
        None,
        Some("false"),
    ));

    // `account-pool.json`: excluding active or only alternate disables failover for that provider.
    fs::write(
        jcode_dir.join("account-pool.json"),
        serde_json::to_string(&json!({ "excluded": ["claude:claude-2"] })).unwrap(),
    )
    .unwrap();
    assert!(!is_jcode_oauth_pool_failover_enabled_with_env(
        "claude", &jcode_dir, &claude, None, None
    ));

    fs::write(
        jcode_dir.join("account-pool.json"),
        serde_json::to_string(&json!({ "excluded": ["claude:claude-1"] })).unwrap(),
    )
    .unwrap();
    assert!(!is_jcode_oauth_pool_failover_enabled_with_env(
        "claude", &jcode_dir, &claude, None, None
    ));

    // Excluding another provider leaves `claude` enabled.
    fs::write(
        jcode_dir.join("account-pool.json"),
        serde_json::to_string(&json!({ "excluded": ["openai:openai-1"] })).unwrap(),
    )
    .unwrap();
    assert!(is_jcode_oauth_pool_failover_enabled_with_env(
        "claude", &jcode_dir, &claude, None, None
    ));

    let _ = fs::remove_dir_all(tmp);
}

#[test]
fn plan_tracker_isolates_todo_swarm_plan_and_swarm_status_slots() {
    let mut plan = PlanTracker::new();

    // 1. Todo plan emits on its own `todo` slot.
    let todo = plan.maybe_emit_plan_update(&json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": "s1",
            "update": {
                "sessionUpdate": "tool_call",
                "toolCallId": "tc-todo",
                "title": "Updating plan",
                "rawInput": {
                    "plan": { "title": "Main Plan" },
                    "todos": [{ "content": "Ship feature", "status": "in_progress" }]
                }
            }
        }
    }));
    assert_eq!(todo.len(), 1);
    assert_eq!(todo[0]["params"]["update"]["plan"]["planId"], "Main Plan");

    // 2. Swarm plan emits on `swarm:<id>` without removing `Main Plan`.
    let swarm_plan_event = json!({
        "type": "swarm_plan",
        "swarm_id": "sw-1",
        "items": [
            { "content": "Build API", "status": "in_progress", "priority": "high", "assigned_to": "fox" },
            { "content": "Write tests", "status": "pending", "priority": "low" }
        ]
    });
    let swarm_plan = plan.emit_swarm_plan("s1", swarm_plan_event.as_object().unwrap());
    assert_eq!(swarm_plan.len(), 1);
    assert_eq!(
        swarm_plan[0]["params"]["update"]["plan"]["planId"],
        "swarm:sw-1"
    );
    assert_eq!(
        swarm_plan[0]["params"]["update"]["plan"]["entries"][0]["content"],
        "Build API (fox)"
    );
    assert_eq!(
        swarm_plan[0]["params"]["update"]["plan"]["entries"][0]["priority"],
        "high"
    );
    // Deduplicates identical swarm_plan payload.
    assert!(
        plan.emit_swarm_plan("s1", swarm_plan_event.as_object().unwrap())
            .is_empty()
    );

    // 3. Solo non-headless member does not emit a spurious swarm card.
    assert!(
        plan.emit_swarm_status(
            "s1",
            json!({
                "type": "swarm_status",
                "members": [{ "session_id": "self", "friendly_name": "humpback", "status": "running", "detail": "<t3_code_instructions> ..." }]
            })
            .as_object()
            .unwrap()
        )
        .is_empty()
    );

    // 4. Multi-member swarm status emits on `jcode-swarm-members` without removing either slot.
    let swarm_status_event = json!({
        "type": "swarm_status",
        "members": [
            { "session_id": "m1", "friendly_name": "fox", "status": "working", "task_label": "Build API" },
            { "session_id": "m2", "friendly_name": "owl", "status": "failed", "detail": "Timeout" },
            { "session_id": "m3", "friendly_name": "jay", "status": "completed", "detail": "<t3_code_instructions> ignored" },
            { "session_id": "m4", "status": "ready" }
        ]
    });
    let swarm_status = plan.emit_swarm_status("s1", swarm_status_event.as_object().unwrap());
    assert_eq!(swarm_status.len(), 1);
    assert_eq!(
        swarm_status[0]["params"]["update"]["plan"]["planId"],
        "jcode-swarm-members"
    );
    let entries = swarm_status[0]["params"]["update"]["plan"]["entries"]
        .as_array()
        .unwrap();
    assert_eq!(entries[0]["content"], "fox: Build API");
    assert_eq!(entries[0]["status"], "in_progress");
    assert_eq!(entries[1]["content"], "owl: Timeout");
    assert_eq!(entries[1]["status"], "cancelled");
    assert_eq!(entries[2]["content"], "jay (completed)");
    assert_eq!(entries[2]["status"], "completed");
    assert_eq!(entries[3]["content"], "m4 (ready)");
    assert_eq!(entries[3]["status"], "pending");

    // 4. Clearing swarm slots removes only their own planIds; todo remains intact.
    let cleared_swarm = plan.emit_swarm_plan(
        "s1",
        json!({ "type": "swarm_plan", "swarm_id": "sw-1", "items": [] })
            .as_object()
            .unwrap(),
    );
    assert_eq!(cleared_swarm.len(), 1);
    assert_eq!(
        cleared_swarm[0]["params"]["update"]["sessionUpdate"],
        "plan_removed"
    );
    assert_eq!(cleared_swarm[0]["params"]["update"]["planId"], "swarm:sw-1");

    let cleared_members = plan.emit_swarm_status(
        "s1",
        json!({ "type": "swarm_status", "members": [] })
            .as_object()
            .unwrap(),
    );
    assert_eq!(cleared_members.len(), 1);
    assert_eq!(
        cleared_members[0]["params"]["update"]["planId"],
        "jcode-swarm-members"
    );

    // Clearing todo still removes `Main Plan` (proving it was never clobbered).
    let cleared_todo = plan.maybe_emit_plan_update(&json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": "s1",
            "update": {
                "sessionUpdate": "tool_call",
                "toolCallId": "tc-todo-clear",
                "title": "Updating plan",
                "rawInput": { "todos": [] }
            }
        }
    }));
    assert_eq!(cleared_todo.len(), 1);
    assert_eq!(cleared_todo[0]["params"]["update"]["planId"], "Main Plan");

    // 5. Antigravity on-disk members.json emits on isolated `agy-swarm` slot.
    let agy_roster = json!({
        "title": "Swarm Test",
        "members": {
            "coordinator": { "role": "coordinator", "phase": "RUNNING" },
            "zeta": { "role": "worker", "phase": "RUNNING", "killed": false },
            "alpha": { "role": "worker", "phase": "RUNNING", "wake_mode": "mentions", "killed": false },
            "beta": { "role": "worker", "phase": "STOPPED", "killed": false },
            "gamma": { "role": "worker", "killed": true }
        }
    });
    let agy_out = plan.emit_agy_swarm_members("s1", agy_roster.as_object().unwrap());
    assert_eq!(agy_out.len(), 1);
    assert_eq!(
        agy_out[0]["params"]["update"]["plan"]["planId"],
        "agy-swarm"
    );
    let agy_entries = agy_out[0]["params"]["update"]["plan"]["entries"]
        .as_array()
        .unwrap();
    assert_eq!(agy_entries.len(), 4);
    assert_eq!(agy_entries[0]["content"], "@alpha (waiting)");
    assert_eq!(agy_entries[0]["status"], "pending");
    assert_eq!(agy_entries[1]["content"], "@beta (stopped)");
    assert_eq!(agy_entries[1]["status"], "completed");
    assert_eq!(agy_entries[2]["content"], "@gamma (killed)");
    assert_eq!(agy_entries[2]["status"], "cancelled");
    assert_eq!(agy_entries[3]["content"], "@zeta (working)");
    assert_eq!(agy_entries[3]["status"], "in_progress");
    // Deduplicates identical roster.
    assert!(
        plan.emit_agy_swarm_members("s1", agy_roster.as_object().unwrap())
            .is_empty()
    );

    // 6. Daemon `todos` push snapshot updates the `todo` slot (title + completed items) and clears on empty.
    let todos_event = json!({
        "type": "todos",
        "session_id": "s1",
        "pushes": true,
        "payload": json!({
            "plan": { "title": "Swarm smoke test" },
            "todos": [
                { "content": "Report cwd and OS", "status": "completed", "priority": "high" },
                { "content": "Report jcode version", "status": "completed", "priority": "medium" }
            ],
            "goals": []
        }).to_string()
    });
    let todos_out = plan.emit_todos_snapshot("s1", todos_event.as_object().unwrap());
    assert_eq!(todos_out.len(), 1);
    assert_eq!(
        todos_out[0]["params"]["update"]["plan"]["planId"],
        "Swarm smoke test"
    );
    let todo_entries = todos_out[0]["params"]["update"]["plan"]["entries"]
        .as_array()
        .unwrap();
    assert_eq!(todo_entries.len(), 2);
    assert_eq!(todo_entries[0]["content"], "Report cwd and OS");
    assert_eq!(todo_entries[0]["status"], "completed");
    assert_eq!(todo_entries[1]["status"], "completed");
    // Deduplicates identical push.
    assert!(
        plan.emit_todos_snapshot("s1", todos_event.as_object().unwrap())
            .is_empty()
    );
    // Empty snapshot emits plan_removed for `Swarm smoke test`.
    let todos_clear = json!({
        "type": "todos",
        "session_id": "s1",
        "payload": "{\"todos\":[],\"plan\":{\"title\":\"Swarm smoke test\"}}"
    });
    let cleared = plan.emit_todos_snapshot("s1", todos_clear.as_object().unwrap());
    assert_eq!(cleared.len(), 1);
    assert_eq!(
        cleared[0]["params"]["update"]["sessionUpdate"],
        "plan_removed"
    );
    assert_eq!(cleared[0]["params"]["update"]["planId"], "Swarm smoke test");
}

#[test]
fn experiments_config_and_arg_parsing() {
    let raw_args = vec![
        "--foo".to_string(),
        "--experiment".to_string(),
        "--bar=1".to_string(),
    ];
    let (spec, fwd) = parse_experiment_args(&raw_args);
    assert_eq!(spec.as_deref(), Some("all"));
    assert_eq!(fwd, vec!["--foo".to_string(), "--bar=1".to_string()]);

    let (spec2, fwd2) = parse_experiment_args(&[
        "--experiment=subagents,subproviders,-limits".to_string(),
        "keep".to_string(),
    ]);
    assert_eq!(spec2.as_deref(), Some("subagents,subproviders,-limits"));
    assert_eq!(fwd2, vec!["keep".to_string()]);

    let mut cfg = ExperimentsConfig::default();
    assert!(cfg.is_default());
    cfg.apply_spec("subagents,subproviders,-limits").unwrap();
    assert!(cfg.subagents);
    assert!(cfg.sub_providers);
    assert!(!cfg.acp_limits);

    let mut eff = EffectiveExperiments::default();
    eff.apply_spec("all,no-mcp").unwrap();
    assert!(eff.subagents && eff.sub_providers && eff.acp_limits && eff.auto_patch);
    assert!(!eff.mcp_exposure);

    // `/experiments` slash command must only be advertised when experiments are enabled.
    let tmp = make_temp_dir("exp-cmd-gate");
    let mut paths = AppPaths::from_env();
    paths.home_dir = tmp.join("home");
    paths.appdata = tmp.join("appdata");
    paths.jcode_dir = tmp.join("jcode");
    let mut known = HashSet::new();
    let off_cmds = build_normalized_available_commands(None, &mut known, "", &paths, false, true);
    assert!(
        !off_cmds
            .iter()
            .any(|c| c.get("name").and_then(|v| v.as_str()) == Some("experiments"))
    );
    let on_cmds = build_normalized_available_commands(None, &mut known, "", &paths, true, true);
    assert!(
        on_cmds
            .iter()
            .any(|c| c.get("name").and_then(|v| v.as_str()) == Some("experiments"))
    );

    // When `include_project_skills` is false (experiments workspaceSnapshots active), project-only
    // skills are excluded from global `available_commands_update` while still recorded in `known_commands`.
    let proj_ws = tmp.join("proj-a");
    let proj_skill_dir = proj_ws.join(".agents").join("skills").join("new-day");
    fs::create_dir_all(&proj_skill_dir).unwrap();
    fs::write(
        proj_skill_dir.join("SKILL.md"),
        "---\nname: new-day\ndescription: Daily check-in\n---\nBody\n",
    )
    .unwrap();
    let mut known_scoped = HashSet::new();
    let scoped_cmds = build_normalized_available_commands(
        Some(&[json!({ "name": "$new-day", "description": "Daily check-in" })]),
        &mut known_scoped,
        &proj_ws.to_string_lossy(),
        &paths,
        true,
        false,
    );
    assert!(
        !scoped_cmds
            .iter()
            .any(|c| c.get("name").and_then(|v| v.as_str()) == Some("$new-day"))
    );
    assert!(known_scoped.contains("new-day"));
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn asar_round_trip_and_t3_patch_apply_revert() {
    let tmp = make_temp_dir("asar-patch");
    let res_dir = tmp.join("resources");
    fs::create_dir_all(&res_dir).unwrap();
    let asar_path = res_dir.join("server.asar");

    // Synthetic minified JS matching the exact T3 server.asar anchors, including a leading shebang.
    let synthetic_runtime = concat!(
        "#!/usr/bin/env node\n",
        "function normalizedModel(e,t){return{id:e,name:boundedText(t.name,160)||e,description:t.description===null?null:boundedText(t.description,Cb)||null}}",
        "function normalizeModels(e,t){let n=new Set,r=[];for(let t of e){if(r.length===256)break;r.push(t)}if(t!==null&&r.length===256&&!n.has(t)){let n=e.find(e=>e.id===t);n!==void 0&&(r[255]=normalizedModel(t,n))}return r}",
        "function selectChoices(e){let t=new Set,n=[];for(let r of e){if(n.push({id:r}),n.length===64)break}return n}",
        "function acpProviderOptionDescriptors(e){let t=[];for(let a of e.configOptions??[]){if(t.length===16)return t}return t.slice(0,16)}",
        "function normalizeAcpRegistryLiveConfiguration(e,t,n,r){let i=x,o=i===void 0?(n?.availableModels??[]).map(e=>({id:e.modelId,name:e.name,description:e.description??null})):flattenSelectChoices(i.options).map(e=>({id:e.value,name:e.name,description:e.description??null}));return o}",
        "function withUsageLimits(e,t){if(e.usageLimits===t)return e;let{usageLimits:n,...r}=e;return t?{...r,usageLimits:t}:r}",
        "function* makeAcpRegistryAdapterV2(){const resolve=(e,t,n)=>({distribution:`local`,spawn:{command:i.isAbsolute(o)?o:`${i.resolve(s)}${i.sep}${o.slice(s.length)}`,args:e.commandArgs,cwd:t,env:a,shell:!1}});return yield*J6({instanceId:e.instanceId,flavor:x,selfInvocation:e.selfInvocation})}",
        "function modelsFromDiscovery(e){return r.map(t=>({slug:t.id,name:t.name,isCustom:!1,...t.id===e?.currentModelId?{isDefault:!0}:{},capabilities:capabilitiesFor(t)}))}",
        "function baseSnapshot(e){return{models:modelsFromDiscovery(e.probe?.probe,e.settings.customModels)}}",
        "function applyAcpRegistryLiveConfiguration(e,t,n,r=e.models){return{...a,status:e.enabled?`ready`:e.status,models:!l&&t.configOptions.length===0?withAcpRegistryDefaultModel(e.models,u):modelsFromDiscovery(d,n,r.filter(e=>!e.isCustom))}}",
        "function withAcceptedFallback(e,n,r,t){return withAcpRegistryLearnedModelOptions({...e,models:[...n,...r]},t)}",
        "function makeAcpRegistrySnapshot(e){return mde({resolveMaintenance:()=>Q(Sde),getSettings:e.getSettings,streamSettings:e.streamSettings,initialSnapshot:()=>Ub(x),checkProvider:e.checkProvider})}",
        r#"const B7=/(?:^|[\s\0])--remote-debugging-port=/;"#
    );
    let side_file = b"hello-unchanged-bytes";
    write_minimal_asar(
        &[
            ("apps/server/dist/other.mjs", side_file, true),
            (
                "apps/server/dist/runtimeLayer-TEST.mjs",
                synthetic_runtime.as_bytes(),
                true,
            ),
        ],
        &asar_path,
    )
    .unwrap();

    let mut eff = EffectiveExperiments::default();
    eff.set_all(true);
    let res_str = res_dir.to_string_lossy().into_owned();
    let before = inspect_t3_patch(Some(&res_str), &eff);
    assert_eq!(before.state, T3PatchState::Unpatched);

    let applied = apply_t3_patch(Some(&res_str), &eff, false).unwrap();
    assert!(applied.changed);
    assert!(applied.has_backup);
    assert_eq!(
        applied.state,
        T3PatchState::Patched(vec![
            "limits".to_string(),
            "mcp".to_string(),
            "quota".to_string(),
            "subagents".to_string(),
            "subproviders".to_string(),
            "updates".to_string(),
        ])
    );

    // Re-applying with identical flags must be a no-op.
    let reapplied = apply_t3_patch(Some(&res_str), &eff, false).unwrap();
    assert!(!reapplied.changed);

    // Verify unchanged sibling file survived repack intact and patched chunk has marker & expanded limits.
    let patched_archive = AsarArchive::open(&asar_path).unwrap();
    assert_eq!(
        patched_archive
            .read_file("apps/server/dist/other.mjs")
            .unwrap()
            .as_deref(),
        Some(side_file.as_slice())
    );
    let patched_js = String::from_utf8(
        patched_archive
            .read_file("apps/server/dist/runtimeLayer-TEST.mjs")
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    assert!(patched_js.starts_with("#!/usr/bin/env node\n"));
    assert_eq!(
        parse_patch_marker(&patched_js),
        Some(vec![
            "limits".to_string(),
            "mcp".to_string(),
            "quota".to_string(),
            "subagents".to_string(),
            "subproviders".to_string(),
            "updates".to_string(),
        ])
    );
    assert!(patched_js.contains(
        r#"T3CODE_JCODE_PATCHED_CAPS:"limits,mcp,quota,subagents,subproviders,updates,portdiscovery""#
    ));
    assert!(patched_js.contains(r#"agy(?:\.exe)?["']?[\s\0]+acp"#));
    assert!(!patched_js.contains(r#"/(?:^|[\s\0])--remote-debugging-port=/"#));
    assert!(patched_js.contains("__t3jcodeHasExp"));
    assert!(patched_js.contains("t3code.jcode/subagent"));
    assert!(patched_js.contains("__t3jcodeAttachSubProviders"));
    assert!(patched_js.contains("===1024"));
    assert!(patched_js.contains("===256)"));
    assert!(patched_js.contains("===32)"));
    assert!(patched_js.contains("__t3jcodeQuotaFor"));
    assert!(patched_js.contains("t3-quota.json"));
    assert!(patched_js.contains("const __q=__t3jcodeQuotaFor(e);if(__q)t=__q;"));
    assert!(patched_js.contains("t3-update.json"));
    assert!(patched_js.contains("__t3jcodeMaintenanceFor(x,Sde)"));
    assert!(patched_js.contains("initialSnapshot:()=>{let __s=Ub(x);"));

    // Revert must restore exact original bytes.
    let reverted = revert_t3_patch(Some(&res_str), false).unwrap();
    assert!(reverted.changed);
    assert!(!reverted.has_backup);
    let restored_archive = AsarArchive::open(&asar_path).unwrap();
    let restored_js = String::from_utf8(
        restored_archive
            .read_file("apps/server/dist/runtimeLayer-TEST.mjs")
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(restored_js, synthetic_runtime);

    // Verify model-picker icon patch updates both React Compiler memo slots, trigger icon,
    // and hides duplicate muted subProvider labels inside grouped sections only.
    let synthetic_picker = concat!(
        r#"function Row(e){let n=[];let s;n[29]!==e.acpRegistryAgentId||n[30]!==e.acpRegistryIconUrl||n[31]!==e.driverKind||n[32]!==e.providerAccentColor?(s=(0,Z.jsx)(Ee,{driverKind:e.driverKind,displayName:e.providerDisplayName,className:`size-4`}),n[29]=e.acpRegistryAgentId,n[30]=e.acpRegistryIconUrl,n[31]=e.driverKind,n[32]=e.providerAccentColor,n[35]=s):s=n[35];let y;n[45]===e.subProvider?y=n[46]:(y=e.subProvider?(0,Z.jsx)(`span`,{className:`min-w-0 shrink truncate text-xs text-muted-foreground/70`,children:e.subProvider}):null,n[45]=e.subProvider,n[46]=y);return [s,y]}"#,
        r#"function Picker(e){let E=e.entry;let k=Vt({driverKind:E?.driverKind,model:e.model,options:t})??null;let o=pt.get(t);if(o){let e=o.unavailableReason!==void 0;return(0,Z.jsx)(B,{className:L(`size-4`,o.isExpanded&&`rotate-90`)})}let s=Nt.get(t);if(!s)return null;return(0,Z.jsx)(At,{index:r,slug:s.slug,name:s.name,subProvider:s.subProvider,instanceId:s.instanceId});return (0,Z.jsx)(`span`,{"data-chat-provider-model-picker-icon":!0,className:`contents`,children:(0,Z.jsx)(Ee,{driverKind:E.driverKind,displayName:E.displayName})})}"#,
    );
    let patched_picker = patch_model_picker_model_icons(synthetic_picker).unwrap();
    assert!(patched_picker.contains("const __t3jcodeIconDriver="));
    assert!(patched_picker.contains("__s.includes(`opencode`)?`opencode`:"));
    assert!(patched_picker.contains("n[31]!==__t3jcodeIconDriver(e.driverKind,e.subProvider)"));
    assert!(patched_picker.contains("driverKind:__t3jcodeIconDriver(e.driverKind,e.subProvider)"));
    assert!(patched_picker.contains("n[31]=__t3jcodeIconDriver(e.driverKind,e.subProvider)"));
    assert!(patched_picker.contains("driverKind:__t3jcodeIconDriver(E.driverKind,k?.subProvider)"));
    assert!(patched_picker.contains("subProvider:s.subProvider,__t3jcodeHideSp:pt.size>0,"));
    assert!(patched_picker.contains("n[45]===(e.__t3jcodeHideSp?``:e.subProvider)?y=n[46]:"));
    // Idempotent when called twice.
    assert_eq!(
        patch_model_picker_model_icons(&patched_picker).unwrap(),
        patched_picker
    );

    let _ = fs::remove_dir_all(&tmp);
}

fn synthetic_runtime_with_workspace_skills() -> &'static str {
    concat!(
        "#!/usr/bin/env node\n",
        "function normalizedModel(e,t){return{id:e,name:boundedText(t.name,160)||e,description:t.description===null?null:boundedText(t.description,Cb)||null}}",
        "function normalizeModels(e,t){let n=new Set,r=[];for(let t of e){if(r.length===256)break;r.push(t)}if(t!==null&&r.length===256&&!n.has(t)){let n=e.find(e=>e.id===t);n!==void 0&&(r[255]=normalizedModel(t,n))}return r}",
        "function selectChoices(e){let t=new Set,n=[];for(let r of e){if(n.push({id:r}),n.length===64)break}return n}",
        "function acpProviderOptionDescriptors(e){let t=[];for(let a of e.configOptions??[]){if(t.length===16)return t}return t.slice(0,16)}",
        "function normalizeAcpRegistryLiveConfiguration(e,t,n,r){let i=x,o=i===void 0?(n?.availableModels??[]).map(e=>({id:e.modelId,name:e.name,description:e.description??null})):flattenSelectChoices(i.options).map(e=>({id:e.value,name:e.name,description:e.description??null}));return o}",
        "function withUsageLimits(e,t){if(e.usageLimits===t)return e;let{usageLimits:n,...r}=e;return t?{...r,usageLimits:t}:r}",
        "function* makeAcpRegistryAdapterV2(){const resolve=(e,t,n)=>({distribution:`local`,spawn:{command:i.isAbsolute(o)?o:`${i.resolve(s)}${i.sep}${o.slice(s.length)}`,args:e.commandArgs,cwd:t,env:a,shell:!1}});return yield*J6({instanceId:e.instanceId,flavor:x,selfInvocation:e.selfInvocation})}",
        "function modelsFromDiscovery(e){return r.map(t=>({slug:t.id,name:t.name,isCustom:!1,...t.id===e?.currentModelId?{isDefault:!0}:{},capabilities:capabilitiesFor(t)}))}",
        "function baseSnapshot(e){return{models:modelsFromDiscovery(e.probe?.probe,e.settings.customModels)}}",
        "function applyAcpRegistryLiveConfiguration(e,t,n,r=e.models){return{...a,status:e.enabled?`ready`:e.status,models:!l&&t.configOptions.length===0?withAcpRegistryDefaultModel(e.models,u):modelsFromDiscovery(d,n,r.filter(e=>!e.isCustom))}}",
        "function withAcceptedFallback(e,n,r,t){return withAcpRegistryLearnedModelOptions({...e,models:[...n,...r]},t)}",
        "function makeAcpRegistrySnapshot(e){return mde({resolveMaintenance:()=>Q(Sde),getSettings:e.getSettings,streamSettings:e.streamSettings,initialSnapshot:()=>Ub(x),checkProvider:e.checkProvider})}",
        "const builtIn={snapshotForCwd:e=>t(e).pipe(mapFn(restamp))};",
        "function* makeAcpDriver(st){return{instanceId:i,driverKind:d,continuationIdentity:c,displayName:n,accentColor:a,enabled:e,auth:u,snapshot:{...s,refresh:r},invalidateCaches:v,textGeneration:yield*tg({instanceId:i,settings:st,})}}"
    )
}

#[test]
fn t3_patch_regex_patterns_and_drift_failures() {
    let base = synthetic_runtime_with_workspace_skills();
    let quota = QuotaPatchContext {
        cache_path: PathBuf::from("/tmp/t3-quota.json"),
        instance_ids: vec!["jcode".to_string()],
        global_enabled: true,
    };
    let mut all = EffectiveExperiments::default();
    all.set_all(true);

    // Full fixture matches every core regex plus best-effort workspace skills (`snapshotForCwd`).
    let patched = patch_runtime_layer_js(base, &all, Some(&quota)).unwrap();
    assert!(patched.contains("__t3jcodeMergeWorkspaceSkills"));
    assert!(patched.contains(
        "withAcpRegistryLearnedModelOptions({...e,...__t3jcodeAttachSubProviders([...n,...r])},t)"
    ));
    assert!(patched.contains("snapshotForCwd:__cwd=>s.getSnapshot.pipe(mapFn("));
    assert!(patched.contains("__t3jcodeMaintenanceFor(x,Sde)"));
    assert!(patched.contains("__t3jcodeApplyVersionAdvisory("));

    // Removing best-effort `snapshotForCwd` anchor must still succeed cleanly.
    let no_ws = base.replace("snapshotForCwd:e=>t(e).pipe(mapFn(restamp))", "noop:1");
    let patched_no_ws = patch_runtime_layer_js(&no_ws, &all, Some(&quota)).unwrap();
    assert!(!patched_no_ws.contains("__t3jcodeMergeWorkspaceSkills"));

    // Breaking any required anchor must return Err (0 matches).
    let broken_anchors = [
        ("spawn_env", ",shell:!1"),
        ("adapter_return", "selfInvocation:e.selfInvocation"),
        ("norm_live_models", "flattenSelectChoices(i.options)"),
        ("normalized_model", "function normalizedModel("),
        ("models_from_discovery", "capabilities:capabilitiesFor(t)"),
        ("base_snapshot", "models:modelsFromDiscovery("),
        ("apply_live_cfg", "withAcpRegistryDefaultModel("),
        ("normalizeModels", "===256"),
        ("selectChoices", "===64)"),
        ("acpProviderOptionDescriptors", ".slice(0,16)}"),
        ("with_usage_limits", "function withUsageLimits("),
        ("initial_snapshot_quota", "initialSnapshot:()=>Ub(x)"),
    ];
    for (label, needle) in broken_anchors {
        let broken = base.replace(needle, "/*BROKEN*/");
        let err = patch_runtime_layer_js(&broken, &all, Some(&quota))
            .expect_err(&format!("expected Err when breaking {label}"));
        assert!(!err.is_empty(), "empty error for {label}");
    }

    // Duplicate anchor must also fail `replace_unique` (expected 1 match, found 2).
    let dup_spawn = format!(
        "{base}const dup=()=>({{command:i.isAbsolute(o)?o:`x`,args:e.commandArgs,cwd:t,env:a,shell:!1}});"
    );
    let dup_err = patch_runtime_layer_js(&dup_spawn, &all, Some(&quota)).unwrap_err();
    assert!(dup_err.contains("expected 1 match, found 2"), "{dup_err}");

    // Model-picker icon regex must reject missing or duplicate blocks.
    assert!(patch_model_picker_model_icons("function Row(){}").is_err());

    // Single-flag patches only apply their own capability without requiring unrelated anchors.
    let limits_only = EffectiveExperiments {
        acp_limits: true,
        ..EffectiveExperiments::default()
    };
    let patched_limits = patch_runtime_layer_js(
        &base.replace("function withUsageLimits(", "/*removed*/"),
        &limits_only,
        None,
    )
    .unwrap();
    assert_eq!(
        parse_patch_marker(&patched_limits),
        Some(vec!["limits".to_string()])
    );
    assert!(patched_limits.contains("===1024"));
    assert!(!patched_limits.contains("__t3jcodeQuotaFor"));
    assert!(!patched_limits.contains("__t3jcodeMaintenanceFor"));

    // Provider-updates-only patch attaches `versionAdvisory` + `resolveMaintenance` without quota.
    let updates_only = EffectiveExperiments {
        provider_updates: true,
        ..EffectiveExperiments::default()
    };
    let updates_ctx = ProviderUpdatesPatchContext {
        cache_path: PathBuf::from("/tmp/t3-update.json"),
        t3_settings_path: PathBuf::from("/tmp/settings.json"),
        instance_ids: vec!["jcode".to_string()],
    };
    let patched_updates =
        patch_runtime_layer_js_with_updates(base, &updates_only, None, Some(&updates_ctx)).unwrap();
    assert_eq!(
        parse_patch_marker(&patched_updates),
        Some(vec!["updates".to_string()])
    );
    assert!(patched_updates.contains("__t3jcodeMaintenanceFor(x,Sde)"));
    assert!(patched_updates.contains("__t3jcodeApplyVersionAdvisory("));
    assert!(!patched_updates.contains("__t3jcodeQuotaFor"));
}

#[test]
fn t3_provider_update_checks_setting_and_snapshot_roundtrip() {
    use t3code_jcode_acp::commands::update::{
        InstallMethod, JsPackageManager, JsRegistry, build_update_snapshot, load_update_snapshot,
        save_update_snapshot,
    };
    use t3code_jcode_acp::core::config::read_t3_provider_update_checks_enabled;

    let tmp = make_temp_dir("provider-update-checks");
    let t3_dir = tmp.join("t3");
    let jcode_dir = tmp.join("jcode");
    fs::create_dir_all(t3_dir.join("userdata")).unwrap();
    fs::create_dir_all(&jcode_dir).unwrap();

    // Missing settings.json defaults to true (matching T3 Code's default).
    assert!(read_t3_provider_update_checks_enabled(&t3_dir));

    // Omitted key defaults to true.
    let settings_path = t3_dir.join("userdata").join("settings.json");
    fs::write(&settings_path, r#"{"providerInstances":{}}"#).unwrap();
    assert!(read_t3_provider_update_checks_enabled(&t3_dir));

    // Explicit false disables update checks; explicit true re-enables them.
    fs::write(&settings_path, r#"{"enableProviderUpdateChecks":false}"#).unwrap();
    assert!(!read_t3_provider_update_checks_enabled(&t3_dir));
    fs::write(&settings_path, r#"{"enableProviderUpdateChecks":true}"#).unwrap();
    assert!(read_t3_provider_update_checks_enabled(&t3_dir));

    // Standalone install produces can_update = true and `t3code-jcode-acp update`.
    let standalone = build_update_snapshot("0.3.2", "v0.3.3", &InstallMethod::Standalone, false);
    assert!(standalone.can_update);
    assert_eq!(standalone.current_version, "0.3.2");
    assert_eq!(standalone.latest_version, "0.3.3");
    assert_eq!(
        standalone.update_command.as_deref(),
        Some("t3code-jcode-acp update")
    );
    assert!(standalone.manual_command.is_none());

    // Package-managed install produces can_update = false and a manual upgrade command.
    let managed = build_update_snapshot(
        "0.3.2",
        "0.3.3",
        &InstallMethod::JsPackageManager {
            manager: JsPackageManager::Bun,
            package_name: "t3code-jcode-acp".to_string(),
            registry: JsRegistry::Npmjs,
        },
        false,
    );
    assert!(!managed.can_update);
    assert!(managed.manual_command.is_some());

    save_update_snapshot(&jcode_dir, &standalone).unwrap();
    let loaded = load_update_snapshot(&jcode_dir).unwrap();
    assert_eq!(loaded, standalone);
}

#[test]
fn t3_patch_handles_upstream_asar_update_and_stale_backup() {
    let tmp = make_temp_dir("asar-update-lifecycle");
    let res_dir = tmp.join("resources");
    fs::create_dir_all(&res_dir).unwrap();
    let asar_path = res_dir.join("server.asar");
    let bak_path = res_dir.join("server.asar.t3jcode-bak");
    let res_str = res_dir.to_string_lossy().into_owned();

    let base_no_shebang = synthetic_runtime_with_workspace_skills()
        .strip_prefix("#!/usr/bin/env node\n")
        .unwrap();
    let v1_js = format!("/*v1-upstream*/\n{base_no_shebang}");
    let v2_js = format!("/*v2-upstream*/\n{base_no_shebang}");
    write_minimal_asar(
        &[(
            "apps/server/dist/runtimeLayer-V1.mjs",
            v1_js.as_bytes(),
            true,
        )],
        &asar_path,
    )
    .unwrap();

    let limits_only = EffectiveExperiments {
        acp_limits: true,
        ..EffectiveExperiments::default()
    };
    let mut all = EffectiveExperiments::default();
    all.set_all(true);

    // 1. Patch v1 with `limits` only, then switch to `all` (DifferentCaps -> re-patch from backup).
    let r1 = apply_t3_patch(Some(&res_str), &limits_only, false).unwrap();
    assert!(r1.changed);
    assert!(bak_path.is_file());
    assert!(matches!(
        inspect_t3_patch(Some(&res_str), &all).state,
        T3PatchState::DifferentCaps { .. }
    ));
    let r2 = apply_t3_patch(Some(&res_str), &all, false).unwrap();
    assert!(r2.changed);
    assert!(matches!(r2.state, T3PatchState::Patched(_)));

    // 2. Simulate T3 Code auto-update replacing `server.asar` with clean v2 while v1 backup remains.
    write_minimal_asar(
        &[(
            "apps/server/dist/runtimeLayer-V2.mjs",
            v2_js.as_bytes(),
            true,
        )],
        &asar_path,
    )
    .unwrap();
    assert_eq!(
        inspect_t3_patch(Some(&res_str), &all).state,
        T3PatchState::Unpatched
    );

    // 3. `revert_t3_patch` must NOT overwrite clean v2 with stale v1 backup; it removes stale backup.
    let stale_revert = revert_t3_patch(Some(&res_str), false).unwrap();
    assert!(!stale_revert.changed);
    assert!(!stale_revert.has_backup);
    assert!(!stale_revert.warnings.is_empty());
    assert!(!bak_path.is_file());
    let still_v2 = String::from_utf8(
        AsarArchive::open(&asar_path)
            .unwrap()
            .read_file("apps/server/dist/runtimeLayer-V2.mjs")
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    assert!(still_v2.starts_with("/*v2-upstream*/"));

    // 4. Even if a stale v1 backup is still present on disk, `apply_t3_patch` refreshes backup to v2.
    write_minimal_asar(
        &[(
            "apps/server/dist/runtimeLayer-V1.mjs",
            v1_js.as_bytes(),
            true,
        )],
        &bak_path,
    )
    .unwrap();
    let v2_patched = apply_t3_patch(Some(&res_str), &all, false).unwrap();
    assert!(v2_patched.changed);
    let refreshed_bak = AsarArchive::open(&bak_path).unwrap();
    let bak_v2 = String::from_utf8(
        refreshed_bak
            .read_file("apps/server/dist/runtimeLayer-V2.mjs")
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(bak_v2, v2_js);

    // 5. Reverting patched v2 restores exact v2 upstream bytes.
    let reverted_v2 = revert_t3_patch(Some(&res_str), false).unwrap();
    assert!(reverted_v2.changed);
    let restored_v2 = String::from_utf8(
        AsarArchive::open(&asar_path)
            .unwrap()
            .read_file("apps/server/dist/runtimeLayer-V2.mjs")
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(restored_v2, v2_js);

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn proxy_experiments_limits_and_subagent_annotations() {
    // 1. Expanded model cap retains 300 models when limit = T3_EXP_MAX_MODELS (1024).
    let models: Vec<_> = (0..300)
        .map(|i| json!({ "modelId": format!("m-{i}"), "name": format!("Model {i}") }))
        .collect();
    let capped_default = bound_models_for_t3(models.clone(), "modelId", "m-299");
    assert_eq!(capped_default.len(), T3_ACP_MAX_MODELS);
    let capped_exp = bound_models_for_t3_with_limit(models, "modelId", "m-299", T3_EXP_MAX_MODELS);
    assert_eq!(capped_exp.len(), 300);

    // 2. annotate_subagent_tool_call injects `_meta["t3code.jcode/subagent"]` for swarm add / subagent calls.
    let mut tool_msg = json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": "s1",
            "update": {
                "sessionUpdate": "tool_call",
                "toolCallId": "call_1",
                "name": "swarm",
                "title": "Add swarm worker @alpha",
                "status": "in_progress",
                "rawInput": {
                    "action": "add",
                    "name": "alpha",
                    "brief": "Audit tests",
                    "model": "claude-sonnet-4"
                }
            }
        }
    });
    annotate_subagent_tool_call(&mut tool_msg);
    let meta = &tool_msg["params"]["update"]["_meta"]["t3code.jcode/subagent"];
    assert_eq!(meta["nativeTaskId"], "call_1");
    assert_eq!(meta["title"], "alpha");
    assert_eq!(meta["prompt"], "Audit tests");
    assert_eq!(meta["model"], "claude-sonnet-4");
    assert_eq!(meta["status"], "running");

    // 3. PlanTracker::emit_swarm_subagent_updates emits native subagent tool_call + update.
    let mut plan = PlanTracker::new();
    let swarm_ev = json!({
        "members": [
            { "session_id": "coord", "role": "coordinator", "status": "working" },
            { "session_id": "w1", "friendly_name": "worker-1", "status": "working", "task_label": "Build ASAR", "model": "gpt-5" }
        ]
    });
    let first = plan.emit_swarm_subagent_updates("s1", swarm_ev.as_object().unwrap());
    assert_eq!(first.len(), 1);
    assert_eq!(first[0]["params"]["update"]["sessionUpdate"], "tool_call");
    assert_eq!(
        first[0]["params"]["update"]["_meta"]["t3code.jcode/subagent"]["childSessionId"],
        "w1"
    );
    assert_eq!(
        first[0]["params"]["update"]["_meta"]["t3code.jcode/subagent"]["status"],
        "running"
    );
}

#[test]
fn quota_parse_and_cache_round_trip() {
    use t3code_jcode_acp::core::quota::{
        T3UsageLimitsSnapshot, parse_jcode_usage_to_windows, quota_cache_path, write_quota_cache,
    };

    let now = chrono::Utc::now();
    let raw = concat!(
        "Claude\n",
        "------\n",
        "Session: ███░░░░░░░  35%  (resets in 2h 10m)\n",
        "Weekly: ██░░░░░░░░  20%  (resets in 3d 4h)\n",
        "\n",
        "Antigravity\n",
        "-----------\n",
        "Gemini 5h: ██████░░░░  60%  (resets in 1h)\n"
    );
    let windows = parse_jcode_usage_to_windows(raw, now);
    // Antigravity sections are intentionally skipped (cache-only, no background `agy` probe).
    assert_eq!(windows.len(), 2);
    assert_eq!(windows[0].kind, "session");
    assert_eq!(windows[0].used_percent, 35.0);
    assert_eq!(windows[0].window_duration_mins, Some(300));
    assert!(windows[0].resets_at.is_some());
    assert_eq!(windows[1].kind, "weekly");
    assert_eq!(windows[1].used_percent, 20.0);
    assert_eq!(windows[1].window_duration_mins, Some(10_080));
    assert_ne!(windows[0].id, windows[1].id);

    let tmp = make_temp_dir("quota-cache");
    // Empty snapshots must never clobber previously known bars.
    let empty = T3UsageLimitsSnapshot {
        checked_at: now.to_rfc3339(),
        windows: Vec::new(),
        accounts: Vec::new(),
        unavailable: None,
    };
    write_quota_cache(&tmp, &empty).unwrap();
    assert!(!quota_cache_path(&tmp).exists());

    let snapshot = T3UsageLimitsSnapshot {
        checked_at: now.to_rfc3339(),
        windows: windows.clone(),
        accounts: Vec::new(),
        unavailable: None,
    };
    write_quota_cache(&tmp, &snapshot).unwrap();
    let written = fs::read_to_string(quota_cache_path(&tmp)).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&written).unwrap();
    assert_eq!(parsed["windows"].as_array().unwrap().len(), 2);
    assert_eq!(parsed["windows"][0]["usedPercent"], 35.0);
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn experiments_yes_no_ask_action_and_disable_completely() {
    assert!(parse_yes_no("y"));
    assert!(parse_yes_no("YES\n"));
    assert!(!parse_yes_no(""));
    assert!(!parse_yes_no("n"));
    assert!(!parse_yes_no("no"));

    assert_eq!(
        parse_experiment_ask_action(&json!({
            "jsonrpc": "2.0",
            "id": "t3code-jcode-exp-elicit-1",
            "result": { "action": "accept", "content": { "action": "restart" } }
        })),
        "restart"
    );
    assert_eq!(
        parse_experiment_ask_action(&json!({
            "jsonrpc": "2.0",
            "id": "t3code-jcode-exp-elicit-1",
            "result": { "action": "accept", "content": { "action": "disable" } }
        })),
        "disable"
    );
    assert_eq!(
        parse_experiment_ask_action(&json!({
            "jsonrpc": "2.0",
            "id": "t3code-jcode-exp-elicit-1",
            "result": { "action": "accept", "content": { "action": "Continue without restart" } }
        })),
        "continue"
    );
    assert_eq!(
        parse_experiment_ask_action(&json!({
            "jsonrpc": "2.0",
            "id": "t3code-jcode-exp-elicit-1",
            "result": { "action": "cancel" }
        })),
        "continue"
    );

    let tmp = make_temp_dir("exp-disable-all");
    let t3_dir = tmp.join("t3");
    let jcode_dir = tmp.join("jcode");
    let userdata_dir = t3_dir.join("userdata");
    fs::create_dir_all(&userdata_dir).unwrap();
    fs::create_dir_all(&jcode_dir).unwrap();

    let settings_path = userdata_dir.join("settings.json");
    fs::write(
        &settings_path,
        serde_json::to_string_pretty(&json!({
            "providerInstances": {
                "jcode": {
                    "enabled": true,
                    "config": {
                        "source": "local",
                        "commandPath": "/home/fae/.cargo/bin/t3code-jcode-acp",
                        "commandArgs": ["--experiment=subagents", "--foo", "--experiments"]
                    }
                },
                "other": {
                    "config": {
                        "commandPath": "/usr/bin/other",
                        "commandArgs": ["--experiment"]
                    }
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    fs::write(
        jcode_dir.join("acp-config.json"),
        serde_json::to_string_pretty(&json!({
            "experiments": { "enabled": true, "subagents": true, "autoPatch": true }
        }))
        .unwrap(),
    )
    .unwrap();

    let mut paths = AppPaths::from_env();
    paths.t3_dir = t3_dir;
    paths.jcode_dir = jcode_dir.clone();

    let summary = disable_experiments_completely(&paths).unwrap();
    assert!(summary.contains("removed --experiment"), "{summary}");

    let updated_settings: Value =
        serde_json::from_str(&fs::read_to_string(&settings_path).unwrap()).unwrap();
    assert_eq!(
        updated_settings["providerInstances"]["jcode"]["config"]["commandArgs"],
        json!(["--foo"])
    );
    assert_eq!(
        updated_settings["providerInstances"]["other"]["config"]["commandArgs"],
        json!(["--experiment"])
    );
    let updated_cfg = read_acp_config(&jcode_dir);
    assert!(updated_cfg.experiments.is_default());

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn experiments_t3_executable_and_macos_bundle_discovery() {
    let tmp = make_temp_dir("exp-t3-exe-discovery");

    // 1. Windows Nightly install directory with uninstaller alongside main exe.
    let nightly_dir = tmp.join("nightly");
    fs::create_dir_all(&nightly_dir).unwrap();
    fs::write(nightly_dir.join("Uninstall T3 Code (Nightly).exe"), b"").unwrap();
    fs::write(nightly_dir.join("T3 Code (Nightly).exe"), b"").unwrap();
    assert_eq!(
        find_windows_t3_executable(&nightly_dir)
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned())),
        Some("T3 Code (Nightly).exe".to_string())
    );

    // 2. Unknown future channel (e.g. Canary) with Squirrel/Uninstall helpers.
    let canary_dir = tmp.join("canary");
    fs::create_dir_all(&canary_dir).unwrap();
    fs::write(canary_dir.join("Uninstall T3 Code (Canary).exe"), b"").unwrap();
    fs::write(canary_dir.join("Squirrel.exe"), b"").unwrap();
    fs::write(canary_dir.join("Update.exe"), b"").unwrap();
    fs::write(canary_dir.join("T3 Code (Canary).exe"), b"").unwrap();
    assert_eq!(
        find_windows_t3_executable(&canary_dir)
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned())),
        Some("T3 Code (Canary).exe".to_string())
    );

    // 3. Directory containing only an uninstaller returns None.
    let uninstall_only = tmp.join("uninstall-only");
    fs::create_dir_all(&uninstall_only).unwrap();
    fs::write(uninstall_only.join("Uninstall T3 Code.exe"), b"").unwrap();
    assert_eq!(find_windows_t3_executable(&uninstall_only), None);

    // 4. macOS `.app` bundle name extraction.
    assert_eq!(
        macos_app_name_from_resources_dir(std::path::Path::new(
            "/Applications/T3 Code (Nightly).app/Contents/Resources"
        )),
        Some("T3 Code (Nightly)".to_string())
    );
    assert_eq!(
        macos_app_name_from_resources_dir(std::path::Path::new(
            "/Applications/T3 Code.app/Contents/Resources"
        )),
        Some("T3 Code".to_string())
    );
    assert_eq!(
        macos_app_name_from_resources_dir(std::path::Path::new("/opt/t3code/resources")),
        None
    );

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn sea_round_trip_exact_size_patch_and_revert() {
    let tmp = make_temp_dir("sea-patch");
    let ver_dir = tmp.join("runtime").join("versions").join("0.1.16-test");
    let assets_dir = ver_dir.join("client").join("assets");
    fs::create_dir_all(&assets_dir).unwrap();
    let bin_path = ver_dir.join("t3");
    let ver_str = ver_dir.to_string_lossy().into_owned();

    // Include realistic `/* @__PURE__ */` annotations so exact-size fitting reclaims space
    // without growing the ELF `.note.node.sea` section.
    let pure_padding = "void(/* @__PURE__ */new Set());\n".repeat(750);
    let runtime_js = format!(
        "{}\n{pure_padding}const B7=/(?:^|[\\s\\0])--remote-debugging-port=/;",
        synthetic_runtime_with_workspace_skills()
    );
    write_minimal_sea_elf(
        &bin_path,
        b"#!/usr/bin/env node\nconsole.log('bootstrap');\n",
        &[
            ("binMain.mjs", b"export function runCliCommand(){}"),
            ("runtimeLayer-TEST.mjs", runtime_js.as_bytes()),
        ],
    )
    .unwrap();

    let picker_path = assets_dir.join("ProviderModelPicker-TEST.js");
    let orig_picker = concat!(
        "function ModelListRow(e){let t=[];",
        "let r;t[0]!==e.driverKind?(r=jsx(Icon,{driverKind:e.driverKind,displayName:e.providerDisplayName}),t[0]=e.driverKind):r=t[1];",
        "return jsx(\"span\",{\"data-chat-provider-model-picker-icon\":!0,children:r})}"
    );
    fs::write(&picker_path, orig_picker).unwrap();
    let orig_bin_bytes = fs::read(&bin_path).unwrap();

    let mut eff = EffectiveExperiments::default();
    eff.set_all(true);

    // 1. Inspect clean standalone SEA binary.
    let before = inspect_t3_patch(Some(&ver_str), &eff);
    assert_eq!(before.state, T3PatchState::Unpatched);
    assert_eq!(before.chunk_path.as_deref(), Some("runtimeLayer-TEST.mjs"));

    // 2. Apply exact-size SEA patch + sibling model-picker icon patch.
    let applied = apply_t3_patch(Some(&ver_str), &eff, false).unwrap();
    assert!(applied.changed);
    assert!(applied.has_backup);
    assert!(matches!(applied.state, T3PatchState::Patched(_)));
    let patched_bin_bytes = fs::read(&bin_path).unwrap();
    assert_eq!(
        patched_bin_bytes.len(),
        orig_bin_bytes.len(),
        "SEA binary byte size must remain identical (zero ELF header shift)"
    );

    let sea = SeaArchive::open(&bin_path).unwrap();
    let patched_js =
        String::from_utf8(sea.read_asset("runtimeLayer-TEST.mjs").unwrap().unwrap()).unwrap();
    assert!(patched_js.contains(
        r#"T3CODE_JCODE_PATCHED_CAPS:"limits,mcp,quota,subagents,subproviders,updates,portdiscovery""#
    ));
    assert!(patched_js.contains(r#"agy(?:\.exe)?["']?[\s\0]+acp"#));
    assert!(patched_js.contains("__t3jcodeMergeWorkspaceSkills"));
    let patched_picker = fs::read_to_string(&picker_path).unwrap();
    assert!(patched_picker.contains("__t3jcodeIconDriver"));

    // 3. Re-apply is idempotent.
    let reapplied = apply_t3_patch(Some(&ver_str), &eff, false).unwrap();
    assert!(!reapplied.changed);
    assert!(matches!(reapplied.state, T3PatchState::Patched(_)));

    // 4. Revert restores exact byte-for-byte original SEA binary and client picker.
    let reverted = revert_t3_patch(Some(&ver_str), false).unwrap();
    assert!(reverted.changed);
    assert!(!reverted.has_backup);
    assert_eq!(reverted.state, T3PatchState::Unpatched);
    assert_eq!(fs::read(&bin_path).unwrap(), orig_bin_bytes);
    assert_eq!(fs::read_to_string(&picker_path).unwrap(), orig_picker);

    // 5. `fit_exact_byte_len` errors cleanly when slot cannot fit.
    assert!(fit_exact_byte_len("const x = 1234567890;", 10).is_err());

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn t3_patch_upgrades_existing_patch_for_port_discovery() {
    let tmp = make_temp_dir("asar-portdiscovery-upgrade");
    let res_dir = tmp.join("resources");
    fs::create_dir_all(&res_dir).unwrap();
    let asar_path = res_dir.join("server.asar");
    let bak_path = res_dir.join("server.asar.t3jcode-bak");
    let res_str = res_dir.to_string_lossy().into_owned();

    let clean_runtime = format!(
        "{}const B7=/(?:^|[\\s\\0])--remote-debugging-port=/;",
        synthetic_runtime_with_workspace_skills()
    );
    // Simulate an older patched server.asar: matching marker + __t3jcodeHasExp + workspace skills,
    // but still carrying the unpatched PortDiscovery regex.
    let stale_patched = format!(
        "/*t3jcode-patched:limits,mcp,quota,subagents,subproviders*/\n\
         const __t3jcodeHasExp=()=>!0;const __t3jcodeMergeWorkspaceSkills=(g)=>g;\n\
         {clean_runtime}"
    );
    write_minimal_asar(
        &[(
            "apps/server/dist/runtimeLayer-TEST.mjs",
            clean_runtime.as_bytes(),
            true,
        )],
        &bak_path,
    )
    .unwrap();
    write_minimal_asar(
        &[(
            "apps/server/dist/runtimeLayer-TEST.mjs",
            stale_patched.as_bytes(),
            true,
        )],
        &asar_path,
    )
    .unwrap();

    let mut eff = EffectiveExperiments::default();
    eff.set_all(true);

    let upgraded = apply_t3_patch(Some(&res_str), &eff, false).unwrap();
    assert!(
        upgraded.changed,
        "older patch missing PortDiscovery must upgrade"
    );
    let archive = AsarArchive::open(&asar_path).unwrap();
    let js = String::from_utf8(
        archive
            .read_file("apps/server/dist/runtimeLayer-TEST.mjs")
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    assert!(js.contains("portdiscovery"));
    assert!(js.contains(r#"agy(?:\.exe)?["']?[\s\0]+acp"#));
    assert!(!js.contains(r#"/(?:^|[\s\0])--remote-debugging-port=/"#));

    // Second apply must now be a no-op.
    let second = apply_t3_patch(Some(&res_str), &eff, false).unwrap();
    assert!(!second.changed);

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn quota_filters_by_selected_antigravity_and_oauth_accounts() {
    use std::collections::{HashMap, HashSet};
    use t3code_jcode_acp::accounts::discovery::{ActiveAccountState, write_account_state_file};
    use t3code_jcode_acp::core::paths::sha256_hex;
    use t3code_jcode_acp::core::quota::{
        collect_cached_antigravity_windows_for_account, heading_matches_selected_oauth_account,
        parse_jcode_usage_to_windows_for_accounts,
    };

    assert!(heading_matches_selected_oauth_account(
        "Anthropic (Claude)",
        "work"
    ));
    assert!(heading_matches_selected_oauth_account(
        "Anthropic - work (w***@x.com) ✦",
        "work"
    ));
    assert!(!heading_matches_selected_oauth_account(
        "Anthropic - personal (p***@x.com)",
        "work"
    ));

    let now = chrono::Utc::now();
    let raw = concat!(
        "Anthropic - personal (p***@x.com) ✦\n",
        "-----------------------------------\n",
        "5-hour window: ██░░░░░░░░  20%  (resets in 2h)\n",
        "\n",
        "Anthropic - work (w***@x.com)\n",
        "-----------------------------\n",
        "5-hour window: ███████░░░  70%  (resets in 1h)\n",
    );
    let mut oauth_filter = HashMap::new();
    oauth_filter.insert("claude".to_string(), "work".to_string());
    let filtered = parse_jcode_usage_to_windows_for_accounts(raw, now, &oauth_filter);
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].used_percent, 70.0);

    let tmp = make_temp_dir("quota-per-account");
    let t3_dir = tmp.join("t3");
    let jcode_dir = tmp.join("jcode");
    let caches_dir = t3_dir.join("caches");
    fs::create_dir_all(&caches_dir).unwrap();
    fs::create_dir_all(&jcode_dir).unwrap();

    let h1 = sha256_hex(b"antigravity");
    let h2 = sha256_hex(b"antigravity_2");
    fs::write(
        caches_dir.join("antigravity.json"),
        serde_json::to_string(&json!({
            "driver": "antigravity",
            "instanceId": "antigravity",
            "displayName": "Gemini Pro (A)",
            "usageLimits": {
                "checkedAt": "2026-12-09T10:00:00Z",
                "windows": [{ "id": "gemini-5h", "kind": "session", "label": "Gemini · 5-hour", "usedPercent": 25.0 }]
            },
            "models": [
                { "slug": "gemini-4-neon" },
                { "slug": "gemini-4-hydrogen" }
            ]
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        caches_dir.join("antigravity_2.json"),
        serde_json::to_string(&json!({
            "driver": "antigravity",
            "instanceId": "antigravity_2",
            "displayName": "Gemini Plus (B)",
            "usageLimits": {
                "checkedAt": "2026-12-09T10:00:00Z",
                "windows": [{ "id": "gemini-5h", "kind": "session", "label": "Gemini · 5-hour", "usedPercent": 80.0 }]
            },
            "models": [
                { "slug": "gemini-4-hydrogen" }
            ]
        }))
        .unwrap(),
    )
    .unwrap();

    let mut paths = AppPaths::from_env();
    paths.t3_dir = t3_dir;
    paths.jcode_dir = jcode_dir.clone();

    // Global state points to account 1, while per-instance state points to account 2.
    write_account_state_file(
        &jcode_dir.join("ag-active.json"),
        &ActiveAccountState {
            mode: "t3".to_string(),
            hash: h1.clone(),
            alias: "a".to_string(),
            email: "a@example.com".to_string(),
            updated_at: Some(1),
        },
    )
    .unwrap();
    let inst_state = jcode_dir.join("ag-active-inst.json");
    write_account_state_file(
        &inst_state,
        &ActiveAccountState {
            mode: "t3".to_string(),
            hash: h2.clone(),
            alias: "b".to_string(),
            email: "b@example.com".to_string(),
            updated_at: Some(2),
        },
    )
    .unwrap();

    let mut seen = HashSet::new();
    let w_global = collect_cached_antigravity_windows_for_account(&paths, None, &mut seen);
    assert_eq!(w_global.len(), 1);
    assert_eq!(w_global[0].used_percent, 25.0);

    seen.clear();
    let w_inst =
        collect_cached_antigravity_windows_for_account(&paths, Some(&inst_state), &mut seen);
    assert_eq!(w_inst.len(), 1);
    assert_eq!(w_inst[0].used_percent, 80.0);

    // Per-account model lists read from caches/*.json; native jcode mode stays unfiltered (`None`).
    let m1 = t3code_jcode_acp::accounts::discovery::resolve_antigravity_account_models(
        &paths,
        &ActiveAccountState {
            mode: "t3".to_string(),
            hash: h1,
            alias: "a".to_string(),
            email: String::new(),
            updated_at: None,
        },
    )
    .unwrap();
    assert_eq!(m1, vec!["gemini-4-neon", "gemini-4-hydrogen"]);

    let m2 = t3code_jcode_acp::accounts::discovery::resolve_antigravity_account_models(
        &paths,
        &ActiveAccountState {
            mode: "t3".to_string(),
            hash: h2,
            alias: "b".to_string(),
            email: String::new(),
            updated_at: None,
        },
    )
    .unwrap();
    assert_eq!(m2, vec!["gemini-4-hydrogen"]);

    assert!(
        t3code_jcode_acp::accounts::discovery::resolve_antigravity_account_models(
            &paths,
            &ActiveAccountState {
                mode: "jcode".to_string(),
                hash: String::new(),
                alias: "jcode".to_string(),
                email: String::new(),
                updated_at: None,
            },
        )
        .is_none()
    );

    // Synchronous in-place Antigravity quota swap preserves non-AG bars and attaches `modelIds`.
    use t3code_jcode_acp::core::quota::{
        QuotaAccountFilter, T3UsageLimitsSnapshot, T3UsageWindow, quota_cache_path,
        sync_antigravity_quota_cache_in_place, write_quota_cache,
    };
    write_quota_cache(
        &paths.jcode_dir,
        &T3UsageLimitsSnapshot {
            checked_at: now.to_rfc3339(),
            windows: vec![
                T3UsageWindow {
                    id: "jcode-claude-5-hour".to_string(),
                    kind: "session".to_string(),
                    label: "Claude · 5-hour".to_string(),
                    model_ids: None,
                    provider_ids: Some(vec!["anthropic".to_string()]),
                    used_percent: 15.0,
                    resets_at: None,
                    window_duration_mins: Some(300),
                },
                T3UsageWindow {
                    id: "ag-gemini-5h".to_string(),
                    kind: "session".to_string(),
                    label: "Antigravity · Gemini · 5-hour".to_string(),
                    model_ids: None,
                    provider_ids: Some(vec!["antigravity".to_string()]),
                    used_percent: 25.0,
                    resets_at: None,
                    window_duration_mins: Some(300),
                },
            ],
            accounts: Vec::new(),
            unavailable: None,
        },
    )
    .unwrap();

    let mut model_ids_by_provider = HashMap::new();
    model_ids_by_provider.insert("claude".to_string(), vec!["claude-opus-4.6".to_string()]);
    model_ids_by_provider.insert(
        "antigravity".to_string(),
        vec!["gemini-4-hydrogen".to_string()],
    );
    let filter = QuotaAccountFilter {
        ag_state_path: Some(inst_state),
        oauth_account_by_provider: HashMap::new(),
        model_ids_by_provider,
    };
    sync_antigravity_quota_cache_in_place(&paths, &filter);
    let synced: Value =
        serde_json::from_str(&fs::read_to_string(quota_cache_path(&paths.jcode_dir)).unwrap())
            .unwrap();
    let wins = synced["windows"].as_array().unwrap();
    assert_eq!(wins.len(), 2);
    assert_eq!(wins[0]["id"], "jcode-claude-5-hour");
    assert_eq!(wins[0]["modelIds"], json!(["claude-opus-4.6"]));
    assert_eq!(wins[1]["id"], "ag-gemini-5h");
    assert_eq!(wins[1]["usedPercent"], 80.0);
    assert_eq!(wins[1]["modelIds"], json!(["gemini-4-hydrogen"]));

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn parse_jcode_usage_to_accounts_pools_canonical_ids_and_skips_antigravity() {
    use chrono::Utc;
    use t3code_jcode_acp::core::quota::parse_jcode_usage_to_accounts;

    let raw = "\
OpenCode Go (API key)
---------------------
Key status: valid
Local spend (this machine): $0.05 all-time

OpenAI - work (a***@work.com) ✦
-------------------------------
Monthly window: ████░░░░░░░░░░░  26% (resets in 24d 3h)
Plan: plus

OpenAI - personal (b***@me.com)
-------------------------------
Monthly window: ██████████░░░░░  65% (resets in 10d)
Plan: free

Anthropic (Claude)
------------------
5-hour window:  ██░░░░░░░░░░░░░  15% (resets in 2h 30m)
Account label: default
Plan: pro

Antigravity
-----------
5-hour window:  █████░░░░░░░░░░  30%
";
    let accounts = parse_jcode_usage_to_accounts(raw, Utc::now());
    assert_eq!(accounts.len(), 3);
    assert_eq!(accounts[0].display_name, "OpenAI (work)");
    assert_eq!(accounts[0].plan.as_deref(), Some("plus"));
    assert_eq!(accounts[0].windows[0].id, "jcode-openai-monthly");
    assert_eq!(accounts[1].display_name, "OpenAI (personal)");
    assert_eq!(accounts[1].plan.as_deref(), Some("free"));
    // Both OpenAI accounts share the same canonical window ID so T3 pools them into one bar.
    assert_eq!(accounts[1].windows[0].id, "jcode-openai-monthly");
    assert_eq!(accounts[2].display_name, "Claude (default)");
    assert_eq!(accounts[2].plan.as_deref(), Some("pro"));
    assert_eq!(accounts[2].windows[0].id, "jcode-claude-5-hour");
}

use crate::accounts::discovery::{
    list_selectable_antigravity_accounts, resolve_active_antigravity_account,
};
use crate::core::config::read_acp_config;
use crate::core::model_names::load_models_dev_cache;
use crate::core::paths::{
    AppPaths, CommandSearchEnv, is_windows_batch_shim, package_version, resolve_command_on_path,
    unix_millis_now,
};
use serde_json::Value;
use std::fs;
use std::path::Path;

fn read_t3_configured_command(t3_settings_path: &Path) -> String {
    let Ok(content) = fs::read_to_string(t3_settings_path) else {
        return "(settings.json missing)".to_string();
    };
    let Ok(parsed) = serde_json::from_str::<Value>(&content) else {
        return "(unreadable settings.json)".to_string();
    };
    let cfg = parsed
        .get("providerInstances")
        .and_then(|v| v.get("jcode"))
        .and_then(|v| v.get("config"));
    let Some(cfg_obj) = cfg.and_then(|v| v.as_object()) else {
        return "(not configured — run t3code-jcode-acp install)".to_string();
    };
    let Some(cmd_path) = cfg_obj
        .get("commandPath")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return "(not configured — run t3code-jcode-acp install)".to_string();
    };
    let args: Vec<&str> = cfg_obj
        .get("commandArgs")
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().filter_map(|v| v.as_str()).collect())
        .unwrap_or_default();
    if args.is_empty() {
        cmd_path.to_string()
    } else {
        format!("{cmd_path} {}", args.join(" "))
    }
}

pub fn run_doctor(paths: &AppPaths) {
    let t3_settings_path = paths.t3_dir.join("userdata").join("settings.json");
    let mcp_path = paths.jcode_dir.join("mcp.json");
    let cache_path = paths.t3_dir.join("caches").join("jcode.json");
    let acp_config = read_acp_config(&paths.jcode_dir);
    let accounts = list_selectable_antigravity_accounts(acp_config.account_source, paths);
    let active_acc = resolve_active_antigravity_account(acp_config.account_source, None, paths);

    let mdev_text = match load_models_dev_cache(&paths.jcode_dir) {
        Some(c) => {
            let mins = unix_millis_now().saturating_sub(c.fetched_at) / 60_000;
            format!("{} names (cached {}m ago)", c.names.len(), mins)
        }
        None if acp_config.models_dev_sync => "not cached yet".to_string(),
        None => "disabled".to_string(),
    };

    let filter_text = if !acp_config.enabled_providers.is_empty() {
        format!("only [{}]", acp_config.enabled_providers.join(", "))
    } else if !acp_config.disabled_providers.is_empty() {
        format!("exclude [{}]", acp_config.disabled_providers.join(", "))
    } else {
        "all authenticated".to_string()
    };

    let search_env = CommandSearchEnv::from_process();
    let cli_bin = resolve_command_on_path("t3code-jcode-acp", &search_env, cfg!(windows));
    let cli_bin_status = match cli_bin {
        None => "(not on PATH — using explicit binary path)".to_string(),
        Some(p) => {
            let s = p.to_string_lossy().into_owned();
            if is_windows_batch_shim(&s, cfg!(windows)) {
                format!("{s} (Windows .cmd shim — native .exe required)")
            } else {
                s
            }
        }
    };

    let exe_path = std::env::current_exe()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| "unknown".to_string());

    let checks = [
        (
            "Package",
            format!("t3code-jcode-acp v{}", package_version()),
        ),
        (
            "Runtime",
            format!(
                "native rust ({}-{}) ({exe_path})",
                std::env::consts::ARCH,
                std::env::consts::OS
            ),
        ),
        ("t3code-jcode-acp", cli_bin_status),
        (
            "T3 ACP Command",
            read_t3_configured_command(&t3_settings_path),
        ),
        (
            "JCODE_BIN",
            format!(
                "{} ({})",
                paths.jcode_bin,
                if Path::new(&paths.jcode_bin).exists() {
                    "found"
                } else {
                    "on PATH / check"
                }
            ),
        ),
        (
            "AGY_BIN",
            format!(
                "{} ({})",
                paths.agy_bin,
                if Path::new(&paths.agy_bin).exists() {
                    "found"
                } else {
                    "on PATH / check"
                }
            ),
        ),
        (
            "AGY_SHIM",
            format!(
                "{} ({})",
                paths.agy_shim_path.display(),
                if paths.agy_shim_path.exists() {
                    "installed"
                } else {
                    "missing — run install"
                }
            ),
        ),
        (
            "Account Source",
            format!(
                "{} ({} selectable, active: {})",
                acp_config.account_source.as_str(),
                accounts.len(),
                active_acc.alias
            ),
        ),
        ("Provider Filter", filter_text),
        ("models.dev Cache", mdev_text),
        (
            "T3_DIR",
            format!(
                "{} ({})",
                paths.t3_dir.display(),
                if paths.t3_dir.exists() {
                    "exists"
                } else {
                    "missing"
                }
            ),
        ),
        (
            "T3 settings.json",
            if t3_settings_path.exists() {
                "exists"
            } else {
                "missing"
            }
            .to_string(),
        ),
        (
            "J-Code mcp.json",
            if mcp_path.exists() {
                "exists"
            } else {
                "missing"
            }
            .to_string(),
        ),
        (
            "T3 jcode cache",
            if cache_path.exists() {
                "exists"
            } else {
                "not cached"
            }
            .to_string(),
        ),
    ];

    for (label, status) in checks {
        println!("{label:<18} {status}");
    }
}

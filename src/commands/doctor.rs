//! Host diagnostics (`t3code-jcode-acp doctor`): install method, T3-visible `PATH`,
//! T3 Code / J-Code wiring, discovered Antigravity accounts, and cache freshness.

// Ref: refs/t3code/main/packages/provider-acp-registry/src/settings.ts (AcpRegistrySettings source="local")
// Ref: refs/t3code/main/packages/provider-acp-registry/src/server/AcpRegistrySupport.ts (validateLocalExecutable .cmd/.bat rejection)

use crate::accounts::discovery::{
    list_selectable_antigravity_accounts, resolve_active_antigravity_account,
};
use crate::commands::experiments::format_patch_state;
use crate::commands::setup::parse_json_lenient;
use crate::commands::update::{InstallMethod, detect_current_install_method};
use crate::core::compat::{CompatProfile, detect_jcode_cli_version};
use crate::core::config::{read_acp_config, resolve_effective_experiments};
use crate::core::model_names::load_models_dev_cache;
use crate::core::paths::{
    AppPaths, CommandSearchEnv, command_exists_or_on_path, is_windows_batch_shim, package_version,
    resolve_t3_visible_command_on_path, unix_millis_now,
};
use crate::core::t3_patch::{find_t3_resources_dir, inspect_t3_patch};
use std::fs;
use std::path::Path;

/// Reads `providerInstances.jcode` from T3 Code's `settings.json` and validates its spawn config.
///
/// Parses the file leniently via `parse_json_lenient` (supporting JSONC comments and trailing
/// commas), formats `config.commandPath` with any `config.commandArgs`, and appends `[warn: ...]`
/// diagnostics if required T3 ACP registry fields (`driver = "acpRegistry"`, `enabled != false`,
/// `config.source = "local"`) are wrong or if Windows `commandPath` points to a `.cmd`/`.bat`
/// shim rejected by T3 Code. Returns a human-readable status message if the file or entry is
/// missing or unreadable.
fn read_t3_configured_command(t3_settings_path: &Path) -> String {
    let Ok(content) = fs::read_to_string(t3_settings_path) else {
        return "(settings.json missing)".to_string();
    };
    let Ok(parsed) = parse_json_lenient(&content) else {
        return "(unreadable settings.json)".to_string();
    };
    let Some(instance_obj) = parsed
        .get("providerInstances")
        .and_then(|v| v.get("jcode"))
        .and_then(|v| v.as_object())
    else {
        return "(not configured — run t3code-jcode-acp install)".to_string();
    };
    let Some(cfg_obj) = instance_obj.get("config").and_then(|v| v.as_object()) else {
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
    let cmd_str = if args.is_empty() {
        cmd_path.to_string()
    } else {
        format!("{cmd_path} {}", args.join(" "))
    };

    // Flag schema or executable mismatches that cause T3 Code to ignore or reject the provider.
    let mut warnings = Vec::new();
    if instance_obj.get("driver").and_then(|v| v.as_str()) != Some("acpRegistry") {
        warnings.push("driver != acpRegistry");
    }
    if instance_obj.get("enabled").and_then(|v| v.as_bool()) == Some(false) {
        warnings.push("disabled");
    }
    if cfg_obj.get("source").and_then(|v| v.as_str()) != Some("local") {
        warnings.push("config.source != local");
    }
    if is_windows_batch_shim(cmd_path, cfg!(windows)) {
        warnings.push("Windows .cmd/.bat shim — T3 rejects");
    }
    if warnings.is_empty() {
        cmd_str
    } else {
        format!("{cmd_str} [warn: {}]", warnings.join(", "))
    }
}

/// Returns the last `--experiment` / `--experiments[=<spec>]` value from T3's configured jcode
/// `commandArgs`, so `doctor` reflects experiments enabled through T3 Arguments rather than only
/// `acp-config.json`. Later flags win; `--no-experiment` clears it.
fn read_t3_configured_experiment_spec(t3_settings_path: &Path) -> Option<String> {
    let content = fs::read_to_string(t3_settings_path).ok()?;
    let parsed = parse_json_lenient(&content).ok()?;
    let args = parsed
        .get("providerInstances")?
        .get("jcode")?
        .get("config")?
        .get("commandArgs")?
        .as_array()?;

    let mut spec: Option<Option<String>> = None;
    for arg in args.iter().filter_map(|v| v.as_str()).map(str::trim) {
        if arg == "--no-experiment" || arg == "--no-experiments" {
            spec = Some(None);
        } else if arg == "--experiment" || arg == "--experiments" {
            spec = Some(Some("all".to_string()));
        } else if let Some(value) = arg
            .strip_prefix("--experiment=")
            .or_else(|| arg.strip_prefix("--experiments="))
        {
            let value = value.trim();
            spec = Some(Some(
                if value.is_empty() { "all" } else { value }.to_string(),
            ));
        }
    }
    spec.flatten()
}

/// Prints aligned human-readable diagnostics for the T3 Code <-> J-Code integration to stdout.
///
/// Inspects and reports:
/// - Package version, native target triple/executable path, and detected install method.
/// - Whether `t3code-jcode-acp` resolves to a T3-visible non-`.cmd` executable on `PATH`.
/// - Configured `providerInstances.jcode` command and validation warnings in `settings.json`.
/// - Availability of `JCODE_BIN`, optional `AGY_BIN`, and installed `AGY_SHIM` binary.
/// - Discovered Antigravity selectable account count, active alias, provider filter,
///   and `models.dev` cache entry count/age in minutes.
/// - Presence of key T3 Code and J-Code directories, config files, and provider status caches.
pub fn run_doctor(paths: &AppPaths) {
    let t3_settings_path = paths.t3_dir.join("userdata").join("settings.json");
    let mcp_path = paths.jcode_dir.join("mcp.json");
    let cache_path = paths.t3_dir.join("caches").join("jcode.json");
    let acp_config = read_acp_config(&paths.jcode_dir);
    let eff_exp = resolve_effective_experiments(&acp_config, None);
    let patch_report = inspect_t3_patch(eff_exp.t3_resources_dir.as_deref(), &eff_exp);
    let resources_dir = find_t3_resources_dir(eff_exp.t3_resources_dir.as_deref());
    let mut compat = CompatProfile::detect(resources_dir.as_deref(), &paths.t3_dir);
    if compat.jcode_version.is_none()
        && let Some((ver, raw)) = detect_jcode_cli_version(&paths.jcode_bin)
    {
        compat.jcode_version = Some(ver);
        compat.jcode_version_raw = Some(raw);
    }
    let exp_text = if eff_exp.any_enabled() {
        let tags = eff_exp.active_feature_tags();
        if tags.is_empty() {
            "autopatch only".to_string()
        } else {
            format!("enabled [{}]", tags.join(", "))
        }
    } else if let Some(spec) = read_t3_configured_experiment_spec(&t3_settings_path) {
        format!("enabled via T3 Arguments [--experiment={spec}]")
    } else {
        "off (pass --experiment in T3 Arguments or run `experiments enable all`)".to_string()
    };
    let accounts = list_selectable_antigravity_accounts(paths);
    let active_acc = resolve_active_antigravity_account(None, paths);

    // Compute cache age in whole minutes (`60_000` ms/min), distinguishing sync-off from unprimed.
    let t3_update_checks_enabled =
        crate::core::config::read_t3_provider_update_checks_enabled(&paths.t3_dir);
    let mdev_text = match load_models_dev_cache(&paths.jcode_dir) {
        Some(c) => {
            let mins = unix_millis_now().saturating_sub(c.fetched_at) / 60_000;
            if t3_update_checks_enabled {
                format!("{} names (cached {}m ago)", c.names.len(), mins)
            } else {
                format!(
                    "{} names (cached {}m ago; T3 Provider update checks off)",
                    c.names.len(),
                    mins
                )
            }
        }
        None if !t3_update_checks_enabled => "paused (T3 Provider update checks off)".to_string(),
        None if acp_config.models_dev_sync => "not cached yet".to_string(),
        None => "disabled".to_string(),
    };

    // An explicit allowlist (`enabled_providers`) takes precedence over `disabled_providers`.
    let filter_text = if !acp_config.enabled_providers.is_empty() {
        format!("only [{}]", acp_config.enabled_providers.join(", "))
    } else if !acp_config.disabled_providers.is_empty() {
        format!("exclude [{}]", acp_config.disabled_providers.join(", "))
    } else {
        "all authenticated".to_string()
    };

    // Probe `PATH` using T3 Code's search rules (excluding Cargo-only dirs off `PATH`) and warn
    // if Windows resolves to a `.cmd` shim instead of a native `.exe`.
    let search_env = CommandSearchEnv::from_process();
    let cli_bin =
        resolve_t3_visible_command_on_path("t3code-jcode-acp", &search_env, cfg!(windows));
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

    // Identify whether the running binary came from a package manager or standalone installer.
    let exe_path = std::env::current_exe()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| "unknown".to_string());
    let install_method = std::env::current_exe()
        .map(|p| detect_current_install_method(&p))
        .unwrap_or(InstallMethod::Standalone);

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
        ("Install Method", install_method.label()),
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
                if command_exists_or_on_path(&paths.jcode_bin, &search_env, cfg!(windows)) {
                    "found"
                } else {
                    "missing / check PATH"
                }
            ),
        ),
        (
            // `agy` is optional because it is only needed when Antigravity models are used.
            "AGY_BIN",
            format!(
                "{} ({})",
                paths.agy_bin,
                if command_exists_or_on_path(&paths.agy_bin, &search_env, cfg!(windows)) {
                    "found"
                } else {
                    "missing / optional"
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
            "Antigravity",
            format!(
                "{} selectable (active: {})",
                accounts.len(),
                active_acc.alias
            ),
        ),
        ("Provider Filter", filter_text),
        ("Experiments", exp_text),
        ("T3 Code Ver", compat.format_t3_label()),
        ("J-Code Ver", compat.format_jcode_label()),
        ("T3 server.asar", format_patch_state(&patch_report.state)),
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

//! CLI handler (`t3code-jcode-acp experiments`) for inspecting and toggling experimental
//! full-support integrations and managing T3 Code's `server.asar` patches.

use crate::commands::setup::{clear_model_caches, parse_json_lenient};
use crate::core::config::{
    AcpConfigPatch, EffectiveExperiments, ExperimentsConfig, read_acp_config,
    resolve_effective_experiments, update_acp_config,
};
use crate::core::paths::{AppPaths, atomic_write_json_pretty};
#[cfg(any(target_os = "macos", windows))]
use crate::core::t3_patch::find_t3_resources_dir;
use crate::core::t3_patch::{
    T3PatchState, apply_t3_patch, inspect_t3_patch, read_live_patched_caps_from_env,
    revert_t3_patch,
};
use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::Path;
use std::process::{Command, Stdio};

/// Parses a CLI `y/n` confirmation answer (defaults to `false` on empty/other input).
pub fn parse_yes_no(input: &str) -> bool {
    matches!(input.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

/// Returns `true` if `arg` is an `--experiment` / `--experiments` CLI flag.
pub fn is_experiment_cli_arg(arg: &str) -> bool {
    let t = arg.trim();
    t == "--experiment"
        || t == "--experiments"
        || t.starts_with("--experiment=")
        || t.starts_with("--experiments=")
}

/// Disables experiments in `acp-config.json`, removes `--experiment` from T3 `userdata/settings.json`,
/// reverts any `server.asar` patch (best-effort), and clears model caches.
pub fn disable_experiments_completely(paths: &AppPaths) -> Result<String, String> {
    let settings_path = paths.t3_dir.join("userdata").join("settings.json");
    let mut removed_from_settings = false;
    if settings_path.is_file() {
        let raw = fs::read_to_string(&settings_path)
            .map_err(|e| format!("Failed to read {}: {e}", settings_path.display()))?;
        if !raw.trim().is_empty() {
            let mut root = parse_json_lenient(&raw)
                .map_err(|e| format!("Failed to parse {}: {e}", settings_path.display()))?;
            if let Some(instances) = root
                .get_mut("providerInstances")
                .and_then(|v| v.as_object_mut())
            {
                for entry in instances.values_mut() {
                    let Some(cfg) = entry.get_mut("config").and_then(|v| v.as_object_mut()) else {
                        continue;
                    };
                    let stem = cfg
                        .get("commandPath")
                        .and_then(|v| v.as_str())
                        .and_then(|p| Path::new(p).file_stem())
                        .and_then(|s| s.to_str())
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    if stem != "t3code-jcode-acp" && stem != "jcode-t3-acp" {
                        continue;
                    }
                    if let Some(arr) = cfg.get_mut("commandArgs").and_then(|v| v.as_array_mut()) {
                        let before = arr.len();
                        arr.retain(|v| !v.as_str().is_some_and(is_experiment_cli_arg));
                        if arr.len() != before {
                            removed_from_settings = true;
                        }
                    }
                }
            }
            if removed_from_settings {
                atomic_write_json_pretty(&settings_path, &root)
                    .map_err(|e| format!("Failed to update {}: {e}", settings_path.display()))?;
            }
        }
    }

    let cur = read_acp_config(&paths.jcode_dir);
    let exp = ExperimentsConfig {
        t3_resources_dir: cur.experiments.t3_resources_dir.clone(),
        ..ExperimentsConfig::default()
    };
    update_acp_config(
        AcpConfigPatch {
            experiments: Some(exp),
            ..AcpConfigPatch::default()
        },
        &paths.jcode_dir,
    )
    .map_err(|e| format!("Failed to reset acp-config.json: {e}"))?;

    let reverted = revert_t3_patch(cur.experiments.t3_resources_dir.as_deref(), false)
        .map(|r| r.changed)
        .unwrap_or(false);
    clear_model_caches(paths);

    let mut parts = vec!["reset acp-config.json"];
    if removed_from_settings {
        parts.push("removed --experiment from T3 settings.json");
    }
    if reverted {
        parts.push("reverted server.asar patch");
    }
    Ok(format!("Disabled experiments ({}).", parts.join(", ")))
}

/// Restarts T3 Code on the current host, optionally applying the `server.asar` patch while stopped.
pub fn restart_t3_code(override_dir: Option<&str>, apply_patch: bool) -> Result<String, String> {
    let paths = AppPaths::from_env();
    let cfg = read_acp_config(&paths.jcode_dir);
    let mut eff = resolve_effective_experiments(&cfg, None);
    if apply_patch && !eff.needs_asar_patch() {
        eff.set_all(true);
    }
    let effective_dir = override_dir
        .map(str::to_string)
        .or_else(|| eff.t3_resources_dir.clone());

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if apply_patch {
            let _ = apply_t3_patch(effective_dir.as_deref(), &eff, false)?;
            clear_model_caches(&paths);
        }
        let unit = std::env::var("T3_BOOT_SERVICE_UNIT")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "t3code.service".to_string());
        let active = Command::new("systemctl")
            .args(["--user", "is-active", "--quiet", &unit])
            .status()
            .is_ok_and(|s| s.success());
        if active {
            let status = Command::new("systemctl")
                .args(["--user", "restart", &unit])
                .status()
                .map_err(|e| format!("Failed to run systemctl: {e}"))?;
            if status.success() {
                return Ok(format!(
                    "Restarted T3 Code (systemd user service `{unit}`)."
                ));
            }
            return Err(format!(
                "`systemctl --user restart {unit}` failed; restart T3 Code manually."
            ));
        }
        Err(format!(
            "Could not detect a managed T3 Code service (`{unit}`); please restart T3 Code manually."
        ))
    }

    #[cfg(target_os = "macos")]
    {
        if apply_patch {
            let _ = apply_t3_patch(effective_dir.as_deref(), &eff, false)?;
            clear_model_caches(&paths);
        }
        let app_name = find_t3_resources_dir(effective_dir.as_deref())
            .and_then(|p| {
                p.to_string_lossy()
                    .contains("T3 Code (Beta)")
                    .then_some("T3 Code (Beta)")
            })
            .unwrap_or("T3 Code");
        let _ = Command::new("osascript")
            .args(["-e", &format!("quit app \"{app_name}\"")])
            .status();
        for _ in 0..20 {
            let running = Command::new("pgrep")
                .args(["-x", app_name])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
            if !running {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
        let status = Command::new("open")
            .args(["-a", app_name])
            .status()
            .map_err(|e| format!("Failed to relaunch {app_name}: {e}"))?;
        if status.success() {
            Ok(format!("Restarted {app_name}."))
        } else {
            Err(format!(
                "Failed to relaunch {app_name}; please open it manually."
            ))
        }
    }

    #[cfg(windows)]
    {
        let Some(res_dir) = find_t3_resources_dir(effective_dir.as_deref()) else {
            return Err(
                "T3 Code installation directory was not found; restart T3 Code manually."
                    .to_string(),
            );
        };
        let app_dir = res_dir.parent().unwrap_or(res_dir.as_path());
        let exe_path = ["T3 Code.exe", "t3code.exe", "T3 Code (Beta).exe"]
            .into_iter()
            .map(|name| app_dir.join(name))
            .find(|p| p.is_file())
            .ok_or_else(|| {
                format!(
                    "Could not find T3 Code executable under {}; restart T3 Code manually.",
                    app_dir.display()
                )
            })?;
        let exe_name = exe_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("T3 Code.exe");
        let _ = Command::new("taskkill")
            .args(["/IM", exe_name])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let mut last_patch_err: Option<String> = None;
        for _ in 0..32 {
            std::thread::sleep(std::time::Duration::from_millis(250));
            if apply_patch {
                match apply_t3_patch(effective_dir.as_deref(), &eff, false) {
                    Ok(_) => {
                        clear_model_caches(&paths);
                        last_patch_err = None;
                        break;
                    }
                    Err(e) => last_patch_err = Some(e),
                }
            }
        }
        let relaunched = Command::new(&exe_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        if let Some(err) = last_patch_err {
            return Err(format!("Patch failed while restarting T3 Code: {err}"));
        }
        match relaunched {
            Ok(_) => Ok(format!("Restarted {}.", exe_path.display())),
            Err(e) => Err(format!("Failed to relaunch {}: {e}", exe_path.display())),
        }
    }
}

/// Spawns `t3code-jcode-acp experiments restart [--apply]` detached so it survives T3 shutting down this proxy.
pub fn spawn_detached_t3_restart(override_dir: Option<&str>, apply: bool) -> Result<(), String> {
    let exe = std::env::current_exe()
        .map_err(|e| format!("Failed to resolve current executable: {e}"))?;
    let mut cmd = Command::new(exe);
    cmd.arg("experiments").arg("restart");
    if apply {
        cmd.arg("--apply");
    }
    if let Some(dir) = override_dir.map(str::trim).filter(|s| !s.is_empty()) {
        cmd.arg("--t3-resources-dir").arg(dir);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd.spawn()
        .map(|_| ())
        .map_err(|e| format!("Failed to spawn restart helper: {e}"))
}

/// Prompts interactively (`[y/N]`) or honors `--restart` / `--no-restart` to restart T3 Code.
pub fn prompt_restart_t3(
    override_dir: Option<&str>,
    apply_patch: bool,
    restart_flag: Option<bool>,
) {
    let should_restart = match restart_flag {
        Some(v) => v,
        None => {
            if !io::stdin().is_terminal() {
                return;
            }
            print!("Restart T3 Code now? [y/N]: ");
            let _ = io::stdout().flush();
            let mut input = String::new();
            if io::stdin().read_line(&mut input).is_err() {
                return;
            }
            parse_yes_no(&input)
        }
    };
    if !should_restart {
        return;
    }
    match restart_t3_code(override_dir, apply_patch) {
        Ok(msg) => println!("{msg}"),
        Err(err) => eprintln!("warning: {err}"),
    }
}

/// Prints CLI usage for `t3code-jcode-acp experiments`.
fn print_experiments_help() {
    println!(
        "t3code-jcode-acp experiments — Manage experimental T3 full-support & server.asar patching

Usage:
  t3code-jcode-acp experiments [status]
  t3code-jcode-acp experiments enable <all|subagents|subproviders|limits|mcp|quota|autopatch>
  t3code-jcode-acp experiments disable <all|subagents|subproviders|limits|mcp|quota|autopatch>
  t3code-jcode-acp experiments apply [--all] [--t3-resources-dir <dir>] [--restart|--no-restart] [--dry-run]
  t3code-jcode-acp experiments revert [--t3-resources-dir <dir>] [--restart|--no-restart] [--dry-run]
  t3code-jcode-acp experiments restart [--apply] [--t3-resources-dir <dir>]
  t3code-jcode-acp experiments set-t3-dir <dir>
  t3code-jcode-acp experiments clear-t3-dir
  t3code-jcode-acp experiments reset [--restart|--no-restart]

Flags:
  subagents      Enable native T3 ACP subagent worker cards & lifecycle events
  subproviders   Expose structured subProvider / subProviders grouping in T3 model picker
  limits         Expand T3 acpRegistry bounds (1024 models, 256 choices, 32 descriptors)
  mcp            Tune T3 MCP exposure (disable deferred proxy filtering for full tools)
  quota          Expose J-Code / cached Antigravity quota bars in T3 sidebar /usage
  autopatch      Auto-patch T3 server.asar on --experiment launch when missing or stale
  all            Enable/disable all flags above

Tip: You can also add `--experiment` (or `--experiment=subagents,subproviders`) in T3 Code's
     provider `Arguments` field for per-instance activation."
    );
}

/// Formats `T3PatchState` into a concise human-readable status string.
pub fn format_patch_state(state: &T3PatchState) -> String {
    match state {
        T3PatchState::NotFound => "T3 server.asar not found".to_string(),
        T3PatchState::Unpatched => "unpatched (clean upstream)".to_string(),
        T3PatchState::Patched(caps) => format!("patched [{}]", caps.join(", ")),
        T3PatchState::DifferentCaps { current, desired } => format!(
            "stale patch (active: [{}], desired: [{}])",
            current.join(", "),
            desired.join(", ")
        ),
    }
}

/// Prints effective experiment flags and `server.asar` patch status to stdout.
fn print_experiments_status(paths: &AppPaths) {
    let cfg = read_acp_config(&paths.jcode_dir);
    let eff = resolve_effective_experiments(&cfg, None);
    let report = inspect_t3_patch(eff.t3_resources_dir.as_deref(), &eff);

    println!(
        "subagents:        {}",
        if eff.subagents { "on" } else { "off" }
    );
    println!(
        "subProviders:     {}",
        if eff.sub_providers { "on" } else { "off" }
    );
    println!(
        "acpLimits:        {}",
        if eff.acp_limits { "on" } else { "off" }
    );
    println!(
        "mcpExposure:      {}",
        if eff.mcp_exposure { "on" } else { "off" }
    );
    println!("quota:            {}", if eff.quota { "on" } else { "off" });
    println!(
        "autoPatch:        {}",
        if eff.auto_patch { "on" } else { "off" }
    );
    println!(
        "T3 Resources Dir: {}",
        report
            .asar_path
            .as_ref()
            .and_then(|p| p.parent())
            .map(|p| p.display().to_string())
            .or_else(|| eff.t3_resources_dir.clone())
            .unwrap_or_else(|| "(not found — use set-t3-dir)".to_string())
    );
    println!("T3 server.asar:   {}", format_patch_state(&report.state));
    println!(
        "ASAR Backup:      {}",
        if report.has_backup {
            report
                .backup_path
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "present".to_string())
        } else {
            "none".to_string()
        }
    );
    if let Some(live) = read_live_patched_caps_from_env() {
        println!("Live T3 Process:  patched [{}]", live.join(", "));
    }
}

/// Executes `t3code-jcode-acp experiments` and returns a process exit code (`0` or `1`).
pub async fn run_experiments(args: &[String]) -> i32 {
    let paths = AppPaths::from_env();
    let sub = args
        .first()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "status".to_string());
    let rest = if args.len() > 1 { &args[1..] } else { &[] };

    match sub.as_str() {
        "--help" | "-h" | "help" => {
            print_experiments_help();
            0
        }
        "status" | "show" | "list" => {
            print_experiments_status(&paths);
            0
        }
        "enable" => {
            let spec = if rest.is_empty() {
                "all".to_string()
            } else {
                rest.join(",")
            };
            let mut exp = read_acp_config(&paths.jcode_dir).experiments;
            if let Err(err) = exp.apply_spec(&spec) {
                eprintln!("{err}");
                return 1;
            }
            if let Err(err) = update_acp_config(
                AcpConfigPatch {
                    experiments: Some(exp),
                    ..AcpConfigPatch::default()
                },
                &paths.jcode_dir,
            ) {
                eprintln!("Failed to update acp-config.json: {err}");
                return 1;
            }
            clear_model_caches(&paths);
            println!("Enabled experiments: {spec}");
            0
        }
        "disable" => {
            let spec = if rest.is_empty() {
                "all".to_string()
            } else {
                rest.iter()
                    .map(|t| format!("no-{}", t.trim().trim_start_matches("no-")))
                    .collect::<Vec<_>>()
                    .join(",")
            };
            let mut exp = read_acp_config(&paths.jcode_dir).experiments;
            if let Err(err) = exp.apply_spec(&spec) {
                eprintln!("{err}");
                return 1;
            }
            if let Err(err) = update_acp_config(
                AcpConfigPatch {
                    experiments: Some(exp),
                    ..AcpConfigPatch::default()
                },
                &paths.jcode_dir,
            ) {
                eprintln!("Failed to update acp-config.json: {err}");
                return 1;
            }
            clear_model_caches(&paths);
            println!("Updated experiments: {spec}");
            0
        }
        "set-t3-dir" => {
            let Some(dir) = rest.first().map(|s| s.trim()).filter(|s| !s.is_empty()) else {
                eprintln!("Usage: t3code-jcode-acp experiments set-t3-dir <dir>");
                return 1;
            };
            let mut exp = read_acp_config(&paths.jcode_dir).experiments;
            exp.t3_resources_dir = Some(dir.to_string());
            if let Err(err) = update_acp_config(
                AcpConfigPatch {
                    experiments: Some(exp),
                    ..AcpConfigPatch::default()
                },
                &paths.jcode_dir,
            ) {
                eprintln!("Failed to update acp-config.json: {err}");
                return 1;
            }
            println!("Set T3 resources directory: {dir}");
            0
        }
        "clear-t3-dir" => {
            let mut exp = read_acp_config(&paths.jcode_dir).experiments;
            exp.t3_resources_dir = None;
            if let Err(err) = update_acp_config(
                AcpConfigPatch {
                    experiments: Some(exp),
                    ..AcpConfigPatch::default()
                },
                &paths.jcode_dir,
            ) {
                eprintln!("Failed to update acp-config.json: {err}");
                return 1;
            }
            println!("Cleared T3 resources directory override.");
            0
        }
        "apply" | "patch" => {
            let mut dry_run = false;
            let mut use_all = false;
            let mut restart_flag: Option<bool> = None;
            let mut dir_override: Option<String> = None;
            let mut i = 0;
            while i < rest.len() {
                let arg = rest[i].as_str();
                if arg == "--dry-run" {
                    dry_run = true;
                } else if arg == "--all" || arg == "all" {
                    use_all = true;
                } else if arg == "--restart" || arg == "-y" {
                    restart_flag = Some(true);
                } else if arg == "--no-restart" {
                    restart_flag = Some(false);
                } else if arg == "--t3-resources-dir" && i + 1 < rest.len() {
                    dir_override = Some(rest[i + 1].clone());
                    i += 1;
                } else if let Some(val) = arg.strip_prefix("--t3-resources-dir=") {
                    dir_override = Some(val.to_string());
                } else {
                    eprintln!("Unknown apply option: {arg}");
                    return 1;
                }
                i += 1;
            }
            let cfg = read_acp_config(&paths.jcode_dir);
            let mut eff = resolve_effective_experiments(&cfg, None);
            if use_all || !eff.needs_asar_patch() {
                eff.set_all(true);
            }
            let effective_dir = dir_override.or(eff.t3_resources_dir.clone());
            match apply_t3_patch(effective_dir.as_deref(), &eff, dry_run) {
                Ok(report) => {
                    let prefix = if dry_run { "[dry-run] " } else { "" };
                    let target = report
                        .asar_path
                        .as_ref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|| "server.asar".to_string());
                    if report.changed {
                        clear_model_caches(&paths);
                        println!(
                            "{prefix}Patched {target} ({}) — restart T3 Code to activate.",
                            format_patch_state(&report.state)
                        );
                        if !dry_run {
                            prompt_restart_t3(effective_dir.as_deref(), false, restart_flag);
                        }
                    } else {
                        println!(
                            "{prefix}No changes needed for {target} ({}).",
                            format_patch_state(&report.state)
                        );
                    }
                    for warning in &report.warnings {
                        eprintln!("warning: {warning}");
                    }
                    0
                }
                Err(err) => {
                    eprintln!("Failed to patch T3 server.asar: {err}");
                    if !dry_run && err.contains("close T3 Code and retry") {
                        prompt_restart_t3(effective_dir.as_deref(), true, restart_flag);
                    }
                    1
                }
            }
        }
        "revert" | "unpatch" => {
            let mut dry_run = false;
            let mut restart_flag: Option<bool> = None;
            let mut dir_override: Option<String> = None;
            let mut i = 0;
            while i < rest.len() {
                let arg = rest[i].as_str();
                if arg == "--dry-run" {
                    dry_run = true;
                } else if arg == "--restart" || arg == "-y" {
                    restart_flag = Some(true);
                } else if arg == "--no-restart" {
                    restart_flag = Some(false);
                } else if arg == "--t3-resources-dir" && i + 1 < rest.len() {
                    dir_override = Some(rest[i + 1].clone());
                    i += 1;
                } else if let Some(val) = arg.strip_prefix("--t3-resources-dir=") {
                    dir_override = Some(val.to_string());
                } else {
                    eprintln!("Unknown revert option: {arg}");
                    return 1;
                }
                i += 1;
            }
            let cfg = read_acp_config(&paths.jcode_dir);
            let effective_dir = dir_override.or(cfg.experiments.t3_resources_dir);
            match revert_t3_patch(effective_dir.as_deref(), dry_run) {
                Ok(report) => {
                    let prefix = if dry_run { "[dry-run] " } else { "" };
                    if report.changed {
                        clear_model_caches(&paths);
                        println!(
                            "{prefix}Restored {} from backup — restart T3 Code to apply.",
                            report
                                .asar_path
                                .map(|p| p.display().to_string())
                                .unwrap_or_else(|| "server.asar".to_string())
                        );
                        if !dry_run {
                            prompt_restart_t3(effective_dir.as_deref(), false, restart_flag);
                        }
                    } else if !report.warnings.is_empty() {
                        for warning in &report.warnings {
                            println!("{prefix}{warning}");
                        }
                    } else {
                        println!("{prefix}No backup patch found to revert.");
                    }
                    0
                }
                Err(err) => {
                    eprintln!("Failed to revert T3 server.asar: {err}");
                    1
                }
            }
        }
        "restart" => {
            let mut apply_patch = false;
            let mut dir_override: Option<String> = None;
            let mut i = 0;
            while i < rest.len() {
                let arg = rest[i].as_str();
                if arg == "--apply" {
                    apply_patch = true;
                } else if arg == "--t3-resources-dir" && i + 1 < rest.len() {
                    dir_override = Some(rest[i + 1].clone());
                    i += 1;
                } else if let Some(val) = arg.strip_prefix("--t3-resources-dir=") {
                    dir_override = Some(val.to_string());
                } else {
                    eprintln!("Unknown restart option: {arg}");
                    return 1;
                }
                i += 1;
            }
            match restart_t3_code(dir_override.as_deref(), apply_patch) {
                Ok(msg) => {
                    println!("{msg}");
                    0
                }
                Err(err) => {
                    eprintln!("{err}");
                    1
                }
            }
        }
        "reset" => {
            let mut restart_flag: Option<bool> = None;
            for arg in rest {
                if arg == "--restart" || arg == "-y" {
                    restart_flag = Some(true);
                } else if arg == "--no-restart" {
                    restart_flag = Some(false);
                }
            }
            let cur = read_acp_config(&paths.jcode_dir);
            let exp = ExperimentsConfig {
                t3_resources_dir: cur.experiments.t3_resources_dir.clone(),
                ..ExperimentsConfig::default()
            };
            if let Err(err) = update_acp_config(
                AcpConfigPatch {
                    experiments: Some(exp),
                    ..AcpConfigPatch::default()
                },
                &paths.jcode_dir,
            ) {
                eprintln!("Failed to reset acp-config.json: {err}");
                return 1;
            }
            let reverted = revert_t3_patch(cur.experiments.t3_resources_dir.as_deref(), false)
                .map(|r| r.changed)
                .unwrap_or(false);
            clear_model_caches(&paths);
            println!(
                "Reset experiments to default (all disabled) and reverted any server.asar patch."
            );
            if reverted {
                prompt_restart_t3(
                    cur.experiments.t3_resources_dir.as_deref(),
                    false,
                    restart_flag,
                );
            }
            0
        }
        other => {
            let _ = EffectiveExperiments::default();
            eprintln!("Unknown experiments subcommand: {other}");
            print_experiments_help();
            1
        }
    }
}

//! CLI handler (`t3code-jcode-acp experiments`) for inspecting and toggling experimental
//! full-support integrations and managing T3 Code's `server.asar` patches.

use crate::commands::setup::clear_model_caches;
use crate::core::config::{
    AcpConfigPatch, EffectiveExperiments, ExperimentsConfig, read_acp_config,
    resolve_effective_experiments, update_acp_config,
};
use crate::core::paths::AppPaths;
use crate::core::t3_patch::{
    T3PatchState, apply_t3_patch, inspect_t3_patch, read_live_patched_caps_from_env,
    revert_t3_patch,
};

/// Prints CLI usage for `t3code-jcode-acp experiments`.
fn print_experiments_help() {
    println!(
        "t3code-jcode-acp experiments — Manage experimental T3 full-support & server.asar patching

Usage:
  t3code-jcode-acp experiments [status]
  t3code-jcode-acp experiments enable <all|subagents|subproviders|limits|mcp|quota|autopatch>
  t3code-jcode-acp experiments disable <all|subagents|subproviders|limits|mcp|quota|autopatch>
  t3code-jcode-acp experiments apply [--all] [--t3-resources-dir <dir>] [--dry-run]
  t3code-jcode-acp experiments revert [--t3-resources-dir <dir>] [--dry-run]
  t3code-jcode-acp experiments set-t3-dir <dir>
  t3code-jcode-acp experiments clear-t3-dir
  t3code-jcode-acp experiments reset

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
            let mut dir_override: Option<String> = None;
            let mut i = 0;
            while i < rest.len() {
                let arg = rest[i].as_str();
                if arg == "--dry-run" {
                    dry_run = true;
                } else if arg == "--all" || arg == "all" {
                    use_all = true;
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
                    1
                }
            }
        }
        "revert" | "unpatch" => {
            let mut dry_run = false;
            let mut dir_override: Option<String> = None;
            let mut i = 0;
            while i < rest.len() {
                let arg = rest[i].as_str();
                if arg == "--dry-run" {
                    dry_run = true;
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
        "reset" => {
            let mut exp = ExperimentsConfig::default();
            let cur = read_acp_config(&paths.jcode_dir);
            exp.t3_resources_dir = cur.experiments.t3_resources_dir.clone();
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
            let _ = revert_t3_patch(cur.experiments.t3_resources_dir.as_deref(), false);
            clear_model_caches(&paths);
            println!(
                "Reset experiments to default (all disabled) and reverted any server.asar patch."
            );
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

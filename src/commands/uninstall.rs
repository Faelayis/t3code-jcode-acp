//! Uninstallation (`t3code-jcode-acp uninstall` / `remove`): cleanly strips T3 provider wiring
//! (global and `projectSettingsOverrides`), `servers["t3-code"]`, `agy-shim` + `.old.*` backups,
//! and model caches, optionally purging config/state while keeping user OAuth credentials.

// Ref: refs/t3code/main/apps/server/src/serverSettings.ts (fromLenientJson, projectSettingsOverrides)
// Ref: refs/t3code/main/packages/provider-acp-registry/src/server/learnedModelOptions.ts (acp-model-options-<hash>.json)
// Ref: refs/t3code/main/packages/provider-acp-registry/src/server/authenticationState.ts (acp-auth-<hash>.json)

use crate::commands::setup::{clear_model_caches, model_cache_paths, parse_json_lenient};
use crate::core::config::{get_acp_config_path, read_acp_config};
use crate::core::paths::{AppPaths, atomic_write_json_pretty};
use crate::core::t3_patch::revert_t3_patch;
use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;

/// Summary of changes performed (or simulated under `--dry-run`) by `run_uninstall`.
#[derive(Debug, Clone)]
pub struct UninstallResult {
    /// Whether filesystem mutations were skipped because `--dry-run` or `--help` was passed.
    pub dry_run: bool,
    /// Whether `--purge` was enabled to also delete wrapper config and state files.
    pub purge: bool,
    /// `true` when `providerInstances.jcode` was found in global or per-project T3 settings.
    pub removed_t3_provider: bool,
    /// `true` when `servers["t3-code"]` was found in `~/.jcode/mcp.json`.
    pub removed_mcp_server: bool,
    /// Sorted list of removed (or would-be-removed) shim binaries, cache files, and purged state files.
    pub removed_files: Vec<PathBuf>,
}

/// Prints CLI usage and available flags for `t3code-jcode-acp uninstall` to stdout.
fn print_uninstall_help() {
    println!(
        "t3code-jcode-acp uninstall — Remove J-Code ACP & MCP bridge wiring

Usage:
  t3code-jcode-acp uninstall [options]

Options:
  --purge       Also remove wrapper config & state files (acp-config.json, tokens-config.json, ag-active.json, t3-mcp-bridge.json, t3-quota.json)
  --dry-run     Show what would be removed without modifying files
  --quiet, -q   Suppress output
  --help, -h    Show this help"
    );
}

/// Removes wrapper wiring, `agy-shim` copies, and model/auth caches (or previews removals under `--dry-run`).
///
/// Supported flags in `args`:
/// - `--help` / `-h`: print usage and return an empty `dry_run: true` result without touching disk.
/// - `--dry-run`: inspect targets and report what would change without modifying or deleting files.
/// - `--purge`: additionally remove wrapper config/state files (`acp-config.json`, `tokens-config.json`,
///   `ag-active.json`, `t3-mcp-bridge.json`).
/// - `--quiet` / `-q`: suppress stdout summary output.
///
/// Always strips `providerInstances.jcode` from both top-level T3 `settings.json` and per-project
/// `projectSettingsOverrides[*]`, removes `servers["t3-code"]` from `~/.jcode/mcp.json`, deletes
/// `agy-shim` plus any `.old.*` Windows replacement backups, and removes all 5 cache files from
/// `model_cache_paths` (including T3's `acp-auth-*` and `acp-model-options-*` caches). User OAuth
/// credentials (`antigravity_oauth.json`) and unrelated providers/MCP servers are preserved.
pub fn run_uninstall(args: &[String], paths: &AppPaths) -> UninstallResult {
    let mut purge = false;
    let mut dry_run = false;
    let mut quiet = false;

    for arg in args {
        if arg == "--help" || arg == "-h" {
            print_uninstall_help();
            return UninstallResult {
                dry_run: true,
                purge: false,
                removed_t3_provider: false,
                removed_mcp_server: false,
                removed_files: Vec::new(),
            };
        }
        if arg == "--purge" {
            purge = true;
        } else if arg == "--dry-run" {
            dry_run = true;
        } else if arg == "--quiet" || arg == "-q" {
            quiet = true;
        }
    }

    // 1. Strip `providerInstances.jcode` from global settings and any `projectSettingsOverrides[*]`.
    // Lenient parsing preserves JSONC settings, and invalid/missing files are skipped safely.
    let mut removed_t3_provider = false;
    let t3_settings_path = paths.t3_dir.join("userdata").join("settings.json");
    if let Ok(content) = fs::read_to_string(&t3_settings_path)
        && let Ok(mut parsed) = parse_json_lenient(&content)
        && let Some(root) = parsed.as_object_mut()
    {
        if let Some(instances) = root
            .get_mut("providerInstances")
            .and_then(|v| v.as_object_mut())
            && instances.contains_key("jcode")
        {
            removed_t3_provider = true;
            if !dry_run {
                instances.remove("jcode");
            }
        }
        // T3 Code also stores per-workspace provider overrides under `projectSettingsOverrides.<projectId>`.
        if let Some(proj_overrides) = root
            .get_mut("projectSettingsOverrides")
            .and_then(|v| v.as_object_mut())
        {
            for proj_val in proj_overrides.values_mut() {
                if let Some(instances) = proj_val
                    .get_mut("providerInstances")
                    .and_then(|v| v.as_object_mut())
                    && instances.contains_key("jcode")
                {
                    removed_t3_provider = true;
                    if !dry_run {
                        instances.remove("jcode");
                    }
                }
            }
        }
        if removed_t3_provider && !dry_run {
            let _ = atomic_write_json_pretty(&t3_settings_path, &parsed);
        }
    }

    // 2. Remove only `servers["t3-code"]` from `~/.jcode/mcp.json`, leaving user MCP servers intact.
    let mut removed_mcp_server = false;
    let mcp_path = paths.jcode_dir.join("mcp.json");
    if let Ok(content) = fs::read_to_string(&mcp_path)
        && let Ok(mut parsed) = parse_json_lenient(&content)
        && let Some(root) = parsed.as_object_mut()
        && let Some(servers) = root.get_mut("servers").and_then(|v| v.as_object_mut())
        && servers.contains_key("t3-code")
    {
        removed_mcp_server = true;
        if !dry_run {
            servers.remove("t3-code");
            let _ = atomic_write_json_pretty(&mcp_path, &parsed);
        }
    }

    // 3. Remove `agy-shim` (both Unix and Windows names) plus any `.old.*` Windows atomic-swap backups.
    let mut removed_files = Vec::new();
    let shim_dir = paths
        .agy_shim_path
        .parent()
        .map(PathBuf::from)
        .unwrap_or_else(|| paths.jcode_dir.join("bin"));
    let mut shim_candidates = HashSet::new();
    shim_candidates.insert(paths.agy_shim_path.clone());
    shim_candidates.insert(shim_dir.join("agy-shim"));
    shim_candidates.insert(shim_dir.join("agy-shim.exe"));
    if let Ok(entries) = fs::read_dir(&shim_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("agy-shim.old.") || name.starts_with("agy-shim.exe.old.") {
                shim_candidates.insert(entry.path());
            }
        }
    }

    let mut sorted_shims: Vec<PathBuf> = shim_candidates.into_iter().collect();
    sorted_shims.sort();
    for target in sorted_shims {
        if target.exists() {
            if !dry_run {
                let _ = fs::remove_file(&target);
            }
            removed_files.push(target);
        }
    }

    // 4. Clear J-Code and T3 caches, including `acp-auth-<hash>.json` and
    // `acp-model-options-<hash>.json`, so stale provider auth/model state does not linger.
    if dry_run {
        for target in model_cache_paths(paths) {
            if target.exists() {
                removed_files.push(target);
            }
        }
    } else {
        removed_files.extend(clear_model_caches(paths));
    }

    // 5. Revert any T3 server.asar experimental patch backup if present.
    let exp_override = read_acp_config(&paths.jcode_dir)
        .experiments
        .t3_resources_dir;
    if let Ok(report) = revert_t3_patch(exp_override.as_deref(), dry_run)
        && report.changed
        && let Some(asar_path) = report.asar_path
    {
        removed_files.push(asar_path);
    }

    // 6. Optionally purge wrapper config/state while keeping `antigravity_oauth.json` untouched.
    if purge {
        for target in [
            get_acp_config_path(&paths.jcode_dir),
            paths.jcode_dir.join("tokens-config.json"),
            paths.jcode_dir.join("ag-active.json"),
            paths.jcode_dir.join("t3-mcp-bridge.json"),
            crate::core::quota::quota_cache_path(&paths.jcode_dir),
        ] {
            if target.exists() {
                if !dry_run {
                    let _ = fs::remove_file(&target);
                }
                removed_files.push(target);
            }
        }
    }

    if !quiet {
        let prefix = if dry_run {
            "[dry-run] Would remove"
        } else {
            "Removed"
        };
        println!(
            "Uninstalled J-Code ACP integration ({}):",
            if dry_run { "dry run" } else { "complete" }
        );
        println!(
            "  T3 settings:  {}",
            if removed_t3_provider {
                format!(
                    "{prefix} providerInstances.jcode ({})",
                    t3_settings_path.display()
                )
            } else {
                "not present".to_string()
            }
        );
        println!(
            "  J-Code MCP:   {}",
            if removed_mcp_server {
                format!("{prefix} servers[\"t3-code\"] ({})", mcp_path.display())
            } else {
                "not present".to_string()
            }
        );
        println!(
            "  Files:        {}",
            if !removed_files.is_empty() {
                format!("{} item(s)", removed_files.len())
            } else {
                "none".to_string()
            }
        );
        for fp in &removed_files {
            println!("    - {}", fp.display());
        }
    }

    UninstallResult {
        dry_run,
        purge,
        removed_t3_provider,
        removed_mcp_server,
        removed_files,
    }
}

use crate::commands::setup::clear_model_caches;
use crate::core::config::get_acp_config_path;
use crate::core::paths::{AppPaths, atomic_write_json_pretty};
use serde_json::Value;
use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;

#[derive(Debug, Clone)]
pub struct UninstallResult {
    pub dry_run: bool,
    pub purge: bool,
    pub removed_t3_provider: bool,
    pub removed_mcp_server: bool,
    pub removed_files: Vec<PathBuf>,
}

fn print_uninstall_help() {
    println!(
        "t3code-jcode-acp uninstall — Remove J-Code ACP & MCP bridge wiring

Usage:
  t3code-jcode-acp uninstall [options]

Options:
  --purge       Also remove wrapper config & state files (acp-config.json, tokens-config.json, ag-active.json, t3-mcp-bridge.json)
  --dry-run     Show what would be removed without modifying files
  --quiet, -q   Suppress output
  --help, -h    Show this help"
    );
}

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

    let mut removed_t3_provider = false;
    let t3_settings_path = paths.t3_dir.join("userdata").join("settings.json");
    if let Ok(content) = fs::read_to_string(&t3_settings_path)
        && let Ok(mut parsed) = serde_json::from_str::<Value>(&content)
        && let Some(root) = parsed.as_object_mut()
        && let Some(instances) = root
            .get_mut("providerInstances")
            .and_then(|v| v.as_object_mut())
        && instances.contains_key("jcode")
    {
        removed_t3_provider = true;
        if !dry_run {
            instances.remove("jcode");
            let _ = atomic_write_json_pretty(&t3_settings_path, &parsed);
        }
    }

    let mut removed_mcp_server = false;
    let mcp_path = paths.jcode_dir.join("mcp.json");
    if let Ok(content) = fs::read_to_string(&mcp_path)
        && let Ok(mut parsed) = serde_json::from_str::<Value>(&content)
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

    if dry_run {
        for target in [
            paths.jcode_dir.join("acp-model-catalog-cache.json"),
            paths.t3_dir.join("caches").join("jcode.json"),
            paths.jcode_dir.join("models-dev-names-cache.json"),
        ] {
            if target.exists() {
                removed_files.push(target);
            }
        }
    } else {
        removed_files.extend(clear_model_caches(paths));
    }

    if purge {
        for target in [
            get_acp_config_path(&paths.jcode_dir),
            paths.jcode_dir.join("tokens-config.json"),
            paths.jcode_dir.join("ag-active.json"),
            paths.jcode_dir.join("t3-mcp-bridge.json"),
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

//! CLI handler for `~/.jcode/acp-config.json` (`source`, `enable`, `disable`, `only`, `order`, `models-dev`, `reset`).
//!
//! Reads effective settings (including environment overrides) and invalidates cached
//! model catalogs via `clear_model_caches` whenever configuration changes so T3 Code
//! picks up the new provider filters, ordering, or account source on the next probe.

use crate::commands::setup::clear_model_caches;
use crate::core::config::{
    AcpConfig, AcpConfigPatch, normalize_account_source, normalize_provider_id_list,
    read_acp_config, update_acp_config, write_acp_config,
};
use crate::core::model_names::refresh_models_dev_cache;
use crate::core::paths::AppPaths;
use crate::core::providers::{build_provider_registry, load_jcode_providers, resolve_provider_id};

/// Prints a human-readable summary of the effective ACP proxy configuration.
///
/// Reads `~/.jcode/acp-config.json` via `read_acp_config`, which reflects active
/// environment overrides (`T3CODE_JCODE_ACCOUNT_SOURCE` / `JCODE_ACCOUNT_SOURCE` and
/// `T3CODE_JCODE_MODELS_DEV_OFFLINE` / `JCODE_MODELS_DEV_OFFLINE`) on top of persisted
/// disk values, and formats empty lists using their semantic defaults.
fn print_config_summary(paths: &AppPaths) {
    // `read_acp_config` merges persisted JSON with any active env overrides.
    let cfg = read_acp_config(&paths.jcode_dir);
    println!(
        "Account Source:     {} (auto | t3 | jcode)",
        cfg.account_source.as_str()
    );
    println!(
        "models.dev Sync:    {}",
        if cfg.models_dev_sync { "on" } else { "off" }
    );
    // An empty `enabled_providers` list means no allowlist restriction is active.
    println!(
        "Enabled Providers:  {}",
        if cfg.enabled_providers.is_empty() {
            "(all authenticated)".to_string()
        } else {
            cfg.enabled_providers.join(", ")
        }
    );
    println!(
        "Disabled Providers: {}",
        if cfg.disabled_providers.is_empty() {
            "(none)".to_string()
        } else {
            cfg.disabled_providers.join(", ")
        }
    );
    // An empty `provider_order` falls back to `DEFAULT_PROVIDER_ORDER`.
    println!(
        "Provider Order:     {}",
        if cfg.provider_order.is_empty() {
            "(default)".to_string()
        } else {
            cfg.provider_order.join(", ")
        }
    );
}

/// Executes the `t3code-jcode-acp config` subcommand and returns a process exit code.
///
/// Supported subcommands:
/// - `show` / `list` / `status` (default when no subcommand is given): print effective settings.
/// - `source <auto|t3|jcode>`: set the Antigravity account discovery mode.
/// - `enable <provider>` / `disable <provider>`: add or remove a normalized provider ID.
/// - `only <id1,id2,...>`: replace the allowlist and clear `disabled_providers`.
/// - `order <ids>`: set explicit provider sort priority (empty resets to built-in default order).
/// - `models-dev <on|off|refresh>`: toggle `models.dev` naming sync or force a cache refresh.
/// - `reset`: restore `AcpConfig::default()` and clear model caches.
///
/// Returns `0` on success, or `1` on invalid/missing arguments or a failed `models.dev` refresh.
pub async fn run_config(args: &[String]) -> i32 {
    let paths = AppPaths::from_env();
    // Default bare `t3code-jcode-acp config` (or whitespace) to `show`.
    let sub = args
        .first()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "show".to_string());
    let rest = if args.len() > 1 { &args[1..] } else { &[] };

    if matches!(sub.as_str(), "show" | "list" | "status") {
        print_config_summary(&paths);
        return 0;
    }

    if sub == "source" {
        let Some(val) = rest.first().and_then(|s| normalize_account_source(s)) else {
            eprintln!("Usage: t3code-jcode-acp config source <auto|t3|jcode>");
            return 1;
        };
        let _ = update_acp_config(
            AcpConfigPatch {
                account_source: Some(val),
                ..AcpConfigPatch::default()
            },
            &paths.jcode_dir,
        );
        // Changing account source alters discovered Antigravity accounts and cached catalog options.
        clear_model_caches(&paths);
        println!("Account Source set to: {}", val.as_str());
        return 0;
    }

    // Load live + built-in provider aliases once so user inputs like `moonshot` resolve to canonical IDs.
    let registry = build_provider_registry(&load_jcode_providers(&paths.jcode_bin, &[]));

    if sub == "enable" {
        let Some(raw) = rest.first() else {
            eprintln!("Usage: t3code-jcode-acp config enable <provider>");
            return 1;
        };
        let id = resolve_provider_id(raw, &registry);
        let cur = read_acp_config(&paths.jcode_dir);
        let disabled: Vec<String> = cur
            .disabled_providers
            .into_iter()
            .filter(|p| p != &id)
            .collect();
        // Only append to `enabled_providers` if an explicit allowlist is already active;
        // otherwise keep it empty so all other authenticated providers remain enabled.
        let enabled = if !cur.enabled_providers.is_empty() {
            let mut v = cur.enabled_providers;
            v.push(id.clone());
            normalize_provider_id_list(v)
        } else {
            cur.enabled_providers
        };
        let _ = update_acp_config(
            AcpConfigPatch {
                enabled_providers: Some(enabled),
                disabled_providers: Some(disabled),
                ..AcpConfigPatch::default()
            },
            &paths.jcode_dir,
        );
        clear_model_caches(&paths);
        println!("Enabled provider: {id}");
        return 0;
    }

    if sub == "disable" {
        let Some(raw) = rest.first() else {
            eprintln!("Usage: t3code-jcode-acp config disable <provider>");
            return 1;
        };
        let id = resolve_provider_id(raw, &registry);
        let cur = read_acp_config(&paths.jcode_dir);
        let mut disabled = cur.disabled_providers;
        disabled.push(id.clone());
        let disabled = normalize_provider_id_list(disabled);
        // Remove the provider from any existing allowlist as well to avoid conflicting rules.
        let enabled: Vec<String> = cur
            .enabled_providers
            .into_iter()
            .filter(|p| p != &id)
            .collect();
        let _ = update_acp_config(
            AcpConfigPatch {
                enabled_providers: Some(enabled),
                disabled_providers: Some(disabled),
                ..AcpConfigPatch::default()
            },
            &paths.jcode_dir,
        );
        clear_model_caches(&paths);
        println!("Disabled provider: {id}");
        return 0;
    }

    if sub == "only" {
        // Accept comma-separated, space-separated, or mixed provider lists.
        let joined = rest.join(",");
        let ids = normalize_provider_id_list(
            joined
                .split(|c: char| c == ',' || c.is_whitespace())
                .filter(|s| !s.is_empty())
                .map(|item| resolve_provider_id(item, &registry)),
        );
        if ids.is_empty() {
            eprintln!("Usage: t3code-jcode-acp config only <id1,id2,...>");
            return 1;
        }
        // Replacing the allowlist clears `disabled_providers` so `only` acts as an exact filter.
        let _ = update_acp_config(
            AcpConfigPatch {
                enabled_providers: Some(ids.clone()),
                disabled_providers: Some(Vec::new()),
                ..AcpConfigPatch::default()
            },
            &paths.jcode_dir,
        );
        clear_model_caches(&paths);
        println!("Provider allowlist set to: {}", ids.join(", "));
        return 0;
    }

    if sub == "order" {
        let joined = rest.join(",");
        let ids = normalize_provider_id_list(
            joined
                .split(|c: char| c == ',' || c.is_whitespace())
                .filter(|s| !s.is_empty())
                .map(|item| resolve_provider_id(item, &registry)),
        );
        // An empty list is allowed here to restore the built-in default ordering.
        let _ = update_acp_config(
            AcpConfigPatch {
                provider_order: Some(ids.clone()),
                ..AcpConfigPatch::default()
            },
            &paths.jcode_dir,
        );
        clear_model_caches(&paths);
        println!(
            "Provider order set to: {}",
            if ids.is_empty() {
                "(default)".to_string()
            } else {
                ids.join(", ")
            }
        );
        return 0;
    }

    if sub == "models-dev" {
        let action = rest
            .first()
            .map(|s| s.trim().to_ascii_lowercase())
            .unwrap_or_default();
        if action == "on" || action == "enable" {
            let _ = update_acp_config(
                AcpConfigPatch {
                    models_dev_sync: Some(true),
                    ..AcpConfigPatch::default()
                },
                &paths.jcode_dir,
            );
            println!("models.dev name sync: on");
            return 0;
        }
        if action == "off" || action == "disable" {
            let _ = update_acp_config(
                AcpConfigPatch {
                    models_dev_sync: Some(false),
                    ..AcpConfigPatch::default()
                },
                &paths.jcode_dir,
            );
            println!("models.dev name sync: off");
            return 0;
        }
        if action == "refresh" {
            // Use a 15s HTTP timeout for explicit manual refreshes (longer than `install`'s 5s prime).
            let Some(res) = refresh_models_dev_cache(&paths.jcode_dir, None, 15_000).await else {
                eprintln!("Failed to refresh models.dev cache.");
                return 1;
            };
            println!("Refreshed models.dev cache ({} entries).", res.names.len());
            return 0;
        }
        eprintln!("Usage: t3code-jcode-acp config models-dev <on|off|refresh>");
        return 1;
    }

    if sub == "reset" {
        let _ = write_acp_config(&AcpConfig::default(), &paths.jcode_dir);
        clear_model_caches(&paths);
        println!("Reset ACP configuration to defaults.");
        return 0;
    }

    eprintln!(
        "Usage: t3code-jcode-acp config [show | source <auto|t3|jcode> | enable <id> | disable <id> | only <ids> | order <ids> | models-dev <on|off|refresh> | reset]"
    );
    1
}

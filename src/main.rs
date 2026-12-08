//! Multi-call CLI entrypoint for `t3code-jcode-acp`.
//!
//! Dispatch order:
//! 1. `argv[0]` stem (`agy-shim`, `t3code-jcode-mcp-bridge`, `t3code-jcode-switch-ag`, and legacy aliases)
//!    so symlinks/copies invoke the specialized runtime wrapper directly.
//! 2. Explicit subcommands (`install`/`setup`, `uninstall`/`remove`, `config`, `update`, `clear`, `doctor`,
//!    `mcp-bridge`, `agy-shim`, `switch-ag`, `--help`, `--version`).
//! 3. Any unrecognized flag or empty args falls through to [`acp::proxy::run_cli`], letting T3 Code
//!    pass through extra ACP flags cleanly.

use std::path::Path;
use t3code_jcode_acp::accounts::switch_ag;
use t3code_jcode_acp::acp::proxy;
use t3code_jcode_acp::bridge::{agy_shim, mcp_bridge};
use t3code_jcode_acp::commands::{config, doctor, experiments, setup, uninstall, update};
use t3code_jcode_acp::core::paths::{AppPaths, package_version};

/// Prints the CLI usage banner and supported subcommands to stdout.
fn print_help() {
    println!(
        "t3code-jcode-acp — Native Rust J-Code ACP wrapper & T3 Code bridge

Usage:
  t3code-jcode-acp              Run ACP wrapper over stdio (used by T3 Code)
  t3code-jcode-acp install      Configure T3 Code settings.json, ~/.jcode/mcp.json, & agy-shim
                                [--no-models-dev] [--use-binary-path] [--experiment[=<spec>]]
  t3code-jcode-acp setup        Alias for install
  t3code-jcode-acp uninstall    Remove T3 Code & MCP wiring [--purge] [--dry-run]
  t3code-jcode-acp config       Manage provider filters, ordering, & models.dev sync
  t3code-jcode-acp experiments  Manage opt-in T3 experiments & server.asar patching
  t3code-jcode-acp quota-snapshot
                                Print & cache T3 `/usage` quota limits JSON (used by experiments)
  t3code-jcode-acp update       Self-update binary from GitHub Releases & re-run install
  t3code-jcode-acp clear        Clear J-Code & T3 Code model/account caches
  t3code-jcode-acp doctor       Check binary, PATH, accounts, and config paths
  t3code-jcode-acp mcp-bridge   Run T3 Code HTTP->stdio MCP bridge
  t3code-jcode-acp switch-ag    Run Antigravity account switcher (pass args through)
  t3code-jcode-acp agy-shim     Run T3-isolated agy CLI shim (used via JCODE_ANTIGRAVITY_CLI)
  t3code-jcode-acp --version    Print binary version
  t3code-jcode-acp --help       Show this help"
    );
}

/// Multi-call binary entrypoint that inspects `argv[0]` before falling back to subcommand dispatch.
///
/// When the binary is invoked via a symlink or hard-linked/copied shim name (`agy-shim`,
/// `t3code-jcode-mcp-bridge`, `t3code-jcode-switch-ag`, or their legacy `jcode-*` aliases),
/// control routes straight to that specialized handler without parsing subcommands; otherwise
/// `args[1..]` is passed to `dispatch_subcommand`. Exits with the selected handler's status code.
#[tokio::main]
async fn main() {
    let raw_args: Vec<String> = std::env::args().collect();
    // Extract the lowercase executable stem from argv[0] (ignoring directory and `.exe` extension)
    // so multi-call copies/symlinks act as standalone tools.
    let invoked_stem = raw_args
        .first()
        .and_then(|p| Path::new(p).file_stem())
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let args: Vec<String> = raw_args.into_iter().skip(1).collect();

    // Multi-call argv[0] dispatch (including legacy wrapper names for upgrade compatibility).
    let code = match invoked_stem.as_str() {
        "agy-shim" => agy_shim::run_cli(&args),
        "t3code-jcode-mcp-bridge" | "jcode-t3code-mcp-bridge" | "jcode-t3-mcp-bridge" => {
            mcp_bridge::run_cli().await
        }
        "t3code-jcode-switch-ag" | "jcode-switch-ag" => switch_ag::run_cli(&args).await,
        _ => dispatch_subcommand(&args).await,
    };

    std::process::exit(code);
}

/// Routes explicit CLI subcommands (`install`, `uninstall`, `config`, `update`, `clear`, `doctor`,
/// `mcp-bridge`, `agy-shim`, `switch-ag`, and help/version flags) and forwards everything else
/// to the stdio ACP proxy.
///
/// Unrecognized commands and bare flag lists fall through to `acp::proxy::run_cli` with the full
/// argument slice intact so T3 Code can pass extra ACP runtime flags without wrapper interference.
/// Returns the process exit code (`0` on success).
async fn dispatch_subcommand(args: &[String]) -> i32 {
    let cmd = args.first().map(String::as_str).unwrap_or("");
    let rest = if args.len() > 1 { &args[1..] } else { &[] };

    match cmd {
        "--help" | "-h" | "help" => {
            print_help();
            0
        }
        "--version" | "-v" => {
            println!("{}", package_version());
            0
        }
        "install" | "setup" => setup::run_setup(rest, setup::SetupOptions::default()).await,
        "uninstall" | "remove" => {
            let paths = AppPaths::from_env();
            uninstall::run_uninstall(rest, &paths);
            0
        }
        "config" => config::run_config(rest).await,
        "experiments" | "experiment" => experiments::run_experiments(rest).await,
        "quota-snapshot" | "quota" => {
            t3code_jcode_acp::core::quota::run_quota_snapshot_cli(rest).await
        }
        "update" | "upgrade" => update::run_update(rest).await,
        "clear" | "clear-cache" => {
            let paths = AppPaths::from_env();
            setup::run_clear(&paths);
            0
        }
        "doctor" => {
            let paths = AppPaths::from_env();
            doctor::run_doctor(&paths);
            0
        }
        "mcp-bridge" => mcp_bridge::run_cli().await,
        "agy-shim" => agy_shim::run_cli(rest),
        "switch-ag" => switch_ag::run_cli(rest).await,
        // Fall through with the full `args` slice (not `rest`) when T3 Code launches the ACP proxy.
        _ => proxy::run_cli(args).await,
    }
}

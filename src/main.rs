use std::path::Path;
use t3code_jcode_acp::accounts::switch_ag;
use t3code_jcode_acp::acp::proxy;
use t3code_jcode_acp::bridge::{agy_shim, mcp_bridge};
use t3code_jcode_acp::commands::{config, doctor, setup, uninstall, update};
use t3code_jcode_acp::core::paths::{AppPaths, package_version};

fn print_help() {
    println!(
        "t3code-jcode-acp — Native Rust J-Code ACP wrapper & T3 Code bridge

Usage:
  t3code-jcode-acp              Run ACP wrapper over stdio (used by T3 Code)
  t3code-jcode-acp install      Configure T3 Code settings.json, ~/.jcode/mcp.json, & agy-shim
                                [--source=auto|t3|jcode] [--no-models-dev] [--use-binary-path]
  t3code-jcode-acp setup        Alias for install
  t3code-jcode-acp uninstall    Remove T3 Code & MCP wiring [--purge] [--dry-run]
  t3code-jcode-acp config       Manage account source, provider filters, & models.dev sync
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

#[tokio::main]
async fn main() {
    let raw_args: Vec<String> = std::env::args().collect();
    let invoked_stem = raw_args
        .first()
        .and_then(|p| Path::new(p).file_stem())
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let args: Vec<String> = raw_args.into_iter().skip(1).collect();

    // Multi-call argv[0] dispatch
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
        _ => proxy::run_cli(args).await,
    }
}

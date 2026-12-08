//! User-facing CLI subcommands for installing, configuring, diagnosing, updating,
//! clearing caches, and uninstalling the `t3code-jcode-acp` integration.
//!
//! Subcommands are dispatched from `main.rs` after checking `argv[0]` multi-call
//! stems (`agy-shim`, `t3code-jcode-mcp-bridge`, `t3code-jcode-switch-ag`):
//!
//! - `install` / `setup` ([`setup::run_setup`]) — configures T3 Code
//!   (`providerInstances.jcode`), J-Code (`servers["t3-code"]` in `mcp.json`), and `agy-shim`.
//! - `uninstall` / `remove` ([`uninstall::run_uninstall`]) — removes provider/MCP wiring
//!   and caches without touching user OAuth credentials.
//! - `config` ([`config::run_config`]) — manages `~/.jcode/acp-config.json` preferences.
//! - `doctor` ([`doctor::run_doctor`]) — prints diagnostics for binaries, `PATH`, wiring,
//!   Antigravity accounts, and caches.
//! - `clear` ([`setup::run_clear`]) — removes model, catalog, auth, and `models.dev` caches.
//! - `update` / `upgrade` ([`update::run_update`]) — checks or applies GitHub Releases
//!   updates while respecting package-manager installations.

/// Configuration subcommand (`t3code-jcode-acp config`) for `~/.jcode/acp-config.json`.
pub mod config;
/// Host diagnostics subcommand (`t3code-jcode-acp doctor`).
pub mod doctor;
/// Experimental feature management and T3 `server.asar` patching (`t3code-jcode-acp experiments`).
pub mod experiments;
/// Installation, cache-clearing, and lenient JSON/JSONC helpers (`install`, `setup`, `clear`).
pub mod setup;
/// Uninstallation subcommand (`t3code-jcode-acp uninstall` / `remove`).
pub mod uninstall;
/// Self-updater and package-manager detection (`t3code-jcode-acp update` / `upgrade`).
pub mod update;

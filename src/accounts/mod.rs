//! Antigravity account discovery, active profile resolution, and manual switching.
//!
//! Coordinates how `t3code-jcode-acp` maps between T3 Code's per-instance
//! Antigravity credential directories, J-Code's native/standalone credentials,
//! and per-thread session overrides:
//! - [`discovery`]: Scans T3 Code provider directories, `caches/*.json`, and
//!   native J-Code/standalone `agy` OAuth files, and resolves the active account
//!   using a deterministic precedence chain.
//! - [`switch_ag`]: Implements the ToS-safe manual-only account switcher CLI
//!   (`switch-ag`), cached/live `agy usage --json` quota probes, and atomic
//!   credential sync into `~/.jcode/antigravity_oauth.json`.

/// Discovery and active-profile resolution across T3 Code and native J-Code accounts.
pub mod discovery;
/// Manual-only Antigravity account switcher (`switch-ag`) and quota window reporting.
pub mod switch_ag;

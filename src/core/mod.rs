//! Core foundation modules shared across the ACP proxy, account discovery, MCP bridge,
//! and CLI management commands:
//!
//! - [`config`]: Persistent ACP preferences (`acp-config.json`), environment overrides,
//!   and catalog fingerprint hashing.
//! - [`model_names`]: Three-layer model display-name resolver (`T3` caches, `models.dev`,
//!   and `J-Code` caches) plus dynamic token-casing heuristics.
//! - [`paths`]: Host directory resolution (`T3CODE_HOME`, `JCODE_HOME`), Windows `PATHEXT`-aware
//!   binary lookup, managed Antigravity runtime probing, and atomic file writes.
//! - [`providers`]: Builtin and live `jcode` provider registry, alias canonicalization,
//!   allowlist/denylist filtering, custom ordering, and `/usage` heading matching.

/// Pure-Rust Electron ASAR archive reader and streaming rewriter.
pub mod asar;
/// Upstream T3 Code & J-Code version detection and version-gated compatibility profiles.
pub mod compat;
/// Persistent ACP proxy configuration, account-source modes, and catalog cache fingerprinting.
pub mod config;
/// Three-layer model display-name resolution, `models.dev` cache refresh, and token casing.
pub mod model_names;
/// Host path resolution, `PATH`/`PATHEXT` command probing, and atomic filesystem helpers.
pub mod paths;
/// Provider metadata registry, alias normalization, menu/short labels, and `/usage` matching.
pub mod providers;
/// Quota snapshot aggregation from `jcode usage` and explicit cached Antigravity limits.
pub mod quota;
/// Pure-Rust Node.js Single Executable Application (`NODE_SEA_BLOB`) reader and exact-size fitter.
pub mod sea;
/// Discovery, inspection, and idempotent pattern-based patching of T3 Code's `server.asar` and standalone SEA `t3`.
pub mod t3_patch;

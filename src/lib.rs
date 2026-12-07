//! `t3code-jcode-acp` — native Rust ACP stdio proxy, multi-provider catalog builder,
//! MCP multiplexer, and isolated Antigravity shim connecting J-Code to T3 Code.
//!
//! Architecture overview:
//! - [`core`]: Host paths (`T3CODE_HOME` / `JCODE_HOME`), `PATHEXT`-safe probing, config, provider
//!   registry, and 3-layer `models.dev` model naming.
//! - [`accounts`]: Discovery of T3 Code per-instance Antigravity profiles and manual account/quota tools.
//! - [`bridge`]: Streamable HTTP/SSE + stdio MCP multiplexer (`mcp-bridge`) and `agy` isolation shim (`agy-shim`).
//! - [`acp`]: Bidirectional JSON-RPC ACP proxy (`proxy`), unified catalog, plans, `$skill` rewrites, and tokens.
//! - [`commands`]: User-facing CLI setup, uninstall, config, doctor, and self-update subcommands.

pub mod accounts;
pub mod acp;
pub mod bridge;
pub mod commands;
pub mod core;

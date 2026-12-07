//! Runtime bridges connecting J-Code to T3 Code's MCP endpoints and isolated Antigravity profiles:
//!
//! - [`agy_shim`]: Multi-call `agy` CLI wrapper (`JCODE_ANTIGRAVITY_CLI`) providing per-instance
//!   T3 Antigravity profile/environment isolation and stdio `session/*` MCP injection.
//! - [`mcp_bridge`]: Async stdio JSON-RPC <-> Streamable HTTP/SSE + stdio MCP multiplexer
//!   (`mcp-bridge`) bridging J-Code's `t3-code` MCP client to T3 Code and session servers.
//! - [`mcp_state`]: Shared MCP bridge state persistence, case-insensitive header merging,
//!   `/mcp/up/<name>` gateway routing, `${VAR:-default}` expansion, and J-Code config discovery.

/// Multi-call `agy` CLI shim for T3 profile isolation and ACP session MCP injection.
pub mod agy_shim;
/// Async stdio JSON-RPC to Streamable HTTP/SSE and stdio MCP multiplexer (`mcp-bridge`).
pub mod mcp_bridge;
/// Shared MCP bridge state parsing, header merging, gateway routing, and J-Code MCP discovery.
pub mod mcp_state;

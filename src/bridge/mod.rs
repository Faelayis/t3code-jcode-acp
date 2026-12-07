//! Runtime bridges connecting J-Code to T3 Code's MCP endpoints and isolated Antigravity profiles:
//!
//! - [`agy_shim`]: Multi-call `agy` CLI wrapper (`JCODE_ANTIGRAVITY_CLI`) providing per-instance
//!   T3 Antigravity profile/environment isolation, stdio `session/*` MCP injection, and ACP
//!   `elicitation/create` relay back to T3 Code.
//! - [`elicitation`]: Shared ACP `elicitation/create` form schema builders, Antigravity prompt
//!   normalization, and localhost TCP relay client/wire types used by `proxy`, `mcp-bridge`, and
//!   `agy-shim`.
//! - [`mcp_bridge`]: Async stdio JSON-RPC <-> Streamable HTTP/SSE + stdio MCP multiplexer
//!   (`mcp-bridge`) bridging J-Code's `t3-code` MCP client to T3 Code, session servers, and the
//!   synthetic `ask_question` UI tool.
//! - [`mcp_state`]: Shared MCP bridge state persistence, case-insensitive header merging,
//!   `/mcp/up/<name>` gateway routing, `${VAR:-default}` expansion, and J-Code config discovery.

/// Multi-call `agy` CLI shim for T3 profile isolation, MCP injection, and elicitation relay.
pub mod agy_shim;
/// Interactive ACP `elicitation/create` form schemas and localhost TCP relay protocol.
pub mod elicitation;
/// Async stdio JSON-RPC to Streamable HTTP/SSE and stdio MCP multiplexer (`mcp-bridge`).
pub mod mcp_bridge;
/// Shared MCP bridge state parsing, header merging, gateway routing, and J-Code MCP discovery.
pub mod mcp_state;

//! Agent Client Protocol (ACP) translation layer bridging T3 Code and J-Code.
//!
//! Submodules:
//! - [`catalog`]: Multi-provider model catalog assembly, fingerprinting, and T3 Registry bounding.
//! - [`labels`]: Model/effort ordering, display-name cleanup, T3 reasoning cache lookup, and error classifiers.
//! - [`plan`]: Translation from J-Code `todo` updates into T3 `plan_update` and `plan_removed` events.
//! - [`proxy`]: Bidirectional JSON-RPC stdio proxy, daemon isolation, local slash commands, and retry logic.
//! - [`skills`]: Multi-root `$skill` discovery, lenient YAML frontmatter parsing, and prompt rewriting.
//! - [`tokens`]: Per-tool inline token estimation/attribution, compaction detection, and turn footers.
//! - [`types`]: Shared ACP protocol bounds (`T3_ACP_MAX_*`), JSON-RPC error codes, and state structs.

/// Multi-provider model catalog loading, OpenRouter pinning, effort grouping, and T3 caps.
pub mod catalog;
/// Model/effort sorting keys, label formatting, reasoning cache parsing, and error classifiers.
pub mod labels;
/// Translation of J-Code `todo` tool updates into deduplicated ACP `plan_update`/`plan_removed` events.
pub mod plan;
/// Bidirectional JSON-RPC ACP stdio proxy connecting T3 Code to an isolated J-Code server.
pub mod proxy;
/// Multi-root `$skill` discovery, command normalization, and leading-space-safe prompt rewriting.
pub mod skills;
/// Hybrid inline tool-call token suffixes, context-compaction detection, and turn usage footers.
pub mod tokens;
/// Shared ACP protocol bounds, JSON-RPC error codes, catalog models, and proxy state types.
pub mod types;

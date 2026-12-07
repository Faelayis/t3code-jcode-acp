# Changelog

All notable changes to `t3code-jcode-acp` are documented in this file.

## [0.1.0] - 2026-12-07

### Added

- Native Rust multi-call binary (`t3code-jcode-acp`) replacing the TypeScript/Bun wrapper with zero runtime dependencies.
- Unified multi-provider ACP model catalog, per-model `Provider` and `Account` menus, `$skill` rewrite, `plan_update`, and token tracking.
- Streamable HTTP/SSE + stdio MCP multiplexer (`mcp-bridge`) and isolated `agy-shim` profile wrapper.
- Cross-platform binary releases via `cargo-dist` (`x86_64-pc-windows-msvc`, `aarch64-unknown-linux-gnu`, `x86_64-unknown-linux-gnu`, `aarch64-apple-darwin`, `x86_64-apple-darwin`) plus `install.sh` and `install.ps1` one-liners.

# AGENTS.md — `t3code-jcode-acp`

Guidance for AI coding agents and contributors working in this Rust repository.

## Overview

- **Crate / Binary**: `t3code-jcode-acp` (MIT, Rust 2024 edition, `rust-version = "1.85"`)
- **Single multi-call binary**: `src/main.rs` dispatches by `argv[0]` stem (`agy-shim`, `t3code-jcode-mcp-bridge`, `t3code-jcode-switch-ag`) or subcommand (`install`/`setup`, `uninstall`/`remove`, `config`, `doctor`, `clear`, `update`, `mcp-bridge`, `switch-ag`, `agy-shim`; default = ACP stdio proxy).
- **Release packaging**: `cargo-dist` configured in `dist-workspace.toml` -> `.github/workflows/release.yml`.

## Module Structure

| Module | Responsibility |
| --- | --- |
| `src/core/` | Host paths & PATH probing (`paths.rs`), config & fingerprint (`config.rs`), provider registry (`providers.rs`), 3-layer `models.dev` model naming (`model_names.rs`) |
| `src/accounts/` | T3 & native Antigravity profile discovery (`discovery.rs`), manual-only account switcher & parallel `agy usage --json` probe (`switch_ag.rs`) |
| `src/bridge/` | T3/extra MCP state parsing (`mcp_state.rs`), async Streamable HTTP/SSE + stdio MCP multiplexer (`mcp_bridge.rs`), multi-call `agy-shim` (`agy_shim.rs`) |
| `src/acp/` | Unified catalog & effort variant grouping (`catalog.rs`), sorting/error classifiers (`labels.rs`), `$skill` discovery & rewrite (`skills.rs`), `plan_update` (`plan.rs`), inline/turn tokens + compaction (`tokens.rs`), isolated ACP proxy (`proxy.rs`) |
| `src/commands/` | `install`/`setup`, `uninstall`, `config`, `doctor`, and GitHub Releases self-updater (`update.rs`) |

## Tooling & Code Standards

1. **Zero native C/CMake/OpenSSL/SQLite build dependencies**: Keep TLS on `reqwest 0.12` (`rustls-tls` using `ring`), compression pure-Rust (`flate2`, `tar`, `zip` with `deflate` only), and zero SQLite crates so Windows MSVC and Linux ARM64 compile without external C build toolchains.
2. **Clippy & Formatting**: Maintain zero warnings under `cargo fmt --check` and `cargo clippy --all-targets -- -D warnings`. Never use `unwrap()` on untrusted external input/JSON/IO paths in library or runtime code.
3. **Critical Invariants**:
   - **Windows `.cmd`/`.bat` rejection**: `resolve_setup_commands` must reject Windows `.cmd`/`.bat` shims (`is_windows_batch_shim`) and fall back to explicit binary path.
   - **Manual-only Antigravity switching (ToS-safe)**: Never re-introduce automatic quota polling, pre-flight account switching, or 429 switch-and-retry loops. `switch-ag best` must return exit code `1`.
   - **Keep `agy-shim` active in `jcode` account mode**: Skip `--gemini-dir`/`--app-data-dir`, but ALWAYS continue injecting `t3-code` and extra MCP servers in `session/new` / `session/load`.
   - **Keep host identifiers intact**: Keep `providerInstances.jcode`, `servers["t3-code"]`, `JCODE_ANTIGRAVITY_CLI`, `~/.jcode/*`, and fall back to legacy `JCODE_*` env vars when reading new `T3CODE_JCODE_*` env vars.
   - **Isolated per-thread daemons**: Keep temp sockets, bridge state, and account state scoped per instance (`T3CODE_JCODE_SHARED_DAEMON=1` opt-out) and clean up process trees + temp files on exit/EOF/signal.

## Reference Submodules

- `refs/t3code` (`pingdotgg/t3code`) and `refs/jcode` (`1jehuang/jcode`) are read-only upstream reference submodules configured with `update = none` in `.gitmodules` so CI (`actions/checkout` `submodules: recursive`) and routine clones skip them (0 bytes).
- To populate them locally on a dev machine: `git submodule update --init --checkout --depth=1`.
- Never edit files inside `refs/` or add compile/CI dependencies on them.

## Verification

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
dist generate --check
```

Git commits use short capitalized imperative English subjects with no AI attribution trailers. Never push or tag unless explicitly instructed.

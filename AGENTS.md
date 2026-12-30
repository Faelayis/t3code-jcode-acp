# AGENTS.md — `t3code-jcode-acp`

Guidance for AI coding agents and contributors working in this Rust repository.

## Overview

- **Crate / Binary**: `t3code-jcode-acp` (MIT, Rust 2024 edition, `rust-version = "1.85"`)
- **Single multi-call binary**: `src/main.rs` dispatches by `argv[0]` stem (`agy-shim`, `t3code-jcode-mcp-bridge`, `t3code-jcode-switch-ag`) or subcommand (`install`/`setup`, `uninstall`/`remove`, `config`, `experiments`, `quota-snapshot`, `doctor`, `clear`, `update`, `mcp-bridge`, `switch-ag`, `agy-shim`; default = ACP stdio proxy).
- **Release packaging**: `cargo-dist` configured in `dist-workspace.toml` -> `.github/workflows/release.yml`.
- **Documentation**: [docs/README.md](docs/README.md) (architecture, commands/config, accounts/compatibility, development/releases).

## Module Structure

| Module | Responsibility |
| --- | --- |
| `src/core/` | Host paths & PATH probing (`paths.rs`), upstream version detection & per-version compatibility specs (`compat/{mod,t3code/*,jcode/*}.rs`), config & fingerprint (`config.rs`), provider registry (`providers.rs`), 3-layer `models.dev` model naming (`model_names.rs`), pure-Rust ASAR engine (`asar.rs`), opt-in `server.asar` patcher (`t3_patch.rs`), quota cache (`quota.rs`) |
| `src/accounts/` | T3 & native Antigravity profile discovery (`discovery.rs`), manual-only account switcher & parallel `agy usage --json` probe (`switch_ag.rs`) |
| `src/bridge/` | T3/extra MCP state parsing (`mcp_state.rs`), async Streamable HTTP/SSE + stdio MCP multiplexer (`mcp_bridge.rs`), elicitation forwarding (`elicitation.rs`), multi-call `agy-shim` (`agy_shim.rs`) |
| `src/acp/` | Unified catalog & effort variant grouping (`catalog.rs`), sorting/error classifiers (`labels.rs`), `$skill` discovery & rewrite (`skills.rs`), `plan_update` (`plan.rs`), inline/turn tokens + compaction (`tokens.rs`), isolated ACP proxy (`proxy.rs`) |
| `src/commands/` | `install`/`setup`, `uninstall`, `config`, `experiments`, `doctor`, and GitHub Releases self-updater (`update.rs`) |

## Tooling & Code Standards

1. **Zero native C/CMake/OpenSSL/SQLite build dependencies**: Keep TLS on `reqwest 0.12` (`rustls-tls` using `ring`), compression pure-Rust (`flate2`, `tar`, `zip` with `deflate` only), and zero SQLite crates so Windows MSVC and Linux ARM64 compile without external C build toolchains.
2. **Clippy & Formatting**: Maintain zero warnings under `cargo fmt --check` and `cargo clippy --all-targets -- -D warnings`. Never use `unwrap()` on untrusted external input/JSON/IO paths in library or runtime code.
3. **Critical Invariants**:
   - **Preserve default (non-experiment) behavior**: Keep `experiments` (`--experiment`, `acp-config.json`, `server.asar` patching) strictly opt-in and off by default. Every fix or feature outside experiment-only capabilities must work cleanly in standard unpatched T3 Code without `--experiment`. Gate experiment-only behavior on both opt-in config/flag and `T3CODE_JCODE_PATCHED_CAPS`, fall back gracefully to default behavior when inactive or unpatched, never surface/advertise features or UI elements that cannot work until `experiments` is enabled, and never modify `server.asar` unless explicitly opted in.
   - **Windows `.cmd`/`.bat` rejection**: `resolve_setup_commands` must reject Windows `.cmd`/`.bat` shims (`is_windows_batch_shim`), enforce Windows `PATHEXT` resolution (never matching extensionless POSIX shims on Windows), and use `resolve_t3_visible_command_on_path` (excluding Cargo-only dirs off `PATH`).
   - **Manual-only Antigravity switching (ToS-safe)**: Never re-introduce automatic quota polling, pre-flight account switching, or 429 switch-and-retry loops. `switch-ag best` must return exit code `1`.
   - **Keep `agy-shim` active in `jcode` account mode**: Skip `--gemini-dir`/`--app-data-dir`, but ALWAYS continue injecting `t3-code` and extra MCP servers in `session/new` / `session/load` / `session/resume` / `session/fork`; in T3 profile mode set `GEMINI_HOME`, scrub `REMOVED_ANTIGRAVITY_ENV_KEYS`, and pass `--login` without `--dangerously-skip-permissions`.
   - **Keep host identifiers intact**: Keep `providerInstances.jcode`, `servers["t3-code"]`, `JCODE_ANTIGRAVITY_CLI`, `~/.jcode/*`, `T3CODE_HOME` (with `T3_HOME` fallback), T3 MCP Gateway `/mcp/up/<name>` routing (`ExtraMcpServer::Http` without clobbering `t3_endpoint`), and fall back to legacy `JCODE_*` env vars when reading new `T3CODE_JCODE_*` env vars.
   - **Version-gated upstream compatibility**: Keep minimum/tested upstream bounds in `Cargo.toml` `[package.metadata.compatibility]` synced with `src/core/compat/mod.rs` (`T3CODE_MIN_VERSION`/`T3CODE_TESTED_VERSION`, `JCODE_MIN_VERSION`/`JCODE_TESTED_VERSION`). Gate every version-specific T3 Code or J-Code behavior through `CompatProfile` and per-version delta files (`src/core/compat/t3code/{v0_1_14,v0_1_15,next}.rs`, `src/core/compat/jcode/{v1_4,v1_5}.rs`, inheriting `..prev::SPEC` to avoid duplication), never hardcode `main`/`master`-only assumptions that break supported release tags (`t3code >= 0.1.14`, `jcode >= 1.4.0`), and fall back safely to baseline specs when the host version is `Unknown` (note: T3 Code sends placeholder `clientInfo.version = "0.0.0"`, so T3 version detection reads `T3CODE_JCODE_T3_VERSION`, `service-state.json`, or `server.asar`).
   - **Isolated per-thread daemons**: Keep temp sockets, bridge state, and account state scoped per instance (`T3CODE_JCODE_SHARED_DAEMON=1` opt-out), launch private daemons with `--temporary-server --owner-pid` (`JCODE_TEMP_SERVER=1`, `JCODE_SERVER_OWNER_PID`), and clean up process trees, sockets, and sibling debug/lock/metadata files on exit/EOF/signal.
4. **Concise Docs & Command Copy**: Never label slash commands, UI descriptions, or docs with `zero-token` / `(0 tokens)` / `0-token`. Keep `README.md`, `docs/`, and command descriptions concise—omit redundant lists, filler, and marketing copy.

## Reference Submodules

- Read-only upstream reference submodules live under versioned paths in `refs/` with `update = none` in `.gitmodules` so CI (`actions/checkout` `submodules: recursive`) and routine clones skip them (0 bytes):
  - **T3 Code** (`pingdotgg/t3code`): `refs/t3code/v0.1.14` (min), `refs/t3code/v0.1.15`, `refs/t3code/v0.1.16`, `refs/t3code/v0.1.17`, `refs/t3code/v0.1.18` (latest tag), `refs/t3code/main` (head).
  - **J-Code** (`1jehuang/jcode`): `refs/jcode/v1.4.0` (min), `refs/jcode/v1.5.0`, `refs/jcode/v1.6.1`, `refs/jcode/v1.11.8`, `refs/jcode/v1.12.0` (latest tag), `refs/jcode/master` (head).
- To populate them locally on a dev machine: `git submodule update --init --checkout --depth=1` (see [refs/README.md](refs/README.md) for selective init, update, and deinit commands).
- Never edit files inside `refs/` or add compile/CI dependencies on them.
- Source compatibility contracts carry inline `// Ref: refs/t3code/<ref>/...` or `// Ref: refs/jcode/<ref>/...` comments validated by `tests/refs_compatibility.rs` (unconditional behavioral assertions + `Cargo.toml` compatibility sync on PRs without `refs/`; strict multi-version drift and path verification when `T3CODE_JCODE_REQUIRE_REFS=1`).
- Whenever bumping pinned tag submodules, also update `Cargo.toml` `[package.metadata.compatibility]` and `src/core/compat/mod.rs` so `CHANGELOG.md` and GitHub Release notes stay accurate.

## Verification

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo build --example mock_cli
cargo test
T3CODE_JCODE_REQUIRE_REFS=1 cargo test --test refs_compatibility # optional with populated refs/
cargo build --release
dist generate --check
```

Git commits use short capitalized imperative English subjects with no AI attribution trailers. Never push or tag unless explicitly instructed.

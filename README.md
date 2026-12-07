# `t3code-jcode-acp`

[![CI](https://github.com/Faelayis/t3code-jcode-acp/actions/workflows/ci.yml/badge.svg)](https://github.com/Faelayis/t3code-jcode-acp/actions/workflows/ci.yml)
[![Release](https://github.com/Faelayis/t3code-jcode-acp/actions/workflows/release.yml/badge.svg)](https://github.com/Faelayis/t3code-jcode-acp/actions/workflows/release.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)

Native Rust multi-call binary bridging **J-Code (`jcode`)** into **T3 Code** over ACP stdio JSON-RPC, with unified multi-provider catalog merging, per-model `Provider` and `Account` menus, Streamable HTTP/SSE MCP multiplexing, and an isolated `agy-shim` profile wrapper.

## Architecture

```mermaid
flowchart LR
    T3["T3 Code UI & Server"] <-->|"ACP JSON-RPC (stdio)"| ACP["t3code-jcode-acp<br/>Catalog · Skills · Plan · Tokens"]
    ACP <-->|"Isolated socket (per thread)"| JCODE["jcode serve + jcode acp<br/>Rust Agent Harness (54+ providers)"]
    T3 <-->|"Streamable HTTP + SSE"| BRIDGE["t3code-jcode-acp mcp-bridge<br/>t3-code + Upstream MCPs"]
    JCODE <-->|"stdio MCP"| BRIDGE
    JCODE -->|"JCODE_ANTIGRAVITY_CLI"| SHIM["agy-shim (~/.jcode/bin/agy-shim)<br/>argv[0] multi-call · --gemini-dir & MCP injection"]
    SHIM <-->|"ACP + injected MCP"| AGY["agy acp (Antigravity Profile)"]
```

One static Rust executable (`t3code-jcode-acp`) handles every role via `argv[0]` dispatch (`agy-shim`, `t3code-jcode-mcp-bridge`, `t3code-jcode-switch-ag`) or subcommand (`install`, `mcp-bridge`, `switch-ag`, `agy-shim`), eliminating Node.js/Bun runtime overhead and per-thread V8/JSC memory footprint.

## Install

**Linux / macOS / Raspberry Pi (ARM64 & x64):**

```sh
curl -fsSL https://raw.githubusercontent.com/Faelayis/t3code-jcode-acp/main/install.sh | bash
t3code-jcode-acp install
```

Pin a specific release tag with `T3CODE_JCODE_ACP_VERSION=v0.1.0`, or run the `cargo-dist` release script directly:
`curl --proto '=https' --tlsv1.2 -LsSf https://github.com/Faelayis/t3code-jcode-acp/releases/latest/download/t3code-jcode-acp-installer.sh | sh`

**Windows (PowerShell):**

```powershell
irm https://raw.githubusercontent.com/Faelayis/t3code-jcode-acp/main/install.ps1 | iex
t3code-jcode-acp install
```

Or run the `cargo-dist` release script directly:
`powershell -ExecutionPolicy Bypass -c "irm https://github.com/Faelayis/t3code-jcode-acp/releases/latest/download/t3code-jcode-acp-installer.ps1 | iex"`

**npm / Bun:**

```sh
npm install -g t3code-jcode-acp
# or: bun add -g t3code-jcode-acp
t3code-jcode-acp install
```

**From Source (Cargo):**

```sh
cargo install --git https://github.com/Faelayis/t3code-jcode-acp.git
t3code-jcode-acp install
```

Supported release targets built automatically via `cargo-dist`:
- `x86_64-pc-windows-msvc` (`.zip`)
- `aarch64-unknown-linux-gnu` (`.tar.gz`, Raspberry Pi 5 / ARM64)
- `x86_64-unknown-linux-gnu` (`.tar.gz`)
- `aarch64-apple-darwin` (`.tar.gz`)
- `x86_64-apple-darwin` (`.tar.gz`)

## CLI Reference

| Command | Description | Key Flags |
| --- | --- | --- |
| `t3code-jcode-acp` | Start ACP JSON-RPC stdio proxy (used by T3 Code). | — |
| `install` / `setup` | Wire `providerInstances.jcode`, `~/.jcode/mcp.json`, and multi-call `~/.jcode/bin/agy-shim(.exe)`. | `--source=auto\|t3\|jcode`, `--models-dev`, `--no-models-dev`, `--use-binary-path`, `--quiet` |
| `uninstall` / `remove` | Remove T3 provider entry, `t3-code` MCP entry, `agy-shim`, and ACP caches. | `--purge`, `--dry-run`, `--quiet`, `--help` |
| `config` | Manage `~/.jcode/acp-config.json` (source, provider allow/block/order, `models.dev`). | `show\|list\|status`, `source`, `enable`, `disable`, `only`, `order`, `models-dev <on\|off\|refresh>`, `reset` |
| `doctor` | Inspect binary, PATH, T3 settings, `jcode`/`agy` detection, accounts, and caches. | — |
| `clear` | Clear ACP model catalog, T3 model options, and `models.dev` caches. | — |
| `update` | Self-update native binary from GitHub Releases (verifies `.sha256`) and re-run `install`. | `--check`, `--force`, `--tag=<vX.Y.Z>`, `--no-setup`, `--help` |
| `mcp-bridge` | Run Streamable HTTP/SSE + stdio MCP multiplexer for `t3-code`. | — |
| `switch-ag` | Manual Antigravity account switcher (`list`, `limits`, `<alias\|email\|#\|jcode>`, `sync`). | `--live`, `--cache`, `--restart` |
| `agy-shim` | Run T3-isolated `agy` CLI shim (also dispatched automatically when invoked as `agy-shim`). | `--resolve-profile` |

## In-Thread Slash Commands

- **Local zero-token commands:** `/ag [target|limits|live|sync]`, `/usage [all|<provider>]`, `/provider [list|source|enable|disable|only|reset]`, `/tokens [on|off|status]`, `/skills [project|all|<filter>]`, `/status`, `/version`, `/help`, `/clear`, `/reload`, `/doctor`, `/mcp`, `/auth`, `/close`
- **Forwarded J-Code commands & skills:** `/compact`, `/memory`, `/swarm`, `/model`, `/models`, `/effort`, plus `$<skill>` discovery & execution rewrite across `.jcode`, `.agents`, `.claude`, `.codex`, `.gemini`, `.cursor`, `.opencode`, and Skillshare.

## Environment Variables

| Variable | Legacy Fallback | Purpose |
| --- | --- | --- |
| `T3CODE_JCODE_SHARED_DAEMON=1` | `JCODE_SHARED_DAEMON=1` | Share one global `jcode serve` daemon instead of per-thread isolation. |
| `T3CODE_JCODE_BRIDGE_STATE_PATH` | `JCODE_T3_BRIDGE_STATE_PATH` | Per-thread state JSON linking `mcp-bridge` to T3's HTTP MCP endpoint. |
| `T3CODE_JCODE_AG_STATE_PATH` | `JCODE_AG_STATE_PATH` | Per-thread Antigravity account state JSON. |
| `T3CODE_JCODE_AG_PROFILE_HASH` | `JCODE_AG_PROFILE_HASH` | Explicit T3 Antigravity profile hash override. |
| `T3CODE_JCODE_ACCOUNT_SOURCE` | `JCODE_ACCOUNT_SOURCE` | Override `accountSource` (`auto` \| `t3` \| `jcode`). |
| `T3CODE_JCODE_MODELS_DEV_OFFLINE=1` | `JCODE_MODELS_DEV_OFFLINE=1` | Disable `models.dev` background refresh. |
| `JCODE_BIN` / `AGY_BIN` | — | Override `jcode` or `agy` executable path. |
| `T3_HOME` / `JCODE_HOME` | — | Override `~/.t3` or `~/.jcode` directories. |

## Development

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
dist generate --check
dist plan
```

## License

[MIT](LICENSE)

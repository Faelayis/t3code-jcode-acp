# `t3code-jcode-acp`

[![CI](https://github.com/Faelayis/t3code-jcode-acp/actions/workflows/ci.yml/badge.svg)](https://github.com/Faelayis/t3code-jcode-acp/actions/workflows/ci.yml)
[![Release](https://github.com/Faelayis/t3code-jcode-acp/actions/workflows/release.yml/badge.svg)](https://github.com/Faelayis/t3code-jcode-acp/actions/workflows/release.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)

Single static Rust binary bridging **J-Code** into **T3 Code** over ACP stdio JSON-RPC — with unified multi-provider models, per-model `Provider`/`Account` menus, Streamable HTTP/SSE MCP multiplexing, and an isolated `agy-shim` wrapper.

<p align="center">
  <img src="assets/demo.gif" width="840" alt="T3 Code model picker with t3code-jcode-acp showing Reasoning Effort, Provider, Account submenus, and live model search" />
</p>

## What You Get in T3 Code

Once installed, **J-Code** adds a dedicated tab in T3 Code's model picker:

- **One searchable list across 55+ providers** — Browse models from Claude, OpenAI, Gemini, DeepSeek, Kimi, GLM, Qwen, Grok, OpenRouter, GitHub Copilot, and Ollama in one list with `Ctrl+1`–`Ctrl+9` shortcuts.
- **Per-model `Provider`, `Account`, and `Reasoning Effort` menus** — Switch which provider serves a model, pick a T3/native Antigravity profile or J-Code OAuth account manually, or change reasoning effort mid-thread.
- **Zero-token slash commands & `$skill` routing** — Run `/ag`, `/usage`, `/provider`, `/tokens`, `/skills`, `/status`, `/version`, `/help`, `/clear`, `/reload`, `/doctor`, `/mcp`, `/auth`, and `/close` locally at 0 tokens; forward `/compact`, `/memory`, `/swarm`, `/model`, `/models`, and `/effort` to J-Code; and expand `$<skill>` from `.jcode`, `.agents`, `.claude`, `.codex`, `.gemini`, `.cursor`, `.opencode`, and Skillshare.
- **Isolated per-thread daemons & MCP bridge** — Each T3 thread gets its own isolated daemon with `t3-code` and extra Streamable HTTP/SSE/stdio MCP servers via `mcp-bridge`, plus `agy-shim` profile isolation.

## Install

**Linux / macOS (x64 & ARM64)**
```sh
curl -fsSL https://faelayis.github.io/t3code-jcode-acp/install.sh | sh
```

**Windows (PowerShell)**
```powershell
irm https://faelayis.github.io/t3code-jcode-acp/install.ps1 | iex
```

**Package Managers (npmjs)**
```sh
# npm
npm install -g t3code-jcode-acp

# Bun
bun add -g t3code-jcode-acp

# pnpm
pnpm add -g t3code-jcode-acp

# Yarn
yarn global add t3code-jcode-acp

# Configure T3 Code & J-Code
t3code-jcode-acp install
```

**Cargo (from source)**
```sh
cargo install --git https://github.com/Faelayis/t3code-jcode-acp.git
t3code-jcode-acp install
```

> `install.sh` / `install.ps1` automatically run `t3code-jcode-acp install` after downloading (set `T3CODE_JCODE_NO_SETUP=1` to install the binary only). Prebuilt targets: `x86_64-pc-windows-msvc`, `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`, `x86_64-apple-darwin`, `aarch64-apple-darwin`. To pin a version, use `https://github.com/Faelayis/t3code-jcode-acp/releases/download/vX.Y.Z/t3code-jcode-acp-installer.{sh,ps1}`.

## Uninstall

**Linux / macOS (x64 & ARM64)**
```sh
curl -fsSL https://faelayis.github.io/t3code-jcode-acp/uninstall.sh | sh
```

**Windows (PowerShell)**
```powershell
irm https://faelayis.github.io/t3code-jcode-acp/uninstall.ps1 | iex
```

> `uninstall.sh` / `uninstall.ps1` run `t3code-jcode-acp uninstall` and remove the standalone binary (set `T3CODE_JCODE_PURGE=1` to also remove config/state, or `T3CODE_JCODE_DRY_RUN=1` to preview).

**Manual / Package Managers**

Remove T3 Code provider wiring, `t3-code` MCP entry, `agy-shim`, and model caches:

```sh
t3code-jcode-acp uninstall          # add --purge to also remove config/state, or --dry-run to preview
```

Then remove the binary based on how you installed it:

```sh
# Linux / macOS (Shell installer)
rm -f "${CARGO_HOME:-$HOME/.cargo}/bin/t3code-jcode-acp"

# Windows PowerShell (PowerShell installer)
Remove-Item "$env:USERPROFILE\.cargo\bin\t3code-jcode-acp.exe"

# npm / Bun / pnpm / Yarn
npm uninstall -g t3code-jcode-acp
bun remove -g t3code-jcode-acp
pnpm remove -g t3code-jcode-acp
yarn global remove t3code-jcode-acp

# GitHub Packages (@faelayis/t3code-jcode-acp)
npm uninstall -g @faelayis/t3code-jcode-acp
bun remove -g @faelayis/t3code-jcode-acp
pnpm remove -g @faelayis/t3code-jcode-acp
yarn global remove @faelayis/t3code-jcode-acp

# Cargo
cargo uninstall t3code-jcode-acp
```

## Benchmark — J-Code Harness vs. T3 Code Direct Providers

Running through **`t3code-jcode-acp`** gives T3 Code the upstream [J-Code](https://github.com/1jehuang/jcode) Rust agent harness instead of locking each thread to a single vendor CLI:

| Dimension | T3 Code Direct Providers (`Claude Code`, `Codex`, `OpenCode`, `pi`, `Antigravity`) | `t3code-jcode-acp` (J-Code Harness) |
| --- | --- | --- |
| **Token Optimization** | Standard search/file reads frequently resend full file contents | Structure-aware `agentgrep` adaptively trims already-seen context |
| **Prompt / KV Cache** | Driver-managed; cache misses happen silently | Built-in KV cache monitor tracks prefix reuse & flags cold-cache drops |
| **Context & Compaction** | Fixed per-driver window/compaction defaults | Per-session `max_context_tokens` ceiling + `compaction_update` UI sync (`>=35%` drop) |
| **Zero-Token Commands** | Status/account switches often require extra turns or new threads | 14 local commands (`/ag`, `/usage`, `/provider`, `/tokens`, `/skills`, `/doctor`, …) use **0 tokens** |
| **Token Telemetry** | Turn-level totals only (varies by driver) | Hybrid inline per-tool token counters + turn summary footers |
| **Model & Account Routing** | Locked to one vendor/account per thread | Switch **55+ providers**, models & Antigravity profiles mid-thread in one context |
| **RAM per Extra Session** *([upstream bench](https://github.com/1jehuang/jcode#benches))* | `5.9 MB` (OpenCode) · `79.6 MB` (pi) · `169.3 MB` (Claude Code) · `194.1 MB` (Codex) | **`~3.3 MB`** (up to **58.8× less RAM**) |
| **Time to First Input** *([upstream bench](https://github.com/1jehuang/jcode#benches))* | `596 ms` (pi) · `906 ms` (Codex) · `1,048 ms` (OpenCode) · `3,513 ms` (Claude Code) | **`19.1 ms`** (up to **183.9× faster**) |

> **Wrapper overhead:** `t3code-jcode-acp` adds `10–12 MB` on disk and `7.8–14.4 MB` idle RSS (`2–18 ms` startup, zero Node/Bun runtime). *Trade-offs:* `jcode` ACP does not stream `agent_thought_chunk` yet, and T3's sidebar quota panel probes built-in drivers only (use `/usage` or `/ag`).

## Documentation

Requires **T3 Code** `>= 0.1.14`, **J-Code** `>= 1.4.0`, and optionally **Antigravity (`agy`)** `>= 1.5.22` — see the [Compatibility Matrix](docs/accounts-and-compatibility.md#compatibility).

- [Documentation Index](docs/README.md) — Overview of all guides
- [Architecture](docs/architecture.md) — Multi-call dispatch, per-thread daemon isolation, `mcp-bridge`, `agy-shim`, and model catalog pipeline
- [Commands, Skills & Configuration](docs/commands-and-config.md) — CLI subcommands, local/forwarded slash commands, `$skill` roots, `acp-config.json`, and environment variables
- [Accounts, Compatibility & Troubleshooting](docs/accounts-and-compatibility.md) — Manual Antigravity switching, J-Code OAuth menus, compatibility matrix, caches, and troubleshooting
- [Development & Releases](docs/development.md) — Build/test gates, dependency policy, CI, and release pipeline
- [Upstream Reference Submodules](refs/README.md) — Managing optional `refs/t3code` and `refs/jcode` checkouts
- [Changelog](CHANGELOG.md) — Release notes

## License

[MIT](LICENSE)

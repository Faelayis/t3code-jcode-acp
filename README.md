# `t3code-jcode-acp`

[![CI](https://github.com/Faelayis/t3code-jcode-acp/actions/workflows/ci.yml/badge.svg)](https://github.com/Faelayis/t3code-jcode-acp/actions/workflows/ci.yml)
[![Release](https://github.com/Faelayis/t3code-jcode-acp/actions/workflows/release.yml/badge.svg)](https://github.com/Faelayis/t3code-jcode-acp/actions/workflows/release.yml)
[![npm](https://img.shields.io/npm/v/t3code-jcode-acp)](https://www.npmjs.com/package/t3code-jcode-acp)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)

Single static Rust binary bridging [**J-Code**](https://jcode.sh) into [**T3 Code**](https://t3.codes) over [ACP](https://agentclientprotocol.com) stdio JSON-RPC — bringing 55+ providers, per-model `Provider`/`Account`/`Reasoning Effort` menus, Streamable HTTP/SSE [MCP](https://modelcontextprotocol.io) multiplexing, and isolated per-thread daemons into one tab.

<p align="center">
  <img src="assets/demo.gif" width="840" alt="T3 Code model picker with t3code-jcode-acp showing Reasoning Effort, Provider, Account submenus, and live model search" />
</p>

## What You Get in T3 Code

Once installed, **J-Code** adds a dedicated tab in T3 Code's model picker:

- **One searchable list across 55+ providers** — Browse models from Anthropic, OpenAI, Gemini, DeepSeek, Kimi, Z.AI, Qwen, xAI, OpenRouter (including pinned subproviders), GitHub Copilot, OpenCode, Ollama, and more in one list with `Ctrl+1`–`Ctrl+9` shortcuts, keeping OAuth and API-key routes distinct.
- **Per-model `Provider`, `Account`, and `Reasoning Effort` menus** — Switch providers mid-thread, pick saved **Claude OAuth** / **OpenAI OAuth** accounts (with J-Code pool failover) or isolated [Antigravity](https://antigravity.google) profiles manually, and change reasoning effort without starting a new thread.
- **Interactive UI, Tasks, Swarm, Thinking & Compaction sync** — Relays interactive question cards (`elicitation/create` / `ask_question`), streams live thinking across all 55+ providers (`JCODE_ACP_PROFILE=extended` + `agy-shim` sideband), maps `todo` (with live daemon push sync), J-Code `/swarm`, and Antigravity `/swarm` (`members.json` + friendly tool labels) into isolated T3 Tasks cards (`plan_update`), shows inline per-tool token counters with KV cache `%` turn footers (`/tokens`), and syncs context compaction (`compaction_update`).
- **Zero-token slash commands & `$skill` routing** — Run `/usage`, `/provider`, `/tokens`, `/skills`, `/status`, `/version`, `/help`, `/clear`, `/reload`, `/doctor`, `/mcp`, `/auth`, `/ag`, and `/close` locally at 0 tokens; forward `/compact`, `/memory`, `/swarm`, `/model`, `/models`, and `/effort` to J-Code; and expand `$<skill>` from `.jcode`, `.agents`, `.claude`, `.codex`, `.gemini`, `.cursor`, `.opencode`, and [Skillshare](https://skillshare.runkids.cc).
- **Isolated per-thread daemons & MCP bridge** — Each T3 thread runs its own private J-Code daemon, multiplexes `t3-code` and extra Streamable HTTP/SSE/stdio MCP servers via `mcp-bridge`, and keeps provider profiles isolated.

## Install

**Linux / macOS (x64 & ARM64)**
```sh
curl -fsSL https://faelayis.github.io/t3code-jcode-acp/install.sh | sh
```

**Windows (PowerShell)**
```powershell
irm https://faelayis.github.io/t3code-jcode-acp/install.ps1 | iex
```

**Package Managers ([npmjs](https://www.npmjs.com/package/t3code-jcode-acp))**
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

> `install.sh` / `install.ps1` automatically run `t3code-jcode-acp install` after downloading (set `T3CODE_JCODE_NO_SETUP=1` to install the binary only). Prebuilt targets: `x86_64-pc-windows-msvc`, `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`, `x86_64-apple-darwin`, `aarch64-apple-darwin` (also published on [npmjs](https://www.npmjs.com/package/t3code-jcode-acp), [GitHub Packages](https://github.com/Faelayis/t3code-jcode-acp/pkgs/npm/t3code-jcode-acp), and [GitHub Releases](https://github.com/Faelayis/t3code-jcode-acp/releases)). To pin a version, use `https://github.com/Faelayis/t3code-jcode-acp/releases/download/vX.Y.Z/t3code-jcode-acp-installer.{sh,ps1}`.

## Update

```sh
# Standalone binary (Shell / PowerShell installer)
t3code-jcode-acp update

# npm / Bun / pnpm / Yarn
npm install -g t3code-jcode-acp@latest
bun add -g t3code-jcode-acp@latest
pnpm add -g t3code-jcode-acp@latest
yarn global add t3code-jcode-acp@latest

# Cargo
cargo install --git https://github.com/Faelayis/t3code-jcode-acp.git --force
```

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

Running through **`t3code-jcode-acp`** gives [T3 Code](https://t3.codes) the upstream [J-Code](https://github.com/1jehuang/jcode) Rust agent harness instead of locking each thread to a single vendor CLI:

| Dimension | T3 Code Direct Providers (`Claude Code`, `Codex`, `OpenCode`, `pi`, `Antigravity`) | `t3code-jcode-acp` (J-Code Harness) |
| --- | --- | --- |
| **Token Optimization** | Standard search/file reads frequently resend full file contents | Structure-aware `agentgrep` adaptively trims already-seen context |
| **Prompt / KV Cache** | Driver-managed; cache misses happen silently | Built-in KV cache monitor tracks prefix reuse, shows cache hit `%` & flags cold-cache drops in turn footers |
| **Context & Compaction** | Fixed per-driver window/compaction defaults | Per-session `max_context_tokens` ceiling + real daemon & `>=35%` `compaction_update` UI sync |
| **Zero-Token Commands** | Status/account switches often require extra turns or new threads | 14 local commands (`/usage`, `/provider`, `/tokens`, `/skills`, `/doctor`, `/ag`, …) use **0 tokens** |
| **Token Telemetry** | Turn-level totals only (varies by driver) | Hybrid inline per-tool token counters + turn summary footers |
| **Model & Account Routing** | Locked to one vendor/account per thread | Switch **55+ providers**, models & accounts (Claude/OpenAI OAuth, Antigravity) mid-thread in one context |
| **RAM per Extra Session** *([upstream bench](https://github.com/1jehuang/jcode#benches))* | `5.9 MB` (OpenCode) · `79.6 MB` (pi) · `169.3 MB` (Claude Code) · `194.1 MB` (Codex) | **`~3.3 MB`** (up to **58.8× less RAM**) |
| **Time to First Input** *([upstream bench](https://github.com/1jehuang/jcode#benches))* | `596 ms` (pi) · `906 ms` (Codex) · `1,048 ms` (OpenCode) · `3,513 ms` (Claude Code) | **`19.1 ms`** (up to **183.9× faster**) |

> **Wrapper overhead:** `t3code-jcode-acp` adds `10–12 MB` on disk and `7.8–14.4 MB` idle RSS (`2–18 ms` startup, zero Node/Bun runtime). *Trade-offs:* T3's sidebar quota panel probes built-in drivers only (use `/usage` or `/ag`).

## Feature Comparison & Compatibility

`t3code-jcode-acp` brings **T3 Code's UI/tools** and **J-Code's multi-provider Rust harness** together in one thread. Click any capability for details in [Feature Compatibility](docs/feature-compatibility.md) or any superscript note for explanations in [Compatibility Notes](docs/compatibility-notes.md).

| Capability | T3 Built-in Drivers | Standalone J-Code | T3 + `t3code-jcode-acp` |
| --- | :---: | :---: | :---: |
| [**ACP & Windows Setup**](docs/feature-compatibility.md#t3-code) | ✅ | ⚠️<sup>[1](docs/compatibility-notes.md#1-acp-and-windows-setup)</sup> | ✅<sup>[1](docs/compatibility-notes.md#1-acp-and-windows-setup)</sup> |
| [**T3 Built-in Tools**](docs/feature-compatibility.md#t3-tools) | ✅ | ❌ | ✅<sup>[2](docs/compatibility-notes.md#2-t3-tools-and-mcp-timeouts)</sup> |
| [**Preview & Devices**](docs/feature-compatibility.md#preview) | ✅ | ❌ | ✅<sup>[2](docs/compatibility-notes.md#2-t3-tools-and-mcp-timeouts)</sup> |
| [**MCP Multiplexing**](docs/feature-compatibility.md#mcp) | ✅ | ⚠️<sup>[3](docs/compatibility-notes.md#3-mcp-multiplexing)</sup> | ✅<sup>[3](docs/compatibility-notes.md#3-mcp-multiplexing)</sup> |
| [**Model & Account Menus**](docs/feature-compatibility.md#ui) | ⚠️<sup>[4](docs/compatibility-notes.md#4-ui-menus-tasks-and-limits)</sup> | —<sup>[4](docs/compatibility-notes.md#4-ui-menus-tasks-and-limits)</sup> | ✅<sup>[4](docs/compatibility-notes.md#4-ui-menus-tasks-and-limits)</sup> |
| [**Tasks & Token UI**](docs/feature-compatibility.md#ui) | ⚠️<sup>[4](docs/compatibility-notes.md#4-ui-menus-tasks-and-limits)</sup> | —<sup>[4](docs/compatibility-notes.md#4-ui-menus-tasks-and-limits)</sup> | ✅<sup>[4](docs/compatibility-notes.md#4-ui-menus-tasks-and-limits)</sup> |
| [**55+ Providers & Pools**](docs/feature-compatibility.md#ai) | ❌<sup>[5](docs/compatibility-notes.md#5-providers-pools-and-tos-safe-antigravity)</sup> | ✅<sup>[5](docs/compatibility-notes.md#5-providers-pools-and-tos-safe-antigravity)</sup> | ✅<sup>[5](docs/compatibility-notes.md#5-providers-pools-and-tos-safe-antigravity)</sup> |
| [**Commands & `$skills`**](docs/feature-compatibility.md#ai) | ⚠️<sup>[6](docs/compatibility-notes.md#6-commands-skills-and-opt-outs)</sup> | ✅<sup>[6](docs/compatibility-notes.md#6-commands-skills-and-opt-outs)</sup> | ✅<sup>[6](docs/compatibility-notes.md#6-commands-skills-and-opt-outs)</sup> |
| [**T3 Subagents**](docs/feature-compatibility.md#subagent) | ✅<sup>[7](docs/compatibility-notes.md#7-subagents-and-swarm)</sup> | ❌ | ✅<sup>[7](docs/compatibility-notes.md#7-subagents-and-swarm)</sup> |
| [**Swarm UI**](docs/feature-compatibility.md#subagent) | ✅<sup>[7](docs/compatibility-notes.md#7-subagents-and-swarm)</sup> | ✅<sup>[7](docs/compatibility-notes.md#7-subagents-and-swarm)</sup> | ⚠️<sup>[7](docs/compatibility-notes.md#7-subagents-and-swarm)</sup> |
| [**Isolated J-Code Daemon**](docs/feature-compatibility.md#j-code) | ❌ | ✅<sup>[8](docs/compatibility-notes.md#8-isolated-daemon-and-harness)</sup> | ✅<sup>[8](docs/compatibility-notes.md#8-isolated-daemon-and-harness)</sup> |
| [**Thinking Stream**](docs/feature-compatibility.md#ui) | ✅ | ⚠️<sup>[9](docs/compatibility-notes.md#9-thinking-stream)</sup> | ✅<sup>[9](docs/compatibility-notes.md#9-thinking-stream)</sup> |
| [**Sidebar Quota Panel**](docs/feature-compatibility.md#ui) | ✅<sup>[10](docs/compatibility-notes.md#10-sidebar-quota-panel)</sup> | — | ⚠️<sup>[10](docs/compatibility-notes.md#10-sidebar-quota-panel)</sup> |

## Documentation

Requires [**T3 Code**](https://t3.codes) `>= 0.1.14` and [**J-Code**](https://jcode.sh) `>= 1.4.0` — see the [Compatibility Matrix](docs/accounts-and-compatibility.md#compatibility) for optional provider CLIs (such as `agy >= 1.5.22`).

- [Documentation Index](docs/README.md) — Overview of all guides
- [Feature Compatibility](docs/feature-compatibility.md) — Full T3 Code × J-Code matrix across ACP lifecycle, T3 tools, MCP, UI, AI, subagents, J-Code harness, and Preview
- [Compatibility Notes](docs/compatibility-notes.md) — Versions, MCP timeouts, UI protocol bounds, ToS-safe policy, and opt-outs
- [Architecture](docs/architecture.md) — Multi-call dispatch, per-thread daemon isolation, `mcp-bridge`, `agy-shim`, and model catalog pipeline
- [Commands, Skills & Configuration](docs/commands-and-config.md) — CLI subcommands, local/forwarded slash commands, `$skill` roots, `acp-config.json`, and environment variables
- [Accounts, Compatibility & Troubleshooting](docs/accounts-and-compatibility.md) — J-Code OAuth account menus, manual Antigravity switching, compatibility matrix, caches, and troubleshooting
- [Development & Releases](docs/development.md) — Build/test gates, dependency policy, CI, and release pipeline
- [Upstream Reference Submodules](refs/README.md) — Managing optional `refs/t3code` and `refs/jcode` checkouts
- [Changelog](CHANGELOG.md) — Release notes

## Contributing

Source code lives at [github.com/Faelayis/t3code-jcode-acp](https://github.com/Faelayis/t3code-jcode-acp). Issues and pull requests are welcome — see [Development & Releases](docs/development.md) for local build/test gates (`cargo fmt`, `cargo clippy`, `cargo test`) and dependency rules before opening a PR.

## Acknowledgments

Thanks to the open-source projects and standards that make this bridge possible:

- [**T3 Code**](https://t3.codes) ([`pingdotgg/t3code`](https://github.com/pingdotgg/t3code)) — open-source control plane for coding agents
- [**J-Code**](https://jcode.sh) ([`1jehuang/jcode`](https://github.com/1jehuang/jcode)) — high-performance Rust coding agent harness
- [**Agent Client Protocol (ACP)**](https://agentclientprotocol.com), [**Model Context Protocol (MCP)**](https://modelcontextprotocol.io), and [**models.dev**](https://models.dev) — open protocols and model catalog metadata

*Unofficial community bridge — not affiliated with or endorsed by T3 Tools, Inc. or J-Code.*

## License

[MIT](LICENSE)

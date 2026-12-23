# `t3code-jcode-acp`

[![CI](https://github.com/Faelayis/t3code-jcode-acp/actions/workflows/ci.yml/badge.svg)](https://github.com/Faelayis/t3code-jcode-acp/actions/workflows/ci.yml)
[![Release](https://github.com/Faelayis/t3code-jcode-acp/actions/workflows/release.yml/badge.svg)](https://github.com/Faelayis/t3code-jcode-acp/actions/workflows/release.yml)
[![npm](https://img.shields.io/npm/v/t3code-jcode-acp)](https://www.npmjs.com/package/t3code-jcode-acp)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)

Single static Rust binary bridging [**J-Code**](https://jcode.sh) into [**T3 Code**](https://t3.codes) over [ACP](https://agentclientprotocol.com) — bringing 55+ providers, per-model `Provider`/`Account`/`Reasoning Effort` menus, MCP multiplexing, and isolated per-thread daemons into one tab.

<p align="center">
  <img src="assets/demo.gif" width="840" alt="T3 Code model picker with t3code-jcode-acp showing Reasoning Effort, Provider, Account submenus, and live model search" />
</p>

## What You Get in T3 Code

Once installed, **J-Code** adds a dedicated tab in T3 Code's model picker:

- **55+ providers in one searchable list** — Browse OAuth and API-key models across providers with `Ctrl+1`–`Ctrl+9` shortcuts and OpenRouter pinned routes.
- **Per-model `Provider`, `Account`, and `Reasoning Effort` menus** — Switch providers, **Claude** / **OpenAI OAuth** pools, manual [Antigravity](https://antigravity.google) profiles, and reasoning effort mid-thread.
- **Interactive UI, Tasks, Thinking & Compaction** — Relays question cards (`ask_question`), streams thinking across providers, maps `todo` and `/swarm` into Tasks cards, shows per-tool/turn tokens with KV cache `%`, and syncs compaction.
- **Local slash commands & `$skill` routing** — Handles 15 proxy commands (`/ag`, `/usage`, `/provider`, `/skills`, `/doctor`, …) locally, forwards `/compact`/`/memory`/`/swarm`, and expands `$<skill>` from workspace, global, and [Skillshare](https://skillshare.runkids.cc) roots.
- **Isolated per-thread daemons & MCP bridge** — Runs a private J-Code daemon per thread (using Unix domain sockets for internal IPC on Linux/macOS to keep T3's Servers panel clean) and multiplexes `t3-code` plus Streamable HTTP/SSE/stdio MCP servers.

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

> `install.sh` / `install.ps1` run `t3code-jcode-acp install` automatically (set `T3CODE_JCODE_NO_SETUP=1` to download only). Prebuilt binaries cover Windows x64, Linux x64/ARM64, and macOS x64/ARM64 on [GitHub Releases](https://github.com/Faelayis/t3code-jcode-acp/releases), [npmjs](https://www.npmjs.com/package/t3code-jcode-acp), and [GitHub Packages](https://github.com/Faelayis/t3code-jcode-acp/pkgs/npm/t3code-jcode-acp).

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

Comparing [J-Code](https://github.com/1jehuang/jcode) via `t3code-jcode-acp` against T3 Code's direct drivers:

| Dimension | T3 Code Direct Providers (`Claude Code`, `Codex`, `OpenCode`, `pi`, `Antigravity`) | `t3code-jcode-acp` (J-Code Harness) |
| --- | --- | --- |
| **Token Optimization** | Standard search/file reads frequently resend full file contents | Structure-aware `agentgrep` adaptively trims already-seen context |
| **Prompt / KV Cache** | Driver-managed; cache misses happen silently | Built-in KV cache monitor tracks prefix reuse, shows cache hit `%` & flags cold-cache drops in turn footers |
| **Context & Compaction** | Fixed per-driver window/compaction defaults | Per-session `max_context_tokens` ceiling + real daemon & `>=35%` `compaction_update` UI sync |
| **Local Commands** | Status/account switches often require extra turns or new threads | 15 local proxy commands (`/usage`, `/provider`, `/tokens`, `/skills`, `/doctor`, `/ag`, …) run without a model turn |
| **Token Telemetry** | Turn-level totals only (varies by driver) | Hybrid inline per-tool token counters + turn summary footers |
| **Model & Account Routing** | Locked to one vendor/account per thread | Switch **55+ providers**, models & accounts (Claude/OpenAI OAuth, Antigravity) mid-thread in one context |
| **RAM per Extra Session** *([upstream bench](https://github.com/1jehuang/jcode#benches))* | `5.9 MB` (OpenCode) · `79.6 MB` (pi) · `169.3 MB` (Claude Code) · `194.1 MB` (Codex) | **`~3.3 MB`** (up to **58.8× less RAM**) |
| **Time to First Input** *([upstream bench](https://github.com/1jehuang/jcode#benches))* | `596 ms` (pi) · `906 ms` (Codex) · `1,048 ms` (OpenCode) · `3,513 ms` (Claude Code) | **`19.1 ms`** (up to **183.9× faster**) |

> **Overhead:** `t3code-jcode-acp` adds `10–12 MB` on disk and `7.8–14.4 MB` idle RSS (`2–18 ms` startup, no Node/Bun runtime).

## Feature Comparison & Compatibility

Add `--experiment` in T3 Code's Provider **Arguments** (or run `t3code-jcode-acp install --experiment`) to enable patched `server.asar` features. See [Feature Compatibility](docs/feature-compatibility.md) and [Compatibility Notes](docs/compatibility-notes.md).

| Capability | T3 Built-in Drivers | Standalone J-Code | T3 + `t3code-jcode-acp` | With `--experiment` |
| --- | :---: | :---: | :---: | :---: |
| [**ACP & Windows Setup**](docs/feature-compatibility.md#t3-code) | ✅ | ⚠️<sup>[1](docs/compatibility-notes.md#1-acp-and-windows-setup)</sup> | ✅<sup>[1](docs/compatibility-notes.md#1-acp-and-windows-setup)</sup> | ✅<sup>[1](docs/compatibility-notes.md#1-acp-and-windows-setup)</sup> |
| [**T3 Built-in Tools**](docs/feature-compatibility.md#t3-tools) | ✅ | ❌ | ✅<sup>[2](docs/compatibility-notes.md#2-t3-tools-and-mcp-timeouts)</sup> | ✅<sup>[2](docs/compatibility-notes.md#2-t3-tools-and-mcp-timeouts)</sup> |
| [**Preview & Devices**](docs/feature-compatibility.md#preview) | ✅ | ❌ | ✅<sup>[2](docs/compatibility-notes.md#2-t3-tools-and-mcp-timeouts)</sup> | ✅<sup>[2](docs/compatibility-notes.md#2-t3-tools-and-mcp-timeouts)</sup> |
| [**MCP Multiplexing & Full Exposure**](docs/feature-compatibility.md#mcp) | ✅ | ⚠️<sup>[3](docs/compatibility-notes.md#3-mcp-multiplexing)</sup> | ✅<sup>[3](docs/compatibility-notes.md#3-mcp-multiplexing)</sup> | ✅<sup>[3](docs/compatibility-notes.md#3-mcp-multiplexing)</sup> |
| [**Model, Account Menus & Limits**](docs/feature-compatibility.md#ui) | ⚠️<sup>[4](docs/compatibility-notes.md#4-ui-menus-tasks-and-limits)</sup> | —<sup>[4](docs/compatibility-notes.md#4-ui-menus-tasks-and-limits)</sup> | ✅<sup>[4](docs/compatibility-notes.md#4-ui-menus-tasks-and-limits)</sup> | ✅<sup>[4](docs/compatibility-notes.md#4-ui-menus-tasks-and-limits)</sup> |
| [**SubProvider Picker Grouping**](docs/feature-compatibility.md#ui) | ⚠️<sup>[4](docs/compatibility-notes.md#4-ui-menus-tasks-and-limits)</sup> | — | ⚠️<sup>[4](docs/compatibility-notes.md#4-ui-menus-tasks-and-limits)</sup> | ✅<sup>[4](docs/compatibility-notes.md#4-ui-menus-tasks-and-limits)</sup> |
| [**Tasks & Token UI**](docs/feature-compatibility.md#ui) | ⚠️<sup>[4](docs/compatibility-notes.md#4-ui-menus-tasks-and-limits)</sup> | —<sup>[4](docs/compatibility-notes.md#4-ui-menus-tasks-and-limits)</sup> | ✅<sup>[4](docs/compatibility-notes.md#4-ui-menus-tasks-and-limits)</sup> | ✅<sup>[4](docs/compatibility-notes.md#4-ui-menus-tasks-and-limits)</sup> |
| [**55+ Providers & Pools**](docs/feature-compatibility.md#ai) | ❌<sup>[5](docs/compatibility-notes.md#5-providers-pools-and-tos-safe-antigravity)</sup> | ✅<sup>[5](docs/compatibility-notes.md#5-providers-pools-and-tos-safe-antigravity)</sup> | ✅<sup>[5](docs/compatibility-notes.md#5-providers-pools-and-tos-safe-antigravity)</sup> | ✅<sup>[5](docs/compatibility-notes.md#5-providers-pools-and-tos-safe-antigravity)</sup> |
| [**Commands & `$skills`**](docs/feature-compatibility.md#ai) | ⚠️<sup>[6](docs/compatibility-notes.md#6-commands-skills-and-opt-outs)</sup> | ✅<sup>[6](docs/compatibility-notes.md#6-commands-skills-and-opt-outs)</sup> | ✅<sup>[6](docs/compatibility-notes.md#6-commands-skills-and-opt-outs)</sup> | ✅<sup>[6](docs/compatibility-notes.md#6-commands-skills-and-opt-outs)</sup> |
| [**T3 Subagents (`delegate_task`)**](docs/feature-compatibility.md#subagent) | ✅<sup>[7](docs/compatibility-notes.md#7-subagents-and-swarm)</sup> | ❌ | ✅<sup>[7](docs/compatibility-notes.md#7-subagents-and-swarm)</sup> | ✅<sup>[7](docs/compatibility-notes.md#7-subagents-and-swarm)</sup> |
| [**Native Swarm / Subagent Cards**](docs/feature-compatibility.md#subagent) | ✅<sup>[7](docs/compatibility-notes.md#7-subagents-and-swarm)</sup> | ✅<sup>[7](docs/compatibility-notes.md#7-subagents-and-swarm)</sup> | ⚠️<sup>[7](docs/compatibility-notes.md#7-subagents-and-swarm)</sup> | ✅<sup>[7](docs/compatibility-notes.md#7-subagents-and-swarm)</sup> |
| [**Isolated J-Code Daemon**](docs/feature-compatibility.md#j-code) | ❌ | ✅<sup>[8](docs/compatibility-notes.md#8-isolated-daemon-and-harness)</sup> | ✅<sup>[8](docs/compatibility-notes.md#8-isolated-daemon-and-harness)</sup> | ✅<sup>[8](docs/compatibility-notes.md#8-isolated-daemon-and-harness)</sup> |
| [**Thinking Stream**](docs/feature-compatibility.md#ui) | ✅ | ⚠️<sup>[9](docs/compatibility-notes.md#9-thinking-stream)</sup> | ✅<sup>[9](docs/compatibility-notes.md#9-thinking-stream)</sup> | ✅<sup>[9](docs/compatibility-notes.md#9-thinking-stream)</sup> |
| [**Sidebar Quota Panel**](docs/feature-compatibility.md#ui) | ✅<sup>[10](docs/compatibility-notes.md#10-sidebar-quota-panel)</sup> | — | ⚠️<sup>[10](docs/compatibility-notes.md#10-sidebar-quota-panel)</sup> | ✅<sup>[10](docs/compatibility-notes.md#10-sidebar-quota-panel)</sup> |

### Opt-In Experiments Mode (`--experiment`)

All experimental flags default to **off**. Adding `--experiment` (or `--experiment=subagents,subproviders`) in T3 Code's Provider **Arguments** — or running `t3code-jcode-acp install --experiment` — strips the flag before spawning `jcode acp`, uses a pure-Rust ASAR/SEA patcher (zero C deps) to patch Electron `server.asar` or standalone Node SEA `t3` runtimes with an automatic backup, and unlocks capabilities that stock `acpRegistry` normally restricts to built-in drivers:

| Flag | What `--experiment` Unlocks | Safe Fallback (Unpatched / Before Restart) |
| --- | --- | --- |
| `subagents` | Native T3 `subagent_update` worker cards, `emitsSubagentLifecycle`, `wakeOnDetachedRequest`, `enablePostSettleContinuation`, and `deferFinalizeForBackgroundWork` | Maps J-Code & Antigravity `/swarm` into isolated `plan_update` Tasks checklists |
| `subproviders` | Structured `subProvider` / `subProviders` grouping and brand icons (row + trigger) in T3 Code's model picker (passed via `_meta.subProvider`) | Flat model list with default ACP icon |
| `limits` | Expands T3 `acpRegistry` bounds (`256 → 1024` models on T3 `<= 0.1.17`, `64 → 256` option choices, `16 → 32` descriptors) | Unlimited models natively on T3 `>= 0.1.18`; caps cleanly to `256 / 64 / 16` on T3 `<= 0.1.17` while keeping the active model |
| `mcp` | Removes `deferMcpTools` filtering (`mcpExposure`) and sets `reportsPerTurnPromptUsage` in patched `server.asar` | Standard T3 MCP exposure (`t3-tool-exposure`) |
| `quota` | Attaches `ServerProvider.usageLimits` from `~/.jcode/t3-quota.json` to matching `acpRegistry` snapshots so the sidebar `Usage limits` panel renders J-Code + Antigravity bars, with 0ms client-side Antigravity account scoping (`ChatView`) | `/usage` and `/ag --live` commands inside a thread |
| `autopatch` | Auto-patches `server.asar` on `--experiment` launch if missing or stale (restart T3 Code once to activate) | Falls back safely until T3 restarts or `experiments apply` runs |

#### Sidebar Quota Panel (`Usage limits`) Support

With `--experiment` (`quota` enabled + patched T3 runtime), the Thread Details sidebar `Usage limits` panel and `/usage-limits` render percentage quota windows for the active J-Code instance:

| Provider | Sidebar `Usage limits` | Live Switch (0ms) | Data Source | Notes |
| --- | :---: | :---: | --- | --- |
| **Antigravity** | ✅ | ✅ | T3 live cache / `providers` in memory | Instant 0ms model + quota filter when switching `Account` (`Gemini Models` & `Claude and GPT models`, 5-hour / Weekly); never background-polls `agy` |
| **OpenAI (ChatGPT / Codex OAuth)** | ✅ | Backend refresh | `jcode usage --no-update` → `~/.jcode/t3-quota.json` | Session / Weekly / Monthly windows; filtered by pinned OAuth account |
| **Claude (Anthropic OAuth)** | ✅ | Backend refresh | `jcode usage --no-update` → `~/.jcode/t3-quota.json` | 5-hour / 7-day windows; filtered by pinned OAuth account |
| **Gemini (Google OAuth)** | ✅ | Backend refresh | `jcode usage --no-update` → `~/.jcode/t3-quota.json` | Shown when J-Code returns percentage windows |
| **GitHub Copilot** | ✅ | Backend refresh | `jcode usage --no-update` → `~/.jcode/t3-quota.json` | Premium request / monthly windows |
| **Kimi for Coding / Z.ai Coding Plan / Cursor / OpenRouter** | ✅ | Backend refresh | `jcode usage --no-update` (generic bar parser) | Auto-parsed whenever `jcode usage` outputs percentage bars |
| **OpenCode Go / API-Key Providers** *(DeepSeek, Moonshot, OpenAI/Anthropic API keys, etc.)* | ❌ *(no % bar)* | — | `jcode usage` (`Key status` / `Balance` / `Local spend`) | Upstream API exposes no percentage quota windows; view status & local spend via `/usage` in-thread |

> On linked remote environments (e.g. Windows T3 Desktop connected to a remote Linux host), 0ms client-side filtering requires patching the local client runtime too; `~/.jcode/t3-quota.json` bars still display from the remote host.

Patched `server.asar` also isolates all experiment hooks per instance (`--experiment` / `--no-experiment`) and adds per-workspace `snapshotForCwd` skill discovery so project-local `$skills` appear immediately per project without leaking across workspaces (non-experiment instances stay untouched, and `/experiments` UI stays hidden unless enabled).

```sh
t3code-jcode-acp experiments status          # Inspect active flags, live T3 caps, and server.asar state
t3code-jcode-acp experiments apply --all     # Manually patch server.asar (e.g. while T3 Code is closed)
t3code-jcode-acp experiments revert          # Restore clean server.asar from server.asar.t3jcode-bak
```

## Documentation

Requires [**T3 Code**](https://t3.codes) `>= 0.1.14` (tested `v0.1.17` & `0.1.18-nightly`) and [**J-Code**](https://jcode.sh) `>= 1.4.0` (tested `v1.11.8`) — see the [Compatibility Matrix](docs/accounts-and-compatibility.md#compatibility) for optional CLIs.

- [Documentation Index](docs/README.md) — Guide overview
- [Feature Compatibility](docs/feature-compatibility.md) — T3 Code × J-Code matrix
- [Compatibility Notes](docs/compatibility-notes.md) — Versions, limits, and opt-outs
- [Architecture](docs/architecture.md) — Binary dispatch, daemon isolation, and MCP/catalog pipeline
- [Commands, Skills & Configuration](docs/commands-and-config.md) — CLI flags, slash commands, `$skill` roots, and config
- [Accounts, Compatibility & Troubleshooting](docs/accounts-and-compatibility.md) — OAuth/Antigravity accounts, matrix, and troubleshooting
- [Development & Releases](docs/development.md) — Build/test gates and release pipeline
- [Upstream Reference Submodules](refs/README.md) — Optional `refs/` checkout guide
- [Changelog](CHANGELOG.md) — Release notes

## Contributing

Issues and pull requests are welcome — see [Development & Releases](docs/development.md) for local verification gates and dependency rules.

## Acknowledgments

- [**T3 Code**](https://t3.codes) ([`pingdotgg/t3code`](https://github.com/pingdotgg/t3code)) — control plane for coding agents
- [**J-Code**](https://jcode.sh) ([`1jehuang/jcode`](https://github.com/1jehuang/jcode)) — Rust coding agent harness
- [**ACP**](https://agentclientprotocol.com), [**MCP**](https://modelcontextprotocol.io), and [**models.dev**](https://models.dev) — protocols and model metadata

*Unofficial community bridge — not affiliated with T3 Tools, Inc. or J-Code.*

## License

[MIT](LICENSE)

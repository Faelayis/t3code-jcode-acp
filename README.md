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

## Compatibility

Major upstream milestones and breaking changes:

| Component | Supported | Tested | Breaking Changes / Notes |
| --- | --- | --- | --- |
| **`t3code-jcode-acp`** | `0.1.x+` (Rust) | `0.1.2` | Replaces legacy TS `@faelayis/jcode-t3code-acp` (`0.1.x–0.4.x`, needed Bun `>=1.2` / Node `>=22.5`). Zero runtime deps; manual-only Antigravity switching. |
| **T3 Code** | `>= 0.1.14` | `0.1.15-nightly` | `0.1.14+` introduced custom local `acpRegistry`, `T3CODE_HOME` (`T3_HOME` fallback), managed `agy` runtime, Windows `.cmd`/`.bat` rejection, MCP Gateway (`/mcp/up/<name>`), Streamable HTTP MCP `2025-06-18` + `DELETE`, JSONC `settings.json`, `acp-auth-*` caches, `session/resume`/`session/fork`, and `antigravity/<hash>` profiles. `< 0.1.14` unsupported. |
| **J-Code (`jcode`)** | `>= 1.4.0` | `1.5.0` *(verified against `refs/jcode` `1.5.0`)* | **`1.4.0` breaking change:** Antigravity switched from `antigravity_oauth.json` to `agy acp` (`JCODE_ANTIGRAVITY_CLI` / `agy-shim`) + ACP images/recovery. Also supports `session/close`, `session/set_reasoning_effort`, multiline skill frontmatter, leading-space escapes (`" $skill"`, `" /cmd"`), and isolated `--temporary-server --owner-pid` daemons. `<= 1.3.x` breaks `agy-shim` isolation. |
| **Antigravity (`agy`)** | `>= 1.5.22` *(optional)* | `1.5.25` | Required only for Antigravity models (`agy acp`, `--gemini-dir` isolation, `agy usage --json` live quota). |

## Architecture

```mermaid
flowchart LR
    T3["T3 Code"] <-->|"ACP stdio"| ACP["t3code-jcode-acp"]
    ACP <-->|"Per-thread socket"| JCODE["jcode serve + acp"]
    T3 <-->|"HTTP / SSE"| BRIDGE["mcp-bridge"]
    JCODE <-->|"stdio MCP"| BRIDGE
    JCODE -->|"JCODE_ANTIGRAVITY_CLI"| SHIM["agy-shim"]
    SHIM <-->|"ACP + MCP"| AGY["agy acp"]
```

One multi-call executable dispatches by `argv[0]` (`agy-shim`, `t3code-jcode-mcp-bridge`, `t3code-jcode-switch-ag`) or subcommand.

## Commands

| Command | Purpose |
| --- | --- |
| `t3code-jcode-acp` | Run ACP stdio proxy (default entrypoint for T3 Code). |
| `install` / `setup` | Configure T3 provider, `~/.jcode/mcp.json`, and `agy-shim`. |
| `uninstall` / `remove` | Remove T3 provider, MCP entry, `agy-shim`, and caches (`--purge`, `--dry-run`). |
| `config` | Manage `~/.jcode/acp-config.json` (`show`, `enable`, `disable`, `only`, `order`, `models-dev`, `reset`). |
| `doctor` | Inspect binary, PATH, T3/J-Code wiring, accounts, and caches. |
| `update` | Self-update standalone binary from GitHub Releases (`.sha256` verified) and re-run `install`; prints package-manager upgrade commands when installed via npm/Bun/pnpm/Yarn/Volta/mise/Cargo (`--self` to override). |
| `clear` | Clear ACP catalog, T3 model options, `acp-auth-*`, and `models.dev` caches. |
| `switch-ag` | Manual Antigravity account switcher (`list`, `limits`, `<target>`, `sync`). |
| `mcp-bridge` / `agy-shim` | Run MCP multiplexer or isolated `agy` profile shim directly. |

## In-Thread Slash Commands & Skills

- **Local zero-token commands:** `/ag [target|limits|live|sync]`, `/usage [all|<provider>]`, `/provider [list|enable|disable|only|reset]`, `/tokens [on|off|status]`, `/skills [project|all|<filter>]`, `/status`, `/version`, `/help`, `/clear`, `/reload`, `/doctor`, `/mcp`, `/auth`, `/close`
- **Forwarded J-Code commands & skills:** `/compact`, `/memory`, `/swarm`, `/model`, `/models`, `/effort`, plus `$<skill>` discovery & rewrite across `.jcode`, `.agents`, `.claude`, `.codex`, `.gemini`, `.cursor`, `.opencode`, and Skillshare.

## Environment Variables

| Variable | Legacy Fallback | Purpose |
| --- | --- | --- |
| `T3CODE_JCODE_SHARED_DAEMON=1` | `JCODE_SHARED_DAEMON=1` | Share one global `jcode serve` daemon. |
| `T3CODE_JCODE_BRIDGE_STATE_PATH` | `JCODE_T3_BRIDGE_STATE_PATH` | Per-thread bridge state JSON path. |
| `T3CODE_JCODE_AG_STATE_PATH` | `JCODE_AG_STATE_PATH` | Per-thread Antigravity account state JSON path. |
| `T3CODE_JCODE_AG_PROFILE_HASH` | `JCODE_AG_PROFILE_HASH` | Explicit T3 Antigravity profile hash override. |
| `T3CODE_JCODE_MODELS_DEV_OFFLINE=1` | `JCODE_MODELS_DEV_OFFLINE=1` | Disable `models.dev` background refresh. |
| `JCODE_BIN` / `AGY_BIN` | — | Override `jcode` or `agy` binary path. |
| `T3CODE_HOME` | `T3_HOME` | Override `~/.t3` directory (supports `~` expansion). |
| `JCODE_HOME` | — | Override `~/.jcode` directory (supports `~` expansion). |
| `T3CODE_JCODE_REQUIRE_REFS=1` | — | Fail `refs_compatibility` tests if `refs/` submodules are missing. |

## Development & Releases

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo build --example mock_cli
cargo test
cargo build --release
dist generate --check
```

- When verifying upstream source drift locally with optional submodules (`git submodule update --init --checkout --depth=1`), run `T3CODE_JCODE_REQUIRE_REFS=1 cargo test --test refs_compatibility` (on CI/PRs without populated `refs/`, `refs_compatibility` still executes all behavioral contracts and skips only submodule string checks).
- GitHub Actions `ci.yml` (`push` to `main` and `pull_request`) and `release.yml` (`pull_request`) use `paths:` filters so runs trigger only on relevant changes.
- Release notes in [CHANGELOG.md](CHANGELOG.md) are generated by `git-cliff` ([.github/cliff.toml](.github/cliff.toml)) and embedded into GitHub Releases by `cargo-dist`.
- Run the **Release** workflow via `workflow_dispatch` (`patch` / `minor` / `major`) to bump version, update changelog, build multi-OS binaries, and publish to **npmjs** (`t3code-jcode-acp`), **[GitHub Packages](https://github.com/users/Faelayis/packages?repo_name=t3code-jcode-acp)** (`@faelayis/t3code-jcode-acp`), and **GitHub Pages** (`install.sh` / `install.ps1`, `uninstall.sh` / `uninstall.ps1`).

## License

[MIT](LICENSE)

# Architecture

`t3code-jcode-acp` connects **T3 Code** to the upstream **J-Code** Rust agent harness over ACP stdio JSON-RPC while preserving T3 Code's MCP server tools, workspace isolation, and Antigravity profile boundaries.

```mermaid
flowchart LR
    T3["T3 Code"] <-->|"ACP stdio"| ACP["t3code-jcode-acp"]
    ACP <-->|"Per-thread socket"| JCODE["jcode serve + acp"]
    T3 <-->|"HTTP / SSE"| BRIDGE["mcp-bridge"]
    JCODE <-->|"stdio MCP"| BRIDGE
    JCODE -->|"JCODE_ANTIGRAVITY_CLI"| SHIM["agy-shim"]
    SHIM <-->|"ACP + MCP"| AGY["agy acp"]
```

## Multi-Call Binary Dispatch

One static Rust executable ([`src/main.rs`](../src/main.rs)) dispatches in this order:

1. **`argv[0]` executable stem** (case-insensitive, ignoring `.exe`):
   - `agy-shim` -> Antigravity CLI isolation shim
   - `t3code-jcode-mcp-bridge` (or legacy `jcode-t3code-mcp-bridge`, `jcode-t3-mcp-bridge`) -> MCP HTTP/SSE/stdio multiplexer
   - `t3code-jcode-switch-ag` (or legacy `jcode-switch-ag`) -> Manual Antigravity account switcher
2. **Explicit subcommands**: `install` / `setup`, `uninstall` / `remove`, `config`, `experiments`, `quota-snapshot`, `update` / `upgrade`, `clear` / `clear-cache`, `doctor`, `mcp-bridge`, `agy-shim`, `switch-ag`, `--help` / `-h` / `help`, `--version` / `-v`.
3. **ACP stdio proxy fallback**: any empty args or unrecognized flags (including `--experiment` / `--experiment=<spec>`, which are stripped before forwarding to `jcode acp`) pass directly to [`acp::proxy`](../src/acp/proxy.rs) so T3 Code can append runtime ACP flags cleanly.

## Per-Thread Daemon Isolation

By default, each ACP proxy invocation isolates its runtime state per T3 thread:

- Allocates unique temporary paths under the OS temp directory (`t3code-jcode-acp-<pid>-<rand>.sock`, `t3code-jcode-bridge-<pid>-<rand>.json`, `t3code-jcode-ag-<pid>-<rand>.json`).
- Spawns a private `jcode serve --temporary-server --owner-pid <pid>` daemon (`JCODE_TEMP_SERVER=1`, `JCODE_SERVER_OWNER_PID`) and connects `jcode acp` to that socket.
- Cleans up the child process tree, temporary sockets, sibling lock/debug/metadata files, and state JSONs on `session/close`, stdin EOF, child exit, `Ctrl+C`, or Unix `SIGTERM`.

Setting `T3CODE_JCODE_SHARED_DAEMON=1` (or `JCODE_SOCKET` / `--socket`) opts out and reuses a shared global daemon and `~/.jcode/` state files.

## `mcp-bridge` Multiplexer

[`src/bridge/mcp_bridge.rs`](../src/bridge/mcp_bridge.rs) exposes T3 Code's session MCP server (`t3-code`), T3 MCP Gateway upstream servers (`/mcp/up/<name>`), and J-Code extra MCP servers over stdio to `jcode`:

- Speaks Streamable HTTP (`MCP-Protocol-Version: 2025-06-18` plus `2026-07-28` `mcp-method`/`mcp-name` routing headers and `_meta["io.modelcontextprotocol/protocolVersion"]`, `Mcp-Session-Id` with reset on re-initialize, HTTP `202`/`204`, incremental SSE framing across `\r\n\r\n`, `\r\n\r`, `\r\r`, and `\n\n`).
- Also multiplexes legacy SSE and extra child `stdio` MCP servers under collision-free `<server>__<tool>` names while forwarding `resources/*` and `prompts/*` to the primary T3 endpoint.
- Sends an HTTP `DELETE` session teardown when stdin closes, `Ctrl+C` fires, or the upstream endpoint changes.

## `agy-shim` Profile & MCP Injection

`install` copies the binary to `~/.jcode/bin/agy-shim` (`.exe` on Windows), and the proxy exports `JCODE_ANTIGRAVITY_CLI` to it unless overridden:

| Mode | Profile Flags & Env | MCP Stdio Proxying |
| --- | --- | --- |
| **T3 profile mode** | Passes `--gemini-dir <profile>` and `--app-data-dir antigravity-acp`, exports `GEMINI_HOME`, sets `AGY_ACP_FORCE_FILE_STORAGE=1` and `AGY_CLI_FORCE_FILE_TOKEN_STORAGE=1`, scrubs conflicting `REMOVED_ANTIGRAVITY_ENV_KEYS` (e.g. `GEMINI_API_KEY`, `GOOGLE_API_KEY`), passes `--login` without `--dangerously-skip-permissions` | Injects `t3-code`, `_meta.antigravity.eagerMcpServers: ["t3-code"]` (`agy >= 1.5.26`), and extra non-duplicate MCPs into `session/new`, `session/load`, `session/resume`, and `session/fork` |
| **Native `jcode` mode** | Skips `--gemini-dir`, `--app-data-dir`, `GEMINI_HOME`, and env scrubbing so `agy` uses native auth directly | **Still active** — injects `t3-code`, `eagerMcpServers`, and extra MCPs into `session/new`, `session/load`, `session/resume`, and `session/fork` |
| **`--help` / `--version`** | Sets `AGY_CLI_DISABLE_AUTO_UPDATE=true` with inherited stdio; no profile flags or proxying | Off |

## Catalog, Plan Tracking & Token Telemetry

- **Unified Catalog ([`src/acp/catalog.rs`](../src/acp/catalog.rs), [`src/core/model_names.rs`](../src/core/model_names.rs))**: aggregates J-Code routes across 55+ providers, groups Antigravity effort-suffixed slugs into shared `variants` (leaving `gpt-oss-*` standalone), encodes OpenRouter pinned routes as `openrouter:<model>@<pin>`, separates API-key vs. OAuth dual-auth providers (`anthropic-api`/`openai-api` vs. `claude-oauth`/`openai-oauth`), resolves display names across three layers (T3 caches -> `models.dev` 24h cache -> J-Code caches + token casing), keeps models uncapped on T3 `>= 0.1.18` (or bounds to `256` on T3 `<= 0.1.17`, `1024` with `--experiment` `limits` in patched `server.asar`), and invalidates via SHA-256 catalog fingerprint.
- **Opt-In T3 Runtime Patcher ([`src/core/asar.rs`](../src/core/asar.rs), [`src/core/sea.rs`](../src/core/sea.rs), [`src/core/t3_patch.rs`](../src/core/t3_patch.rs))**: pure-Rust Electron `.asar` and standalone Node SEA binary patcher that creates a `.t3jcode-bak` backup, applies pattern-based patches across monolithic `runtimeLayer-*.mjs` (`0.1.14`–`0.1.16`) or split-chunk `apps/server/dist/*.mjs` (`>= 0.1.17`) plus `ProviderModelPicker-*.js` / `ChatView-*.js` (`subagents`, `subproviders` + memo-safe model brand icons, `limits`, `mcp`, `quota`, per-workspace `snapshotForCwd` skills), rejects unsupported `< 0.1.14` runtimes, gates server hooks per instance (`--experiment` / `--no-experiment`) so non-experiment instances remain untouched, and injects `T3CODE_JCODE_PATCHED_CAPS` into spawned proxies. The `quota` patch attaches `ServerProvider.usageLimits` read from `~/.jcode/t3-quota.json` to matching experiment `acpRegistry` snapshots; the proxy refreshes that file at startup, on `/usage`, and at most every 2 minutes during prompts through [`src/core/quota.rs`](../src/core/quota.rs) (`jcode usage --no-update` only, cached Antigravity bars only).
- **Plan Updates ([`src/acp/plan.rs`](../src/acp/plan.rs))**: converts J-Code `todo` tool updates into T3 `plan_update` / `plan_removed` notifications with normalized required `priority` (`high`, `medium`, `low`).
- **Inline Tokens & Compaction ([`src/acp/tokens.rs`](../src/acp/tokens.rs))**: estimates `~N tok` on completed tools and reconciles exact `+N tok` / weighted `≈+N tok` deltas from `usage_update`, emits synthetic `compaction_update` events when `usage_update.used` drops by `>= 35%` from `>= 30k` tokens, and appends optional turn summary footers (`/tokens on|off`).

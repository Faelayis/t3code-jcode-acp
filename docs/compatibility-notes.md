# Compatibility Notes

Numbered reference notes for the [README Feature Comparison](../README.md#feature-comparison--compatibility) table (`[1]`–`[10]`).

For the full RPC, MCP tool, and architecture breakdown, see [Feature Compatibility](feature-compatibility.md).

## 1. ACP and Windows Setup

- **Standalone J-Code (`⚠️`)**: Uses raw `jcode acp` without T3 Code wiring or Windows `.cmd`/`.bat` shim rejection.
- **T3 + `t3code-jcode-acp` (`✅`)**: Full ACP lifecycle (`initialize`, `new`, `load`, `resume`, `fork`, `prompt`, `cancel`, `close`) plus direct `.exe` resolution on Windows (`PATHEXT` + T3-visible `PATH`).
- **Minimum versions**: **T3 Code** `>= 0.1.14`, **J-Code** `>= 1.4.0`, and optional **`agy`** `>= 1.5.22` — see [Version Compatibility Matrix](accounts-and-compatibility.md#compatibility).

## 2. T3 Tools and MCP Timeouts

- **T3 + `t3code-jcode-acp` (`✅`)**: Exposes T3 Code's built-in tools (PR, CI, Issues, Worktrees, Queue, Preview, HTML Visuals, and Mobile Devices) via `servers["t3-code"]` MCP.
- `t3code-jcode-acp install` writes `timeout_secs: 600` in `~/.jcode/mcp.json` (matching `MCP_BRIDGE_CALL_TIMEOUT_MS=600000`) so long-running tool calls do not hit J-Code's 30-second default MCP timeout (`MCP_BRIDGE_META_TIMEOUT_MS` defaults to `30000`; `0` = 24h).
- See [T3 Tools](feature-compatibility.md#t3-tools), [Preview](feature-compatibility.md#preview), and [Environment Variables](commands-and-config.md#environment-variables).

## 3. MCP Multiplexing

- **Standalone J-Code (`⚠️`)**: Requires manual server entries in `~/.jcode/mcp.json`.
- **T3 + `t3code-jcode-acp` (`✅`)**: Automatically multiplexes `t3-code`, T3 MCP Gateway `/mcp/up/<name>`, and extra Streamable HTTP/SSE/stdio servers via `mcp-bridge`, and injects MCP servers into Antigravity via `agy-shim`.
- See [MCP details](feature-compatibility.md#mcp).

## 4. UI Menus, Tasks, and Limits

- **T3 Built-in Drivers (`⚠️`)**: Model and reasoning effort only (no mid-thread provider or account switching); Tasks and token display vary by driver.
- **Standalone J-Code (`—`)**: TUI-only (no T3 Code web/desktop UI panels).
- **T3 + `t3code-jcode-acp` (`✅`)**: Adds the **J-Code** tab with live `Model`, `Provider`, `Account`, and `Reasoning Effort` menus (bounded to `256` models, `64` choices per option, and `16` descriptors; active model is always retained), interactive `elicitation/create` question cards (`ask_question`), `plan_update` Tasks UI, inline tool token badges + turn footers (`/tokens`), and `>= 35%` `compaction_update` sync.
- See [UI details](feature-compatibility.md#ui).

## 5. Providers, Pools, and ToS-Safe Antigravity

- **T3 Built-in Drivers (`❌`)**: Locked to one vendor/account per thread.
- **Standalone J-Code (`✅`)**: Supports 55+ providers, OAuth pools, and native `agy`.
- **T3 + `t3code-jcode-acp` (`✅`)**: Switch 55+ providers and saved Claude/OpenAI OAuth pools mid-thread in one context, plus strictly **manual-only** Antigravity profile switching with per-session account persistence (`~/.jcode/ag-session-accounts/`) and same-account `-32002` stale session recovery (no background quota polling, no pre-flight auto-switching, no 429 switch-and-retry loops; `switch-ag best` exits `1`; non-auth `-32000` errors remapped to prevent false re-login prompts).
- See [Antigravity Accounts & Manual Switching](accounts-and-compatibility.md#antigravity-accounts--manual-switching).

## 6. Commands, Skills, and Opt-Outs

- **T3 Built-in Drivers (`⚠️`)**: Slash command support varies by driver.
- **Standalone J-Code (`✅`)**: Native TUI slash commands.
- **T3 + `t3code-jcode-acp` (`✅`)**: 14 zero-token proxy commands, 6 forwarded J-Code commands, and `$skill` discovery across 8+ workspace/global/Skillshare roots.
- **Literal escape**: Prefix with a leading space (`" /cmd"`, `" $skill"`) to bypass proxy handling and send the text literally to the model.
- See [Commands, Skills & Configuration](commands-and-config.md).

## 7. Subagents and Swarm

- **T3 Built-in Drivers (`✅`)**: Supports T3 Code's multi-thread orchestrator.
- **Standalone J-Code (`✅`)**: Supports J-Code's in-harness `/swarm` only.
- **T3 + `t3code-jcode-acp` (`✅`)**: Supports **both** T3 Code's orchestrator (via `t3-code` MCP) and J-Code's native `/swarm`.
- See [Subagent details](feature-compatibility.md#subagent).

## 8. Isolated Daemon and Harness

- **Standalone J-Code (`✅`)**: Runs the J-Code Rust harness (`agentgrep`, KV cache monitor, `/compact`, `/memory`).
- **T3 + `t3code-jcode-acp` (`✅`)**: Spawns a private per-thread J-Code daemon with automatic cleanup on exit/close while keeping the full J-Code harness.
- **Shared daemon opt-out**: Set `T3CODE_JCODE_SHARED_DAEMON=1` (or `JCODE_SOCKET` / `--socket`) to reuse one shared daemon across threads.
- See [J-Code details](feature-compatibility.md#j-code).

## 9. Thinking Stream

- **Standalone J-Code (`⚠️`)**: Streams thinking blocks in TUI, but `jcode acp` does not emit `agent_thought_chunk` yet.
- **T3 + `t3code-jcode-acp` (`✅`)**: Enables `JCODE_ACP_PROFILE=extended` by default to translate J-Code `_jcode/server_event` (`reasoning_delta` → `agent_thought_chunk`, real `compaction`, `kv_cache_miss` footer warnings) across all providers while filtering raw status banners, and mirrors Antigravity live updates via `agy-shim`'s loopback sideband tap (set `JCODE_ACP_PROFILE=standard` to opt out).
- See [Thinking Stream](feature-compatibility.md#ui).

## 10. Sidebar Quota Panel

- **T3 Built-in Drivers (`✅`)**: T3 Code's built-in sidebar quota widget probes first-party built-in drivers only.
- **T3 + `t3code-jcode-acp` (`⚠️`)**: Use zero-token `/usage` (or `/usage all`) and `/ag --live` inside any thread instead.
- See [Sidebar Quota Panel](feature-compatibility.md#ui).

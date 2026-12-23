# Compatibility Notes

Numbered reference notes for the [README Feature Comparison](../README.md#feature-comparison--compatibility) table (`[1]`–`[10]`).

For the full RPC, MCP tool, and architecture breakdown, see [Feature Compatibility](feature-compatibility.md).

## 1. ACP and Windows Setup

| Setup | Status | Behavior & Details |
| --- | :---: | --- |
| **T3 Built-in Drivers** | ✅ | Native first-party integration managed directly by T3 Code. |
| **Standalone J-Code** | ⚠️ | Uses raw `jcode acp` without T3 Code wiring or Windows `.cmd`/`.bat` shim rejection. |
| **T3 + `t3code-jcode-acp`** | ✅ | Full ACP lifecycle (`initialize`, `new`, `load`, `resume`, `fork`, `prompt`, `cancel`, `close`) plus direct `.exe` resolution on Windows (`PATHEXT` + T3-visible `PATH`). |

- **Minimum versions**: **T3 Code** `>= 0.1.14`, **J-Code** `>= 1.4.0`, and optional **`agy`** `>= 1.5.22` — see [Version Compatibility Matrix](accounts-and-compatibility.md#compatibility).

## 2. T3 Tools and MCP Timeouts

| Setup | Status | Behavior & Details |
| --- | :---: | --- |
| **T3 Built-in Drivers** | ✅ | Direct access to T3 Code's built-in tools (PR, CI, Issues, Worktrees, Queue, Preview, HTML Visuals, Mobile Devices). |
| **Standalone J-Code** | ❌ | No T3 Code control plane or built-in T3 tools. |
| **T3 + `t3code-jcode-acp`** | ✅ | Exposes all T3 Code built-in tools via `servers["t3-code"]` MCP. `install` writes `timeout_secs: 600` in `~/.jcode/mcp.json` (matching `MCP_BRIDGE_CALL_TIMEOUT_MS=600000`) to avoid J-Code's 30s default timeout (`MCP_BRIDGE_META_TIMEOUT_MS=30000`; `0` = 24h). |

- See [T3 Tools](feature-compatibility.md#t3-tools), [Preview](feature-compatibility.md#preview), and [Environment Variables](commands-and-config.md#environment-variables).

## 3. MCP Multiplexing

| Provider / Setup | Status | Behavior & Details |
| --- | :---: | --- |
| **T3 Built-in Drivers** | ✅ | Managed directly by T3 Code's MCP gateway. |
| **Standalone J-Code** | ⚠️ | Requires manual server entries in `~/.jcode/mcp.json`. |
| **T3 + `t3code-jcode-acp` (J-Code Providers)** | ✅ | Automatically multiplexes `t3-code`, T3 MCP Gateway `/mcp/up/<name>`, and extra Streamable HTTP/SSE/stdio servers via `mcp-bridge`. With `--experiment` (`mcp`), patched `server.asar` also clears `deferMcpTools` filtering so all tools stay immediately available. |
| **T3 + `t3code-jcode-acp` (Antigravity)** | ✅ | `agy-shim` injects `t3-code` and non-duplicate extra MCP servers into `session/new`, `load`, `resume`, and `fork` in both T3 profile and native `jcode` account modes, and sets `_meta.antigravity.eagerMcpServers: ["t3-code"]` on `session/new` for `agy >= 1.5.26`. |

- See [MCP details](feature-compatibility.md#mcp).

## 4. UI Menus, Tasks, and Limits

| Provider / Setup | Status | Behavior & Details |
| --- | :---: | --- |
| **T3 Built-in Drivers** | ⚠️ | Model and reasoning effort only (no mid-thread provider or account switching); Tasks and token display vary by driver. |
| **Standalone J-Code** | — | TUI-only (no T3 Code web/desktop UI panels). |
| **T3 + `t3code-jcode-acp` (J-Code Providers)** | ✅ | Live `Model`, `Provider`, `Account`, and `Reasoning Effort` menus; synthetic `ask_question` interactive cards (`elicitation/create`); `plan_update` Tasks UI + live daemon `todos` push; inline tool token badges + turn footers (`/tokens`); real + `>= 35%` `compaction_update` sync. |
| **T3 + `t3code-jcode-acp` (Antigravity)** | ✅ | Same menus & token footers, plus native `elicitation/create` relay, `update_steps` / `plan_update` streaming, and live tool updates via `agy-shim` sideband. |

| **T3 + `t3code-jcode-acp` (`--experiment`)** | ✅ | Expands `acpRegistry` bounds to `1024` models / `256` choices / `32` descriptors (`limits`), groups models via structured `_meta.subProvider` -> `subProviders` (`subproviders`), and sets `reportsPerTurnPromptUsage` in patched `server.asar`. |

- **ACP protocol bounds**: unlimited models natively on T3 `>= 0.1.18`; `256` models on T3 `<= 0.1.17`, `64` choices per option, `16` descriptors by default (expanded to `1024` / `256` / `32` when `--experiment` `limits` is active in patched `server.asar`; active model always retained). See [UI details](feature-compatibility.md#ui).

## 5. Providers, Pools, and ToS-Safe Antigravity

| Provider / Setup | Status | Behavior & Details |
| --- | :---: | --- |
| **T3 Built-in Drivers** | ❌ | Locked to a single vendor/account per thread. |
| **Standalone J-Code** | ✅ | Supports 55+ providers, OAuth pools, and native `agy`. |
| **T3 + `t3code-jcode-acp` (Claude / OpenAI OAuth)** | ✅ | Surfaces saved accounts from `~/.jcode/auth.json` and `~/.jcode/openai-auth.json` in T3's `Account` menu; supports J-Code pool failover (`Auto` / `Default`) or pinned accounts mid-thread. |
| **T3 + `t3code-jcode-acp` (API & Other 55+ Providers)** | ✅ | Switch Anthropic, OpenAI, Gemini, DeepSeek, Kimi, Z.AI, Qwen, xAI, OpenRouter (pinned subproviders), Copilot, OpenCode, Ollama, etc. mid-thread in one context. |
| **T3 + `t3code-jcode-acp` (Antigravity)** | ✅ | Strictly **manual-only** switching (`/ag`, `Account` menu, `switch-ag`) with per-session persistence (`~/.jcode/ag-session-accounts/`) and single same-account `-32002` recovery. Zero background quota polling, zero pre-flight auto-switch, zero 429 retry-switch loops (`switch-ag best` exits `1`); non-auth `-32000` errors remapped. |

- See [Antigravity Accounts & Manual Switching](accounts-and-compatibility.md#antigravity-accounts--manual-switching).

## 6. Commands, Skills, and Opt-Outs

| Setup | Status | Behavior & Details |
| --- | :---: | --- |
| **T3 Built-in Drivers** | ⚠️ | Slash command and skill discovery support varies by driver. |
| **Standalone J-Code** | ✅ | Native TUI slash commands and `.jcode` / `.agents` skills. |
| **T3 + `t3code-jcode-acp`** | ✅ | 15 local proxy commands (`/usage`, `/provider`, `/tokens`, `/ag`, `/doctor`, `/experiments`, …), 6 forwarded J-Code commands (`/compact`, `/memory`, `/swarm`, …), and `$skill` discovery across 8+ workspace/global/Skillshare roots. |

- **Literal escape**: Prefix with a leading space (`" /cmd"`, `" $skill"`) to bypass proxy handling and send text literally to the model. See [Commands, Skills & Configuration](commands-and-config.md).

## 7. Subagents and Swarm

| Provider / Setup | T3 Subagents | Swarm UI | Behavior & Details |
| --- | :---: | :---: | --- |
| **T3 Built-in Drivers** | ✅ | ✅ | Native T3 multi-thread orchestration (`delegate_task`) plus native `subagent` worker cards and Swarm Overview Panel on the built-in Antigravity driver. |
| **Standalone J-Code** | ❌ | ✅ | No T3 thread orchestrator; supports J-Code's in-harness `/swarm` with native TUI status and plan views. |
| **T3 + `t3code-jcode-acp` (J-Code Providers)** | ✅ | ⚠️ | Full `delegate_task` child threads via `t3-code` MCP. In-harness `/swarm` runs normally and maps `swarm_plan`, `swarm_status`, and live daemon `todos` pushes into isolated Tasks checklist cards (workaround — no native T3 `subagent` cards). |
| **T3 + `t3code-jcode-acp` (Antigravity)** | ✅ | ⚠️ | Full `delegate_task` child threads via `t3-code` MCP. Native `/swarm` runs normally; `agy-shim` normalizes swarm tool card titles and reads `swarm/members.json` into an isolated `agy-swarm` checklist card (workaround — Swarm Overview Panel is built-in driver only unless `--experiment` is active). |
| **T3 + `t3code-jcode-acp` (`--experiment`)** | ✅ | ✅ | Patched `server.asar` enables `supportsSubagents`, `emitsSubagentLifecycle`, `extractSubagentUpdate` (`_meta["t3code.jcode/subagent"]`), `wakeOnDetachedRequest`, `enablePostSettleContinuation`, and `deferFinalizeForBackgroundWork` so J-Code & Antigravity swarm workers render native T3 subagent cards (with automatic `plan_update` fallback if unpatched). |

- See [Subagent details](feature-compatibility.md#subagent).

## 8. Isolated Daemon and Harness

| Setup | Status | Behavior & Details |
| --- | :---: | --- |
| **T3 Built-in Drivers** | ❌ | Uses each vendor's standalone CLI harness instead of J-Code. |
| **Standalone J-Code** | ✅ | Runs the J-Code Rust harness (`agentgrep`, KV cache monitor, `/compact`, `/memory`). |
| **T3 + `t3code-jcode-acp`** | ✅ | Spawns a private per-thread J-Code daemon (`--temporary-server --owner-pid`) with automatic process/socket cleanup on exit or close while keeping the full J-Code harness. |

- **Shared daemon opt-out**: Set `T3CODE_JCODE_SHARED_DAEMON=1` (or `JCODE_SOCKET` / `--socket`) to reuse one shared daemon across threads. See [J-Code details](feature-compatibility.md#j-code).

## 9. Thinking Stream

| Provider / Setup | Status | Behavior & Details |
| --- | :---: | --- |
| **T3 Built-in Drivers** | ✅ | Native thinking/reasoning stream rendered directly by T3 Code. |
| **Standalone J-Code** | ⚠️ | Streams thinking blocks in TUI, but raw `jcode acp` does not emit `agent_thought_chunk` by default. |
| **T3 + `t3code-jcode-acp` (J-Code Providers)** | ✅ | Enables `JCODE_ACP_PROFILE=extended` by default to translate `_jcode/server_event` (`reasoning_delta` → `agent_thought_chunk`, real `compaction`, `kv_cache_miss` footer warnings) across all providers while filtering raw status banners. |
| **T3 + `t3code-jcode-acp` (Antigravity)** | ✅ | Mirrors live `agy acp` thinking chunks, tool calls, plans, and usage updates via `agy-shim`'s loopback sideband tap. |

- **Opt-out**: Set `JCODE_ACP_PROFILE=standard` to disable extended server event forwarding. See [Thinking Stream](feature-compatibility.md#ui).

## 10. Sidebar Quota Panel

| Setup | Status | Behavior & Details |
| --- | :---: | --- |
| **T3 Built-in Drivers** | ✅ | Built-in sidebar quota widget probes first-party drivers directly. |
| **Standalone J-Code** | — | No T3 Code sidebar UI (use TUI usage commands). |
| **T3 + `t3code-jcode-acp`** | ⚠️ | Without experiments, T3 Code's sidebar quota widget does not probe custom `acpRegistry` providers: use `/usage` (`/usage all`) and `/ag --live` inside any thread. With `experiments quota` + a patched T3 runtime, J-Code OAuth/plan bars (`~/.jcode/t3-quota.json`) and live 0ms Antigravity account-scoped bars render directly in the sidebar `Usage limits` panel (never background-polls `agy`). API-key providers without percentage windows (e.g. OpenCode Go) remain available via `/usage` in-thread. |

- See [Sidebar Quota Panel](feature-compatibility.md#ui).

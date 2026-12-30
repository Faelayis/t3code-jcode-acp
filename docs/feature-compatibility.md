# Feature Compatibility (`T3 Code` × `J-Code`)

Detailed breakdown of how `t3code-jcode-acp` maps **T3 Code** features, tools, UI surfaces, MCP servers, subagents, preview panels, and **J-Code** harness capabilities.

For minimum supported versions and upstream breaking changes, see the [Version Compatibility Matrix](accounts-and-compatibility.md#compatibility) and [Compatibility Notes](compatibility-notes.md).

- **✅ Full** — Supported end-to-end with verified protocol translation or passthrough.
- **⚠️ Workaround** — Upstream host UI limitation with a local or CLI alternative.
- **❌ Not yet** — Waiting on upstream protocol/runtime support.

---

## T3 Code

### ACP Session Lifecycle — ✅ Full

The stdio ACP proxy ([`src/acp/proxy.rs`](../src/acp/proxy.rs)) implements T3 Code's custom local `acpRegistry` lifecycle against `jcode acp`:

- **Session setup & branching**: `initialize`, `session/new`, `session/load`, `session/resume`, and `session/fork` (tracking per-session workspace `cwd` and synchronizing MCP bridge state before forwarding).
- **Turn control**: `session/prompt`, `session/cancel`, and `session/close` (which prunes per-session state and shuts down the isolated daemon tree).
- **Live session configuration**: `session/set_config_option` (`model`, `provider`, `account`, `reasoning_effort`) plus legacy/direct `session/set_model` and `session/set_reasoning_effort`.
- **Error mapping**: Non-authentication JSON-RPC `-32000` errors (such as 429 quota or rate limits) are remapped to `-32602` / `-32603` so T3 Code does not pop up false re-login prompts.

### Host & Windows Setup — ✅ Full

- **Home resolution**: Honors `T3CODE_HOME` with `T3_HOME` fallback (`~/` expansion supported) and reads/writes JSONC `userdata/settings.json` safely without overwriting corrupt files.
- **Windows `.cmd` / `.bat` rejection**: T3 Code's `validateLocalExecutable` rejects batch shims (including npm `.cmd` wrappers). `t3code-jcode-acp install` checks `PATHEXT` and T3-visible `PATH` (excluding Cargo-only directories off `PATH`) and writes the direct `.exe` path into `settings.json` and `~/.jcode/mcp.json`.
- **Managed runtime compatibility**: Supports T3 Code's `>= 0.1.14` managed `agy` runtime, `antigravity/<sha256(instanceId)>` profile layout, and `acp-auth-*` / `acp-model-options-*` cache files.

---

## T3 Tools

All T3 Code built-in tools are exposed to J-Code through the `servers["t3-code"]` MCP entry managed by [`mcp-bridge`](architecture.md#mcp-bridge-multiplexer).

- **Long-running call timeout**: `t3code-jcode-acp install` writes `timeout_secs: 600` to `servers["t3-code"]` in `~/.jcode/mcp.json` (matching `MCP_BRIDGE_CALL_TIMEOUT_MS=600000`) so interactive prompts, CI log fetches, and device/preview actions do not hit J-Code's 30-second default MCP timeout.
- **Tool exposure filtering**: Preserves T3 Code's `t3-tool-exposure` HTTP header so T3 Code controls which tools are visible for the active runtime/interaction mode (or disables `deferMcpTools` filtering when `--experiment` `mcp` is active in patched `server.asar`).

| Group | Status | Exposed T3 MCP Tools |
| --- | --- | --- |
| **Git, PR, CI & Issues** | ✅ Full | `pull_request_read`, `pull_request_list`, `pull_request_create`, `pull_request_update`, `pull_request_respond`, `pull_request_review`, `pull_request_merge`, `link_pull_request(s)`, `unlink_pull_request(s)`, `list_thread_pull_requests`, `watch_pull_request`, `unwatch_pull_request`, `write_pull_request_guides`, `read_pull_request_guide`, `ci_logs`, `ci_rerun`, `list_issues`, `read_issue`, `create_issue`, `comment_on_issue`, `set_issue_state`, `link_issue`, `unlink_issue`, `list_thread_issues` |
| **Threads, Worktrees & Environments** | ✅ Full | `t3_thread_list`, `t3_thread_read`, `t3_thread_update`, `t3_thread_send`, `t3_thread_wait`, `t3_thread_interrupt`, `t3_thread_search`, `t3_thread_configure`, `t3_thread_transfer`, `t3_thread_organize`, `t3_thread_handoff`, `t3_worktree_status`, `t3_worktree_list`, `t3_worktree_handoff`, `t3_environment_links`, `t3_environment_link`, `t3_environment_unlink`, `t3_environment_read`, `t3_environment_preferences_update`, `t3_project_*`, `t3_mcp_servers_read`, `t3_theme_read`, `t3_theme_set` |
| **Interactive, Queue & Scheduling** | ✅ Full | `request_secret`, `send_to_user`, `t3_queue`, `t3_pending_request`, `t3_submit_output`, `t3_attachment_prepare_upload`, `t3_attachment_discard`, `t3_thread_send_attachments`, `list_scheduled_tasks`, `delete_scheduled_task`, `run_scheduled_task_now` |

---

## MCP

### Streamable HTTP & T3 MCP Gateway — ✅ Full

[`src/bridge/mcp_bridge.rs`](../src/bridge/mcp_bridge.rs) and [`src/bridge/mcp_state.rs`](../src/bridge/mcp_state.rs) translate T3 Code's session MCP servers into stdio JSON-RPC for J-Code:

- **Streamable HTTP**: Negotiates `MCP-Protocol-Version: 2025-06-18` plus `2026-07-28` routing headers (`mcp-method`, `mcp-name`, `_meta["io.modelcontextprotocol/protocolVersion"]`), tracks `Mcp-Session-Id` (resetting cached sessions on re-initialize), handles HTTP `202`/`204` responses, and parses incremental SSE frames across `\r\n\r\n`, `\r\n\r`, `\r\r`, and `\n\n`.
- **T3 MCP Gateway routing**: Detects `/mcp/up/<name>` gateway servers as `ExtraMcpServer::Http` entries without overwriting the primary `t3-code` endpoint (`t3_endpoint`).
- **Clean session teardown**: Sends HTTP `DELETE` to the upstream MCP session on stdin EOF, `Ctrl+C`, or when the upstream endpoint changes.

### Extra Server Multiplexing — ✅ Full

- **Transports**: Multiplexes Streamable HTTP, legacy SSE, and extra child `stdio` MCP servers configured in T3 Code into one stdio bridge.
- **Namespace isolation**: Prefixes extra server tools as `<server>__<tool>` to prevent name collisions with `t3-code` tools.
- **Resources & Prompts**: Forwards `resources/*` and `prompts/*` calls to the primary T3 endpoint.
- **Configurable timeouts**: Tune via `MCP_BRIDGE_META_TIMEOUT_MS` (default `30000`, `0` = 24h) and `MCP_BRIDGE_CALL_TIMEOUT_MS` (default `600000`, `0` = 24h).

### Antigravity MCP Injection — ✅ Full

[`src/bridge/agy_shim.rs`](../src/bridge/agy_shim.rs) wraps `agy` via `JCODE_ANTIGRAVITY_CLI` (`~/.jcode/bin/agy-shim`):

- Injects `t3-code`, `_meta.antigravity.eagerMcpServers: ["t3-code"]` (`agy >= 1.5.26`), and non-duplicate extra MCP servers into `session/new`, `session/load`, `session/resume`, and `session/fork` in **both** T3 profile mode and native `jcode` account mode.
- In T3 profile mode, also isolates `--gemini-dir`, `--app-data-dir antigravity-acp`, `GEMINI_HOME`, `AGY_ACP_FORCE_FILE_STORAGE=1`, and `AGY_CLI_FORCE_FILE_TOKEN_STORAGE=1`, scrubs `REMOVED_ANTIGRAVITY_ENV_KEYS`, and passes `--login` without `--dangerously-skip-permissions`.

---

## UI

### Model & Config Menus — ✅ Full

- Registers a dedicated **J-Code** provider tab in T3 Code (`providerInstances.jcode`).
- Exposes live `configOptions` selectors for **Model**, **Provider**, **Account**, and **Reasoning Effort** (`session/update` `config_option_update`).
- Enforces T3 Code's ACP protocol limits ([`src/acp/types.rs`](../src/acp/types.rs)) while always retaining the active model:
  - `T3_ACP_MAX_MODELS = 256` on T3 `<= 0.1.17` (`1024` with `--experiment` `limits` in patched `server.asar`; **unlimited natively on T3 `>= 0.1.18`**)
  - `T3_ACP_MAX_OPTION_CHOICES = 64` (`256` with `--experiment` `limits`)
  - `T3_ACP_MAX_OPTION_DESCRIPTORS = 16` (`32` with `--experiment` `limits`)
  - `T3_ACP_MAX_ID_LENGTH = 128`, `T3_ACP_MAX_NAME_LENGTH = 160`, `T3_ACP_MAX_OPTION_ID_LENGTH = 256`, `T3_ACP_MAX_DESCRIPTION_LENGTH = 1024`
- **Structured `subProviders` & Model Brand Icons (`--experiment` `subproviders`)**: Emits `_meta.subProvider` on models, groups them under `subProviders`, and renders matching brand icons in both `ModelListRow` and the composer trigger when patched `server.asar` advertises `subproviders` via `T3CODE_JCODE_PATCHED_CAPS`.

### Tasks, Inline Tokens & Compaction — ✅ Full

- **Tasks & Swarm checklists (`plan_update`)**: [`src/acp/plan.rs`](../src/acp/plan.rs) maps J-Code `todo` tool calls and live daemon `todos` push snapshots (`ServerEvent::Todos`), J-Code `swarm_plan` / `swarm_status`, and Antigravity on-disk `swarm/members.json` rosters into isolated T3 `plan_update` / `plan_removed` slots (`todo`, `swarm:<id>`, `jcode-swarm-members`, `agy-swarm`) with normalized `priority` (`high`, `medium`, `low`) so swarm cards never clobber the session's `todo` checklist.
- **Inline tool token badges**: [`src/acp/tokens.rs`](../src/acp/tokens.rs) attaches estimated `~N tok` badges to completed tool calls and reconciles exact `+N tok` (single tool) or character-weighted `≈+N tok` (concurrent batch) deltas from `usage_update`.
- **Turn usage footer**: Controlled via `/tokens on|off|status|preview|<style>` (persisted in `~/.jcode/tokens-config.json`, enabled by default).
- **Compaction UI sync**: Emits synthetic `compaction_update` notifications when `usage_update.used` drops by `>= 35%` from `>= 30k` tokens so T3 Code's timeline reflects context compaction.

### Command & Skill Palette — ✅ Full

- Emits normalized `available_commands_update` lists so T3 Code's slash-command and skill autocomplete stays in sync with proxy commands, forwarded J-Code commands, and discovered `$skill` entries (auto-syncs on session setup and prompt changes; `/reload` forces a manual rescan). With `--experiment` and patched `server.asar`, `snapshotForCwd` scopes project-local skills per workspace `cwd` (immediate on project open, zero cross-project leakage).

### Interactive Question Cards (`elicitation/create`) — ✅ Full

- [`src/bridge/elicitation.rs`](../src/bridge/elicitation.rs) runs an authenticated local IPC relay (Unix domain socket on Unix, loopback TCP on Windows) so agents can render T3 Code's native interactive question cards (single-select with `Other`, multi-select, free-text, and cancel handling):
  - **Antigravity**: `agy-shim` advertises `clientCapabilities.elicitation.form` to `agy acp`, intercepts native `elicitation/create` requests, normalizes `title`/`description` for T3's form parser, and relays answers back to `agy acp`.
  - **Other J-Code providers**: `mcp-bridge` exposes a synthetic `ask_question` tool inside `t3-code` MCP whenever T3 Code advertises form elicitation support.

### Thinking Stream — ✅ Full

- **All J-Code providers**: Sets `JCODE_ACP_PROFILE=extended` by default (opt out with `JCODE_ACP_PROFILE=standard`) and translates `_jcode/server_event` (`reasoning_delta` → `agent_thought_chunk`, real `compaction` → `compaction_update`, `kv_cache_miss` → footer warning) while suppressing raw `[Jcode ...]` text banners.
- **Antigravity (isolated mode)**: `agy-shim` mirrors `agy acp` `session/update` notifications (thinking chunks, tool calls, plans, usage updates) and `session/prompt` `result.usage` over a per-instance IPC sideband tap (Unix domain socket on Unix, loopback TCP on Windows) so T3 Code renders live thinking, tool cards, and turn token footers (with cache hit `%`).
- Selecting `Reasoning Effort` in T3 Code's menu always forwards the requested reasoning level to the underlying model.

### Sidebar Quota Panel — ⚠️ Workaround (✅ with `experiments quota`)

- T3 Code's built-in sidebar quota widget only probes first-party built-in drivers (`Claude Code`, `Codex`, `Antigravity`, etc.), not custom `acpRegistry` providers. Enable the `quota` experiment (`t3code-jcode-acp experiments enable quota` then `apply`, or `--experiment` in T3 Arguments) and patch `server.asar` once to render J-Code and cached Antigravity bars directly in the sidebar `/usage` panel from `~/.jcode/t3-quota.json` (the proxy refreshes it at startup, on `/usage`, and at most every 2 minutes during prompts using `jcode usage --no-update` only, never `agy`; bars update on the next provider refresh or the panel's Refresh action, and a missing/empty cache never clears them).
- **Workarounds**:
  - Run `/usage` or `/usage all` in any thread for live provider quota limits.
  - Run `/ag --live` in-thread or `t3code-jcode-acp switch-ag limits` in a terminal for parallel live `agy usage --json` quota probes.

---

## AI

### Multi-Provider Catalog — ✅ Full

- Aggregates **55+ providers** configured in J-Code behind a single T3 Code thread (switch providers and models mid-thread while keeping context).
- Resolves display names across three layers: T3 caches -> 24h `models.dev` cache -> J-Code caches + smart token casing.
- Splits dual-auth providers cleanly (`anthropic-api` / `openai-api` vs. `claude-oauth` / `openai-oauth`), groups Antigravity effort-suffixed slugs into shared `variants` (keeping `gpt-oss-*` standalone), and supports OpenRouter pinned routes (`openrouter:<model>@<pin>`).
- Uses a SHA-256 catalog fingerprint to detect auth or config changes automatically; configurable via `t3code-jcode-acp config` (`~/.jcode/acp-config.json`).

### Multi-Account Routing — ✅ Full

- **Claude & OpenAI OAuth pools**: Surfaces saved accounts from `~/.jcode/auth.json` (`anthropic_accounts`) and `~/.jcode/openai-auth.json` (`openai_accounts`) in T3 Code's `Account` selector. Picking a named account routes via `<provider>@<label>:<model>`; picking `Auto` or `Default` follows J-Code's pool failover settings (`JCODE_CROSS_PROVIDER_FAILOVER`, `JCODE_SAME_PROVIDER_ACCOUNT_FAILOVER`, `account-pool.json`).
- **Antigravity profiles (ToS-safe manual-only)**: Discovers T3 isolated profiles plus native J-Code credentials. Switching is strictly manual (`/ag`, T3 `Account` menu, or `switch-ag`) with zero background quota polling, zero pre-flight auto-switching, and zero 429 switch-and-retry loops (`switch-ag best` intentionally exits with code `1`). Per-session accounts persist under `~/.jcode/ag-session-accounts/` so cold `session/load` restores the thread's original profile, and stale `-32002` session mappings recover with a single same-account retry. See [Antigravity Accounts & Manual Switching](accounts-and-compatibility.md#antigravity-accounts--manual-switching).

### Slash Commands & `$skill` — ✅ Full

- **14 local proxy commands** (+ `/experiments` when experiments are enabled): `/ag`, `/usage`, `/provider`, `/tokens`, `/skills`, `/status`, `/version`, `/help`, `/clear`, `/reload`, `/doctor`, `/mcp`, `/auth`, `/close`.
- **6 forwarded J-Code commands**: `/compact`, `/memory`, `/swarm`, `/model`, `/models`, `/effort`.
- **Leading-space escape**: Prefix with a space (`" /status"`, `" $brainstorming"`) to pass the text literally to the model.
- **`$skill` discovery**: Scans 8 workspace roots (`.jcode/skills`, `.agents/skills`, `.claude/skills`, `.claude/commands`, `.codex/skills`, `.gemini/skills`, `.cursor/skills`, `.opencode/skills`), 4 global roots, and Skillshare directories, with lenient multiline YAML frontmatter parsing. See [Commands, Skills & Configuration](commands-and-config.md).

---

## Subagent

### T3 Orchestration — ✅ Full

- Full passthrough of T3 Code's multi-thread and cross-provider orchestration tools via `t3-code` MCP: `orchestrator_capabilities`, `delegate_task`, `task_status`, `task_cancel`, `create_threads`, `t3_thread_send`/`wait`/`read`/`interrupt`, and `t3_workflow_stop`.
- Works across linked remote environments (`t3_environment_links`) and worktree strategies managed by T3 Code.

### J-Code & Antigravity Native Swarm — ⚠️ Workaround (✅ Full with `--experiment`)

- **Execution**: Supports J-Code's in-harness `/swarm` (inside the thread's J-Code daemon) and Antigravity native `/swarm` (`agy acp`), independent of T3 Code's thread orchestrator.
- **Default UI workaround**: Without `--experiment`, T3 Code's native `subagent` worker cards and Swarm Overview Panel are restricted to first-party built-in drivers (`antigravity`), not custom `acpRegistry` providers. Instead, `t3code-jcode-acp` maps J-Code `swarm_plan`/`swarm_status` (plus live daemon `todos` push sync) and Antigravity's on-disk `swarm/members.json` roster into isolated T3 Tasks checklist cards (`plan_update`) and normalizes Antigravity swarm tool card titles (`Set swarm title`, `Add swarm worker @name`, `Read swarm board`, `Post to swarm board`, `Stop swarm worker @name`, etc.). For full native child-thread UI without patching, use `delegate_task` above.
- **Full native mode (`--experiment` `subagents`)**: When `server.asar` is patched and the live T3 server advertises `subagents` in `T3CODE_JCODE_PATCHED_CAPS`, `t3code-jcode-acp` annotates subagent tools and swarm events with `_meta["t3code.jcode/subagent"]` (`extractSubagentUpdate`, `supportsSubagents`, `emitsSubagentLifecycle`, `wakeOnDetachedRequest`, `enablePostSettleContinuation`, `deferFinalizeForBackgroundWork`) to render native T3 subagent cards directly.

---

## J-Code

### Per-Thread Daemon Isolation — ✅ Full

- Spawns a dedicated `jcode serve --temporary-server --owner-pid <pid>` daemon (`JCODE_TEMP_SERVER=1`, `JCODE_SERVER_OWNER_PID`) with unique per-thread temp paths (`t3code-jcode-acp-*.sock`, `t3code-jcode-bridge-*.json`, `t3code-jcode-ag-*.json`).
- Automatically cleans up child process trees, sockets, lock/debug/metadata siblings, and state JSONs on `session/close`, stdin EOF, child exit, `Ctrl+C`, or Unix `SIGTERM`.
- **Opt-out**: Set `T3CODE_JCODE_SHARED_DAEMON=1` (or `JCODE_SOCKET` / `--socket`) to reuse one shared daemon across threads.

### Harness Optimizations — ✅ Full

- Retains J-Code's Rust harness features inside T3 Code: structure-aware `agentgrep`, built-in KV/prompt cache monitor, `/compact`, `/memory`, and `/close` (terminates the idle J-Code process tree to reclaim RAM and resumes automatically on the next prompt).

---

## Preview

All T3 Code preview and device surfaces work out of the box via the `t3-code` MCP server (with the 600s bridge timeout preventing premature cancellation during browser waits or simulator boots):

| Surface | Status | Exposed T3 MCP Tools |
| --- | --- | --- |
| **Browser Preview** | ✅ Full | `preview_status`, `preview_open`, `preview_navigate`, `preview_snapshot`, `preview_act`, `preview_evaluate`, `preview_wait_for`, `preview_resize`, `preview_set_appearance`, `preview_dialog`, `preview_recording_start`, `preview_recording_stop`, `t3_preview_list`, `t3_preview_close` |
| **HTML Visuals** | ✅ Full | `html_preview`, `html_render` |
| **Mobile Devices (iOS Simulator / Android Emulator)** | ✅ Full | `device_list`, `device_open`, `device_close`, `device_screenshot` |

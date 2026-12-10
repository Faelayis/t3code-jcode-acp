# Commands, Skills & Configuration

## CLI Subcommands

| Command | Description |
| --- | --- |
| `t3code-jcode-acp` | Run ACP stdio proxy (default entrypoint invoked by T3 Code). |
| `install` / `setup` | Wire `providerInstances.jcode` in T3 Code `userdata/settings.json`, `servers["t3-code"]` in `~/.jcode/mcp.json`, install `agy-shim`, clear caches, and prime `models.dev`. |
| `uninstall` / `remove` | Remove T3 provider wiring (global and `projectSettingsOverrides`), `servers["t3-code"]`, `agy-shim`, `.old.*` backups, and caches. |
| `config` | Manage `~/.jcode/acp-config.json` provider filters, ordering, and `models.dev` sync. |
| `experiments` | Inspect/toggle opt-in T3 experiment flags and apply/revert `server.asar` patches (`server.asar.t3jcode-bak` backup). |
| `quota-snapshot` | Print T3 `ServerProviderUsageLimits` JSON and refresh `~/.jcode/t3-quota.json` (the `quota` experiment's sidebar `/usage` source; never probes `agy`). |
| `update` / `upgrade` | Self-update standalone binaries from GitHub Releases (`.sha256` verified) and re-run `install`; for package-manager installs (`npm`, `bun`, `pnpm`, `yarn`, `volta`, `mise`, `cargo`), prints the native upgrade command unless `--self` is passed. |
| `clear` / `clear-cache` | Delete the 5 managed J-Code / T3 Code model, auth, and `models.dev` caches. |
| `doctor` | Print diagnostics for binary path, install method, T3 `PATH` visibility, `settings.json`, `JCODE_BIN`, `AGY_BIN`, `AGY_SHIM`, experiments/`server.asar` state, accounts, and caches. |
| `switch-ag` | Manually list, inspect live/cached quota, or switch Antigravity accounts. |
| `mcp-bridge` | Run the HTTP/SSE -> stdio MCP multiplexer directly. |
| `agy-shim` | Run the isolated `agy` CLI shim directly. |
| `--version` / `-v`, `--help` / `-h` | Print version or CLI usage. |

### Command Flags

- **`install` / `setup`**:
  - `--models-dev` / `--no-models-dev` — enable or disable `models.dev` background name sync
  - `--experiment[=<spec>]` / `--no-experiment` — enable/persist `--experiment` in `providerInstances.jcode.config.commandArgs`, update `acp-config.json`, and apply (or revert) `server.asar` patch
  - `--restart` (`-y`) / `--no-restart` — restart T3 Code (or skip prompt) when `server.asar` changes
  - `--use-binary-path` / `--use-runtime-path` — write the explicit executable path instead of bare `t3code-jcode-acp`
  - `--quiet` / `-q` — suppress output
- **`uninstall` / `remove`**:
  - `--purge` — also delete wrapper config/state files (`acp-config.json`, `tokens-config.json`, `ag-active.json`, `t3-mcp-bridge.json`; keeps user OAuth tokens)
  - `--dry-run` — preview removals without modifying files
  - `--quiet` / `-q`, `--help` / `-h`
- **`config`**:
  - `show` / `list` / `status` (default)
  - `enable <provider>` / `disable <provider>`
  - `only <id1,id2,...>` — set exact allowlist and clear `disabledProviders`
  - `order <id1,id2,...>` — set provider priority order (omit IDs to reset to built-in default order)
  - `models-dev <on|off|refresh>`
  - `reset`
- **`experiments`**:
  - `status` / `show` / `list` (default) — print active flags, live `T3CODE_JCODE_PATCHED_CAPS`, and `server.asar` patch status
  - `enable <all|subagents|subproviders|limits|mcp|quota|autopatch>` — persist flags in `acp-config.json`
  - `disable <all|subagents|subproviders|limits|mcp|quota|autopatch>` — disable flags in `acp-config.json`
  - `apply [--all] [--t3-resources-dir <dir>] [--restart|--no-restart] [--dry-run]` — patch T3 Code's `server.asar` (creates `server.asar.t3jcode-bak`; prompts `[y/N]` to restart T3 Code on TTY)
  - `revert [--t3-resources-dir <dir>] [--restart|--no-restart] [--dry-run]` — restore clean `server.asar` from backup (skips stale backups when `server.asar` is already unpatched)
  - `restart [--apply] [--t3-resources-dir <dir>]` — restart T3 Code (optionally applying `server.asar` patch while stopped)
  - `set-t3-dir <dir>` / `clear-t3-dir` — override or clear custom T3 `resources/` directory
  - `reset [--restart|--no-restart]` — reset all experiment flags to `false` and revert any `server.asar` patch
- **`update` / `upgrade`**:
  - `--check` / `--dry-run` — check latest GitHub Release without installing
  - `--beta` / `--pre` / `--prerelease` — include beta/prerelease GitHub Releases (default: stable only)
  - `--force` / `-f` — reinstall even if already up to date
  - `--self` / `--force-binary` — overwrite package-manager-managed binary directly
  - `--no-setup` — skip running `t3code-jcode-acp install` after update
  - `--tag=<vX.Y.Z>` / `--version=<X.Y.Z>` — install a specific release tag
  - `--help` / `-h`
- **`switch-ag`**:
  - `list` / `status` (default), `limits` / `usage`, `jcode` / `native`, `sync`, `<alias|email|number>`
  - `--live` / `-f` — run parallel live `agy usage --json` probes
  - `--cache` — read cached T3 usage limits only
  - `--restart` / `-r` — stop shared `jcode` daemon (`jcode server stop --no-update`) after switching

## In-Thread Slash Commands

### Local Proxy Commands

Answered directly by the ACP proxy without starting a model turn:

- `/ag [list | --live | <alias|email|number|jcode> | sync]` — list or switch Antigravity account
- `/usage [all | <provider>]` — show live provider quota limits
- `/provider [list | enable <id> | disable <id> | only <ids> | reset]` — inspect or configure exposed providers
- `/experiments [status | enable <flag|all> | disable <flag|all>]` — inspect or toggle opt-in T3 experiment flags (run `t3code-jcode-acp experiments apply` in a terminal if `server.asar` is locked)
- `/tokens [on | off | status | preview | context | delta | minimal | billing | legacy]` — toggle the per-turn token footer, preview every style, or pick one (`~/.jcode/tokens-config.json`)
- `/skills [project | all | <filter>]` — list discovered project and global skills
- `/status` — show active session, model, effort, account, and skills count
- `/version` — show `t3code-jcode-acp` and `jcode` versions
- `/help` — list slash commands and `$skill` usage
- `/clear [models | cache]` — clear model/account caches and reload
- `/reload` — rescan skills and refresh T3 Code commands
- `/doctor` — run auth and provider diagnostics
- `/mcp` — list configured J-Code MCP servers
- `/auth` — show J-Code authentication status across providers
- `/close` — close the current J-Code ACP process tree to free RAM (resumes on next message)

### Forwarded J-Code Commands

- `/compact`, `/memory [search <query> | list | save <note>]`, `/swarm [status | <task>]`, `/model`, `/models`, `/effort`

Prefix any slash command or `$skill` with a leading space (`" /status"`, `" $brainstorming"`) to send it literally to the model without interception.

## `$skill` Discovery

Skills are scanned in precedence order (project overrides global):

1. **Workspace roots**: `.jcode/skills`, `.agents/skills`, `.claude/skills`, `.claude/commands`, `.codex/skills`, `.gemini/skills`, `.cursor/skills`, `.opencode/skills`
2. **Global roots**: `~/.jcode/skills`, `~/.agents/skills`, `~/.claude/skills`, `~/.claude/commands`
3. **Skillshare**: `%APPDATA%\skillshare\skills` (Windows), `~/.config/skillshare/skills` and `~/.local/share/skillshare/skills` (POSIX)

Lenient YAML frontmatter (including multiline `|` descriptions) is parsed, and `$<skill>` mentions in prompts are expanded automatically.

## Config File (`~/.jcode/acp-config.json`)

```json
{
  "enabledProviders": [],
  "disabledProviders": [],
  "providerOrder": [],
  "modelsDevSync": true,
  "experiments": {
    "enabled": false,
    "subagents": false,
    "subProviders": false,
    "acpLimits": false,
    "mcpExposure": false,
    "quota": false,
    "autoPatch": false
  }
}
```

- `enabledProviders`: optional allowlist (empty = all authenticated providers)
- `disabledProviders`: denylist applied after `enabledProviders`
- `providerOrder`: preferred provider order ahead of built-in defaults
- `modelsDevSync`: toggle background 24h `models.dev` name refresh
- `experiments`: opt-in T3 integration flags (all `false` by default; `t3ResourcesDir` optional override for custom T3 `resources/` path). `quota` injects `~/.jcode/t3-quota.json` windows into the patched sidebar `/usage` panel; the proxy refreshes it at startup, on `/usage`, and at most every 2 minutes during prompts (`jcode usage --no-update` only, no `agy` probes).

## Environment Variables

All `T3CODE_JCODE_*` variables fall back to their legacy `JCODE_*` names when unset.

| Variable | Legacy Fallback | Purpose |
| --- | --- | --- |
| `T3CODE_JCODE_SHARED_DAEMON=1` | `JCODE_SHARED_DAEMON=1` | Share one global `jcode serve` daemon instead of per-thread isolation. |
| `T3CODE_JCODE_BRIDGE_STATE_PATH` | `JCODE_T3_BRIDGE_STATE_PATH` | Override MCP bridge state JSON path. |
| `T3CODE_JCODE_AG_STATE_PATH` | `JCODE_AG_STATE_PATH` | Override per-thread Antigravity account state JSON path. |
| `T3CODE_JCODE_AG_PROFILE_HASH` | `JCODE_AG_PROFILE_HASH` | Force a specific T3 Antigravity profile hash. |
| `T3CODE_JCODE_MODELS_DEV_OFFLINE=1` | `JCODE_MODELS_DEV_OFFLINE=1` | Disable background `models.dev` refresh. |
| `T3CODE_JCODE_MODELS_DEV_URL` | `JCODE_MODELS_DEV_URL` | Override `models.dev` JSON endpoint URL. |
| `T3CODE_JCODE_CATALOG_CACHE_TTL_MS` | `JCODE_CATALOG_CACHE_TTL_MS` | Catalog cache TTL in ms (default `600000`, floor `30000`). |
| `T3CODE_JCODE_RELEASE_API_URL` | `JCODE_RELEASE_API_URL` | Override GitHub Releases API base URL for `update`. |
| `T3CODE_JCODE_UPDATE_TARGET` | `JCODE_UPDATE_TARGET` | Override binary path replaced by `update`. |
| `T3CODE_HOME` | `T3_HOME` | Override `~/.t3` directory (supports `~/` expansion). |
| `JCODE_HOME` | — | Override `~/.jcode` directory (supports `~/` expansion). |
| `JCODE_BIN` / `AGY_BIN` | — | Override `jcode` or `agy` executable path. |
| `JCODE_ANTIGRAVITY_CLI` | — | Override `agy-shim` path passed to `jcode`. |
| `JCODE_SOCKET` | — | Connect to a specific `jcode` daemon socket (disables per-thread daemon isolation). |
| `JCODE_DISABLE_CLAUDE_MCP` | — | Disable importing Claude MCP config inside J-Code. |
| `MCP_BRIDGE_META_TIMEOUT_MS` | — | `mcp-bridge` metadata/lifecycle RPC timeout in ms (default `30000`; `0` = 24h). |
| `MCP_BRIDGE_CALL_TIMEOUT_MS` | — | `mcp-bridge` tool call timeout in ms (default `600000`; `0` = 24h). |
| `T3CODE_JCODE_NO_SETUP=1` | — | Skip automatic `t3code-jcode-acp install` in `install.sh` / `install.ps1`. |
| `T3CODE_JCODE_PURGE=1` | — | Pass `--purge` automatically in `uninstall.sh` / `uninstall.ps1`. |
| `T3CODE_JCODE_DRY_RUN=1` | — | Pass `--dry-run` automatically in `uninstall.sh` / `uninstall.ps1`. |
| `T3CODE_JCODE_EXPERIMENTS` | `JCODE_EXPERIMENTS` | Comma-separated experiment override (`all`, `off`, `subagents,subproviders,limits,mcp,autopatch`). |
| `T3CODE_RESOURCES_DIR` | — | Override T3 Code `resources/` directory containing `server.asar`. |
| `T3CODE_JCODE_PATCHED_CAPS` | — | Set automatically by patched T3 `server.asar` when spawning `t3code-jcode-acp` so the proxy only activates patched features when the live T3 server supports them. |
| `T3CODE_JCODE_REQUIRE_REFS=1` | — | Fail `refs_compatibility` tests if `refs/` submodules are missing. |

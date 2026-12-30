# Accounts, Compatibility & Troubleshooting

## Antigravity Accounts & Manual Switching

### Profile Discovery & Resolution Order

T3 Code stores isolated Antigravity profiles under `<t3_dir>/userdata/providers/antigravity/<sha256(instanceId)>/antigravity-acp/`. Native J-Code credentials live in `~/.gemini/antigravity-cli/antigravity-oauth-token` and `~/.jcode/antigravity_oauth.json`.

`agy-shim` and `switch-ag` resolve the active Antigravity mode in this order:

1. `T3CODE_JCODE_AG_PROFILE_HASH` (`JCODE_AG_PROFILE_HASH`) env override
2. Per-thread state file (`T3CODE_JCODE_AG_STATE_PATH` / `JCODE_AG_STATE_PATH`) — setting `"mode": "jcode"` skips T3 profile isolation
3. Global `~/.jcode/ag-active.json`
4. Email match between `~/.jcode/antigravity_oauth.json` and a T3 profile
5. First discovered T3 profile (or native `jcode` mode if none exist)

### Manual-Only Policy (ToS-Safe)

Account switching is **strictly manual**:

- No background quota polling, no pre-flight auto-switching, and no automatic 429 retry-and-switch loops.
- `t3code-jcode-acp switch-ag best` intentionally exits with status code `1`.
- Non-auth `-32000` errors (including 429 quota/rate limits) are remapped to `-32602`/`-32603` so T3 Code does not trigger bogus re-login dialogs.

Pick accounts manually via T3 Code's `Account` menu, `/ag <alias|email|number|jcode>`, or `switch-ag`:

```sh
t3code-jcode-acp switch-ag list
t3code-jcode-acp switch-ag limits          # parallel live `agy usage --json` probe
t3code-jcode-acp switch-ag limits --cache  # read cached T3 usage limits only
t3code-jcode-acp switch-ag 1 --restart     # switch to account #1 and stop shared daemon
```

## J-Code OAuth Multi-Account Menus

For `claude-oauth` and `openai-oauth` models, the proxy exposes J-Code's saved accounts from `~/.jcode/auth.json` (`anthropic_accounts`) and `~/.jcode/openai-auth.json` (`openai_accounts`) in T3 Code's `Account` submenu:

- Picking a named account sends `<provider>@<label>:<model>` to J-Code (`MultiProvider::set_model`).
- Picking `Auto` or `Default` matches J-Code's pool failover settings (`JCODE_CROSS_PROVIDER_FAILOVER`, `JCODE_SAME_PROVIDER_ACCOUNT_FAILOVER`, `account-pool.json`).

## Compatibility

Major upstream milestones and breaking changes:

| Component | Supported | Tested | Breaking Changes / Notes |
| --- | --- | --- | --- |
| **`t3code-jcode-acp`** | `0.1.x+` (Rust) | `0.6.0` | Replaces legacy TS `@faelayis/jcode-t3code-acp` (`0.1.x–0.4.x`, needed Bun `>=1.2` / Node `>=22.5`). Zero runtime deps; manual-only Antigravity switching; version-gated upstream compatibility (`src/core/compat/`). |
| **T3 Code** | `>= 0.1.14` | `v0.1.18` *(verified against `refs/t3code/v0.1.14`, `v0.1.15`, `v0.1.16`, `v0.1.17`, `v0.1.18`, `main`)* | `0.1.14+` introduced custom local `acpRegistry`, `T3CODE_HOME` (`T3_HOME` fallback), managed `agy` runtime, Windows `.cmd`/`.bat` rejection, MCP Gateway (`/mcp/up/<name>`), Streamable HTTP MCP `2025-06-18` + `DELETE`, JSONC `settings.json`, `acp-auth-*` caches, `session/resume`/`session/fork`, and `antigravity/<hash>` profiles. `0.1.17+` added split-chunk `server.asar`, MCP `2026-07-28` routing headers, and `agy >= 1.5.26` `eagerMcpServers`; `0.1.18+` removed the 256-model cap natively and hardened MCP re-initialize session generation guards. `< 0.1.14` unsupported. |
| **J-Code (`jcode`)** | `>= 1.4.0` | `v1.12.0` *(verified against `refs/jcode/v1.4.0`, `v1.5.0`, `v1.6.1`, `v1.11.8`, `v1.12.0`, `master`)* | **`1.4.0` breaking change:** Antigravity switched from `antigravity_oauth.json` to `agy acp` (`JCODE_ANTIGRAVITY_CLI` / `agy-shim`) + ACP images/recovery. `1.5.0+` expanded the provider catalog; `1.6.1+` added native ACP subagents, notices, tool images, and daemon restart reattach; `1.11.8+` normalized ACP turn usage. `<= 1.3.x` breaks `agy-shim` isolation. |
| **Antigravity (`agy`)** | `>= 1.5.22` *(optional)* | `1.6.6` | Required only for Antigravity models (`agy acp`, `--gemini-dir` isolation, `agy usage --json` live quota). `1.5.26+` lazy-loads client MCPs unless `_meta.antigravity.eagerMcpServers` is sent (`agy-shim` injects `["t3-code"]` automatically on `session/new|load|resume|fork`). |

## Caches & Troubleshooting

### Run Diagnostics or Clear Caches

```sh
t3code-jcode-acp doctor
t3code-jcode-acp clear
```

`clear` removes all 5 managed cache files:

1. `~/.jcode/acp-model-catalog-cache.json`
2. `~/.t3/caches/jcode.json`
3. `~/.t3/caches/acp-model-options-<hash>.json`
4. `~/.t3/caches/acp-auth-<hash>.json`
5. `~/.jcode/models-dev-names-cache.json`

### Common Issues

- **Windows `.cmd` / `.bat` shim rejected by T3 Code**: T3 Code's `validateLocalExecutable` rejects Windows batch shims (including npm `.cmd` wrappers). `t3code-jcode-acp install` detects this automatically via strict `PATHEXT` + T3-visible `PATH` probing and writes the explicit `.exe` path into `settings.json` and `mcp.json`. Run `t3code-jcode-acp install --use-binary-path` if you move binaries.
- **Corrupt JSONC in `settings.json` or `mcp.json`**: `install` aborts without overwriting if an existing config file fails lenient JSONC parsing. Fix the syntax error and re-run `t3code-jcode-acp install`.
- **Stale models or missing new providers**: Run `/clear` in a thread (or `t3code-jcode-acp clear` in a terminal), then refresh J-Code in T3 Settings or open a new thread.

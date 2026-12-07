# Documentation

Guides and reference documentation for `t3code-jcode-acp`.

| Document | Contents |
| --- | --- |
| [Feature Compatibility](feature-compatibility.md) | Full T3 Code × J-Code breakdown across ACP lifecycle, T3 tools, MCP, UI, AI, subagents, J-Code harness, and Preview |
| [Compatibility Notes](compatibility-notes.md) | Minimum versions, MCP timeouts, UI protocol bounds, ToS-safe Antigravity policy, and opt-outs |
| [Architecture](architecture.md) | Multi-call binary dispatch, per-thread daemon isolation, `mcp-bridge`, `agy-shim`, and model catalog translation |
| [Commands, Skills & Configuration](commands-and-config.md) | CLI commands/flags, in-thread slash commands, `$skill` discovery, `~/.jcode/acp-config.json`, and environment variables |
| [Accounts, Compatibility & Troubleshooting](accounts-and-compatibility.md) | Manual Antigravity account switching, J-Code OAuth pools, version compatibility matrix, caches, and diagnostics |
| [Development & Releases](development.md) | Local build/test gates, zero-C-dependency policy, CI workflows, `git-cliff`, and `cargo-dist` releases |

## Related Files

- [README.md](../README.md) — Quick overview, installation, uninstallation, and harness benchmark
- [AGENTS.md](../AGENTS.md) — Contributor & AI agent rules, module map, and invariants
- [CHANGELOG.md](../CHANGELOG.md) — Release history
- [refs/README.md](../refs/README.md) — Optional upstream reference submodules (`t3code` and `jcode`)

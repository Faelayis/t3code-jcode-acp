# Upstream Reference Submodules

Optional read-only upstream checkouts organized by release tag and default branch to verify version-gated compatibility contracts and `// Ref: refs/...` comments in `src/`.

| Submodule | Upstream | Pin / Track | Role | `update` |
| --- | --- | --- | --- | --- |
| `refs/t3code/v0.1.14` | <https://github.com/pingdotgg/t3code.git> | tag `v0.1.14` | Min supported | `none` |
| `refs/t3code/v0.1.15` | <https://github.com/pingdotgg/t3code.git> | tag `v0.1.15` | Stable milestone | `none` |
| `refs/t3code/v0.1.16` | <https://github.com/pingdotgg/t3code.git> | tag `v0.1.16` | Stable milestone | `none` |
| `refs/t3code/v0.1.17` | <https://github.com/pingdotgg/t3code.git> | tag `v0.1.17` | Stable milestone | `none` |
| `refs/t3code/v0.1.18` | <https://github.com/pingdotgg/t3code.git> | tag `v0.1.18` | Latest stable | `none` |
| `refs/t3code/main` | <https://github.com/pingdotgg/t3code.git> | branch `main` | Upstream HEAD | `none` |
| `refs/jcode/v1.4.0` | <https://github.com/1jehuang/jcode.git> | tag `v1.4.0` | Min supported | `none` |
| `refs/jcode/v1.5.0` | <https://github.com/1jehuang/jcode.git> | tag `v1.5.0` | Stable milestone | `none` |
| `refs/jcode/v1.6.1` | <https://github.com/1jehuang/jcode.git> | tag `v1.6.1` | Stable milestone | `none` |
| `refs/jcode/v1.11.8` | <https://github.com/1jehuang/jcode.git> | tag `v1.11.8` | Stable milestone | `none` |
| `refs/jcode/v1.12.0` | <https://github.com/1jehuang/jcode.git> | tag `v1.12.0` | Latest stable | `none` |
| `refs/jcode/master` | <https://github.com/1jehuang/jcode.git> | branch `master` | Upstream HEAD | `none` |

All entries in [`.gitmodules`](../.gitmodules) set `update = none`, so fresh clones and CI (`actions/checkout`, including `submodules: recursive`) skip them (0 bytes).

> **Important:** Because `update = none` causes plain `git submodule update` to skip these submodules, always pass `--checkout`.

## Commands

### Initialize locally (shallow)

```sh
# All reference submodules
git submodule update --init --checkout --depth=1

# Specific ref only
git submodule update --init --checkout --depth=1 refs/t3code/v0.1.18 refs/t3code/main
git submodule update --init --checkout --depth=1 refs/jcode/v1.12.0 refs/jcode/master
```

### Check status

```sh
git submodule status
```

### Sync back to repo-pinned commits

```sh
git submodule update --checkout --depth=1
```

### Update tracking HEAD submodules (`main` / `master`)

```sh
git submodule update --remote --checkout --depth=1 refs/t3code/main refs/jcode/master
```

### Verify multi-version compatibility & source drift

Run [`tests/refs_compatibility.rs`](../tests/refs_compatibility.rs) in strict mode to verify upstream contract symbols across all pinned tags and HEAD branches, `Cargo.toml` `[package.metadata.compatibility]` sync, and every `// Ref: refs/...` path in `src/`:

```sh
# POSIX (bash / zsh)
T3CODE_JCODE_REQUIRE_REFS=1 cargo test --test refs_compatibility
```

```powershell
# Windows PowerShell
$env:T3CODE_JCODE_REQUIRE_REFS="1"; cargo test --test refs_compatibility; Remove-Item Env:T3CODE_JCODE_REQUIRE_REFS
```

Without `T3CODE_JCODE_REQUIRE_REFS=1`, `cargo test` runs all behavioral assertions and skips submodule file checks when `refs/` is uninitialized.

### Deinitialize to reclaim disk space

```sh
git submodule deinit -f refs/t3code/v0.1.14 refs/t3code/v0.1.15 refs/t3code/v0.1.16 refs/t3code/v0.1.17 refs/t3code/v0.1.18 refs/t3code/main refs/jcode/v1.4.0 refs/jcode/v1.5.0 refs/jcode/v1.6.1 refs/jcode/v1.11.8 refs/jcode/v1.12.0 refs/jcode/master
```

## Rules

- Never edit files inside `refs/`.
- Never add compile-time, runtime, or required CI dependencies on `refs/`.
- Update `// Ref: refs/...` comments in `src/` whenever upstream file paths move.
- When bumping pinned tag submodules, also update `Cargo.toml` `[package.metadata.compatibility]` and `src/core/compat/mod.rs`.

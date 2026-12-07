# Upstream Reference Submodules

Optional read-only upstream checkouts used to inspect protocol contracts and verify `// Ref: refs/...` comments in `src/`.

| Submodule | Upstream | Default Branch | Configured `update` |
| --- | --- | --- | --- |
| `refs/t3code` | <https://github.com/pingdotgg/t3code.git> | `main` | `none` |
| `refs/jcode` | <https://github.com/1jehuang/jcode.git> | `master` | `none` |

Both entries in [`.gitmodules`](../.gitmodules) set `update = none`, so fresh clones and CI (`actions/checkout`, including `submodules: recursive`) skip them (0 bytes).

> **Important:** Because `update = none` causes plain `git submodule update` to skip these submodules, always pass `--checkout`.

## Commands

### Initialize locally (shallow)

```sh
# Both submodules
git submodule update --init --checkout --depth=1

# Single submodule
git submodule update --init --checkout --depth=1 refs/t3code
git submodule update --init --checkout --depth=1 refs/jcode
```

### Check status

Show pinned commits vs. currently checked-out commits:

```sh
git submodule status
```

### Sync back to repo-pinned commits

After pulling `main` or switching branches:

```sh
git submodule update --checkout --depth=1
```

### Update to latest upstream HEAD

Because `.gitmodules` omits `branch =`, Git `>= 2.22` tracks each remote's default `HEAD` (`main` for `t3code`, `master` for `jcode`):

```sh
# Both submodules
git submodule update --remote --checkout --depth=1

# Single submodule
git submodule update --remote --checkout --depth=1 refs/t3code
git submodule update --remote --checkout --depth=1 refs/jcode
```

Fallback for older Git (`< 2.22`):

```sh
git -C refs/t3code fetch --depth=1 origin main && git -C refs/t3code checkout FETCH_HEAD
git -C refs/jcode fetch --depth=1 origin master && git -C refs/jcode checkout FETCH_HEAD
```

### Verify compatibility & source drift

Run [`tests/refs_compatibility.rs`](../tests/refs_compatibility.rs) in strict mode to verify upstream contract symbols, minimum versions (`t3code >= 0.1.14`, `jcode >= 1.4.0`), and every `// Ref: refs/...` path in `src/`:

```sh
# POSIX (bash / zsh)
T3CODE_JCODE_REQUIRE_REFS=1 cargo test --test refs_compatibility
```

```powershell
# Windows PowerShell
$env:T3CODE_JCODE_REQUIRE_REFS="1"; cargo test --test refs_compatibility; Remove-Item Env:T3CODE_JCODE_REQUIRE_REFS
```

Without `T3CODE_JCODE_REQUIRE_REFS=1`, `cargo test` runs all behavioral assertions and skips submodule file checks when `refs/` is uninitialized.

### Commit updated submodule pointers

Only when intentionally bumping the pinned upstream commits:

```sh
git add refs/t3code refs/jcode
git commit -m "Update upstream reference submodules"
```

### Deinitialize to reclaim disk space

```sh
git submodule deinit -f refs/t3code refs/jcode
```

## Rules

- Never edit files inside `refs/t3code/` or `refs/jcode/`.
- Never add compile-time, runtime, or required CI dependencies on `refs/`.
- Update `// Ref: refs/...` comments in `src/` whenever upstream file paths move.

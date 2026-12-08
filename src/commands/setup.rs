//! Installation & setup (`t3code-jcode-acp install` / `setup` / `clear`).
//!
//! Responsibilities:
//! - Reject Windows `.cmd`/`.bat` shims via `PATHEXT`-strict probing and exclude Cargo-only dirs off `PATH`.
//! - Non-destructively parse/merge JSONC in T3 Code `userdata/settings.json` (`providerInstances.jcode`)
//!   and `~/.jcode/mcp.json` (`servers["t3-code"]` with `timeout_secs: 600`), aborting cleanly on corrupt JSON.
//! - Install/refresh the `~/.jcode/bin/agy-shim` multi-call copy and prime caches.

// Ref: refs/t3code/main/apps/server/src/serverSettings.ts (fromLenientJson, projectSettingsOverrides)
// Ref: refs/t3code/main/packages/contracts/src/providerInstance.ts (ProviderInstanceConfig)
// Ref: refs/t3code/main/packages/provider-acp-registry/src/settings.ts (AcpRegistrySettings source="local")
// Ref: refs/t3code/main/packages/provider-acp-registry/src/server/AcpRegistrySupport.ts (validateLocalExecutable .cmd/.bat rejection)
// Ref: refs/t3code/main/packages/provider-acp-registry/src/server/learnedModelOptions.ts (acp-model-options-<hash>.json)
// Ref: refs/t3code/main/packages/provider-acp-registry/src/server/authenticationState.ts (acp-auth-<hash>.json)
// Ref: refs/jcode/master/crates/jcode-base/src/mcp/client.rs (DEFAULT_MCP_REQUEST_TIMEOUT = 30s -> timeout_secs: 600)

use crate::accounts::discovery::{get_t3_acp_auth_cache_path, get_t3_acp_model_options_cache_path};
use crate::commands::experiments::prompt_restart_t3;
use crate::core::config::{
    AcpConfigPatch, read_acp_config, resolve_effective_experiments, update_acp_config,
};
use crate::core::model_names::{get_models_dev_cache_path, refresh_models_dev_cache};
use crate::core::paths::{
    AppPaths, CommandSearchEnv, atomic_write_bytes, atomic_write_json_pretty,
    is_windows_batch_shim, resolve_t3_visible_command_on_path,
};
use crate::core::t3_patch::{T3PatchState, apply_t3_patch, revert_t3_patch};
use serde_json::{Value, json};
use std::fs;
use std::path::PathBuf;

/// Returns all 5 J-Code and T3 Code cache paths managed by `clear` and `uninstall`.
///
/// The list covers:
/// 1. `<jcode_dir>/acp-model-catalog-cache.json` — wrapper's cached unified model catalog.
/// 2. `<t3_dir>/caches/jcode.json` — T3 Code's provider status and model list cache for `jcode`.
/// 3. `<t3_dir>/caches/acp-model-options-<hash>.json` — T3 Code's learned ACP model options cache.
/// 4. `<t3_dir>/caches/acp-auth-<hash>.json` — T3 Code's cached ACP authentication state.
/// 5. `<jcode_dir>/models-dev-names-cache.json` — cached `models.dev` display names and casing table.
pub fn model_cache_paths(paths: &AppPaths) -> [PathBuf; 5] {
    [
        paths.jcode_dir.join("acp-model-catalog-cache.json"),
        paths.t3_dir.join("caches").join("jcode.json"),
        get_t3_acp_model_options_cache_path(&paths.t3_dir, "jcode"),
        get_t3_acp_auth_cache_path(&paths.t3_dir, "jcode"),
        get_models_dev_cache_path(&paths.jcode_dir),
    ]
}

/// Deletes every existing model, catalog, auth, and `models.dev` cache returned by `model_cache_paths`.
///
/// Missing files and individual deletion errors are ignored; returns the list of paths that were
/// successfully removed from disk.
pub fn clear_model_caches(paths: &AppPaths) -> Vec<PathBuf> {
    let mut cleared = Vec::new();
    for target in model_cache_paths(paths) {
        if target.exists() && fs::remove_file(&target).is_ok() {
            cleared.push(target);
        }
    }
    cleared
}

// Ref: refs/t3code/main/apps/server/src/serverSettings.ts (fromLenientJson)
/// Parses strict JSON or JSONC (line/block comments and trailing commas) into a `serde_json::Value`.
///
/// Strips any leading UTF-8 BOM (`\u{feff}`), attempts strict parsing first as a fast path, and
/// otherwise runs a two-pass string-aware sanitizer that drops `//` and `/* ... */` comments
/// before removing trailing commas immediately preceding `}` or `]`. Quoted string literals
/// (including URLs containing `//`) are preserved untouched. Returns `serde_json::Error` if the
/// normalized text is still malformed.
pub fn parse_json_lenient(input: &str) -> Result<Value, serde_json::Error> {
    // Strip an optional UTF-8 BOM and take the zero-allocation fast path for strict JSON.
    let trimmed = input.strip_prefix('\u{feff}').unwrap_or(input);
    if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
        return Ok(val);
    }

    // Pass 1: strip `//` and `/* ... */` comments only outside double-quoted JSON strings.
    let bytes = trimmed.as_bytes();
    let mut no_comments = String::with_capacity(trimmed.len());
    let mut i = 0usize;
    let mut in_str = false;
    let mut esc = false;
    while i < bytes.len() {
        let ch = trimmed[i..].chars().next().unwrap_or('\0');
        let clen = ch.len_utf8();
        if in_str {
            no_comments.push(ch);
            if esc {
                esc = false;
            } else if ch == '\\' {
                esc = true;
            } else if ch == '"' {
                in_str = false;
            }
            i += clen;
            continue;
        }
        if ch == '"' {
            in_str = true;
            no_comments.push(ch);
            i += clen;
        } else if trimmed[i..].starts_with("//") {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else if trimmed[i..].starts_with("/*") {
            i += 2;
            while i < bytes.len() && !trimmed[i..].starts_with("*/") {
                i += 1;
            }
            if i < bytes.len() {
                i += 2;
            }
        } else {
            no_comments.push(ch);
            i += clen;
        }
    }

    // Pass 2: drop trailing commas before `}` or `]` outside quoted strings so JSONC parses cleanly.
    let mut clean = String::with_capacity(no_comments.len());
    let cbytes = no_comments.as_bytes();
    i = 0;
    in_str = false;
    esc = false;
    while i < cbytes.len() {
        let ch = no_comments[i..].chars().next().unwrap_or('\0');
        let clen = ch.len_utf8();
        if in_str {
            clean.push(ch);
            if esc {
                esc = false;
            } else if ch == '\\' {
                esc = true;
            } else if ch == '"' {
                in_str = false;
            }
            i += clen;
            continue;
        }
        if ch == '"' {
            in_str = true;
            clean.push(ch);
            i += clen;
        } else if ch == ',' {
            let next_non_ws = no_comments[i + 1..].chars().find(|c| !c.is_whitespace());
            if matches!(next_non_ws, Some('}' | ']')) {
                i += clen;
                continue;
            }
            clean.push(ch);
            i += clen;
        } else {
            clean.push(ch);
            i += clen;
        }
    }

    serde_json::from_str::<Value>(&clean)
}

/// Executes the `t3code-jcode-acp clear` / `clear-cache` subcommand.
///
/// Clears all 5 model, auth, and `models.dev` cache files via `clear_model_caches`, prints the
/// removed file paths (or a notice when none existed), and reminds the user to refresh T3 Settings.
pub fn run_clear(paths: &AppPaths) {
    let cleared = clear_model_caches(paths);
    if cleared.is_empty() {
        println!("No J-Code / T3 model caches found to clear.");
    } else {
        println!("Cleared model caches:");
        for file_path in cleared {
            println!("  - {}", file_path.display());
        }
    }
    println!("Refresh the J-Code provider in T3 Settings (or open a new thread) to reload models.");
}

/// Strategy selected by `resolve_setup_commands` for invoking `t3code-jcode-acp` from T3 Code and `mcp.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetupCommandMode {
    /// A native `t3code-jcode-acp` binary was found on T3's `PATH`, so bare `"t3code-jcode-acp"` is written.
    BareBin,
    /// Caller passed `--use-binary-path` / `--use-runtime-path`, forcing the explicit executable path.
    BinaryExplicit,
    /// T3's `PATH` resolved to a Windows `.cmd`/`.bat` shim, forcing fallback to the explicit `.exe` path.
    BinaryFallbackCmd,
    /// No T3-visible `t3code-jcode-acp` executable was found on `PATH`, forcing fallback to `current_exe`.
    BinaryFallbackMissing,
}

impl SetupCommandMode {
    /// Returns the kebab-case diagnostic label for this resolution mode.
    pub fn as_str(self) -> &'static str {
        match self {
            SetupCommandMode::BareBin => "bare-bin",
            SetupCommandMode::BinaryExplicit => "binary-explicit",
            SetupCommandMode::BinaryFallbackCmd => "binary-fallback-cmd",
            SetupCommandMode::BinaryFallbackMissing => "binary-fallback-missing",
        }
    }
}

/// Resolved executable paths and arguments to persist in T3 Code `settings.json` and `~/.jcode/mcp.json`.
#[derive(Debug, Clone)]
pub struct ResolvedSetupCommands {
    /// Selected resolution mode indicating whether a bare command or explicit executable path was chosen.
    pub mode: SetupCommandMode,
    /// Executable command written to `providerInstances.jcode.config.commandPath`.
    pub acp_command_path: String,
    /// CLI arguments written to `providerInstances.jcode.config.commandArgs` (empty for native binary).
    pub acp_command_args: Vec<String>,
    /// Executable command written to `servers["t3-code"].command` in `~/.jcode/mcp.json`.
    pub mcp_command: String,
    /// Subcommand arguments written to `servers["t3-code"].args` (always `["mcp-bridge"]`).
    pub mcp_args: Vec<String>,
    /// First T3-visible candidate found on `PATH`, even when rejected as a Windows batch shim.
    pub resolved_acp_bin: Option<PathBuf>,
    /// Optional advisory message when setup fell back from bare command resolution.
    pub warning: Option<String>,
}

/// Inputs required by `resolve_setup_commands` to choose bare vs explicit executable paths.
pub struct ResolveSetupCommandsParams<'a> {
    /// Force explicit `current_exe` paths even when a valid binary exists on `PATH`.
    pub use_binary_path: bool,
    /// Process environment snapshot used for `PATH` and `PATHEXT` probing.
    pub search_env: &'a CommandSearchEnv,
    /// Path to the currently executing `t3code-jcode-acp` binary used for fallback/explicit modes.
    pub current_exe: &'a str,
    /// Whether Windows `.cmd`/`.bat` shim rejection and `PATHEXT` rules apply.
    pub is_windows: bool,
}

/// Resolves whether `install` writes bare `t3code-jcode-acp` or an explicit executable path
/// when Windows `.cmd`/`.bat` shims or off-`PATH` installs are detected.
///
/// Probing uses `resolve_t3_visible_command_on_path`, which omits Cargo-only directories that are
/// not on `PATH` and enforces `PATHEXT` on Windows so extensionless POSIX shims cannot shadow
/// native `.exe` or `.cmd` wrappers. Both the T3 ACP entrypoint and `servers["t3-code"]`
/// (`["mcp-bridge"]`) share the resolved executable target.
pub fn resolve_setup_commands(params: &ResolveSetupCommandsParams<'_>) -> ResolvedSetupCommands {
    // Match T3 Code's own `PATH` visibility rules (excluding Cargo-only dirs off `PATH`).
    let resolved_acp_bin = resolve_t3_visible_command_on_path(
        "t3code-jcode-acp",
        params.search_env,
        params.is_windows,
    );

    if params.use_binary_path {
        return ResolvedSetupCommands {
            mode: SetupCommandMode::BinaryExplicit,
            acp_command_path: params.current_exe.to_string(),
            acp_command_args: Vec::new(),
            mcp_command: params.current_exe.to_string(),
            mcp_args: vec!["mcp-bridge".to_string()],
            resolved_acp_bin,
            warning: None,
        };
    }

    if let Some(ref bin_path) = resolved_acp_bin {
        let bin_str = bin_path.to_string_lossy().into_owned();
        // T3 Code's `validateLocalExecutable` rejects `.cmd`/`.bat` wrappers on Windows; use explicit `.exe`.
        if is_windows_batch_shim(&bin_str, params.is_windows) {
            return ResolvedSetupCommands {
                mode: SetupCommandMode::BinaryFallbackCmd,
                acp_command_path: params.current_exe.to_string(),
                acp_command_args: Vec::new(),
                mcp_command: params.current_exe.to_string(),
                mcp_args: vec!["mcp-bridge".to_string()],
                resolved_acp_bin,
                warning: Some(format!(
                    "Detected Windows batch shim ({bin_str}); T3 Code rejects .cmd/.bat local ACP executables, so explicit binary path fallback was used."
                )),
            };
        }
        return ResolvedSetupCommands {
            mode: SetupCommandMode::BareBin,
            acp_command_path: "t3code-jcode-acp".to_string(),
            acp_command_args: Vec::new(),
            mcp_command: "t3code-jcode-acp".to_string(),
            mcp_args: vec!["mcp-bridge".to_string()],
            resolved_acp_bin,
            warning: None,
        };
    }

    // Fallback when installed outside T3-visible `PATH` (e.g., `~/.cargo/bin` before shell restart).
    ResolvedSetupCommands {
        mode: SetupCommandMode::BinaryFallbackMissing,
        acp_command_path: params.current_exe.to_string(),
        acp_command_args: Vec::new(),
        mcp_command: params.current_exe.to_string(),
        mcp_args: vec!["mcp-bridge".to_string()],
        resolved_acp_bin: None,
        warning: Some(
            "Global `t3code-jcode-acp` binary was not found on PATH; configured explicit binary path instead. Install into PATH and re-run `t3code-jcode-acp install` to use bare `t3code-jcode-acp`."
                .to_string(),
        ),
    }
}

/// Programmatic options controlling `run_setup` behavior alongside CLI flags.
#[derive(Debug, Default)]
pub struct SetupOptions {
    /// HTTP timeout in milliseconds for priming the `models.dev` cache (defaults to `5000` ms).
    pub models_dev_timeout_ms: Option<u64>,
    /// Suppress stdout summary output even if `--quiet` / `-q` was not passed in `args`.
    pub quiet: bool,
}

/// Executes `t3code-jcode-acp install` / `setup` to wire T3 Code, J-Code MCP, and `agy-shim`.
///
/// Supported flags in `args`:
/// - `--models-dev` / `--no-models-dev`: enable or disable `models.dev` name sync in `acp-config.json`.
/// - `--experiment` / `--experiment=<spec>` / `--no-experiment`: enable or disable experimental T3
///   `Arguments` wiring (`commandArgs`), `acp-config.json` flags, and best-effort `server.asar` patching.
/// - `--use-binary-path` / `--use-runtime-path`: force explicit `current_exe` paths instead of bare `PATH` commands.
/// - `--quiet` / `-q`: suppress stdout summary output.
///
/// Performs five steps in sequence:
/// 1. Non-destructively merges `providerInstances.jcode` into `<t3_dir>/userdata/settings.json`.
/// 2. Merges `servers["t3-code"]` (`timeout_secs: 600`) into `<jcode_dir>/mcp.json`.
/// 3. Copies the running multi-call binary to `<jcode_dir>/bin/agy-shim(.exe)`.
/// 4. Clears stale model/auth caches via `clear_model_caches`.
/// 5. Best-effort primes `models-dev-names-cache.json` when `models_dev_sync` is enabled.
///
/// Returns `0` on success, or `1` if CLI flags are invalid, an existing JSONC file is unreadable
/// or malformed (abort-on-corrupt-JSON safety guard), or an atomic write fails.
pub async fn run_setup(args: &[String], options: SetupOptions) -> i32 {
    let paths = AppPaths::from_env();
    let current_exe = std::env::current_exe()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| "t3code-jcode-acp".to_string());

    let mut models_dev_flag: Option<bool> = None;
    let mut experiment_flag: Option<Option<String>> = None; // Some(Some(spec)) = enable, Some(None) = disable
    let mut restart_flag: Option<bool> = None;
    let mut use_binary_path = false;
    let mut quiet = options.quiet;

    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--no-models-dev" {
            models_dev_flag = Some(false);
        } else if arg == "--models-dev" {
            models_dev_flag = Some(true);
        } else if arg == "--experiment" || arg == "--experiments" {
            experiment_flag = Some(Some("all".to_string()));
        } else if let Some(val) = arg
            .strip_prefix("--experiment=")
            .or_else(|| arg.strip_prefix("--experiments="))
        {
            let spec = if val.trim().is_empty() {
                "all".to_string()
            } else {
                val.trim().to_string()
            };
            experiment_flag = Some(Some(spec));
        } else if arg == "--no-experiment" || arg == "--no-experiments" {
            experiment_flag = Some(None);
        } else if arg == "--restart" || arg == "-y" {
            restart_flag = Some(true);
        } else if arg == "--no-restart" {
            restart_flag = Some(false);
        } else if arg == "--use-binary-path" || arg == "--use-runtime-path" {
            use_binary_path = true;
        } else if arg == "--quiet" || arg == "-q" {
            quiet = true;
        }
        i += 1;
    }

    // Persist CLI config overrides first so effective settings drive cache priming below.
    if models_dev_flag.is_some() || experiment_flag.is_some() {
        let updated_exp = match experiment_flag {
            Some(Some(ref spec)) => {
                let mut exp = read_acp_config(&paths.jcode_dir).experiments;
                if let Err(err) = exp.apply_spec(spec) {
                    eprintln!("Invalid --experiment spec '{spec}': {err}");
                    return 1;
                }
                Some(exp)
            }
            Some(None) => {
                let mut exp = read_acp_config(&paths.jcode_dir).experiments;
                exp.disable_all();
                Some(exp)
            }
            None => None,
        };
        let _ = update_acp_config(
            AcpConfigPatch {
                models_dev_sync: models_dev_flag,
                experiments: updated_exp,
                ..AcpConfigPatch::default()
            },
            &paths.jcode_dir,
        );
    }
    let acp_config = read_acp_config(&paths.jcode_dir);
    let eff_experiments = resolve_effective_experiments(&acp_config, None);

    let search_env = CommandSearchEnv::from_process();
    let resolved_cmds = resolve_setup_commands(&ResolveSetupCommandsParams {
        use_binary_path,
        search_env: &search_env,
        current_exe: &current_exe,
        is_windows: cfg!(windows),
    });

    // 1. Wire T3 Code providerInstances.jcode (non-destructive merge; never wipe JSONC/invalid settings.json)
    // Abort immediately if an existing file cannot be read, parses to a non-object root, or fails JSONC parsing.
    let t3_settings_path = paths.t3_dir.join("userdata").join("settings.json");
    let mut t3_settings: Value = if t3_settings_path.exists() {
        let content = match fs::read_to_string(&t3_settings_path) {
            Ok(s) => s,
            Err(err) => {
                eprintln!("Failed to read {}: {err}", t3_settings_path.display());
                return 1;
            }
        };
        if content.trim().is_empty() {
            json!({})
        } else {
            match parse_json_lenient(&content) {
                Ok(v) if v.is_object() => v,
                Ok(_) => {
                    eprintln!(
                        "Refusing to overwrite {}: expected JSON object root.",
                        t3_settings_path.display()
                    );
                    return 1;
                }
                Err(err) => {
                    eprintln!(
                        "Refusing to overwrite invalid JSON in {}: {err}",
                        t3_settings_path.display()
                    );
                    return 1;
                }
            }
        }
    } else {
        json!({})
    };

    if let Some(root) = t3_settings.as_object_mut() {
        let mut providers = root
            .get("providerInstances")
            .and_then(|v| v.as_object())
            .cloned()
            .unwrap_or_default();
        let mut jcode_entry = providers
            .get("jcode")
            .and_then(|v| v.as_object())
            .cloned()
            .unwrap_or_default();
        // Force `driver = "acpRegistry"` and `config.source = "local"`. Set default
        // `displayName = "Jcode"` (migrating prior `"J-Code"` defaults on re-install) while
        // preserving any user-customized `displayName` and `enabled` flag.
        jcode_entry.insert(
            "driver".to_string(),
            Value::String("acpRegistry".to_string()),
        );
        let needs_default_display_name =
            match jcode_entry.get("displayName").and_then(|v| v.as_str()) {
                None => true,
                Some(existing) => existing.trim().is_empty() || existing == "J-Code",
            };
        if needs_default_display_name {
            jcode_entry.insert(
                "displayName".to_string(),
                Value::String("Jcode".to_string()),
            );
        }
        jcode_entry
            .entry("enabled".to_string())
            .or_insert(Value::Bool(true));

        let mut cfg_obj = jcode_entry
            .get("config")
            .and_then(|v| v.as_object())
            .cloned()
            .unwrap_or_default();
        cfg_obj.insert("source".to_string(), Value::String("local".to_string()));
        cfg_obj.insert(
            "commandPath".to_string(),
            Value::String(resolved_cmds.acp_command_path.clone()),
        );
        let existing_exp_args: Vec<String> = cfg_obj
            .get("commandArgs")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str())
                    .filter(|s| {
                        let t = s.trim();
                        t == "--experiment"
                            || t == "--experiments"
                            || t.starts_with("--experiment=")
                            || t.starts_with("--experiments=")
                    })
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let mut final_acp_args = resolved_cmds.acp_command_args.clone();
        match &experiment_flag {
            Some(Some(spec)) => {
                if spec == "all" {
                    final_acp_args.push("--experiment".to_string());
                } else {
                    final_acp_args.push(format!("--experiment={spec}"));
                }
            }
            Some(None) => {}
            None => final_acp_args.extend(existing_exp_args),
        }
        cfg_obj.insert("commandArgs".to_string(), json!(final_acp_args));
        jcode_entry.insert("config".to_string(), Value::Object(cfg_obj));

        providers.insert("jcode".to_string(), Value::Object(jcode_entry));
        root.insert("providerInstances".to_string(), Value::Object(providers));
    }
    if let Err(err) = atomic_write_json_pretty(&t3_settings_path, &t3_settings) {
        eprintln!("Failed to update {}: {err}", t3_settings_path.display());
        return 1;
    }

    // 2. Wire ~/.jcode/mcp.json t3-code bridge (with timeout_secs >= 600 so T3 tools don't hit jcode's 30s default)
    // Apply the same JSONC + abort-on-corrupt-JSON guard so user MCP definitions are never lost.
    let mcp_path = paths.jcode_dir.join("mcp.json");
    let mut mcp_config: Value = if mcp_path.exists() {
        let content = match fs::read_to_string(&mcp_path) {
            Ok(s) => s,
            Err(err) => {
                eprintln!("Failed to read {}: {err}", mcp_path.display());
                return 1;
            }
        };
        if content.trim().is_empty() {
            json!({ "servers": {} })
        } else {
            match parse_json_lenient(&content) {
                Ok(v) if v.is_object() => v,
                Ok(_) => {
                    eprintln!(
                        "Refusing to overwrite {}: expected JSON object root.",
                        mcp_path.display()
                    );
                    return 1;
                }
                Err(err) => {
                    eprintln!(
                        "Refusing to overwrite invalid JSON in {}: {err}",
                        mcp_path.display()
                    );
                    return 1;
                }
            }
        }
    } else {
        json!({ "servers": {} })
    };
    if let Some(root) = mcp_config.as_object_mut() {
        let mut servers = root
            .get("servers")
            .and_then(|v| v.as_object())
            .cloned()
            .unwrap_or_default();
        let mut t3_entry = servers
            .get("t3-code")
            .and_then(|v| v.as_object())
            .cloned()
            .unwrap_or_default();
        t3_entry.insert(
            "command".to_string(),
            Value::String(resolved_cmds.mcp_command.clone()),
        );
        t3_entry.insert("args".to_string(), json!(resolved_cmds.mcp_args));
        t3_entry
            .entry("env".to_string())
            .or_insert_with(|| json!({}));
        t3_entry.entry("shared".to_string()).or_insert(json!(true));
        // Override J-Code's 30s default MCP tool timeout (`DEFAULT_MCP_REQUEST_TIMEOUT`) to 600s
        // because T3 interactive permission/tool calls can wait for user input.
        t3_entry.insert("timeout_secs".to_string(), json!(600));
        servers.insert("t3-code".to_string(), Value::Object(t3_entry));
        root.insert("servers".to_string(), Value::Object(servers));
    }
    if let Err(err) = atomic_write_json_pretty(&mcp_path, &mcp_config) {
        eprintln!("Failed to update {}: {err}", mcp_path.display());
        return 1;
    }

    // 3. Install multi-call ~/.jcode/bin/agy-shim(.exe) copy of current binary
    let shim_status = install_agy_shim(&paths, &current_exe);

    // 4. Clear stale model caches
    clear_model_caches(&paths);

    // 5. Prime models.dev cache (best effort; offline failures never fail installation)
    let models_dev_status = if acp_config.models_dev_sync {
        let timeout_ms = options.models_dev_timeout_ms.unwrap_or(5000);
        match refresh_models_dev_cache(&paths.jcode_dir, None, timeout_ms).await {
            Some(primed) => format!("primed ({} entries)", primed.names.len()),
            None => "deferred (offline or unreachable)".to_string(),
        }
    } else {
        "disabled".to_string()
    };

    // 6. Best-effort T3 server.asar patch / revert when experiments are explicitly toggled or auto_patch is on.
    let mut asar_changed_or_locked: Option<bool> = None; // Some(apply_on_restart)
    let exp_patch_status = if matches!(experiment_flag, Some(None)) {
        match revert_t3_patch(eff_experiments.t3_resources_dir.as_deref(), false) {
            Ok(r) if r.changed => {
                asar_changed_or_locked = Some(false);
                Some("reverted server.asar patch (restart T3 Code)".to_string())
            }
            _ => None,
        }
    } else if eff_experiments.auto_patch && eff_experiments.needs_asar_patch() {
        match apply_t3_patch(
            eff_experiments.t3_resources_dir.as_deref(),
            &eff_experiments,
            false,
        ) {
            Ok(r) if r.changed => {
                asar_changed_or_locked = Some(false);
                Some(format!(
                    "patched server.asar [{}] — restart T3 Code once to activate",
                    eff_experiments.active_feature_tags().join(", ")
                ))
            }
            Ok(r) => match r.state {
                T3PatchState::Patched(caps) => Some(format!("active [{}]", caps.join(", "))),
                _ => None,
            },
            Err(err) => {
                if err.contains("close T3 Code and retry") {
                    asar_changed_or_locked = Some(true);
                }
                Some(format!("patch deferred ({err})"))
            }
        }
    } else {
        None
    };

    if !quiet {
        let acp_display = if resolved_cmds.acp_command_args.is_empty() {
            resolved_cmds.acp_command_path.clone()
        } else {
            format!(
                "{} {}",
                resolved_cmds.acp_command_path,
                resolved_cmds.acp_command_args.join(" ")
            )
        };
        let mcp_display = if resolved_cmds.mcp_args.is_empty() {
            resolved_cmds.mcp_command.clone()
        } else {
            format!(
                "{} {}",
                resolved_cmds.mcp_command,
                resolved_cmds.mcp_args.join(" ")
            )
        };
        println!("Configured J-Code ACP for T3 Code:");
        println!("  Binary:         {current_exe}");
        println!(
            "  ACP Command:    {acp_display} ({})",
            resolved_cmds.mode.as_str()
        );
        println!("  MCP Command:    {mcp_display}");
        println!("  models.dev:     {models_dev_status}");
        println!("  T3 settings:    {}", t3_settings_path.display());
        println!("  J-Code MCP:     {}", mcp_path.display());
        println!("  AGY Shim:       {shim_status}");
        if let Some(ref exp_msg) = exp_patch_status {
            println!("  Experiments:    {exp_msg}");
        }
        if let Some(ref w) = resolved_cmds.warning {
            println!("  Note:           {w}");
        }
        println!("Refresh the J-Code provider in T3 Settings (or open a new thread).");
        if let Some(apply_on_restart) = asar_changed_or_locked {
            prompt_restart_t3(
                eff_experiments.t3_resources_dir.as_deref(),
                apply_on_restart,
                restart_flag,
            );
        }
    }

    0
}

/// Copies the currently running multi-call binary to `paths.agy_shim_path` (`agy-shim` / `agy-shim.exe`).
///
/// Copying the executable under the `agy-shim` basename lets `main.rs` dispatch directly into
/// `agy_shim::run_cli` via `argv[0]` stem detection when J-Code launches `JCODE_ANTIGRAVITY_CLI`.
/// Cleans up leftover `<shim>.old.*` backup files from prior Windows atomic swaps and returns the
/// installed path or a human-readable error/skip description.
fn install_agy_shim(paths: &AppPaths, current_exe: &str) -> String {
    let Some(shim_dir) = paths.agy_shim_path.parent() else {
        return "skipped (invalid agy-shim path)".to_string();
    };
    let shim_base = paths
        .agy_shim_path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();

    // Remove `.old.<pid>` leftovers left behind if an earlier Windows swap renamed a running shim.
    if let Ok(entries) = fs::read_dir(shim_dir) {
        let prefix = format!("{shim_base}.old.");
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with(&prefix) {
                let _ = fs::remove_file(entry.path());
            }
        }
    }

    match fs::read(current_exe) {
        Ok(bytes) => match atomic_write_bytes(&paths.agy_shim_path, &bytes, true) {
            Ok(()) => paths.agy_shim_path.to_string_lossy().into_owned(),
            Err(err) => format!("failed ({err})"),
        },
        Err(err) => format!("failed reading {current_exe} ({err})"),
    }
}

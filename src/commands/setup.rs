use crate::accounts::discovery::get_t3_acp_model_options_cache_path;
use crate::core::config::{
    AcpConfigPatch, normalize_account_source, read_acp_config, update_acp_config,
};
use crate::core::model_names::{get_models_dev_cache_path, refresh_models_dev_cache};
use crate::core::paths::{
    AppPaths, CommandSearchEnv, atomic_write_bytes, atomic_write_json_pretty,
    is_windows_batch_shim, resolve_command_on_path,
};
use serde_json::{Value, json};
use std::fs;
use std::path::PathBuf;

pub fn clear_model_caches(paths: &AppPaths) -> Vec<PathBuf> {
    let targets = [
        paths.jcode_dir.join("acp-model-catalog-cache.json"),
        paths.t3_dir.join("caches").join("jcode.json"),
        get_t3_acp_model_options_cache_path(&paths.t3_dir, "jcode"),
        get_models_dev_cache_path(&paths.jcode_dir),
    ];
    let mut cleared = Vec::new();
    for target in targets {
        if target.exists() && fs::remove_file(&target).is_ok() {
            cleared.push(target);
        }
    }
    cleared
}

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetupCommandMode {
    BareBin,
    BinaryExplicit,
    BinaryFallbackCmd,
    BinaryFallbackMissing,
}

impl SetupCommandMode {
    pub fn as_str(self) -> &'static str {
        match self {
            SetupCommandMode::BareBin => "bare-bin",
            SetupCommandMode::BinaryExplicit => "binary-explicit",
            SetupCommandMode::BinaryFallbackCmd => "binary-fallback-cmd",
            SetupCommandMode::BinaryFallbackMissing => "binary-fallback-missing",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ResolvedSetupCommands {
    pub mode: SetupCommandMode,
    pub acp_command_path: String,
    pub acp_command_args: Vec<String>,
    pub mcp_command: String,
    pub mcp_args: Vec<String>,
    pub resolved_acp_bin: Option<PathBuf>,
    pub warning: Option<String>,
}

pub struct ResolveSetupCommandsParams<'a> {
    pub use_binary_path: bool,
    pub search_env: &'a CommandSearchEnv,
    pub current_exe: &'a str,
    pub is_windows: bool,
}

pub fn resolve_setup_commands(params: &ResolveSetupCommandsParams<'_>) -> ResolvedSetupCommands {
    let resolved_acp_bin =
        resolve_command_on_path("t3code-jcode-acp", params.search_env, params.is_windows);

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

#[derive(Debug, Default)]
pub struct SetupOptions {
    pub models_dev_timeout_ms: Option<u64>,
    pub quiet: bool,
}

pub async fn run_setup(args: &[String], options: SetupOptions) -> i32 {
    let paths = AppPaths::from_env();
    let current_exe = std::env::current_exe()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| "t3code-jcode-acp".to_string());

    let mut requested_source = None;
    let mut models_dev_flag: Option<bool> = None;
    let mut use_binary_path = false;
    let mut quiet = options.quiet;

    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if let Some(raw) = arg.strip_prefix("--source=") {
            match normalize_account_source(raw) {
                Some(v) => requested_source = Some(v),
                None => {
                    eprintln!("Invalid --source value \"{raw}\". Expected: auto | t3 | jcode");
                    return 1;
                }
            }
        } else if arg == "--source"
            && let Some(raw) = args.get(i + 1)
        {
            match normalize_account_source(raw) {
                Some(v) => requested_source = Some(v),
                None => {
                    eprintln!("Invalid --source value \"{raw}\". Expected: auto | t3 | jcode");
                    return 1;
                }
            }
            i += 1;
        } else if arg == "--no-models-dev" {
            models_dev_flag = Some(false);
        } else if arg == "--models-dev" {
            models_dev_flag = Some(true);
        } else if arg == "--use-binary-path" || arg == "--use-runtime-path" {
            use_binary_path = true;
        } else if arg == "--quiet" || arg == "-q" {
            quiet = true;
        }
        i += 1;
    }

    if requested_source.is_some() || models_dev_flag.is_some() {
        let _ = update_acp_config(
            AcpConfigPatch {
                account_source: requested_source,
                models_dev_sync: models_dev_flag,
                ..AcpConfigPatch::default()
            },
            &paths.jcode_dir,
        );
    }
    let acp_config = read_acp_config(&paths.jcode_dir);

    let search_env = CommandSearchEnv::from_process();
    let resolved_cmds = resolve_setup_commands(&ResolveSetupCommandsParams {
        use_binary_path,
        search_env: &search_env,
        current_exe: &current_exe,
        is_windows: cfg!(windows),
    });

    // 1. Wire T3 Code providerInstances.jcode
    let t3_settings_path = paths.t3_dir.join("userdata").join("settings.json");
    let mut t3_settings: Value = fs::read_to_string(&t3_settings_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .filter(|v: &Value| v.is_object())
        .unwrap_or_else(|| json!({}));
    if let Some(root) = t3_settings.as_object_mut() {
        let mut providers = root
            .get("providerInstances")
            .and_then(|v| v.as_object())
            .cloned()
            .unwrap_or_default();
        providers.insert(
            "jcode".to_string(),
            json!({
                "driver": "acpRegistry",
                "displayName": "J-Code",
                "enabled": true,
                "config": {
                    "commandPath": resolved_cmds.acp_command_path,
                    "commandArgs": resolved_cmds.acp_command_args,
                    "source": "local"
                }
            }),
        );
        root.insert("providerInstances".to_string(), Value::Object(providers));
    }
    if let Err(err) = atomic_write_json_pretty(&t3_settings_path, &t3_settings) {
        eprintln!("Failed to update {}: {err}", t3_settings_path.display());
        return 1;
    }

    // 2. Wire ~/.jcode/mcp.json t3-code bridge
    let mcp_path = paths.jcode_dir.join("mcp.json");
    let mut mcp_config: Value = fs::read_to_string(&mcp_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .filter(|v: &Value| v.is_object())
        .unwrap_or_else(|| json!({ "servers": {} }));
    if let Some(root) = mcp_config.as_object_mut() {
        let mut servers = root
            .get("servers")
            .and_then(|v| v.as_object())
            .cloned()
            .unwrap_or_default();
        servers.insert(
            "t3-code".to_string(),
            json!({
                "command": resolved_cmds.mcp_command,
                "args": resolved_cmds.mcp_args,
                "env": {},
                "shared": true
            }),
        );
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

    // 5. Prime models.dev cache (best effort)
    let models_dev_status = if acp_config.models_dev_sync {
        let timeout_ms = options.models_dev_timeout_ms.unwrap_or(5000);
        match refresh_models_dev_cache(&paths.jcode_dir, None, timeout_ms).await {
            Some(primed) => format!("primed ({} entries)", primed.names.len()),
            None => "deferred (offline or unreachable)".to_string(),
        }
    } else {
        "disabled".to_string()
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
        println!("  Account Source: {}", acp_config.account_source.as_str());
        println!("  models.dev:     {models_dev_status}");
        println!("  T3 settings:    {}", t3_settings_path.display());
        println!("  J-Code MCP:     {}", mcp_path.display());
        println!("  AGY Shim:       {shim_status}");
        if let Some(ref w) = resolved_cmds.warning {
            println!("  Note:           {w}");
        }
        println!("Refresh the J-Code provider in T3 Settings (or open a new thread).");
    }

    0
}

fn install_agy_shim(paths: &AppPaths, current_exe: &str) -> String {
    let Some(shim_dir) = paths.agy_shim_path.parent() else {
        return "skipped (invalid agy-shim path)".to_string();
    };
    let shim_base = paths
        .agy_shim_path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();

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

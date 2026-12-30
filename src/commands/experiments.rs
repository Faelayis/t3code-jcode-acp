//! CLI handler (`t3code-jcode-acp experiments`) for inspecting and toggling experimental
//! full-support integrations and managing T3 Code's `server.asar` patches.

use crate::commands::setup::{clear_model_caches, parse_json_lenient};
use crate::core::config::{
    AcpConfigPatch, EffectiveExperiments, ExperimentsConfig, read_acp_config,
    resolve_effective_experiments, update_acp_config,
};
use crate::core::paths::{AppPaths, atomic_write_json_pretty};
#[cfg(any(target_os = "macos", windows))]
use crate::core::t3_patch::find_t3_resources_dir;
use crate::core::t3_patch::{
    T3PatchState, apply_t3_patch, inspect_t3_patch, read_live_patched_caps_from_env,
    revert_t3_patch,
};
use std::fs::{self, OpenOptions};
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::UNIX_EPOCH;

/// Parses a CLI `y/n` confirmation answer (defaults to `false` on empty/other input).
pub fn parse_yes_no(input: &str) -> bool {
    matches!(input.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

/// Returns `true` if `arg` is an `--experiment` / `--experiments` CLI flag.
pub fn is_experiment_cli_arg(arg: &str) -> bool {
    let t = arg.trim();
    t == "--experiment"
        || t == "--experiments"
        || t.starts_with("--experiment=")
        || t.starts_with("--experiments=")
}

/// Disables experiments in `acp-config.json`, removes `--experiment` from T3 `userdata/settings.json`,
/// reverts any `server.asar` patch (best-effort), and clears model caches.
pub fn disable_experiments_completely(paths: &AppPaths) -> Result<String, String> {
    let settings_path = paths.t3_dir.join("userdata").join("settings.json");
    let mut removed_from_settings = false;
    if settings_path.is_file() {
        let raw = fs::read_to_string(&settings_path)
            .map_err(|e| format!("Failed to read {}: {e}", settings_path.display()))?;
        if !raw.trim().is_empty() {
            let mut root = parse_json_lenient(&raw)
                .map_err(|e| format!("Failed to parse {}: {e}", settings_path.display()))?;
            if let Some(instances) = root
                .get_mut("providerInstances")
                .and_then(|v| v.as_object_mut())
            {
                for entry in instances.values_mut() {
                    let Some(cfg) = entry.get_mut("config").and_then(|v| v.as_object_mut()) else {
                        continue;
                    };
                    let stem = cfg
                        .get("commandPath")
                        .and_then(|v| v.as_str())
                        .and_then(|p| Path::new(p).file_stem())
                        .and_then(|s| s.to_str())
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    if stem != "t3code-jcode-acp" && stem != "jcode-t3-acp" {
                        continue;
                    }
                    if let Some(arr) = cfg.get_mut("commandArgs").and_then(|v| v.as_array_mut()) {
                        let before = arr.len();
                        arr.retain(|v| !v.as_str().is_some_and(is_experiment_cli_arg));
                        if arr.len() != before {
                            removed_from_settings = true;
                        }
                    }
                }
            }
            if removed_from_settings {
                atomic_write_json_pretty(&settings_path, &root)
                    .map_err(|e| format!("Failed to update {}: {e}", settings_path.display()))?;
            }
        }
    }

    let cur = read_acp_config(&paths.jcode_dir);
    let exp = ExperimentsConfig {
        t3_resources_dir: cur.experiments.t3_resources_dir.clone(),
        ..ExperimentsConfig::default()
    };
    update_acp_config(
        AcpConfigPatch {
            experiments: Some(exp),
            ..AcpConfigPatch::default()
        },
        &paths.jcode_dir,
    )
    .map_err(|e| format!("Failed to reset acp-config.json: {e}"))?;

    let reverted = revert_t3_patch(cur.experiments.t3_resources_dir.as_deref(), false)
        .map(|r| r.changed)
        .unwrap_or(false);
    clear_model_caches(paths);

    let mut parts = vec!["reset acp-config.json"];
    if removed_from_settings {
        parts.push("removed --experiment from T3 settings.json");
    }
    if reverted {
        parts.push("reverted server.asar patch");
    }
    Ok(format!("Disabled experiments ({}).", parts.join(", ")))
}

/// Resolves the T3 Code executable inside a Windows installation directory (`app_dir`),
/// checking known channel filenames first and falling back to scanning `*.exe` while
/// skipping uninstallers/updaters/helpers (e.g. `Uninstall T3 Code (Nightly).exe`).
pub fn find_windows_t3_executable(app_dir: &Path) -> Option<PathBuf> {
    for name in [
        "T3 Code.exe",
        "t3code.exe",
        "T3 Code (Nightly).exe",
        "T3 Code (Beta).exe",
        "T3 Code (Alpha).exe",
    ] {
        let candidate = app_dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }

    let entries = fs::read_dir(app_dir).ok()?;
    let mut t3_candidates: Vec<(String, PathBuf)> = Vec::new();
    let mut other_candidates: Vec<(String, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            continue;
        };
        if !ext.eq_ignore_ascii_case("exe") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let lower = stem.to_ascii_lowercase();
        if lower.starts_with("uninstall")
            || lower.starts_with("update")
            || lower.starts_with("squirrel")
            || lower.starts_with("elevate")
            || lower.starts_with("vc_redist")
        {
            continue;
        }
        if lower.contains("t3") {
            t3_candidates.push((lower, path));
        } else {
            other_candidates.push((lower, path));
        }
    }
    t3_candidates.sort_by(|a, b| a.0.cmp(&b.0));
    if let Some((_, path)) = t3_candidates.into_iter().next() {
        return Some(path);
    }
    if other_candidates.len() == 1 {
        return other_candidates.into_iter().next().map(|(_, p)| p);
    }
    None
}

/// Extracts the macOS `.app` bundle name from a `.../T3 Code (Nightly).app/Contents/Resources` path.
pub fn macos_app_name_from_resources_dir(res_dir: &Path) -> Option<String> {
    for ancestor in res_dir.ancestors() {
        let Some(name) = ancestor.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.len() > 4 && name[name.len() - 4..].eq_ignore_ascii_case(".app") {
            let stem = name[..name.len() - 4].trim();
            if !stem.is_empty() {
                return Some(stem.to_string());
            }
        }
    }
    None
}

#[cfg(windows)]
fn is_windows_process_running(exe_name: &str) -> bool {
    let filter = format!("IMAGENAME eq {exe_name}");
    let Ok(output) = Command::new("tasklist")
        .args(["/FI", &filter, "/FO", "CSV", "/NH"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
    else {
        return false;
    };
    let stdout = String::from_utf8_lossy(&output.stdout).to_ascii_lowercase();
    let needle = format!("\"{}\"", exe_name.to_ascii_lowercase());
    stdout.contains(&needle)
}

/// Restarts T3 Code on the current host, optionally applying the `server.asar` patch while stopped.
pub fn restart_t3_code(override_dir: Option<&str>, apply_patch: bool) -> Result<String, String> {
    restart_t3_code_with_experiments(override_dir, apply_patch, None)
}

/// Restarts T3 Code on the current host, using `desired_override` when applying the patch.
fn restart_t3_code_with_experiments(
    override_dir: Option<&str>,
    apply_patch: bool,
    desired_override: Option<EffectiveExperiments>,
) -> Result<String, String> {
    let paths = AppPaths::from_env();
    let cfg = read_acp_config(&paths.jcode_dir);
    let mut eff = desired_override.unwrap_or_else(|| resolve_effective_experiments(&cfg, None));
    if apply_patch && !eff.needs_asar_patch() {
        eff.set_all(true);
    }
    let effective_dir = override_dir
        .map(str::to_string)
        .or_else(|| eff.t3_resources_dir.clone());

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if apply_patch {
            let _ = apply_t3_patch(effective_dir.as_deref(), &eff, false)?;
            clear_model_caches(&paths);
        }
        let unit = std::env::var("T3_BOOT_SERVICE_UNIT")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "t3code.service".to_string());
        let active = Command::new("systemctl")
            .args(["--user", "is-active", "--quiet", &unit])
            .status()
            .is_ok_and(|s| s.success());
        if active {
            let status = Command::new("systemctl")
                .args(["--user", "restart", &unit])
                .status()
                .map_err(|e| format!("Failed to run systemctl: {e}"))?;
            if status.success() {
                return Ok(format!(
                    "Restarted T3 Code (systemd user service `{unit}`)."
                ));
            }
            return Err(format!(
                "`systemctl --user restart {unit}` failed; restart T3 Code manually."
            ));
        }
        Err(format!(
            "Could not detect a managed T3 Code service (`{unit}`); please restart T3 Code manually."
        ))
    }

    #[cfg(target_os = "macos")]
    {
        if apply_patch {
            let _ = apply_t3_patch(effective_dir.as_deref(), &eff, false)?;
            clear_model_caches(&paths);
        }
        let app_name = find_t3_resources_dir(effective_dir.as_deref())
            .and_then(|p| macos_app_name_from_resources_dir(&p))
            .unwrap_or_else(|| "T3 Code".to_string());
        let _ = Command::new("osascript")
            .args(["-e", &format!("quit app \"{app_name}\"")])
            .status();
        for _ in 0..20 {
            let running = Command::new("pgrep")
                .args(["-x", &app_name])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
            if !running {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
        let status = Command::new("open")
            .args(["-a", &app_name])
            .status()
            .map_err(|e| format!("Failed to relaunch {app_name}: {e}"))?;
        if status.success() {
            Ok(format!("Restarted {app_name}."))
        } else {
            Err(format!(
                "Failed to relaunch {app_name}; please open it manually."
            ))
        }
    }

    #[cfg(windows)]
    {
        let Some(res_dir) = find_t3_resources_dir(effective_dir.as_deref()) else {
            return Err(
                "T3 Code installation directory was not found; restart T3 Code manually."
                    .to_string(),
            );
        };
        let app_dir = res_dir.parent().unwrap_or(res_dir.as_path());
        let exe_path = find_windows_t3_executable(app_dir).ok_or_else(|| {
            format!(
                "Could not find T3 Code executable under {}; restart T3 Code manually.",
                app_dir.display()
            )
        })?;
        let exe_name = exe_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("T3 Code.exe");
        let _ = Command::new("taskkill")
            .args(["/IM", exe_name])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        for attempt in 0..32 {
            if !is_windows_process_running(exe_name) {
                break;
            }
            if attempt == 12 {
                // Omit /T so force-kill targets T3 processes only and never walks back to a restart helper.
                let _ = Command::new("taskkill")
                    .args(["/F", "/IM", exe_name])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
        let mut last_patch_err: Option<String> = None;
        if apply_patch {
            for attempt in 0..12 {
                match apply_t3_patch(effective_dir.as_deref(), &eff, false) {
                    Ok(_) => {
                        clear_model_caches(&paths);
                        last_patch_err = None;
                        break;
                    }
                    Err(e) => {
                        let is_lock = e.contains("close T3 Code and retry");
                        last_patch_err = Some(e);
                        if !is_lock || attempt == 11 {
                            break;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(250));
                    }
                }
            }
        }
        let relaunched = Command::new(&exe_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        if let Some(err) = last_patch_err {
            return Err(format!("Patch failed while restarting T3 Code: {err}"));
        }
        match relaunched {
            Ok(_) if apply_patch => Ok(format!(
                "Patched server.asar and restarted {}.",
                exe_path.display()
            )),
            Ok(_) => Ok(format!("Restarted {}.", exe_path.display())),
            Err(e) => Err(format!("Failed to relaunch {}: {e}", exe_path.display())),
        }
    }
}

/// Minimum cooldown (seconds) between automatic T3 restart attempts across concurrent probes.
const AUTOPATCH_RESTART_COOLDOWN_SECS: u64 = 30;

/// Claims a one-shot auto-restart slot for the current T3 build (`path|size|mtime|caps`).
///
/// Returns `true` only once per unique T3 build (and never within `AUTOPATCH_RESTART_COOLDOWN_SECS`
/// of a previous attempt), preventing restart loops and concurrent probe races.
pub fn claim_autopatch_restart_slot(
    jcode_dir: &Path,
    target_path: &Path,
    desired_caps: &[&str],
    now_secs: u64,
) -> bool {
    let Ok(meta) = fs::metadata(target_path) else {
        return false;
    };
    let mtime_secs = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let stamp = format!(
        "{}|{}|{}|{}",
        target_path.display(),
        meta.len(),
        mtime_secs,
        desired_caps.join(",")
    );
    let stamp_path = jcode_dir.join("autopatch-restart.stamp");
    if let Ok(raw) = fs::read_to_string(&stamp_path) {
        let mut lines = raw.lines();
        let prev_secs = lines
            .next()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(0);
        let prev_stamp = lines.next().unwrap_or("").trim();
        if now_secs.saturating_sub(prev_secs) < AUTOPATCH_RESTART_COOLDOWN_SECS
            || prev_stamp == stamp
        {
            return false;
        }
        let _ = fs::remove_file(&stamp_path);
    }
    let _ = fs::create_dir_all(jcode_dir);
    let Ok(mut file) = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&stamp_path)
    else {
        return false;
    };
    writeln!(file, "{now_secs}\n{stamp}").is_ok()
}

/// Formats CLI arguments into a single Win32 `CommandLineToArgvW`-compatible string for `ShellExecute`.
pub fn format_windows_shell_args(args: &[String]) -> String {
    args.iter()
        .map(|arg| {
            if !arg.is_empty() && !arg.chars().any(|c| c.is_whitespace() || c == '"') {
                return arg.clone();
            }
            let mut out = String::with_capacity(arg.len() + 2);
            out.push('"');
            let mut backslashes = 0usize;
            for ch in arg.chars() {
                match ch {
                    '\\' => backslashes += 1,
                    '"' => {
                        for _ in 0..(backslashes * 2 + 1) {
                            out.push('\\');
                        }
                        backslashes = 0;
                        out.push('"');
                    }
                    _ => {
                        for _ in 0..backslashes {
                            out.push('\\');
                        }
                        backslashes = 0;
                        out.push(ch);
                    }
                }
            }
            for _ in 0..(backslashes * 2) {
                out.push('\\');
            }
            out.push('"');
            out
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Appends a single timestamped line to `~/.jcode/restart-helper.log` (best-effort).
fn append_restart_helper_log(jcode_dir: &Path, message: &str) {
    let _ = fs::create_dir_all(jcode_dir);
    let now_secs = std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if let Ok(mut file) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(jcode_dir.join("restart-helper.log"))
    {
        let _ = writeln!(file, "[{now_secs}] {message}");
    }
}

/// Delegates process launch to the Desktop `explorer.exe` shell (`IShellWindows::FindWindowSW`),
/// escaping T3 Code's `KILL_ON_JOB_CLOSE` Windows Job Object and process tree while staying in the
/// interactive desktop session so the relaunched GUI window is visible.
#[cfg(windows)]
fn spawn_via_windows_desktop_shell(exe: &Path, args: &[String]) -> Result<(), String> {
    use std::os::windows::process::CommandExt;

    const SCRIPT: &str = "$s=[Activator]::CreateInstance([Type]::GetTypeFromCLSID([Guid]'9BA05972-F6A8-11CF-A442-00A0C90A8F39'));$h=0;$d=$s.FindWindowSW(0,$null,8,[ref]$h,1);if($null -eq $d -or $null -eq $d.Document){exit 2};$d.Document.Application.ShellExecute($env:T3CODE_JCODE_SHELL_EXE,$env:T3CODE_JCODE_SHELL_ARGS,'','open',0)";
    let arg_str = format_windows_shell_args(args);
    let output = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
            SCRIPT,
        ])
        .env("T3CODE_JCODE_SHELL_EXE", exe)
        .env("T3CODE_JCODE_SHELL_ARGS", &arg_str)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .output()
        .map_err(|e| format!("Failed to invoke powershell.exe for desktop ShellExecute: {e}"))?;
    if output.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        Err(format!(
            "Desktop ShellExecute failed (exit {:?}): {}",
            output.status.code(),
            if stderr.is_empty() {
                "no explorer.exe desktop shell"
            } else {
                &stderr
            }
        ))
    }
}

/// Spawns `t3code-jcode-acp experiments restart [--apply]` detached so it survives T3 shutting down this proxy.
pub fn spawn_detached_t3_restart(override_dir: Option<&str>, apply: bool) -> Result<(), String> {
    let exe = std::env::current_exe()
        .map_err(|e| format!("Failed to resolve current executable: {e}"))?;
    let mut args = vec!["experiments".to_string(), "restart".to_string()];
    if apply {
        args.push("--apply".to_string());
    }
    let effective_override = override_dir
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| crate::core::paths::non_empty_env("T3CODE_RESOURCES_DIR"));
    if let Some(dir) = effective_override.as_deref() {
        args.push("--t3-resources-dir".to_string());
        args.push(dir.to_string());
    }

    #[cfg(windows)]
    {
        match spawn_via_windows_desktop_shell(&exe, &args) {
            Ok(()) => return Ok(()),
            Err(err) => {
                let paths = AppPaths::from_env();
                append_restart_helper_log(
                    &paths.jcode_dir,
                    &format!("warning: {err}; falling back to direct detached spawn"),
                );
            }
        }
    }

    let mut cmd = Command::new(exe);
    cmd.args(&args);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP: detach cleanly without flashing a console.
        cmd.creation_flags(0x0800_0000 | 0x0000_0200);
    }
    cmd.spawn()
        .map(|_| ())
        .map_err(|e| format!("Failed to spawn restart helper: {e}"))
}

/// Prompts interactively (`[y/N]`) or honors `--restart` / `--no-restart` to restart T3 Code.
/// Returns `true` if T3 Code was restarted successfully.
pub fn prompt_restart_t3(
    override_dir: Option<&str>,
    apply_patch: bool,
    restart_flag: Option<bool>,
) -> bool {
    prompt_restart_t3_with_experiments(override_dir, apply_patch, None, restart_flag)
}

fn prompt_restart_t3_with_experiments(
    override_dir: Option<&str>,
    apply_patch: bool,
    desired_override: Option<EffectiveExperiments>,
    restart_flag: Option<bool>,
) -> bool {
    let should_restart = match restart_flag {
        Some(v) => v,
        None => {
            if !io::stdin().is_terminal() {
                return false;
            }
            let prompt = if apply_patch {
                "Close T3 Code, apply patch, and relaunch now? [y/N]: "
            } else {
                "Restart T3 Code now to activate? [y/N]: "
            };
            print!("\n{prompt}");
            let _ = io::stdout().flush();
            let mut input = String::new();
            if io::stdin().read_line(&mut input).is_err() {
                return false;
            }
            parse_yes_no(&input)
        }
    };
    if !should_restart {
        return false;
    }
    match restart_t3_code_with_experiments(override_dir, apply_patch, desired_override) {
        Ok(msg) => {
            println!("{msg}");
            true
        }
        Err(err) => {
            eprintln!("warning: {err}");
            false
        }
    }
}

/// Prints CLI usage for `t3code-jcode-acp experiments`.
fn print_experiments_help() {
    println!(
        "t3code-jcode-acp experiments — Manage experimental T3 full-support & server.asar patching

Usage:
  t3code-jcode-acp experiments [status]
  t3code-jcode-acp experiments enable <all|subagents|subproviders|limits|mcp|quota|updates|autopatch|autorestart>
  t3code-jcode-acp experiments disable <all|subagents|subproviders|limits|mcp|quota|updates|autopatch|autorestart>
  t3code-jcode-acp experiments apply [--all] [--t3-resources-dir <dir>] [--restart|--no-restart] [--dry-run]
  t3code-jcode-acp experiments revert [--t3-resources-dir <dir>] [--restart|--no-restart] [--dry-run]
  t3code-jcode-acp experiments restart [--apply] [--t3-resources-dir <dir>]
  t3code-jcode-acp experiments set-t3-dir <dir>
  t3code-jcode-acp experiments clear-t3-dir
  t3code-jcode-acp experiments reset [--restart|--no-restart]

Flags:
  subagents      Enable native T3 ACP subagent worker cards & lifecycle events
  subproviders   Expose structured subProvider / subProviders grouping in T3 model picker
  limits         Expand T3 acpRegistry bounds (1024 models, 256 choices, 32 descriptors)
  mcp            Tune T3 MCP exposure (disable deferred proxy filtering for full tools)
  quota          Expose J-Code / cached Antigravity quota bars in T3 sidebar /usage
  updates        Expose Provider update checks & one-click Update now in T3 Settings
  autopatch      Auto-patch T3 server.asar on --experiment launch when missing or stale
  autorestart    Auto-patch & restart T3 Code once per build on launch (falls back to prompt)
  all            Enable/disable all flags above (except autorestart, which stays opt-in)

Tip: You can also add `--experiment` or `--experiment=autorestart` in T3 Code's
     provider `Arguments` field for per-instance activation."
    );
}

/// Formats `T3PatchState` into a concise human-readable status string.
pub fn format_patch_state(state: &T3PatchState) -> String {
    match state {
        T3PatchState::NotFound => {
            "T3 installation not found (server.asar / standalone t3)".to_string()
        }
        T3PatchState::Unpatched => "unpatched (clean upstream)".to_string(),
        T3PatchState::Patched(caps) => format!("patched [{}]", caps.join(", ")),
        T3PatchState::DifferentCaps { current, desired } => format!(
            "stale patch (active: [{}], desired: [{}])",
            current.join(", "),
            desired.join(", ")
        ),
    }
}

/// Prints effective experiment flags and `server.asar` patch status to stdout.
fn print_experiments_status(paths: &AppPaths) {
    let cfg = read_acp_config(&paths.jcode_dir);
    let eff = resolve_effective_experiments(&cfg, None);
    let report = inspect_t3_patch(eff.t3_resources_dir.as_deref(), &eff);

    println!(
        "subagents:        {}",
        if eff.subagents { "on" } else { "off" }
    );
    println!(
        "subProviders:     {}",
        if eff.sub_providers { "on" } else { "off" }
    );
    println!(
        "acpLimits:        {}",
        if eff.acp_limits { "on" } else { "off" }
    );
    println!(
        "mcpExposure:      {}",
        if eff.mcp_exposure { "on" } else { "off" }
    );
    println!("quota:            {}", if eff.quota { "on" } else { "off" });
    println!(
        "providerUpdates:  {}",
        if eff.provider_updates { "on" } else { "off" }
    );
    println!(
        "autoPatch:        {}",
        if eff.auto_patch { "on" } else { "off" }
    );
    println!(
        "autoRestart:      {}",
        if eff.auto_restart { "on" } else { "off" }
    );
    println!(
        "T3 Resources Dir: {}",
        report
            .asar_path
            .as_ref()
            .and_then(|p| p.parent())
            .map(|p| p.display().to_string())
            .or_else(|| eff.t3_resources_dir.clone())
            .unwrap_or_else(|| "(not found — use set-t3-dir)".to_string())
    );
    println!("T3 server.asar:   {}", format_patch_state(&report.state));
    println!(
        "ASAR Backup:      {}",
        if report.has_backup {
            report
                .backup_path
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "present".to_string())
        } else {
            "none".to_string()
        }
    );
    if let Some(live) = read_live_patched_caps_from_env() {
        println!("Live T3 Process:  patched [{}]", live.join(", "));
    }
}

/// Executes `t3code-jcode-acp experiments` and returns a process exit code (`0` or `1`).
pub async fn run_experiments(args: &[String]) -> i32 {
    let paths = AppPaths::from_env();
    let sub = args
        .first()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "status".to_string());
    let rest = if args.len() > 1 { &args[1..] } else { &[] };

    match sub.as_str() {
        "--help" | "-h" | "help" => {
            print_experiments_help();
            0
        }
        "status" | "show" | "list" => {
            print_experiments_status(&paths);
            0
        }
        "enable" => {
            let spec = if rest.is_empty() {
                "all".to_string()
            } else {
                rest.join(",")
            };
            let mut exp = read_acp_config(&paths.jcode_dir).experiments;
            if let Err(err) = exp.apply_spec(&spec) {
                eprintln!("{err}");
                return 1;
            }
            if let Err(err) = update_acp_config(
                AcpConfigPatch {
                    experiments: Some(exp),
                    ..AcpConfigPatch::default()
                },
                &paths.jcode_dir,
            ) {
                eprintln!("Failed to update acp-config.json: {err}");
                return 1;
            }
            clear_model_caches(&paths);
            println!("Enabled experiments: {spec}");
            0
        }
        "disable" => {
            let spec = if rest.is_empty() {
                "no-all".to_string()
            } else {
                rest.iter()
                    .map(|t| format!("no-{}", t.trim().trim_start_matches("no-")))
                    .collect::<Vec<_>>()
                    .join(",")
            };
            let mut exp = read_acp_config(&paths.jcode_dir).experiments;
            if let Err(err) = exp.apply_spec(&spec) {
                eprintln!("{err}");
                return 1;
            }
            if let Err(err) = update_acp_config(
                AcpConfigPatch {
                    experiments: Some(exp),
                    ..AcpConfigPatch::default()
                },
                &paths.jcode_dir,
            ) {
                eprintln!("Failed to update acp-config.json: {err}");
                return 1;
            }
            clear_model_caches(&paths);
            println!("Updated experiments: {spec}");
            0
        }
        "set-t3-dir" => {
            let Some(dir) = rest.first().map(|s| s.trim()).filter(|s| !s.is_empty()) else {
                eprintln!("Usage: t3code-jcode-acp experiments set-t3-dir <dir>");
                return 1;
            };
            let mut exp = read_acp_config(&paths.jcode_dir).experiments;
            exp.t3_resources_dir = Some(dir.to_string());
            if let Err(err) = update_acp_config(
                AcpConfigPatch {
                    experiments: Some(exp),
                    ..AcpConfigPatch::default()
                },
                &paths.jcode_dir,
            ) {
                eprintln!("Failed to update acp-config.json: {err}");
                return 1;
            }
            println!("Set T3 resources directory: {dir}");
            0
        }
        "clear-t3-dir" => {
            let mut exp = read_acp_config(&paths.jcode_dir).experiments;
            exp.t3_resources_dir = None;
            if let Err(err) = update_acp_config(
                AcpConfigPatch {
                    experiments: Some(exp),
                    ..AcpConfigPatch::default()
                },
                &paths.jcode_dir,
            ) {
                eprintln!("Failed to update acp-config.json: {err}");
                return 1;
            }
            println!("Cleared T3 resources directory override.");
            0
        }
        "apply" | "patch" => {
            let mut dry_run = false;
            let mut use_all = false;
            let mut restart_flag: Option<bool> = None;
            let mut dir_override: Option<String> = None;
            let mut i = 0;
            while i < rest.len() {
                let arg = rest[i].as_str();
                if arg == "--dry-run" {
                    dry_run = true;
                } else if arg == "--all" || arg == "all" {
                    use_all = true;
                } else if arg == "--restart" || arg == "-y" {
                    restart_flag = Some(true);
                } else if arg == "--no-restart" {
                    restart_flag = Some(false);
                } else if arg == "--t3-resources-dir" && i + 1 < rest.len() {
                    dir_override = Some(rest[i + 1].clone());
                    i += 1;
                } else if let Some(val) = arg.strip_prefix("--t3-resources-dir=") {
                    dir_override = Some(val.to_string());
                } else {
                    eprintln!("Unknown apply option: {arg}");
                    return 1;
                }
                i += 1;
            }
            let cfg = read_acp_config(&paths.jcode_dir);
            let mut eff = resolve_effective_experiments(&cfg, None);
            if use_all || !eff.needs_asar_patch() {
                eff.set_all(true);
            }
            let effective_dir = dir_override.or(eff.t3_resources_dir.clone());
            match apply_t3_patch(effective_dir.as_deref(), &eff, dry_run) {
                Ok(report) => {
                    let prefix = if dry_run { "[dry-run] " } else { "" };
                    let target = report
                        .asar_path
                        .as_ref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|| "server.asar".to_string());
                    if report.changed {
                        clear_model_caches(&paths);
                        println!(
                            "{prefix}Patched {target} ({}) — restart T3 Code to activate.",
                            format_patch_state(&report.state)
                        );
                        if !dry_run {
                            prompt_restart_t3(effective_dir.as_deref(), false, restart_flag);
                        }
                    } else {
                        println!(
                            "{prefix}No changes needed for {target} ({}).",
                            format_patch_state(&report.state)
                        );
                    }
                    for warning in &report.warnings {
                        eprintln!("warning: {warning}");
                    }
                    0
                }
                Err(err) => {
                    let is_locked = !dry_run && err.contains("close T3 Code and retry");
                    let can_prompt_or_restart = restart_flag == Some(true)
                        || (restart_flag.is_none() && io::stdin().is_terminal());
                    if is_locked && can_prompt_or_restart {
                        println!("T3 Code is currently running and locking server.asar.");
                        if prompt_restart_t3_with_experiments(
                            effective_dir.as_deref(),
                            true,
                            Some(eff),
                            restart_flag,
                        ) {
                            return 0;
                        }
                        return 1;
                    }
                    eprintln!("Failed to patch T3 server.asar: {err}");
                    1
                }
            }
        }
        "revert" | "unpatch" => {
            let mut dry_run = false;
            let mut restart_flag: Option<bool> = None;
            let mut dir_override: Option<String> = None;
            let mut i = 0;
            while i < rest.len() {
                let arg = rest[i].as_str();
                if arg == "--dry-run" {
                    dry_run = true;
                } else if arg == "--restart" || arg == "-y" {
                    restart_flag = Some(true);
                } else if arg == "--no-restart" {
                    restart_flag = Some(false);
                } else if arg == "--t3-resources-dir" && i + 1 < rest.len() {
                    dir_override = Some(rest[i + 1].clone());
                    i += 1;
                } else if let Some(val) = arg.strip_prefix("--t3-resources-dir=") {
                    dir_override = Some(val.to_string());
                } else {
                    eprintln!("Unknown revert option: {arg}");
                    return 1;
                }
                i += 1;
            }
            let cfg = read_acp_config(&paths.jcode_dir);
            let effective_dir = dir_override.or(cfg.experiments.t3_resources_dir);
            match revert_t3_patch(effective_dir.as_deref(), dry_run) {
                Ok(report) => {
                    let prefix = if dry_run { "[dry-run] " } else { "" };
                    if report.changed {
                        clear_model_caches(&paths);
                        println!(
                            "{prefix}Restored {} from backup — restart T3 Code to apply.",
                            report
                                .asar_path
                                .map(|p| p.display().to_string())
                                .unwrap_or_else(|| "server.asar".to_string())
                        );
                        if !dry_run {
                            prompt_restart_t3(effective_dir.as_deref(), false, restart_flag);
                        }
                    } else if !report.warnings.is_empty() {
                        for warning in &report.warnings {
                            println!("{prefix}{warning}");
                        }
                    } else {
                        println!("{prefix}No backup patch found to revert.");
                    }
                    0
                }
                Err(err) => {
                    eprintln!("Failed to revert T3 server.asar: {err}");
                    1
                }
            }
        }
        "restart" => {
            let mut apply_patch = false;
            let mut dir_override: Option<String> = None;
            let mut i = 0;
            while i < rest.len() {
                let arg = rest[i].as_str();
                if arg == "--apply" {
                    apply_patch = true;
                } else if arg == "--t3-resources-dir" && i + 1 < rest.len() {
                    dir_override = Some(rest[i + 1].clone());
                    i += 1;
                } else if let Some(val) = arg.strip_prefix("--t3-resources-dir=") {
                    dir_override = Some(val.to_string());
                } else {
                    eprintln!("Unknown restart option: {arg}");
                    return 1;
                }
                i += 1;
            }
            match restart_t3_code(dir_override.as_deref(), apply_patch) {
                Ok(msg) => {
                    if !io::stderr().is_terminal() {
                        append_restart_helper_log(&paths.jcode_dir, &format!("ok: {msg}"));
                    }
                    println!("{msg}");
                    0
                }
                Err(err) => {
                    if !io::stderr().is_terminal() {
                        append_restart_helper_log(&paths.jcode_dir, &format!("error: {err}"));
                    }
                    eprintln!("{err}");
                    1
                }
            }
        }
        "reset" => {
            let mut restart_flag: Option<bool> = None;
            for arg in rest {
                if arg == "--restart" || arg == "-y" {
                    restart_flag = Some(true);
                } else if arg == "--no-restart" {
                    restart_flag = Some(false);
                }
            }
            let cur = read_acp_config(&paths.jcode_dir);
            let exp = ExperimentsConfig {
                t3_resources_dir: cur.experiments.t3_resources_dir.clone(),
                ..ExperimentsConfig::default()
            };
            if let Err(err) = update_acp_config(
                AcpConfigPatch {
                    experiments: Some(exp),
                    ..AcpConfigPatch::default()
                },
                &paths.jcode_dir,
            ) {
                eprintln!("Failed to reset acp-config.json: {err}");
                return 1;
            }
            let reverted = revert_t3_patch(cur.experiments.t3_resources_dir.as_deref(), false)
                .map(|r| r.changed)
                .unwrap_or(false);
            clear_model_caches(&paths);
            println!(
                "Reset experiments to default (all disabled) and reverted any server.asar patch."
            );
            if reverted {
                prompt_restart_t3(
                    cur.experiments.t3_resources_dir.as_deref(),
                    false,
                    restart_flag,
                );
            }
            0
        }
        other => {
            let _ = EffectiveExperiments::default();
            eprintln!("Unknown experiments subcommand: {other}");
            print_experiments_help();
            1
        }
    }
}

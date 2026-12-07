use crate::accounts::discovery::{
    AccountMode, ActiveAccountState, AntigravityAccountOption, AntigravityUsageLimits,
    AntigravityUsageWindow, discover_native_jcode_antigravity_account,
    discover_t3_antigravity_accounts, load_t3_antigravity_cache_meta,
    resolve_active_antigravity_account, write_account_state_file,
};
use crate::core::config::{AccountSource, read_acp_config};
use crate::core::paths::{
    AppPaths, atomic_write_json_pretty, env_with_fallback, non_empty_env, unix_millis_now,
};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime};

const WINDOW_ORDER: &[&str] = &["gemini-5h", "gemini-weekly", "3p-5h", "3p-weekly"];

fn window_label(id: &str, fallback: Option<&str>) -> String {
    match id {
        "gemini-5h" => "Gemini 5h".to_string(),
        "gemini-weekly" => "Gemini Weekly".to_string(),
        "3p-5h" => "Claude/GPT 5h".to_string(),
        "3p-weekly" => "Claude/GPT Wk".to_string(),
        _ => fallback.unwrap_or(id).to_string(),
    }
}

fn jcode_cli_env_overrides(paths: &AppPaths) -> Vec<(String, String)> {
    if non_empty_env("JCODE_ANTIGRAVITY_CLI").is_none() && paths.agy_shim_path.exists() {
        vec![(
            "JCODE_ANTIGRAVITY_CLI".to_string(),
            paths.agy_shim_path.to_string_lossy().into_owned(),
        )]
    } else {
        Vec::new()
    }
}

fn is_same_account(current: &ActiveAccountState, acc: &AntigravityAccountOption) -> bool {
    if current.is_jcode() || acc.mode == AccountMode::Jcode {
        return current.is_jcode() && acc.mode == AccountMode::Jcode;
    }
    if !current.hash.is_empty() && !acc.hash.is_empty() && current.hash == acc.hash {
        return true;
    }
    if !current.email.is_empty()
        && !acc.email.is_empty()
        && current.email.eq_ignore_ascii_case(&acc.email)
    {
        return true;
    }
    false
}

fn load_t3_usage_limits(t3_dir: &Path) -> HashMap<String, AntigravityUsageLimits> {
    let mut map = HashMap::new();
    for (hash, meta) in load_t3_antigravity_cache_meta(t3_dir) {
        if let Some(limits) = meta.usage_limits {
            map.insert(hash, limits);
        }
    }
    map
}

fn format_duration_short(ms: i64) -> String {
    let mins = ((ms as f64) / 60_000.0).round().max(0.0) as i64;
    if mins < 60 {
        return format!("{mins}m");
    }
    let hours = mins / 60;
    if hours < 48 {
        let rem_m = mins % 60;
        return if rem_m > 0 {
            format!("{hours}h{rem_m}m")
        } else {
            format!("{hours}h")
        };
    }
    let days = hours / 24;
    let rem_h = hours % 24;
    if rem_h > 0 {
        format!("{days}d{rem_h}h")
    } else {
        format!("{days}d")
    }
}

fn format_age(iso: Option<&str>) -> String {
    let Some(s) = iso else {
        return String::new();
    };
    let Ok(dt) = DateTime::parse_from_rfc3339(s) else {
        return String::new();
    };
    let ms = (unix_millis_now() as i64) - dt.timestamp_millis();
    if ms < 0 {
        return String::new();
    }
    format!("{} ago", format_duration_short(ms))
}

fn make_bar(left_percent: f64, width: usize) -> String {
    let clamped = left_percent.clamp(0.0, 100.0);
    let filled = ((clamped / 100.0) * (width as f64)).round() as usize;
    let filled = filled.min(width);
    format!("{}{}", "■".repeat(filled), "□".repeat(width - filled))
}

fn format_account_bars(limits: Option<&AntigravityUsageLimits>) -> Vec<String> {
    let Some(lim) = limits else {
        return vec!["  (no T3 limit cache)".to_string()];
    };
    let by_id: HashMap<&str, &AntigravityUsageWindow> =
        lim.windows.iter().map(|w| (w.id.as_str(), w)).collect();
    let now_ms = unix_millis_now() as i64;
    let mut lines = Vec::new();
    for id in WINDOW_ORDER {
        let Some(w) = by_id.get(id) else {
            continue;
        };
        let label = format!("{:<14}", window_label(id, w.label.as_deref()));
        let left_percent = (100.0 - w.used_percent).clamp(0.0, 100.0);
        let bar = make_bar(left_percent, 15);
        let pct = format!("{:>3}%", left_percent.round() as i64);
        let reset = if w.used_percent > 0.0
            && let Some(ref ra) = w.resets_at
            && let Ok(dt) = DateTime::parse_from_rfc3339(ra)
        {
            format!(
                " (resets in {})",
                format_duration_short(dt.timestamp_millis() - now_ms)
            )
        } else {
            String::new()
        };
        lines.push(format!("  {label}: {bar} {pct} left{reset}"));
    }
    if lines.is_empty() {
        vec!["  (no windows)".to_string()]
    } else {
        lines
    }
}

#[derive(Deserialize)]
struct AgyUsageBucket {
    id: Option<String>,
    name: Option<String>,
    remaining_fraction: Option<f64>,
    reset_time: Option<String>,
}

#[derive(Deserialize)]
struct AgyUsageGroup {
    buckets: Option<Vec<AgyUsageBucket>>,
}

#[derive(Deserialize)]
struct AgyUsageData {
    groups: Option<Vec<AgyUsageGroup>>,
}

#[derive(Deserialize)]
struct AgyUsageCommand {
    data: Option<AgyUsageData>,
}

#[derive(Deserialize)]
struct AgyUsagePayload {
    status: Option<String>,
    command: Option<AgyUsageCommand>,
}

pub fn parse_agy_usage_json(stdout: &str) -> Option<AntigravityUsageLimits> {
    let parsed: AgyUsagePayload = serde_json::from_str(stdout.trim()).ok()?;
    if parsed.status.as_deref() != Some("SUCCESS") {
        return None;
    }
    let groups = parsed.command?.data?.groups?;
    let mut windows = Vec::new();
    for group in groups {
        for bucket in group.buckets.unwrap_or_default() {
            let (Some(id), Some(frac)) = (bucket.id, bucket.remaining_fraction) else {
                continue;
            };
            if !frac.is_finite() {
                continue;
            }
            let used_percent = ((1.0 - frac) * 100.0).clamp(0.0, 100.0);
            let resets_at = bucket.reset_time.and_then(|rt| {
                DateTime::parse_from_rfc3339(&rt)
                    .ok()
                    .filter(|dt| dt.timestamp_millis() > 0)
                    .map(|_| rt)
            });
            windows.push(AntigravityUsageWindow {
                label: Some(bucket.name.unwrap_or_else(|| id.clone())),
                id,
                used_percent,
                resets_at,
            });
        }
    }
    if windows.is_empty() {
        None
    } else {
        Some(AntigravityUsageLimits {
            checked_at: Some(Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)),
            live: Some(true),
            windows,
        })
    }
}

async fn probe_live_account_limits(
    account: AntigravityAccountOption,
    paths: AppPaths,
) -> Option<AntigravityUsageLimits> {
    if account.mode != AccountMode::T3
        || !Path::new(&paths.agy_bin).exists()
        || !account.token_path.exists()
    {
        return None;
    }
    let t3_ag_dir = paths
        .t3_dir
        .join("userdata")
        .join("providers")
        .join("antigravity");
    let usage_home = t3_ag_dir.join(&account.hash).join("usage-home");
    let usage_token_path = usage_home
        .join(".gemini")
        .join("antigravity-cli")
        .join("antigravity-oauth-token");

    if let Some(parent) = usage_token_path.parent() {
        if fs::create_dir_all(parent).is_err() {
            return None;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        }
    }
    if fs::copy(&account.token_path, &usage_token_path).is_err() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&usage_token_path, fs::Permissions::from_mode(0o600));
    }

    let ssh_conn =
        non_empty_env("SSH_CONNECTION").unwrap_or_else(|| "127.0.0.1 0 127.0.0.1 0".into());
    let mut cmd = tokio::process::Command::new(&paths.agy_bin);
    cmd.args(["usage", "--json"])
        .current_dir(&usage_home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .env("HOME", &usage_home)
        .env("USERPROFILE", &usage_home)
        .env("SSH_CONNECTION", ssh_conn)
        .env("AGY_ACP_FORCE_FILE_STORAGE", "1")
        .env("AGY_CLI_DISABLE_AUTO_UPDATE", "true");

    let out = tokio::time::timeout(Duration::from_secs(15), cmd.output())
        .await
        .ok()?
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    parse_agy_usage_json(&stdout)
}

async fn load_limits_map(
    accounts: &[AntigravityAccountOption],
    paths: &AppPaths,
    live: bool,
) -> (HashMap<String, AntigravityUsageLimits>, usize) {
    let mut by_hash = load_t3_usage_limits(&paths.t3_dir);
    if !live {
        return (by_hash, 0);
    }
    let futs = accounts
        .iter()
        .cloned()
        .map(|acc| probe_live_account_limits(acc, paths.clone()));
    let results = futures_util::future::join_all(futs).await;
    let mut live_count = 0usize;
    for (acc, res) in accounts.iter().zip(results) {
        if let Some(lim) = res
            && !acc.hash.is_empty()
        {
            by_hash.insert(acc.hash.clone(), lim);
            live_count += 1;
        }
    }
    (by_hash, live_count)
}

async fn format_accounts_with_bars(
    accounts: &[AntigravityAccountOption],
    native_account: Option<&AntigravityAccountOption>,
    current: &ActiveAccountState,
    paths: &AppPaths,
    show_header: bool,
    show_usage_hint: bool,
    live: bool,
) -> String {
    let (limits_map, live_count) = load_limits_map(accounts, paths, live).await;
    let source_note = if live && !accounts.is_empty() && live_count == accounts.len() {
        "live via agy usage".to_string()
    } else if live && live_count > 0 {
        format!("live {live_count}/{}, rest from T3 cache", accounts.len())
    } else {
        let mut newest: Option<String> = None;
        for lim in limits_map.values() {
            if let Some(ref c) = lim.checked_at
                && newest.as_ref().is_none_or(|n| c > n)
            {
                newest = Some(c.clone());
            }
        }
        match newest {
            Some(ts) => format!("T3 cache, checked {}", format_age(Some(&ts))),
            None => "no cache".to_string(),
        }
    };

    let mut out = String::new();
    if show_header {
        let _ = writeln!(out, "Antigravity Limits ({source_note})");
        let _ = writeln!(
            out,
            "------------------------------------------------------------"
        );
    } else {
        let _ = writeln!(out, "Google Antigravity accounts ({source_note}):");
    }

    for (i, acc) in accounts.iter().enumerate() {
        let mark = if is_same_account(current, acc) {
            "*"
        } else {
            " "
        };
        let _ = writeln!(
            out,
            "{mark} [{}] {:<5} — {} ({})",
            i + 1,
            acc.alias,
            acc.label,
            acc.email
        );
        for line in format_account_bars(limits_map.get(&acc.hash)) {
            let _ = writeln!(out, "{line}");
        }
        if i + 1 < accounts.len() {
            let _ = writeln!(out);
        }
    }

    if let Some(native) = native_account {
        if !accounts.is_empty() {
            let _ = writeln!(out);
        }
        let mark = if is_same_account(current, native) {
            "*"
        } else {
            " "
        };
        let email_part = if native.email.is_empty() {
            String::new()
        } else {
            format!(" ({})", native.email)
        };
        let _ = writeln!(out, "{mark} [jcode] {}{email_part}", native.label);
    }

    if show_usage_hint {
        let _ = writeln!(
            out,
            "\nUsage: t3code-jcode-acp switch-ag <alias|email|number|jcode|sync|list|limits> [--live] [--restart]"
        );
    }

    out.trim_end().to_string()
}

fn with_switch_lock<T, F>(jcode_dir: &Path, f: F) -> T
where
    F: FnOnce() -> T,
{
    let _ = fs::create_dir_all(jcode_dir);
    let lock_path = jcode_dir.join("antigravity_oauth.switch.lock");
    let deadline = SystemTime::now() + Duration::from_millis(4000);
    let stale_dur = Duration::from_millis(6000);
    let mut locked = false;

    while SystemTime::now() < deadline {
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock_path)
        {
            Ok(mut file) => {
                let _ = writeln!(file, "{}", std::process::id());
                locked = true;
                break;
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                if let Ok(meta) = fs::metadata(&lock_path)
                    && let Ok(mtime) = meta.modified()
                    && SystemTime::now().duration_since(mtime).unwrap_or_default() > stale_dur
                {
                    let _ = fs::remove_file(&lock_path);
                    continue;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(_) => break,
        }
    }

    let result = f();
    if locked {
        let _ = fs::remove_file(&lock_path);
    }
    result
}

fn stop_jcode_daemon_if_requested(
    restart_daemon: bool,
    paths: &AppPaths,
    cli_env: &[(String, String)],
) {
    if !restart_daemon {
        return;
    }
    let mut cmd = Command::new(&paths.jcode_bin);
    cmd.args(["server", "stop", "--no-update"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    for (k, v) in cli_env {
        cmd.env(k, v);
    }
    let _ = cmd.output();
}

#[derive(Serialize)]
struct SwitchOauthPayload<'a> {
    access_token: &'a str,
    refresh_token: &'a str,
    expires_at: u64,
    email: &'a str,
    project_id: &'a str,
}

fn switch_to(account: &AntigravityAccountOption, restart_daemon: bool, paths: &AppPaths) -> String {
    let _ = fs::create_dir_all(&paths.jcode_dir);
    let ag_active_path = paths.jcode_dir.join("ag-active.json");
    let jcode_oauth_path = paths.jcode_dir.join("antigravity_oauth.json");
    let jcode_oauth_bak = paths.jcode_dir.join("antigravity_oauth.bak");
    let cli_env = jcode_cli_env_overrides(paths);
    let mut out = String::new();

    if account.mode == AccountMode::Jcode {
        let _ = write_account_state_file(
            &ag_active_path,
            &ActiveAccountState {
                mode: "jcode".to_string(),
                hash: String::new(),
                alias: "jcode".to_string(),
                email: account.email.clone(),
                updated_at: Some(unix_millis_now()),
            },
        );
        stop_jcode_daemon_if_requested(restart_daemon, paths, &cli_env);
        let email_part = if account.email.is_empty() {
            String::new()
        } else {
            format!("{} | ", account.email)
        };
        let _ = writeln!(
            out,
            "Switched jcode Antigravity -> jcode ({email_part}{})",
            account.label
        );
        if restart_daemon {
            let _ = writeln!(
                out,
                "jcode daemon stopped (will auto-start with native account on next request)."
            );
        }
        return out.trim_end().to_string();
    }

    if jcode_oauth_path.exists() {
        let _ = fs::copy(&jcode_oauth_path, &jcode_oauth_bak);
    }
    let payload = SwitchOauthPayload {
        access_token: &account.access_token,
        refresh_token: &account.refresh_token,
        expires_at: account.expires_at,
        email: &account.email,
        project_id: &account.project_id,
    };
    let _ = atomic_write_json_pretty(&jcode_oauth_path, &payload);
    let _ = write_account_state_file(
        &ag_active_path,
        &ActiveAccountState {
            mode: "t3".to_string(),
            hash: account.hash.clone(),
            alias: account.alias.clone(),
            email: account.email.clone(),
            updated_at: Some(unix_millis_now()),
        },
    );

    stop_jcode_daemon_if_requested(restart_daemon, paths, &cli_env);

    let mut auth_summary = String::new();
    let mut cmd = Command::new(&paths.jcode_bin);
    cmd.args(["auth", "status", "--no-update"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    for (k, v) in &cli_env {
        cmd.env(k, v);
    }
    if let Ok(res) = cmd.output()
        && res.status.success()
    {
        let stdout = String::from_utf8_lossy(&res.stdout);
        if let Some(line) = stdout.lines().find(|l| l.starts_with("antigravity\t")) {
            auth_summary = line.trim().to_string();
        }
    }

    let _ = writeln!(
        out,
        "Switched jcode Antigravity -> {} ({} | {})",
        account.alias, account.email, account.label
    );
    if restart_daemon {
        let _ = writeln!(
            out,
            "jcode daemon stopped (will auto-start with new account on next request)."
        );
    }
    if !auth_summary.is_empty() {
        let _ = writeln!(out, "jcode auth: {auth_summary}");
    }

    out.trim_end().to_string()
}

pub async fn execute_switch_ag(
    raw_args: &[String],
    paths: &AppPaths,
    instance_state_path: Option<&Path>,
) -> (i32, String, String) {
    let restart_daemon = raw_args.iter().any(|a| a == "--restart" || a == "-r");
    let force_live = raw_args.iter().any(|a| a == "--live" || a == "-f");
    let force_cache = raw_args.iter().any(|a| a == "--cache");
    let args: Vec<&str> = raw_args
        .iter()
        .map(String::as_str)
        .filter(|a| !matches!(*a, "--restart" | "-r" | "--live" | "-f" | "--cache"))
        .collect();
    let cmd = args
        .first()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "list".to_string());

    if cmd == "best" {
        return (
            1,
            String::new(),
            "Auto-switching (`best`) was removed for ToS compliance. Pick an account manually with: t3code-jcode-acp switch-ag <alias|email|number|jcode> or the T3 Code Account menu.".to_string(),
        );
    }

    let acp_config = read_acp_config(&paths.jcode_dir);
    let t3_accounts = discover_t3_antigravity_accounts(&paths.t3_dir);
    let include_placeholder =
        acp_config.account_source == AccountSource::Jcode || t3_accounts.is_empty();
    let native_account = discover_native_jcode_antigravity_account(
        &paths.home_dir,
        &paths.jcode_dir,
        &t3_accounts,
        include_placeholder,
    );

    let env_state_path = instance_state_path.map(PathBuf::from).or_else(|| {
        env_with_fallback("T3CODE_JCODE_AG_STATE_PATH", "JCODE_AG_STATE_PATH").map(PathBuf::from)
    });
    let current = resolve_active_antigravity_account(
        acp_config.account_source,
        env_state_path.as_deref(),
        paths,
    );

    if t3_accounts.is_empty() && native_account.is_none() {
        let t3_ag_dir = paths
            .t3_dir
            .join("userdata")
            .join("providers")
            .join("antigravity");
        return (
            1,
            String::new(),
            format!("No Antigravity accounts found in {}", t3_ag_dir.display()),
        );
    }

    if matches!(cmd.as_str(), "list" | "status" | "-l" | "--list") {
        let text = format_accounts_with_bars(
            &t3_accounts,
            native_account.as_ref(),
            &current,
            paths,
            false,
            true,
            force_live && !force_cache,
        )
        .await;
        return (0, text, String::new());
    }

    if matches!(cmd.as_str(), "limits" | "usage") {
        let text = format_accounts_with_bars(
            &t3_accounts,
            native_account.as_ref(),
            &current,
            paths,
            true,
            false,
            !force_cache,
        )
        .await;
        return (0, text, String::new());
    }

    if cmd == "jcode" || cmd == "native" {
        let target_native = native_account.or_else(|| {
            discover_native_jcode_antigravity_account(
                &paths.home_dir,
                &paths.jcode_dir,
                &t3_accounts,
                true,
            )
        });
        let Some(acc) = target_native else {
            return (
                1,
                String::new(),
                "Native J-Code account option is unavailable.".to_string(),
            );
        };
        let msg = with_switch_lock(&paths.jcode_dir, || switch_to(&acc, restart_daemon, paths));
        return (0, msg, String::new());
    }

    if cmd == "sync" {
        if current.email.is_empty() && current.hash.is_empty() && !current.is_jcode() {
            return (
                1,
                String::new(),
                "No active jcode Antigravity account to sync. Run: t3code-jcode-acp switch-ag <alias>".to_string(),
            );
        }
        if current.is_jcode()
            && let Some(native) = native_account
        {
            let msg = with_switch_lock(&paths.jcode_dir, || {
                switch_to(&native, restart_daemon, paths)
            });
            return (0, msg, String::new());
        }
        let Some(matched) = t3_accounts.iter().find(|a| is_same_account(&current, a)) else {
            let ident = if current.email.is_empty() {
                &current.hash
            } else {
                &current.email
            };
            return (
                1,
                String::new(),
                format!("Active jcode account ({ident}) not found in T3 Code profiles."),
            );
        };
        let msg = with_switch_lock(&paths.jcode_dir, || {
            switch_to(matched, restart_daemon, paths)
        });
        return (0, msg, String::new());
    }

    let num = cmd.parse::<usize>().ok();
    let target = num
        .and_then(|n| {
            if n >= 1 && n <= t3_accounts.len() {
                Some(&t3_accounts[n - 1])
            } else {
                None
            }
        })
        .or_else(|| {
            t3_accounts.iter().find(|a| {
                a.alias.eq_ignore_ascii_case(&cmd)
                    || a.email.eq_ignore_ascii_case(&cmd)
                    || a.email.to_ascii_lowercase().starts_with(&cmd)
                    || a.hash.to_ascii_lowercase().starts_with(&cmd)
            })
        });

    let Some(acc) = target else {
        let list_text = format_accounts_with_bars(
            &t3_accounts,
            native_account.as_ref(),
            &current,
            paths,
            false,
            true,
            false,
        )
        .await;
        let requested = args.first().copied().unwrap_or("");
        return (1, list_text, format!("Account \"{requested}\" not found."));
    };

    let msg = with_switch_lock(&paths.jcode_dir, || switch_to(acc, restart_daemon, paths));
    (0, msg, String::new())
}

pub async fn run_cli(args: &[String]) -> i32 {
    let paths = AppPaths::from_env();
    let (code, stdout, stderr) = execute_switch_ag(args, &paths, None).await;
    if !stderr.is_empty() {
        eprintln!("{stderr}");
    }
    if !stdout.is_empty() {
        println!("{stdout}");
    }
    code
}

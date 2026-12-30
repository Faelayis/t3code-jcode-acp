//! Manual-only Antigravity account switcher and live quota probe (`switch-ag`).
//!
//! Serves both the standalone `switch-ag` CLI (`run_cli`) and the ACP proxy's
//! interactive account/limits commands (`execute_switch_ag`).
//!
//! ToS-safety invariant:
//! - Account selection is strictly manual (`switch-ag best` exits `1`); no background quota polling,
//!   pre-flight auto-switching, or 429 retry loops are ever performed.
//! - Live quota checks isolate `agy usage --json` in a temporary `usage-home` with scrubbed env vars,
//!   and sort returned windows `Gemini` before `Claude/GPT`, `5h` before `weekly`.

// Ref: refs/t3code/main/apps/server/src/provider/antigravityUsageLimits.ts (antigravityUsageOutputToLimits, makeAntigravityUsageProbe)
// Ref: refs/t3code/main/packages/shared/src/usageLimits.ts (sortUsageWindows)
// Ref: refs/t3code/main/apps/server/src/provider/antigravityAuthSupport.ts (antigravityUsageEnvironment)
// Ref: refs/jcode/master/crates/jcode-base/src/auth/antigravity.rs (AntigravityTokens)

use crate::accounts::discovery::{
    AccountMode, ActiveAccountState, AntigravityAccountOption, AntigravityUsageLimits,
    AntigravityUsageWindow, discover_native_jcode_antigravity_account,
    discover_t3_antigravity_accounts, load_t3_antigravity_cache_meta,
    resolve_active_antigravity_account, write_account_state_file,
};
use crate::core::paths::{
    ANTIGRAVITY_SSH_CONNECTION_FALLBACK, AppPaths, CommandSearchEnv,
    apply_scrubbed_antigravity_env_tokio, atomic_write_json_pretty, command_exists_or_on_path,
    env_with_fallback, non_empty_env, resolve_antigravity_ca_bundle, unix_millis_now,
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

// Ref: refs/t3code/main/apps/server/src/provider/antigravityUsageLimits.ts (30 seconds timeout)
/// Maximum duration (in seconds) allowed for a single `agy usage --json` subprocess probe.
const ANTIGRAVITY_USAGE_TIMEOUT_SECS: u64 = 30;

/// Maps canonical Antigravity bucket IDs to compact labels aligned in quota bar columns.
///
/// Falls back to `fallback` or `id` for unrecognized bucket identifiers.
fn window_label(id: &str, fallback: Option<&str>) -> String {
    match id {
        "gemini-5h" => "Gemini 5h".to_string(),
        "gemini-weekly" => "Gemini Weekly".to_string(),
        "3p-5h" => "Claude/GPT 5h".to_string(),
        "3p-weekly" => "Claude/GPT Wk".to_string(),
        _ => fallback.unwrap_or(id).to_string(),
    }
}

/// Builds `JCODE_ANTIGRAVITY_CLI` override pointing to `agy-shim` when not already set.
///
/// Ensures `jcode` server/auth subcommands invoked by `switch-ag` use T3 Code profile isolation
/// whenever `paths.agy_shim_path` exists on disk.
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

/// Returns `true` when `current` active account state refers to the same profile as `acc`.
///
/// Native `Jcode` entries only match `Jcode` state; `T3` profiles match by `hash` first and
/// fall back to case-insensitive `email` comparison.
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

/// Loads cached quota limits from T3 Code's `caches/*.json`, keyed by `sha256(instance_id)`.
fn load_t3_usage_limits(t3_dir: &Path) -> HashMap<String, AntigravityUsageLimits> {
    let mut map = HashMap::new();
    for (hash, meta) in load_t3_antigravity_cache_meta(t3_dir) {
        if let Some(limits) = meta.usage_limits {
            map.insert(hash, limits);
        }
    }
    map
}

/// Formats a millisecond duration into a compact human string (`"15m"`, `"6h30m"`, or `"2d4h"`).
///
/// Rounds to the nearest minute (clamping negative spans to `0m`), switches from hours to
/// days at 48 hours, and omits zero trailing minutes/hours.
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

/// Formats an optional RFC 3339 timestamp as `"<duration> ago"` relative to current UTC time.
///
/// Returns an empty string when `iso` is missing, invalid, or in the future.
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

/// Renders a fixed-width Unicode progress bar (`■` remaining, `□` used) for `left_percent`.
///
/// Clamps `left_percent` to `0.0..=100.0` and caps filled cells at `width`.
fn make_bar(left_percent: f64, width: usize) -> String {
    let clamped = left_percent.clamp(0.0, 100.0);
    let filled = ((clamped / 100.0) * (width as f64)).round() as usize;
    let filled = filled.min(width);
    format!("{}{}", "■".repeat(filled), "□".repeat(width - filled))
}

// Ref: refs/t3code/main/packages/shared/src/usageLimits.ts (antigravityWindowGroup, sortUsageWindows)
/// Computes a deterministic 4-tuple sort key `(group_rank, group_key, kind_rank, id)` for `w`.
///
/// Assigns `group_rank` `0` to Gemini windows, `1` to third-party (`3p`, Claude, GPT) windows,
/// and `2` to any other model family; within each group, orders `session`/`-5h` (`0`),
/// `weekly`/`-weekly` (`1`), `monthly` (`2`), and other windows (`3`).
fn antigravity_window_sort_key(w: &AntigravityUsageWindow) -> (u8, String, u8, &str) {
    let label = w.label.as_deref().unwrap_or("");
    let label_group = label
        .split_once(" · ")
        .map(|(head, _)| head.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let id_prefix =
        w.id.rsplit_once('-')
            .map(|(head, _)| head.to_ascii_lowercase());
    let key = label_group
        .as_deref()
        .filter(|g| *g != "antigravity")
        .map(str::to_string)
        .or_else(|| id_prefix.clone())
        .unwrap_or_else(|| w.id.to_ascii_lowercase());

    // Group precedence: Gemini (0) before 3p Claude/GPT (1) before unrecognized groups (2).
    let group_rank = if id_prefix.as_deref() == Some("gemini")
        || id_prefix
            .as_deref()
            .is_some_and(|p| p.starts_with("gemini-"))
        || label_group
            .as_deref()
            .is_some_and(|g| g.starts_with("gemini"))
    {
        0
    } else if id_prefix.as_deref() == Some("3p")
        || id_prefix.as_deref().is_some_and(|p| p.starts_with("3p-"))
        || label_group
            .as_deref()
            .is_some_and(|g| g.contains("claude") || g.contains("gpt"))
    {
        1
    } else {
        2
    };

    // Cadence precedence within each group: 5h session -> weekly -> monthly -> other.
    let kind_rank = match w.kind.as_deref() {
        Some("session") => 0,
        Some("weekly") => 1,
        Some("monthly") => 2,
        Some(_) => 3,
        None if w.id.ends_with("-5h") => 0,
        None if w.id.ends_with("-weekly") => 1,
        None => 3,
    };

    (group_rank, key, kind_rank, w.id.as_str())
}

/// Orders Antigravity quota windows deterministically (`Gemini` before `Claude/GPT`, `5h` before `weekly`).
///
/// Leaves slices with fewer than two elements untouched.
pub fn sort_antigravity_usage_windows(windows: &mut [AntigravityUsageWindow]) {
    if windows.len() < 2 {
        return;
    }
    windows.sort_by(|a, b| antigravity_window_sort_key(a).cmp(&antigravity_window_sort_key(b)));
}

/// Formats an account's quota windows (or diagnostic cache placeholder) as indented display lines.
///
/// Sorts windows via [`sort_antigravity_usage_windows`], renders a 15-cell remaining-quota bar,
/// and appends ` (resets in <duration>)` whenever `used_percent > 0.0` and `resets_at` is valid.
fn format_account_bars(limits: Option<&AntigravityUsageLimits>) -> Vec<String> {
    let Some(lim) = limits else {
        return vec!["  (no T3 limit cache)".to_string()];
    };
    if lim.windows.is_empty() {
        if lim.needs_usage_access == Some(true) {
            return vec!["  (usage access disabled in T3)".to_string()];
        }
        if let Some(ref unavail) = lim.unavailable {
            let msg = unavail
                .message
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&unavail.reason);
            return vec![format!("  ({msg})")];
        }
        return vec!["  (no windows)".to_string()];
    }

    let mut sorted = lim.windows.clone();
    sort_antigravity_usage_windows(&mut sorted);
    let now_ms = unix_millis_now() as i64;
    let mut lines = Vec::new();
    for w in &sorted {
        let label = format!("{:<14}", window_label(&w.id, w.label.as_deref()));
        // Convert consumed percentage into remaining percentage before rendering the 15-cell bar.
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
    lines
}

/// Raw quota bucket object emitted inside `command.data.groups[*].buckets` by `agy usage --json`.
#[derive(Deserialize)]
struct AgyUsageBucket {
    /// Bucket identifier (for example, `"gemini-5h"` or `"3p-weekly"`).
    id: Option<String>,
    /// Optional human-readable bucket name used when `window` is unrecognized.
    name: Option<String>,
    /// Window cadence string (`"5h"` or `"weekly"`).
    window: Option<String>,
    /// Remaining quota fraction in `0.0..=1.0`.
    remaining_fraction: Option<f64>,
    /// Optional RFC 3339 reset timestamp string.
    reset_time: Option<String>,
}

/// Model-family quota group emitted inside `command.data.groups` by `agy usage --json`.
#[derive(Deserialize)]
struct AgyUsageGroup {
    /// Display group name (such as `"Gemini"` or `"Claude/GPT"`).
    name: Option<String>,
    /// Quota buckets belonging to this model group.
    buckets: Option<Vec<AgyUsageBucket>>,
}

/// Data payload nested under `command.data` in `agy usage --json` output.
#[derive(Deserialize)]
struct AgyUsageData {
    /// List of model-family quota groups returned by `agy`.
    groups: Option<Vec<AgyUsageGroup>>,
}

/// Command wrapper object in `agy usage --json` output.
#[derive(Deserialize)]
struct AgyUsageCommand {
    /// Subcommand name; expected to be `"usage"` when present.
    name: Option<String>,
    /// Structured quota payload returned by the `usage` command.
    data: Option<AgyUsageData>,
}

/// Top-level JSON envelope printed by `agy usage --json`.
#[derive(Deserialize)]
struct AgyUsagePayload {
    /// Execution status string; only `"SUCCESS"` payloads are accepted.
    status: Option<String>,
    /// Executed command descriptor and quota payload.
    command: Option<AgyUsageCommand>,
}

/// Maps an `agy` bucket's `window` string (`"5h"`, `"weekly"`, or other) to `(kind, Option<(label, duration_mins)>)`.
fn map_agy_window_spec(window: Option<&str>) -> (&'static str, Option<(&'static str, u64)>) {
    match window.map(str::trim) {
        Some("5h") => ("session", Some(("5-hour", 300))),
        Some("weekly") => ("weekly", Some(("Weekly", 10_080))),
        _ => ("other", None),
    }
}

// Ref: refs/t3code/main/apps/server/src/provider/antigravityUsageLimits.ts (antigravityUsageOutputToLimits)
/// Parses `agy usage --json` output into normalized quota windows with duration metadata.
///
/// Validates `status == "SUCCESS"` and `command.name == "usage"` (when provided), converts
/// `remaining_fraction` to clamped `used_percent`, validates RFC 3339 `reset_time` values with
/// positive timestamps, sorts windows via [`sort_antigravity_usage_windows`], and stamps
/// `checked_at` (UTC RFC 3339 millis) and `live: Some(true)`. Returns `None` if parsing fails
/// or zero valid buckets remain.
pub fn parse_agy_usage_json(stdout: &str) -> Option<AntigravityUsageLimits> {
    let parsed: AgyUsagePayload = serde_json::from_str(stdout.trim()).ok()?;
    if parsed.status.as_deref() != Some("SUCCESS") {
        return None;
    }
    let command = parsed.command?;
    if command.name.as_deref().is_some_and(|n| n != "usage") {
        return None;
    }
    let groups = command.data?.groups?;
    let mut windows = Vec::new();
    for group in groups {
        let group_name = group
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Antigravity");
        for bucket in group.buckets.unwrap_or_default() {
            let (Some(id), Some(frac)) = (bucket.id, bucket.remaining_fraction) else {
                continue;
            };
            if !frac.is_finite() {
                continue;
            }
            let (kind, win_meta) = map_agy_window_spec(bucket.window.as_deref());
            let bucket_name = bucket
                .name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let label = if let Some(bname) = bucket_name
                && win_meta.is_none()
            {
                if group.name.is_some() {
                    format!("{group_name} · {bname}")
                } else {
                    bname.to_string()
                }
            } else {
                let win_label = win_meta.map(|(l, _)| l).or(bucket_name).unwrap_or("Quota");
                format!("{group_name} · {win_label}")
            };
            let used_percent = ((1.0 - frac) * 100.0).clamp(0.0, 100.0);
            let resets_at = bucket.reset_time.and_then(|rt| {
                DateTime::parse_from_rfc3339(&rt)
                    .ok()
                    .filter(|dt| dt.timestamp_millis() > 0)
                    .map(|_| rt)
            });
            windows.push(AntigravityUsageWindow {
                kind: Some(kind.to_string()),
                label: Some(label),
                id,
                used_percent,
                resets_at,
                window_duration_mins: win_meta.map(|(_, mins)| mins),
            });
        }
    }
    if windows.is_empty() {
        None
    } else {
        sort_antigravity_usage_windows(&mut windows);
        Some(AntigravityUsageLimits {
            checked_at: Some(Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)),
            live: Some(true),
            needs_usage_access: None,
            unavailable: None,
            windows,
        })
    }
}

/// Probes live quota limits for a single T3 account using an isolated temporary `usage-home`.
///
/// Copies `account.token_path` into `<t3_dir>/userdata/providers/antigravity/<hash>/usage-home/.gemini/antigravity-cli/antigravity-oauth-token`
/// (with `0700`/`0600` permissions on Unix), scrubs `REMOVED_ANTIGRAVITY_ENV_KEYS`, points
/// `HOME` and `USERPROFILE` at `usage-home`, sets Linux `SSL_CERT_FILE` when available, forces
/// file token storage and disables auto-updates, and runs `agy usage --json` with a 30-second
/// timeout. Only runs for `AccountMode::T3` profiles when `paths.agy_bin` is executable.
async fn probe_live_account_limits(
    account: AntigravityAccountOption,
    paths: AppPaths,
) -> Option<AntigravityUsageLimits> {
    let search_env = CommandSearchEnv::from_process();
    if account.mode != AccountMode::T3
        || !command_exists_or_on_path(&paths.agy_bin, &search_env, cfg!(windows))
        || !account.token_path.exists()
    {
        return None;
    }
    // Isolate `agy usage` inside a per-hash `usage-home` so probing never mutates T3's live ACP state or the user's real `$HOME`.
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

    let ssh_conn = non_empty_env("SSH_CONNECTION")
        .unwrap_or_else(|| ANTIGRAVITY_SSH_CONNECTION_FALLBACK.into());
    let mut cmd = tokio::process::Command::new(&paths.agy_bin);
    apply_scrubbed_antigravity_env_tokio(&mut cmd);
    if let Some(ca_bundle) = resolve_antigravity_ca_bundle() {
        cmd.env("SSL_CERT_FILE", ca_bundle);
    }
    cmd.args(["usage", "--json"])
        .current_dir(&usage_home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .env("HOME", &usage_home)
        .env("USERPROFILE", &usage_home)
        .env("SSH_CONNECTION", ssh_conn)
        .env("AGY_ACP_FORCE_FILE_STORAGE", "1")
        .env("AGY_CLI_FORCE_FILE_TOKEN_STORAGE", "1")
        .env("AGY_CLI_DISABLE_AUTO_UPDATE", "true");

    let out = tokio::time::timeout(
        Duration::from_secs(ANTIGRAVITY_USAGE_TIMEOUT_SECS),
        cmd.output(),
    )
    .await
    .ok()?
    .ok()?;
    if !out.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    parse_agy_usage_json(&stdout)
}

/// Loads quota limits for `accounts`, optionally running parallel live `agy usage --json` probes.
///
/// Seeds the result map from T3 Code's cached limits first; when `live` is `true`, probes all
/// `accounts` concurrently via `futures_util::future::join_all` and overlays successful live
/// snapshots onto the map, returning `(limits_by_hash, live_success_count)`.
async fn load_limits_map(
    accounts: &[AntigravityAccountOption],
    paths: &AppPaths,
    live: bool,
) -> (HashMap<String, AntigravityUsageLimits>, usize) {
    let mut by_hash = load_t3_usage_limits(&paths.t3_dir);
    if !live {
        return (by_hash, 0);
    }
    // Probe all discovered T3 accounts concurrently so total latency is bounded by one timeout (~30s).
    let futs = accounts
        .iter()
        .cloned()
        .map(|acc| probe_live_account_limits(acc, paths.clone()));
    let results = futures_util::future::join_all(futs).await;
    let mut live_count = 0usize;
    let mut live_updates = HashMap::new();
    for (acc, res) in accounts.iter().zip(results) {
        if let Some(lim) = res
            && !acc.hash.is_empty()
        {
            live_updates.insert(acc.hash.clone(), lim.clone());
            by_hash.insert(acc.hash.clone(), lim);
            live_count += 1;
        }
    }
    if !live_updates.is_empty() {
        let _ = crate::core::quota::save_ag_usage_cache(&paths.jcode_dir, &live_updates);
    }
    (by_hash, live_count)
}

/// Renders the formatted account listing and quota bar table for `list` and `limits` commands.
///
/// Marks the `current` account with `*`, labels T3 accounts by 1-based index `[1]..[N]`,
/// appends `[jcode]` when `native_account` is present, indicates whether data came from live
/// `agy usage` probes or T3 cache age, and optionally appends the CLI usage hint footer.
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

/// Serializes concurrent `switch-ag` writes using `<jcode_dir>/antigravity_oauth.switch.lock`.
///
/// Creates the lock file atomically with `create_new(true)` (writing the current PID), polls
/// every `25ms` up to `4000ms`, reaps stale lock files whose modification time exceeds `6000ms`,
/// and always removes the lock file once `f` returns.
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

/// Stops the shared `jcode` daemon (`jcode server stop --no-update`) when `restart_daemon` is set.
///
/// Passes `cli_env` overrides (such as `JCODE_ANTIGRAVITY_CLI`) and ignores non-zero exit
/// status so missing or already-stopped daemons do not abort an account switch.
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

/// JSON credential payload synchronized into `<jcode_dir>/antigravity_oauth.json` on T3 switch.
#[derive(Serialize)]
struct SwitchOauthPayload<'a> {
    /// OAuth bearer access token copied from the selected T3 profile.
    access_token: &'a str,
    /// OAuth refresh token copied from the selected T3 profile.
    refresh_token: &'a str,
    /// Access token expiration timestamp in Unix epoch milliseconds.
    expires_at: u64,
    /// Google account email associated with the selected T3 profile.
    email: &'a str,
    /// Code Assist project ID associated with the selected T3 profile.
    project_id: &'a str,
}

/// Persists the selected account in `<jcode_dir>/ag-active.json` and syncs J-Code credentials.
///
/// - For `AccountMode::Jcode`: updates `ag-active.json` (`mode = "jcode"`) without overwriting
///   `antigravity_oauth.json`, then optionally stops the shared `jcode` daemon.
/// - For `AccountMode::T3`: backs up existing `antigravity_oauth.json` to `antigravity_oauth.bak`,
///   atomically writes the T3 profile's OAuth fields into `antigravity_oauth.json`, updates
///   `ag-active.json`, optionally stops the daemon, and appends `jcode auth status --no-update`
///   verification output if available.
fn switch_to(account: &AntigravityAccountOption, restart_daemon: bool, paths: &AppPaths) -> String {
    let _ = fs::create_dir_all(&paths.jcode_dir);
    let ag_active_path = paths.jcode_dir.join("ag-active.json");
    let jcode_oauth_path = paths.jcode_dir.join("antigravity_oauth.json");
    let jcode_oauth_bak = paths.jcode_dir.join("antigravity_oauth.bak");
    let cli_env = jcode_cli_env_overrides(paths);
    let mut out = String::new();

    // Native J-Code mode only flips ag-active.json so existing native OAuth files remain untouched.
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

/// Executes a `switch-ag` command and returns `(exit_code, stdout, stderr)`.
///
/// Supports `list`/`status`, `limits`/`usage` (live by default unless `--cache` is passed),
/// `jcode`/`native`, `sync`, and manual selection by 1-based index, alias, email/email prefix,
/// or profile hash prefix under `with_switch_lock`. Rejects `best` with exit code `1` to
/// uphold the manual-only ToS-safety invariant. When `instance_state_path` is `None`, falls back
/// to `T3CODE_JCODE_AG_STATE_PATH` / `JCODE_AG_STATE_PATH` when resolving the active marker.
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

    // ToS-safety invariant: automatic quota-based switching (`best`) is intentionally disallowed.
    if cmd == "best" {
        return (
            1,
            String::new(),
            "Auto-switching (`best`) was removed for ToS compliance. Pick an account manually with: t3code-jcode-acp switch-ag <alias|email|number|jcode> or the T3 Code Account menu.".to_string(),
        );
    }

    let t3_accounts = discover_t3_antigravity_accounts(&paths.t3_dir);
    let include_placeholder = t3_accounts.is_empty();
    let native_account = discover_native_jcode_antigravity_account(
        &paths.home_dir,
        &paths.jcode_dir,
        &t3_accounts,
        include_placeholder,
    );

    let env_state_path = instance_state_path.map(PathBuf::from).or_else(|| {
        env_with_fallback("T3CODE_JCODE_AG_STATE_PATH", "JCODE_AG_STATE_PATH").map(PathBuf::from)
    });
    let current = resolve_active_antigravity_account(env_state_path.as_deref(), paths);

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

    // Match 1-based account index first, then exact alias/email or email/hash prefix.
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

/// CLI entrypoint for `t3code-jcode-acp switch-ag` and the `t3code-jcode-switch-ag` multicall binary.
///
/// Resolves [`AppPaths::from_env`], delegates to [`execute_switch_ag`], prints non-empty `stderr`
/// and `stdout` streams, and returns the process exit code.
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

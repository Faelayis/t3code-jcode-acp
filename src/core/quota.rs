//! Quota snapshot builder & explicit Antigravity cache persistence for T3 Sidebar `/usage`.
//!
//! Collects non-Antigravity rate-limit bars from `jcode usage --no-update` and merges them with
//! cached Antigravity limits stored in T3 Code's `caches/*.json` and `<jcode_dir>/ag-usage-cache.json`.
//!
//! ToS-safety invariant:
//! - Background/periodic `quota-snapshot` invocations NEVER spawn `agy` or probe live Antigravity
//!   endpoints. `<jcode_dir>/ag-usage-cache.json` is written solely by explicit user `--live` probes
//!   in `switch-ag`.

use crate::accounts::discovery::{
    AntigravityUsageLimits, AntigravityUsageWindow, discover_t3_antigravity_accounts,
    load_t3_antigravity_cache_meta, resolve_active_antigravity_account,
};
use crate::core::paths::{
    AppPaths, CommandSearchEnv, atomic_write_json_pretty, command_exists_or_on_path,
};
use chrono::{DateTime, Duration as ChronoDuration, SecondsFormat, Utc};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::process::Stdio;
use std::sync::LazyLock;
use std::time::Duration;
use tokio::process::Command;

/// Relative filename under `<jcode_dir>` storing explicit `--live` Antigravity quota snapshots.
const AG_USAGE_CACHE_FILENAME: &str = "ag-usage-cache.json";

/// Relative filename under `<jcode_dir>` holding the latest `ServerProviderUsageLimits` snapshot
/// read by the patched T3 `server.asar` runtime layer for the sidebar `/usage` panel.
const T3_QUOTA_CACHE_FILENAME: &str = "t3-quota.json";

/// Maximum wait time for `jcode usage --no-update` inside `quota-snapshot`.
const JCODE_USAGE_TIMEOUT_SECS: u64 = 6;

static PERCENT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(\d+(?:\.\d+)?)\s*%").expect("percent regex literal must compile")
});

static RESETS_IN_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)resets\s+in\s+([^)\r\n·]+)").expect("resets-in regex literal must compile")
});

static DURATION_TOKEN_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(\d+)\s*([wdhms])").expect("duration token regex literal must compile")
});

/// Single quota window serialized to match T3 Code's `ServerProviderUsageWindow` schema.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct T3UsageWindow {
    /// Stable per-window identifier used by T3 Code's merge/sort helpers.
    pub id: String,
    /// Window cadence classification (`"session"`, `"weekly"`, `"monthly"`, or `"other"`).
    pub kind: String,
    /// Human-readable label shown above the quota bar in T3 Sidebar `/usage`.
    pub label: String,
    /// Optional provider model IDs this quota window applies to (matched by T3 Sidebar `/usage`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_ids: Option<Vec<String>>,
    /// Optional provider hints (such as `["openai"]` or `["antigravity"]`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_ids: Option<Vec<String>>,
    /// Consumed quota percentage in the inclusive range `0.0..=100.0`.
    pub used_percent: f64,
    /// Optional RFC 3339 UTC timestamp when this quota window resets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<String>,
    /// Optional window duration in minutes (`300` for 5h, `10080` for weekly, `43200` for monthly).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_duration_mins: Option<u64>,
}

/// Optional unavailable state returned when no quota windows could be collected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct T3UsageUnavailable {
    /// Reason enum expected by T3 (`"unsupported"` or `"probeFailed"`).
    pub reason: String,
    /// Explanatory message displayed when no bars are available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Per-account quota snapshot for J-Code's native/OAuth accounts (non-Antigravity),
/// surfaced by T3 Code's pooled `/usage` view under `ACP Registry`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct T3QuotaAccount {
    /// Stable per-account identifier (e.g. `"openai:default"`, `"claude:work"`).
    pub id: String,
    /// Human-readable label shown on T3's pooled `/usage` segment bar (e.g. `"OpenAI (default)"`).
    pub display_name: String,
    /// Optional subscription plan label parsed from `Plan: ...`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    /// Quota windows for this account using canonical per-provider window IDs so accounts of the
    /// same provider pool into one segmented bar.
    #[serde(default)]
    pub windows: Vec<T3UsageWindow>,
}

/// Full `ServerProviderUsageLimits` JSON payload printed by `t3code-jcode-acp quota-snapshot`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct T3UsageLimitsSnapshot {
    /// RFC 3339 UTC timestamp when this snapshot was constructed.
    pub checked_at: String,
    /// Quota windows combined from `jcode usage --no-update` and cached Antigravity limits.
    #[serde(default)]
    pub windows: Vec<T3UsageWindow>,
    /// Per-account non-Antigravity breakdown for T3's pooled `/usage` view.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub accounts: Vec<T3QuotaAccount>,
    /// Present only when `windows` is empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable: Option<T3UsageUnavailable>,
}

/// Disk format for `<jcode_dir>/ag-usage-cache.json` updated by explicit `--live` probes.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgUsageCacheFile {
    updated_at: String,
    #[serde(default)]
    by_hash: HashMap<String, AntigravityUsageLimits>,
}

/// Persists Antigravity usage snapshots to `<jcode_dir>/ag-usage-cache.json`.
///
/// Merges `updates` into any existing entries, keeping whichever entry for a given hash
/// has the newer `checked_at` timestamp.
pub fn save_ag_usage_cache(
    jcode_dir: &Path,
    updates: &HashMap<String, AntigravityUsageLimits>,
) -> Result<(), String> {
    if updates.is_empty() {
        return Ok(());
    }
    let cache_path = jcode_dir.join(AG_USAGE_CACHE_FILENAME);
    let mut merged = load_ag_usage_cache(jcode_dir);
    for (hash, lim) in updates {
        let should_replace = match merged.get(hash) {
            None => true,
            Some(prev) => is_newer_limits(lim, prev),
        };
        if should_replace {
            merged.insert(hash.clone(), lim.clone());
        }
    }
    let payload = AgUsageCacheFile {
        updated_at: Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true),
        by_hash: merged,
    };
    atomic_write_json_pretty(&cache_path, &payload).map_err(|e| e.to_string())
}

/// Loads cached Antigravity usage limits from `<jcode_dir>/ag-usage-cache.json`.
pub fn load_ag_usage_cache(jcode_dir: &Path) -> HashMap<String, AntigravityUsageLimits> {
    let cache_path = jcode_dir.join(AG_USAGE_CACHE_FILENAME);
    let Ok(raw) = fs::read_to_string(&cache_path) else {
        return HashMap::new();
    };
    serde_json::from_str::<AgUsageCacheFile>(&raw)
        .map(|f| f.by_hash)
        .unwrap_or_default()
}

/// Returns `true` when `candidate` carries a newer valid `checked_at` timestamp than `existing`.
fn is_newer_limits(candidate: &AntigravityUsageLimits, existing: &AntigravityUsageLimits) -> bool {
    match (
        candidate.checked_at.as_deref(),
        existing.checked_at.as_deref(),
    ) {
        (Some(c), Some(e)) => c >= e,
        (Some(_), None) => true,
        (None, _) => false,
    }
}

/// Converts a compact human reset string (`"25d 22h"`, `"2h 5m"`, `"< 1m"`) into seconds.
fn parse_reset_duration_secs(raw: &str) -> Option<i64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.eq_ignore_ascii_case("now") || trimmed.starts_with('<') {
        return Some(30);
    }
    let mut total_secs: i64 = 0;
    let mut matched = false;
    for caps in DURATION_TOKEN_RE.captures_iter(trimmed) {
        let Ok(val) = caps[1].parse::<i64>() else {
            continue;
        };
        let unit = caps[2].to_ascii_lowercase();
        let mult = match unit.as_str() {
            "w" => 7 * 86_400,
            "d" => 86_400,
            "h" => 3_600,
            "m" => 60,
            "s" => 1,
            _ => continue,
        };
        total_secs = total_secs.saturating_add(val.saturating_mul(mult));
        matched = true;
    }
    if matched { Some(total_secs) } else { None }
}

/// Maps a section heading in `jcode usage --no-update` to `(display_prefix, id_slug, provider_id)`.
fn classify_usage_section(heading: &str) -> (String, String, Option<&'static str>) {
    let lower = heading.trim().to_ascii_lowercase();
    if lower.contains("openai") || lower.contains("chatgpt") || lower.contains("codex") {
        return ("OpenAI".to_string(), "openai".to_string(), Some("openai"));
    }
    if lower.contains("claude") || lower.contains("anthropic") {
        return (
            "Claude".to_string(),
            "claude".to_string(),
            Some("anthropic"),
        );
    }
    if lower.contains("gemini") {
        return ("Gemini".to_string(), "gemini".to_string(), Some("google"));
    }
    if lower.contains("copilot") {
        return (
            "Copilot".to_string(),
            "copilot".to_string(),
            Some("github-copilot"),
        );
    }
    if lower.contains("opencode") {
        return (
            "OpenCode".to_string(),
            "opencode".to_string(),
            Some("opencode"),
        );
    }
    let prefix = heading.trim().to_string();
    let slug = slugify_id(&prefix);
    (prefix, slug, None)
}

/// Classifies a quota window label into T3 `(kind, windowDurationMins)` and trimmed label.
fn classify_window_label(raw_name: &str) -> (&'static str, Option<u64>, String) {
    let trimmed = raw_name.trim();
    let clean = trimmed
        .strip_suffix(" window")
        .or_else(|| trimmed.strip_suffix(" Window"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(trimmed);
    let lower = clean.to_ascii_lowercase();
    if lower.contains("5-hour")
        || lower.contains("5 hour")
        || lower.contains("5h")
        || lower.contains("session")
    {
        ("session", Some(300), clean.to_string())
    } else if lower.contains("weekly")
        || lower.contains("7-day")
        || lower.contains("7 day")
        || lower.contains("7d")
    {
        ("weekly", Some(10_080), clean.to_string())
    } else if lower.contains("monthly")
        || lower.contains("30-day")
        || lower.contains("30 day")
        || lower.contains("30d")
    {
        ("monthly", Some(43_200), clean.to_string())
    } else {
        ("other", None, clean.to_string())
    }
}

/// Converts arbitrary text into a lowercase ASCII hyphenated identifier fragment.
fn slugify_id(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_dash = false;
    for ch in input.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "quota".to_string()
    } else {
        out
    }
}

/// Allocates a unique window `id` by appending `-2`, `-3`, ... on collisions.
fn unique_window_id(base: String, seen: &mut HashSet<String>) -> String {
    if seen.insert(base.clone()) {
        return base;
    }
    let mut idx = 2usize;
    loop {
        let candidate = format!("{base}-{idx}");
        if seen.insert(candidate.clone()) {
            return candidate;
        }
        idx += 1;
    }
}

/// Returns `true` if `line` contains any Unicode quota progress-bar block characters.
fn contains_bar_glyph(line: &str) -> bool {
    line.chars()
        .any(|c| matches!(c, '█' | '░' | '▓' | '▒' | '■' | '□'))
}

/// Active account scope used to filter quota windows for the selected thread/session account.
#[derive(Debug, Clone, Default)]
pub struct QuotaAccountFilter {
    /// Per-instance Antigravity state file path (`None` reads the global `~/.jcode/ag-active.json`).
    pub ag_state_path: Option<std::path::PathBuf>,
    /// Pinned J-Code OAuth account labels keyed by provider (`"claude"`, `"openai"`).
    pub oauth_account_by_provider: HashMap<String, String>,
    /// Visible exposed model IDs keyed by canonical provider ID (`"antigravity"`, `"claude"`, `"openai"`, ...).
    pub model_ids_by_provider: HashMap<String, Vec<String>>,
}

/// Attaches `model_ids` to each quota window from `model_ids_by_provider` when known.
fn attach_window_model_ids(
    windows: &mut [T3UsageWindow],
    model_ids_by_provider: &HashMap<String, Vec<String>>,
) {
    if model_ids_by_provider.is_empty() {
        return;
    }
    for w in windows {
        let Some(pids) = w.provider_ids.as_deref() else {
            continue;
        };
        let mut matched: Vec<String> = Vec::new();
        for pid in pids {
            let key = match pid.as_str() {
                "anthropic" => "claude",
                "google" => "gemini",
                "github-copilot" => "copilot",
                other => other,
            };
            if let Some(models) = model_ids_by_provider
                .get(pid)
                .or_else(|| model_ids_by_provider.get(key))
            {
                for m in models {
                    if !matched.contains(m) {
                        matched.push(m.clone());
                    }
                }
            }
        }
        if !matched.is_empty() {
            let wid = w.id.to_ascii_lowercase();
            let scoped: Vec<String> = if wid.starts_with("ag-gemini") || wid.starts_with("gemini-")
            {
                matched
                    .iter()
                    .filter(|m| m.to_ascii_lowercase().starts_with("gemini"))
                    .cloned()
                    .collect()
            } else if wid.starts_with("ag-3p") || wid.starts_with("3p-") {
                matched
                    .iter()
                    .filter(|m| !m.to_ascii_lowercase().starts_with("gemini"))
                    .cloned()
                    .collect()
            } else {
                Vec::new()
            };
            w.model_ids = Some(if scoped.is_empty() { matched } else { scoped });
        }
    }
}

/// Returns `true` when a `jcode usage --no-update` section heading matches `selected_label`.
///
/// Single-account headings (without `" - "`, e.g. `"Anthropic (Claude)"`) always match.
/// Multi-account headings (`"Anthropic - work (a***@b.com) ✦"`) match when the extracted label
/// equals `selected_label` (ASCII case-insensitive).
pub fn heading_matches_selected_oauth_account(heading: &str, selected_label: &str) -> bool {
    let target = selected_label.trim();
    if target.is_empty() {
        return true;
    }
    let Some((_, tail)) = heading.split_once(" - ") else {
        return true;
    };
    let tail = tail.trim().trim_end_matches('✦').trim();
    let label = match tail.rfind(" (") {
        Some(idx) if tail.ends_with(')') => tail[..idx].trim(),
        _ => tail,
    };
    !label.is_empty() && label.eq_ignore_ascii_case(target)
}

/// Parses plain-text `jcode usage --no-update` output into structured T3 quota windows.
///
/// Any `Antigravity` heading section is skipped intentionally so Antigravity windows are
/// sourced solely from local caches without triggering background `agy` CLI probes.
pub fn parse_jcode_usage_to_windows(raw: &str, now: DateTime<Utc>) -> Vec<T3UsageWindow> {
    parse_jcode_usage_to_windows_for_accounts(raw, now, &HashMap::new())
}

/// Parses `jcode usage --no-update` output while filtering multi-account Claude/OpenAI sections
/// to any pinned labels in `oauth_account_by_provider`.
pub fn parse_jcode_usage_to_windows_for_accounts(
    raw: &str,
    now: DateTime<Utc>,
    oauth_account_by_provider: &HashMap<String, String>,
) -> Vec<T3UsageWindow> {
    let normalized = raw.replace("\r\n", "\n");
    let lines: Vec<&str> = normalized.lines().collect();
    let mut windows = Vec::new();
    let mut seen_ids = HashSet::new();
    let mut current_heading: Option<String> = None;
    let mut skip_underline_idx: Option<usize> = None;

    for (idx, line) in lines.iter().enumerate() {
        if skip_underline_idx == Some(idx) {
            continue;
        }
        let trimmed = line.trim();
        if !trimmed.is_empty()
            && let Some(next_line) = lines.get(idx + 1)
        {
            let next_trimmed = next_line.trim();
            if next_trimmed.len() >= 3 && next_trimmed.chars().all(|c| c == '-') {
                current_heading = Some(trimmed.to_string());
                skip_underline_idx = Some(idx + 1);
                continue;
            }
        }

        let Some(ref heading) = current_heading else {
            continue;
        };
        if heading.trim().eq_ignore_ascii_case("antigravity") {
            continue;
        }
        if !contains_bar_glyph(trimmed) {
            continue;
        }
        let Some((raw_label, rest)) = trimmed.split_once(':') else {
            continue;
        };
        let Some(pct_caps) = PERCENT_RE.captures(rest) else {
            continue;
        };
        let Ok(raw_pct) = pct_caps[1].parse::<f64>() else {
            continue;
        };
        if !raw_pct.is_finite() {
            continue;
        }
        let used_percent = raw_pct.clamp(0.0, 100.0);

        let resets_at = RESETS_IN_RE.captures(rest).and_then(|caps| {
            let secs = parse_reset_duration_secs(&caps[1])?;
            let dt = now + ChronoDuration::seconds(secs);
            Some(dt.to_rfc3339_opts(SecondsFormat::Millis, true))
        });

        let (prefix, section_slug, provider_id) = classify_usage_section(heading);
        if let Some(pinned) = oauth_account_by_provider.get(&section_slug)
            && !heading_matches_selected_oauth_account(heading, pinned)
        {
            continue;
        }
        let (kind, window_duration_mins, clean_label) = classify_window_label(raw_label);
        let window_slug = slugify_id(&clean_label);
        let id = unique_window_id(format!("jcode-{section_slug}-{window_slug}"), &mut seen_ids);
        let label = format!("{prefix} · {clean_label}");

        windows.push(T3UsageWindow {
            id,
            kind: kind.to_string(),
            label,
            model_ids: None,
            provider_ids: provider_id.map(|p| vec![p.to_string()]),
            used_percent,
            resets_at,
            window_duration_mins,
        });
    }

    windows
}

/// Extracts an OAuth account label from a multi-account heading like
/// `"Anthropic - work (a***@b.com) ✦"` -> `Some("work")`.
fn extract_heading_account_label(heading: &str) -> Option<String> {
    let (_, tail) = heading.split_once(" - ")?;
    let tail = tail.trim().trim_end_matches('✦').trim();
    let label = match tail.rfind(" (") {
        Some(idx) if tail.ends_with(')') => tail[..idx].trim(),
        _ => tail,
    };
    (!label.is_empty()).then(|| label.to_string())
}

/// Parses plain-text `jcode usage --no-update` output into per-account quota snapshots
/// (excluding `Antigravity`, which T3 Code already pools natively in its own `/usage` section).
///
/// Each account uses canonical window IDs (`jcode-{section_slug}-{window_slug}`) so multiple
/// accounts under the same provider pool into a single segmented bar in T3 Code's `/usage` view.
pub fn parse_jcode_usage_to_accounts(raw: &str, now: DateTime<Utc>) -> Vec<T3QuotaAccount> {
    let normalized = raw.replace("\r\n", "\n");
    let lines: Vec<&str> = normalized.lines().collect();

    struct PendingSection {
        heading: String,
        account_label: Option<String>,
        plan: Option<String>,
        windows: Vec<T3UsageWindow>,
        seen_ids: HashSet<String>,
    }

    let mut sections: Vec<PendingSection> = Vec::new();
    let mut skip_underline_idx: Option<usize> = None;

    for (idx, line) in lines.iter().enumerate() {
        if skip_underline_idx == Some(idx) {
            continue;
        }
        let trimmed = line.trim();
        if !trimmed.is_empty()
            && let Some(next_line) = lines.get(idx + 1)
        {
            let next_trimmed = next_line.trim();
            if next_trimmed.len() >= 3 && next_trimmed.chars().all(|c| c == '-') {
                sections.push(PendingSection {
                    heading: trimmed.to_string(),
                    account_label: extract_heading_account_label(trimmed),
                    plan: None,
                    windows: Vec::new(),
                    seen_ids: HashSet::new(),
                });
                skip_underline_idx = Some(idx + 1);
                continue;
            }
        }

        let Some(sec) = sections.last_mut() else {
            continue;
        };
        if sec.heading.trim().eq_ignore_ascii_case("antigravity") {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            let key = k.trim();
            let val = v.trim();
            if !val.is_empty() {
                if key.eq_ignore_ascii_case("account label") && sec.account_label.is_none() {
                    sec.account_label = Some(val.to_string());
                    continue;
                }
                if key.eq_ignore_ascii_case("plan") && sec.plan.is_none() {
                    sec.plan = Some(val.to_string());
                    continue;
                }
            }
        }
        if !contains_bar_glyph(trimmed) {
            continue;
        }
        let Some((raw_label, rest)) = trimmed.split_once(':') else {
            continue;
        };
        let Some(pct_caps) = PERCENT_RE.captures(rest) else {
            continue;
        };
        let Ok(raw_pct) = pct_caps[1].parse::<f64>() else {
            continue;
        };
        if !raw_pct.is_finite() {
            continue;
        }
        let used_percent = raw_pct.clamp(0.0, 100.0);
        let resets_at = RESETS_IN_RE.captures(rest).and_then(|caps| {
            let secs = parse_reset_duration_secs(&caps[1])?;
            let dt = now + ChronoDuration::seconds(secs);
            Some(dt.to_rfc3339_opts(SecondsFormat::Millis, true))
        });

        let (prefix, section_slug, provider_id) = classify_usage_section(&sec.heading);
        let (kind, window_duration_mins, clean_label) = classify_window_label(raw_label);
        let window_slug = slugify_id(&clean_label);
        let id = unique_window_id(
            format!("jcode-{section_slug}-{window_slug}"),
            &mut sec.seen_ids,
        );
        let label = format!("{prefix} · {clean_label}");

        sec.windows.push(T3UsageWindow {
            id,
            kind: kind.to_string(),
            label,
            model_ids: None,
            provider_ids: provider_id.map(|p| vec![p.to_string()]),
            used_percent,
            resets_at,
            window_duration_mins,
        });
    }

    let mut seen_account_ids: HashSet<String> = HashSet::new();
    let mut accounts = Vec::new();
    for sec in sections {
        if sec.windows.is_empty() {
            continue;
        }
        let (prefix, section_slug, _) = classify_usage_section(&sec.heading);
        let display_name = match sec.account_label.as_deref() {
            Some(label) if !label.is_empty() => format!("{prefix} ({label})"),
            _ => prefix,
        };
        let label_slug = sec
            .account_label
            .as_deref()
            .map(slugify_id)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| slugify_id(&sec.heading));
        let id = unique_window_id(
            format!("{section_slug}:{label_slug}"),
            &mut seen_account_ids,
        );
        accounts.push(T3QuotaAccount {
            id,
            display_name,
            plan: sec.plan,
            windows: sec.windows,
        });
    }
    accounts
}

/// Converts cached Antigravity windows for the active profile into T3 quota windows.
pub fn collect_cached_antigravity_windows(
    paths: &AppPaths,
    seen_ids: &mut HashSet<String>,
) -> Vec<T3UsageWindow> {
    collect_cached_antigravity_windows_for_account(paths, None, seen_ids)
}

/// Converts cached Antigravity windows for the account resolved from `ag_state_path` (or global).
pub fn collect_cached_antigravity_windows_for_account(
    paths: &AppPaths,
    ag_state_path: Option<&Path>,
    seen_ids: &mut HashSet<String>,
) -> Vec<T3UsageWindow> {
    let t3_meta = load_t3_antigravity_cache_meta(&paths.t3_dir);
    let ag_cache = load_ag_usage_cache(&paths.jcode_dir);

    let mut by_hash: HashMap<String, AntigravityUsageLimits> = HashMap::new();
    for (hash, meta) in t3_meta {
        if let Some(lim) = meta.usage_limits {
            by_hash.insert(hash, lim);
        }
    }
    for (hash, lim) in ag_cache {
        let should_replace = match by_hash.get(&hash) {
            None => true,
            Some(prev) => is_newer_limits(&lim, prev),
        };
        if should_replace {
            by_hash.insert(hash, lim);
        }
    }
    if by_hash.is_empty() {
        return Vec::new();
    }

    let current = resolve_active_antigravity_account(ag_state_path, paths);
    let accounts = discover_t3_antigravity_accounts(&paths.t3_dir);
    let target_hash = accounts
        .iter()
        .find(|acc| {
            (!current.hash.is_empty() && acc.hash == current.hash)
                || (!current.email.is_empty() && acc.email.eq_ignore_ascii_case(&current.email))
        })
        .map(|acc| acc.hash.as_str())
        .or_else(|| {
            if !current.hash.is_empty() && by_hash.contains_key(&current.hash) {
                Some(current.hash.as_str())
            } else if accounts.len() == 1 && by_hash.contains_key(&accounts[0].hash) {
                Some(accounts[0].hash.as_str())
            } else if by_hash.len() == 1 {
                by_hash.keys().next().map(String::as_str)
            } else {
                None
            }
        });

    let Some(hash) = target_hash else {
        return Vec::new();
    };
    let Some(limits) = by_hash.get(hash) else {
        return Vec::new();
    };

    limits
        .windows
        .iter()
        .cloned()
        .map(|w| ag_window_to_t3_window(w, seen_ids))
        .collect()
}

/// Converts a single `AntigravityUsageWindow` into a normalized `T3UsageWindow`.
fn ag_window_to_t3_window(
    w: AntigravityUsageWindow,
    seen_ids: &mut HashSet<String>,
) -> T3UsageWindow {
    let raw_label = w.label.unwrap_or_else(|| w.id.clone());
    let label = raw_label
        .strip_prefix("Antigravity · ")
        .unwrap_or(&raw_label)
        .to_string();
    let id = unique_window_id(format!("ag-{}", slugify_id(&w.id)), seen_ids);
    let kind = w.kind.unwrap_or_else(|| "other".to_string());
    let kind = match kind.as_str() {
        "session" | "weekly" | "monthly" | "other" => kind,
        _ => "other".to_string(),
    };
    T3UsageWindow {
        id,
        kind,
        label,
        model_ids: None,
        provider_ids: Some(vec!["antigravity".to_string()]),
        used_percent: if w.used_percent.is_finite() {
            w.used_percent.clamp(0.0, 100.0)
        } else {
            0.0
        },
        resets_at: w.resets_at,
        window_duration_mins: w.window_duration_mins,
    }
}

/// Executes `jcode usage --no-update` with a bounded timeout and returns stdout on success.
async fn run_jcode_usage_no_update(paths: &AppPaths) -> Option<String> {
    let search_env = CommandSearchEnv::from_process();
    if !command_exists_or_on_path(&paths.jcode_bin, &search_env, cfg!(windows)) {
        return None;
    }
    let mut cmd = Command::new(&paths.jcode_bin);
    cmd.args(["usage", "--no-update"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let out = tokio::time::timeout(Duration::from_secs(JCODE_USAGE_TIMEOUT_SECS), cmd.output())
        .await
        .ok()?
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    Some(stdout)
}

/// Builds a complete T3 `ServerProviderUsageLimits` payload from `jcode usage --no-update`
/// and cached Antigravity quota limits.
pub async fn build_quota_snapshot(paths: &AppPaths) -> T3UsageLimitsSnapshot {
    build_quota_snapshot_for_account(paths, &QuotaAccountFilter::default()).await
}

/// Builds a quota snapshot scoped to the active account(s) in `filter`.
pub async fn build_quota_snapshot_for_account(
    paths: &AppPaths,
    filter: &QuotaAccountFilter,
) -> T3UsageLimitsSnapshot {
    let now = Utc::now();
    let checked_at = now.to_rfc3339_opts(SecondsFormat::Millis, true);
    let (mut windows, accounts) = match run_jcode_usage_no_update(paths).await {
        Some(raw) => (
            parse_jcode_usage_to_windows_for_accounts(&raw, now, &filter.oauth_account_by_provider),
            parse_jcode_usage_to_accounts(&raw, now),
        ),
        None => (Vec::new(), Vec::new()),
    };
    let mut seen_ids: HashSet<String> = windows.iter().map(|w| w.id.clone()).collect();
    let ag_windows = collect_cached_antigravity_windows_for_account(
        paths,
        filter.ag_state_path.as_deref(),
        &mut seen_ids,
    );
    windows.extend(ag_windows);
    attach_window_model_ids(&mut windows, &filter.model_ids_by_provider);

    let unavailable = if windows.is_empty() {
        Some(T3UsageUnavailable {
            reason: "unsupported".to_string(),
            message: Some(
                "No quota bars reported yet. Run /usage or switch-ag limits --live to cache Antigravity limits."
                    .to_string(),
            ),
        })
    } else {
        None
    };

    T3UsageLimitsSnapshot {
        checked_at,
        windows,
        accounts,
        unavailable,
    }
}

/// Absolute path of the T3 `/usage` snapshot cache consumed by the patched runtime layer.
pub fn quota_cache_path(jcode_dir: &Path) -> std::path::PathBuf {
    jcode_dir.join(T3_QUOTA_CACHE_FILENAME)
}

/// Persists `snapshot` as the T3 `/usage` cache, keeping any previous bars when nothing is known.
pub fn write_quota_cache(jcode_dir: &Path, snapshot: &T3UsageLimitsSnapshot) -> Result<(), String> {
    if snapshot.windows.is_empty() {
        return Ok(());
    }
    let path = quota_cache_path(jcode_dir);
    atomic_write_json_pretty(&path, snapshot).map_err(|e| e.to_string())
}

/// Synchronously swaps the Antigravity windows inside `<jcode_dir>/t3-quota.json` using local
/// caches only (no subprocesses), preserving any existing non-Antigravity windows.
///
/// Called immediately before emitting `config_option_update` on an Antigravity account switch so
/// T3 Code's `publishLiveConfiguration` -> `withUsageLimits` reads the newly selected account's
/// bars on the exact same tick without racing the async `jcode usage --no-update` refresh.
pub fn sync_antigravity_quota_cache_in_place(paths: &AppPaths, filter: &QuotaAccountFilter) {
    let cache_path = quota_cache_path(&paths.jcode_dir);
    let prev_snapshot = fs::read_to_string(&cache_path)
        .ok()
        .and_then(|raw| serde_json::from_str::<T3UsageLimitsSnapshot>(&raw).ok());
    let prev_accounts = prev_snapshot
        .as_ref()
        .map(|prev| prev.accounts.clone())
        .unwrap_or_default();
    let mut windows: Vec<T3UsageWindow> = prev_snapshot
        .map(|prev| {
            prev.windows
                .into_iter()
                .filter(|w| {
                    !w.id.starts_with("ag-")
                        && w.provider_ids
                            .as_deref()
                            .is_none_or(|pids| !pids.iter().any(|p| p == "antigravity"))
                })
                .collect()
        })
        .unwrap_or_default();

    let mut seen_ids: HashSet<String> = windows.iter().map(|w| w.id.clone()).collect();
    let ag_windows = collect_cached_antigravity_windows_for_account(
        paths,
        filter.ag_state_path.as_deref(),
        &mut seen_ids,
    );
    windows.extend(ag_windows);
    attach_window_model_ids(&mut windows, &filter.model_ids_by_provider);

    if windows.is_empty() {
        return;
    }
    let snapshot = T3UsageLimitsSnapshot {
        checked_at: Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true),
        windows,
        accounts: prev_accounts,
        unavailable: None,
    };
    let _ = write_quota_cache(&paths.jcode_dir, &snapshot);
}

/// Builds a fresh quota snapshot and persists it for T3's sidebar `/usage` panel.
///
/// Runs `jcode usage --no-update` (never `agy`) so periodic callers stay ToS-safe; Antigravity
/// bars come from caches written by explicit `--live` probes only.
pub async fn refresh_quota_cache(paths: &AppPaths) -> T3UsageLimitsSnapshot {
    refresh_quota_cache_for_account(paths, &QuotaAccountFilter::default()).await
}

/// Builds and persists a quota snapshot scoped to the active account(s) in `filter`.
pub async fn refresh_quota_cache_for_account(
    paths: &AppPaths,
    filter: &QuotaAccountFilter,
) -> T3UsageLimitsSnapshot {
    let snapshot = build_quota_snapshot_for_account(paths, filter).await;
    if let Err(err) = write_quota_cache(&paths.jcode_dir, &snapshot) {
        eprintln!("warning: failed to write T3 quota cache: {err}");
    }
    snapshot
}

/// CLI entrypoint for `t3code-jcode-acp quota-snapshot [--json]`.
///
/// Prints a JSON `ServerProviderUsageLimits` payload to stdout, refreshes `<jcode_dir>/t3-quota.json`
/// for T3's sidebar `/usage`, and exits `0`.
pub async fn run_quota_snapshot_cli(_args: &[String]) -> i32 {
    let paths = AppPaths::from_env();
    let snapshot = refresh_quota_cache(&paths).await;
    match serde_json::to_string(&snapshot) {
        Ok(json) => {
            println!("{json}");
            0
        }
        Err(err) => {
            let fallback = serde_json::json!({
                "checkedAt": snapshot.checked_at,
                "windows": [],
                "unavailable": {
                    "reason": "probeFailed",
                    "message": format!("Failed to serialize quota snapshot: {err}"),
                }
            });
            println!("{fallback}");
            0
        }
    }
}

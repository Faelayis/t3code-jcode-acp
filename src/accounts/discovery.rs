//! Antigravity account discovery and active profile resolution across T3 Code and J-Code.
//!
//! Directory layout and precedence:
//! - T3 Code profiles live under `<t3_dir>/userdata/providers/antigravity/<sha256(instanceId)>/antigravity-acp/`.
//! - Metadata is aggregated from the built-in `"antigravity"` instance, `userdata/settings.json`,
//!   and `caches/*.json` status files.
//! - Token expiries given in epoch seconds (`< 1e12`) are normalized to milliseconds.
//! - Native J-Code fallback reads `~/.gemini/antigravity-cli/antigravity-oauth-token` and
//!   `~/.jcode/antigravity_oauth.json` (`acp-auth-*` and `acp-model-options-*` caches respected).
//! - Active account resolution checks env overrides, per-thread state files, global
//!   `~/.jcode/ag-active.json`, and OAuth email matching in descending order.

// Ref: refs/t3code/main/apps/server/src/provider/antigravityAuthSupport.ts (resolveAntigravityInstanceDirectories)
// Ref: refs/t3code/main/apps/server/src/provider/providerStatusCache.ts (caches/<instanceId>.json)
// Ref: refs/t3code/main/packages/provider-acp-registry/src/server/learnedModelOptions.ts (acp-model-options-<hash>.json)
// Ref: refs/t3code/main/packages/provider-acp-registry/src/server/authenticationState.ts (acp-auth-<hash>.json)
// Ref: refs/t3code/main/packages/contracts/src/providerUsageLimits.ts (ServerProviderUsageLimits, ServerProviderUsageWindow)
// Ref: refs/jcode/master/crates/jcode-base/src/auth/antigravity.rs (AntigravityTokens)
// Ref: refs/jcode/master/crates/jcode-base/src/auth/claude.rs (JcodeAuthFile, AnthropicAccount, LegacyAnthropicAuth)
// Ref: refs/jcode/master/crates/jcode-base/src/auth/codex.rs (JcodeOpenAiAuthFile, OpenAiAccount, extract_email)
// Ref: refs/jcode/master/crates/jcode-base/src/auth/account_store.rs (canonical_account_label)
// Ref: refs/jcode/master/crates/jcode-base/src/config/env_overrides.rs (JCODE_CROSS_PROVIDER_FAILOVER, JCODE_SAME_PROVIDER_ACCOUNT_FAILOVER)
// Ref: refs/jcode/master/crates/jcode-base/src/auth/account_pool.rs (account-pool.json, excluded)
// Ref: refs/jcode/master/crates/jcode-config-types/src/update_policy.rs (CrossProviderFailoverMode)

use crate::core::paths::{
    AppPaths, atomic_write_json_pretty, env_with_fallback, sha256_hex, unix_millis_now,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

/// Single quota window reported for an Antigravity provider instance.
///
/// Mirrors T3 Code's `ServerProviderUsageWindow` contract (camelCase JSON) and
/// carries normalized percentage and reset timing used by `switch-ag`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AntigravityUsageWindow {
    /// Stable bucket identifier from `agy` (for example, `"gemini-5h"` or `"3p-weekly"`).
    pub id: String,
    /// Normalized window category (`"session"`, `"weekly"`, `"monthly"`, or `"other"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// Human-readable display label (such as `"Gemini · 5-hour"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Consumed quota percentage in the inclusive range `0.0..=100.0`.
    pub used_percent: f64,
    /// Optional RFC 3339 UTC timestamp indicating when the quota window resets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<String>,
    /// Window length in minutes (for example, `300` for 5h or `10_080` for weekly).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_duration_mins: Option<u64>,
}

/// Reason payload attached when Antigravity quota limits could not be fetched.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageLimitsUnavailable {
    /// Machine-readable reason code from T3 Code's provider status cache.
    pub reason: String,
    /// Optional human-readable explanation surfaced in `switch-ag` status output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Aggregated Antigravity quota limits snapshot for a provider instance.
///
/// Loaded either from T3 Code's `caches/*.json` status cache or produced live
/// by `parse_agy_usage_json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AntigravityUsageLimits {
    /// RFC 3339 timestamp of when this snapshot was collected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked_at: Option<String>,
    /// `Some(true)` when obtained directly from a live `agy usage --json` invocation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live: Option<bool>,
    /// Indicates T3 Code needs user consent or scope access to query usage limits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub needs_usage_access: Option<bool>,
    /// Diagnostic details when limit windows are unavailable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable: Option<UsageLimitsUnavailable>,
    /// Quota buckets belonging to this account, ordered by model family and cadence.
    #[serde(default)]
    pub windows: Vec<AntigravityUsageWindow>,
}

/// Credential backing mode for an Antigravity account option.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccountMode {
    /// Account managed by T3 Code under `<t3_dir>/userdata/providers/antigravity/<hash>/`.
    T3,
    /// Native J-Code or standalone `agy` CLI account without `GEMINI_HOME` redirection.
    Jcode,
}

impl AccountMode {
    /// Returns the lowercase wire identifier (`"t3"` or `"jcode"`) persisted in state files.
    pub fn as_str(&self) -> &'static str {
        match self {
            AccountMode::T3 => "t3",
            AccountMode::Jcode => "jcode",
        }
    }
}

/// Selectable Antigravity account descriptor shared across ACP `configOptions`,
/// `agy-shim` profile resolution, `doctor`, and `switch-ag`.
#[derive(Debug, Clone)]
pub struct AntigravityAccountOption {
    /// ACP config option value (`"t3:<hash>"` for T3 profiles or `"jcode"` for native mode).
    pub value: String,
    /// Whether this option uses an isolated T3 profile directory or native J-Code credentials.
    pub mode: AccountMode,
    /// Primary display name presented in ACP `configOptions` selectors.
    pub name: String,
    /// Secondary descriptive subtitle (`"<email> · T3 Code"` or `"<email> · J-Code / agy"`).
    pub description: String,
    /// Short lowercase identifier derived from `(alias)` in `displayName` or the email local part.
    pub alias: String,
    /// Full human-readable label (T3 `displayName`, email fallback, or `"J-Code Native (...)"`).
    pub label: String,
    /// Google account email associated with the OAuth token (may be empty for a native placeholder).
    pub email: String,
    /// SHA-256 hex digest of `instance_id` for T3 profiles; empty string in `Jcode` mode.
    pub hash: String,
    /// T3 provider instance ID (e.g. `"antigravity"`), hash fallback, or `"jcode-native"`.
    pub instance_id: String,
    /// Filesystem path to the backing OAuth token JSON file (`antigravity-oauth-token` or `antigravity_oauth.json`).
    pub token_path: PathBuf,
    /// Access token expiration timestamp normalized to Unix epoch milliseconds (`0` for placeholder).
    pub expires_at: u64,
    /// Google Cloud / Code Assist project ID (defaults to `"aicode-consumers"` when omitted).
    pub project_id: String,
    /// OAuth bearer access token read from the profile's token file.
    pub access_token: String,
    /// OAuth refresh token read from the profile's token file.
    pub refresh_token: String,
}

/// Persisted selection state for the active Antigravity account.
///
/// Stored globally in `~/.jcode/ag-active.json` and per-thread in the proxy's
/// `T3CODE_JCODE_AG_STATE_PATH` file so `proxy` and `agy-shim` stay synchronized.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActiveAccountState {
    /// Selection mode string (`"t3"` or `"jcode"`).
    pub mode: String,
    /// Target T3 profile hash (`sha256(instanceId)`); empty when `mode == "jcode"`.
    pub hash: String,
    /// Short human-friendly account alias (`"jcode"`, `"unknown"`, `"none"`, or derived alias).
    pub alias: String,
    /// Associated account email address used as secondary identity when hashes differ.
    pub email: String,
    /// Optional Unix epoch milliseconds timestamp recording when this state was written.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<u64>,
}

impl ActiveAccountState {
    /// Returns `true` when this state selects native J-Code mode (`mode == "jcode"`).
    pub fn is_jcode(&self) -> bool {
        self.mode == "jcode"
    }

    /// Returns `true` if this state identifies a concrete account (native `jcode` mode, non-empty `hash`, or non-empty `email`).
    pub fn has_identity(&self) -> bool {
        self.is_jcode() || !self.hash.is_empty() || !self.email.is_empty()
    }

    /// Compares two active states by mode first, then T3 `hash`, then case-insensitive `email`.
    ///
    /// Used by the ACP proxy to decide whether switching accounts requires restarting
    /// the Antigravity runtime for the current session.
    pub fn is_same(&self, other: &Self) -> bool {
        let a_jcode = self.is_jcode();
        let b_jcode = other.is_jcode();
        if a_jcode != b_jcode {
            return false;
        }
        if a_jcode {
            return true;
        }
        if !self.hash.is_empty() && !other.hash.is_empty() {
            return self.hash == other.hash;
        }
        if !self.email.is_empty() && !other.email.is_empty() {
            return self.email.eq_ignore_ascii_case(&other.email);
        }
        false
    }
}

/// Cached T3 Code metadata for a single Antigravity provider instance, keyed by `sha256(instance_id)`.
#[derive(Debug, Clone)]
pub struct T3AntigravityCacheMeta {
    /// Provider instance ID configured in T3 Code (such as `"antigravity"` or a custom instance ID).
    pub instance_id: String,
    /// User-facing label from `settings.json` or `caches/*.json` (falls back to `instance_id`).
    pub display_name: String,
    /// Optional cached quota usage snapshot from `caches/<instanceId>.json`.
    pub usage_limits: Option<AntigravityUsageLimits>,
    /// Cached model slugs reported for this Antigravity account in `caches/<instanceId>.json`.
    pub models: Vec<String>,
}

// Ref: refs/t3code/main/packages/provider-acp-registry/src/server/learnedModelOptions.ts (learnedModelOptionsCachePath)
/// Computes T3 Code's learned model-options cache file path for `instance_id`.
///
/// Matches T3 Code's `learnedModelOptionsCachePath` by hashing the JSON-serialized
/// `instance_id` string (including surrounding quotes) with SHA-256 under `<t3_dir>/caches/`.
pub fn get_t3_acp_model_options_cache_path(t3_dir: &Path, instance_id: &str) -> PathBuf {
    // T3 Code hashes `JSON.stringify(instanceId)`, not the bare string bytes.
    let serialized =
        serde_json::to_string(instance_id).unwrap_or_else(|_| format!("\"{instance_id}\""));
    let hash = sha256_hex(serialized.as_bytes());
    t3_dir
        .join("caches")
        .join(format!("acp-model-options-{hash}.json"))
}

// Ref: refs/t3code/main/packages/provider-acp-registry/src/server/authenticationState.ts (authCachePath)
/// Computes T3 Code's ACP authentication cache file path for `instance_id`.
///
/// Mirrors `authCachePath` by hashing the JSON-serialized `instance_id` under
/// `<t3_dir>/caches/acp-auth-<hash>.json`, allowing `setup` and `clear` to purge stale auth state.
pub fn get_t3_acp_auth_cache_path(t3_dir: &Path, instance_id: &str) -> PathBuf {
    let serialized =
        serde_json::to_string(instance_id).unwrap_or_else(|_| format!("\"{instance_id}\""));
    let hash = sha256_hex(serialized.as_bytes());
    t3_dir.join("caches").join(format!("acp-auth-{hash}.json"))
}

/// Performs case-insensitive natural sorting between two strings (`"ag-2"` before `"ag-10"`).
///
/// Compares contiguous ASCII digit runs numerically (breaking numeric ties by digit
/// length so `"01"` vs `"1"` remains deterministic) and compares non-digit bytes ASCII-lowercased.
pub fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    let mut ia = a.as_bytes();
    let mut ib = b.as_bytes();
    while !ia.is_empty() && !ib.is_empty() {
        if ia[0].is_ascii_digit() && ib[0].is_ascii_digit() {
            let na_end = ia
                .iter()
                .position(|c| !c.is_ascii_digit())
                .unwrap_or(ia.len());
            let nb_end = ib
                .iter()
                .position(|c| !c.is_ascii_digit())
                .unwrap_or(ib.len());
            let na_str = std::str::from_utf8(&ia[..na_end]).unwrap_or("0");
            let nb_str = std::str::from_utf8(&ib[..nb_end]).unwrap_or("0");
            let na: u64 = na_str.parse().unwrap_or(0);
            let nb: u64 = nb_str.parse().unwrap_or(0);
            match na.cmp(&nb) {
                std::cmp::Ordering::Equal => {}
                ord => return ord,
            }
            match na_str.len().cmp(&nb_str.len()) {
                std::cmp::Ordering::Equal => {}
                ord => return ord,
            }
            ia = &ia[na_end..];
            ib = &ib[nb_end..];
        } else {
            let ca = (ia[0] as char).to_ascii_lowercase();
            let cb = (ib[0] as char).to_ascii_lowercase();
            match ca.cmp(&cb) {
                std::cmp::Ordering::Equal => {}
                ord => return ord,
            }
            ia = &ia[1..];
            ib = &ib[1..];
        }
    }
    ia.len().cmp(&ib.len())
}

/// Partial projection of `<t3_dir>/userdata/settings.json` for reading custom `providerInstances`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct T3SettingsPartial {
    /// Map from provider instance ID to its driver and optional display name.
    provider_instances: Option<HashMap<String, T3InstancePartial>>,
}

/// Partial per-instance configuration entry within T3 Code's `settings.json`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct T3InstancePartial {
    /// Provider driver identifier; only `"antigravity"` entries are collected here.
    driver: Option<String>,
    /// Optional user-configured display label for the instance.
    display_name: Option<String>,
}

/// Partial cached model entry inside `<t3_dir>/caches/*.json`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct T3AgCacheModel {
    /// Canonical model slug advertised for this account.
    slug: Option<String>,
}

/// Partial schema for T3 Code provider status cache files under `<t3_dir>/caches/*.json`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct T3AgCacheFile {
    /// Provider driver identifier; non-`"antigravity"` cache files are ignored.
    driver: Option<String>,
    /// Primary `instanceId` field written by newer T3 Code status caches.
    instance_id: Option<String>,
    /// Legacy/alternate `providerInstanceId` field used if `instanceId` is absent.
    provider_instance_id: Option<String>,
    /// Optional cached display name for the provider instance.
    display_name: Option<String>,
    /// Cached quota usage windows and timestamp from T3 Code's background probe.
    usage_limits: Option<AntigravityUsageLimits>,
    /// Cached models available to this Antigravity account.
    #[serde(default)]
    models: Vec<T3AgCacheModel>,
}

/// Aggregates T3 Code Antigravity instance metadata keyed by `sha256(instance_id)`.
///
/// Merges three sources in order:
/// 1. The built-in default `"antigravity"` instance (`display_name = "Antigravity"`).
/// 2. `<t3_dir>/userdata/settings.json` entries whose `driver == "antigravity"`.
/// 3. `<t3_dir>/caches/*.json` status files (skipping `jcode.json`, `acp-auth-*`, and
///    `acp-model-options-*`), preserving prior `display_name` or `usage_limits` when a cache
///    file omits them.
pub fn load_t3_antigravity_cache_meta(t3_dir: &Path) -> HashMap<String, T3AntigravityCacheMeta> {
    let mut by_hash: HashMap<String, T3AntigravityCacheMeta> = HashMap::new();

    // Ref: refs/t3code/main/packages/contracts/src/providerInstance.ts + ProviderInstanceRegistryHydration.ts
    // Built-in default "antigravity" instance exists even before settings.json or caches/antigravity.json is written.
    by_hash.insert(
        sha256_hex(b"antigravity"),
        T3AntigravityCacheMeta {
            instance_id: "antigravity".to_string(),
            display_name: "Antigravity".to_string(),
            usage_limits: None,
            models: Vec::new(),
        },
    );

    // Layer 2: User-configured Antigravity instances in T3 Code's userdata/settings.json.
    let settings_path = t3_dir.join("userdata").join("settings.json");
    if let Ok(content) = fs::read_to_string(&settings_path)
        && let Ok(parsed) = serde_json::from_str::<T3SettingsPartial>(&content)
        && let Some(instances) = parsed.provider_instances
    {
        for (instance_id, cfg) in instances {
            if cfg.driver.as_deref() != Some("antigravity") {
                continue;
            }
            // T3 profile directory names under userdata/providers/antigravity/ use raw SHA-256 of instanceId.
            let hash = sha256_hex(instance_id.as_bytes());
            let display_name = cfg
                .display_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&instance_id)
                .to_string();
            by_hash.insert(
                hash,
                T3AntigravityCacheMeta {
                    instance_id,
                    display_name,
                    usage_limits: None,
                    models: Vec::new(),
                },
            );
        }
    }

    // Layer 3: Per-instance status caches in caches/*.json carrying display names and cached usageLimits.
    let caches_dir = t3_dir.join("caches");
    if let Ok(entries) = fs::read_dir(&caches_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            // Custom Antigravity instances can have any valid instanceId (not only `antigravity*`).
            if !name.ends_with(".json")
                || name == "jcode.json"
                || name.starts_with("acp-auth-")
                || name.starts_with("acp-model-options-")
            {
                continue;
            }
            let Ok(content) = fs::read_to_string(entry.path()) else {
                continue;
            };
            let Ok(data) = serde_json::from_str::<T3AgCacheFile>(&content) else {
                continue;
            };
            if data.driver.as_deref() != Some("antigravity") {
                continue;
            }
            // Resolve instanceId from explicit cache fields first, falling back to the `<id>.json` stem.
            let instance_id = data
                .instance_id
                .as_deref()
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    data.provider_instance_id
                        .as_deref()
                        .filter(|s| !s.is_empty())
                })
                .unwrap_or_else(|| name.strip_suffix(".json").unwrap_or(&name))
                .to_string();
            let hash = sha256_hex(instance_id.as_bytes());
            let prev = by_hash.get(&hash);
            let display_name = data
                .display_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| prev.map(|p| p.display_name.clone()))
                .unwrap_or_else(|| instance_id.clone());
            let usage_limits = data
                .usage_limits
                .or_else(|| prev.and_then(|p| p.usage_limits.clone()));
            let cached_models: Vec<String> = data
                .models
                .into_iter()
                .filter_map(|m| m.slug)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            let models = if !cached_models.is_empty() {
                cached_models
            } else {
                prev.map(|p| p.models.clone()).unwrap_or_default()
            };
            by_hash.insert(
                hash,
                T3AntigravityCacheMeta {
                    instance_id,
                    display_name,
                    usage_limits,
                    models,
                },
            );
        }
    }

    by_hash
}

/// Returns the cached T3 model slugs available to `active`, or `None` when unfiltered.
///
/// Returns `None` for native J-Code mode or when the account has no non-empty cached model list,
/// so callers safely fall back to the full catalog.
pub fn resolve_antigravity_account_models(
    paths: &AppPaths,
    active: &ActiveAccountState,
) -> Option<Vec<String>> {
    if active.is_jcode() {
        return None;
    }
    let cache_by_hash = load_t3_antigravity_cache_meta(&paths.t3_dir);
    let mut target_hash = if !active.hash.is_empty() {
        Some(active.hash.clone())
    } else {
        None
    };
    if target_hash
        .as_deref()
        .is_none_or(|h| !cache_by_hash.contains_key(h))
        && !active.email.is_empty()
    {
        let accounts = discover_t3_antigravity_accounts(&paths.t3_dir);
        if let Some(acc) = accounts
            .iter()
            .find(|a| !a.email.is_empty() && a.email.eq_ignore_ascii_case(&active.email))
        {
            target_hash = Some(acc.hash.clone());
        }
    }
    let hash = target_hash?;
    let meta = cache_by_hash.get(&hash)?;
    if meta.models.is_empty() {
        None
    } else {
        Some(meta.models.clone())
    }
}

/// Derives a short CLI-friendly account alias from `display_name` or `email`.
///
/// If `display_name` contains a parenthesized suffix such as `"Antigravity (work)"`,
/// extracts and normalizes that parenthesized segment (replacing non-alphanumeric
/// runs with single `'-'`). Otherwise falls back to the lowercased `email` local part,
/// or `"account"` when `email` has no local part.
pub fn derive_alias(display_name: Option<&str>, email: &str) -> String {
    if let Some(dn) = display_name.map(str::trim).filter(|s| !s.is_empty())
        && let Some(open) = dn.find('(')
        && let Some(close) = dn[open + 1..].find(')')
    {
        let inner = dn[open + 1..open + 1 + close].trim().to_ascii_lowercase();
        if !inner.is_empty() {
            let mut out = String::new();
            let mut last_dash = false;
            for ch in inner.chars() {
                if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
                    out.push(ch);
                    last_dash = false;
                } else if !last_dash {
                    out.push('-');
                    last_dash = true;
                }
            }
            if !out.is_empty() {
                return out;
            }
        }
    }
    let local = email
        .split('@')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if local.is_empty() {
        "account".to_string()
    } else {
        local
    }
}

/// Normalizes an OAuth token payload's expiration into Unix epoch milliseconds.
///
/// Inspects `expiry` then `expiry_timestamp`:
/// - RFC 3339 strings are parsed and converted to epoch milliseconds.
/// - Numeric timestamps below `1_000_000_000_000` (`1e12`) are treated as epoch seconds
///   and scaled by `1000`; larger values are kept as epoch milliseconds.
/// - If neither field produces a valid timestamp, adds `expires_in` seconds (defaulting
///   to `3600` seconds) to the current UTC clock in milliseconds.
fn parse_expiry_ms(tok: &serde_json::Value) -> u64 {
    if let Some(exp) = tok.get("expiry").or_else(|| tok.get("expiry_timestamp")) {
        if let Some(s) = exp.as_str()
            && let Ok(dt) = chrono::DateTime::parse_from_rfc3339(s)
        {
            return dt.timestamp_millis().max(0) as u64;
        }
        let raw_num = exp
            .as_u64()
            .map(|n| n as f64)
            .or_else(|| exp.as_f64().filter(|n| n.is_finite() && *n >= 0.0));
        if let Some(n) = raw_num {
            // Threshold 1e12 distinguishes Unix epoch seconds (~1.7e9) from epoch milliseconds (~1.7e12).
            let ms = if n < 1_000_000_000_000.0 {
                n * 1000.0
            } else {
                n
            };
            return ms as u64;
        }
    }
    let expires_in = tok
        .get("expires_in")
        .and_then(|v| v.as_f64())
        .filter(|v| v.is_finite() && *v >= 0.0)
        .unwrap_or(3600.0);
    unix_millis_now().saturating_add((expires_in * 1000.0) as u64)
}

/// Deserialized representation of `antigravity-oauth-token` written by `agy` / T3 Code.
#[derive(Deserialize)]
struct AgOauthTokenFile {
    /// Authenticated Google account email embedded alongside the token payload.
    id_token_email: Option<String>,
    /// Nested OAuth token JSON object containing `access_token`, `refresh_token`, and expiry fields.
    token: Option<serde_json::Value>,
}

/// Deserialized representation of `antigravity-acp/acp_token.json` inside a T3 profile.
#[derive(Deserialize)]
struct AcpTokenFile {
    /// Optional Code Assist project ID override; defaults to `"aicode-consumers"` when missing.
    project_id: Option<String>,
}

/// Scans T3 Code's hashed profile directories and attaches cached display names and token expiries.
///
/// Walks `<t3_dir>/userdata/providers/antigravity/<hash>/antigravity-acp/antigravity-oauth-token`,
/// skips profiles without a valid non-empty `id_token_email`, reads optional `acp_token.json`
/// for `project_id`, enriches labels/aliases from [`load_t3_antigravity_cache_meta`], and
/// sorts the resulting accounts naturally by `instance_id`.
pub fn discover_t3_antigravity_accounts(t3_dir: &Path) -> Vec<AntigravityAccountOption> {
    // T3 Code stores isolated agy homes at userdata/providers/antigravity/<sha256(instanceId)>/antigravity-acp/.
    let ag_dir = t3_dir
        .join("userdata")
        .join("providers")
        .join("antigravity");
    let Ok(entries) = fs::read_dir(&ag_dir) else {
        return Vec::new();
    };
    let cache_by_hash = load_t3_antigravity_cache_meta(t3_dir);
    let mut accounts = Vec::new();

    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|ft| ft.is_dir()) {
            continue;
        }
        let hash = entry.file_name().to_string_lossy().into_owned();
        let token_path = entry
            .path()
            .join("antigravity-acp")
            .join("antigravity-oauth-token");
        let Ok(content) = fs::read_to_string(&token_path) else {
            continue;
        };
        let Ok(raw) = serde_json::from_str::<AgOauthTokenFile>(&content) else {
            continue;
        };
        let email = raw
            .id_token_email
            .as_deref()
            .map(str::trim)
            .unwrap_or("")
            .to_string();
        if email.is_empty() {
            continue;
        }

        let tok_val = raw.token.unwrap_or(serde_json::Value::Null);
        let access_token = tok_val
            .get("access_token")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let refresh_token = tok_val
            .get("refresh_token")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        // Read optional acp_token.json beside antigravity-oauth-token for project_id override.
        let mut project_id = "aicode-consumers".to_string();
        let acp_token_path = entry.path().join("antigravity-acp").join("acp_token.json");
        if let Ok(acp_raw) = fs::read_to_string(acp_token_path)
            && let Ok(acp) = serde_json::from_str::<AcpTokenFile>(&acp_raw)
            && let Some(pid) = acp
                .project_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            project_id = pid.to_string();
        }

        let expires_at = parse_expiry_ms(&tok_val);
        let cache_meta = cache_by_hash.get(&hash);
        let label = cache_meta
            .map(|m| m.display_name.clone())
            .unwrap_or_else(|| email.clone());
        let alias = derive_alias(cache_meta.map(|m| m.display_name.as_str()), &email);
        let instance_id = cache_meta
            .map(|m| m.instance_id.clone())
            .unwrap_or_else(|| hash.clone());

        accounts.push(AntigravityAccountOption {
            value: format!("t3:{hash}"),
            mode: AccountMode::T3,
            name: label.clone(),
            description: format!("{email} · T3 Code"),
            alias,
            label,
            email,
            hash,
            instance_id,
            token_path,
            expires_at,
            project_id,
            access_token,
            refresh_token,
        });
    }

    accounts.sort_by(|a, b| natural_cmp(&a.instance_id, &b.instance_id));
    accounts
}

/// Normalized native Antigravity credential metadata extracted from standalone `agy` or J-Code files.
struct NativeTokenInfo {
    /// Authenticated Google account email address.
    email: String,
    /// Source file path from which the token was read.
    token_path: PathBuf,
    /// OAuth access token string.
    access_token: String,
    /// OAuth refresh token string.
    refresh_token: String,
    /// Normalized expiration timestamp in Unix epoch milliseconds.
    expires_at: u64,
    /// Code Assist project ID (`"aicode-consumers"` if unspecified).
    project_id: String,
    /// `true` when loaded from `~/.gemini/antigravity-cli/antigravity-oauth-token` rather than `antigravity_oauth.json`.
    from_standalone_agy: bool,
}

/// Deserialized representation of J-Code's `<jcode_dir>/antigravity_oauth.json`.
#[derive(Deserialize)]
struct JcodeNativeOauthFile {
    /// Account email written by J-Code or synchronized by `switch-ag`.
    email: Option<String>,
    /// OAuth access token.
    access_token: Option<String>,
    /// OAuth refresh token.
    refresh_token: Option<String>,
    /// Pre-normalized expiration timestamp in Unix epoch milliseconds.
    expires_at: Option<u64>,
    /// Optional Code Assist project ID.
    project_id: Option<String>,
}

/// Reads native Antigravity credentials from standalone `agy` first, then `<jcode_dir>/antigravity_oauth.json`.
///
/// Checks `<home_dir>/.gemini/antigravity-cli/antigravity-oauth-token` before falling back
/// to `<jcode_dir>/antigravity_oauth.json`, requiring a non-empty email in either file.
fn read_native_antigravity_token_info(
    home_dir: &Path,
    jcode_dir: &Path,
) -> Option<NativeTokenInfo> {
    // Prefer standalone `agy` CLI credentials over `~/.jcode/antigravity_oauth.json` because
    // `switch-ag` also writes synced T3 tokens into `antigravity_oauth.json`.
    let standalone_path = home_dir
        .join(".gemini")
        .join("antigravity-cli")
        .join("antigravity-oauth-token");
    if let Ok(content) = fs::read_to_string(&standalone_path)
        && let Ok(raw) = serde_json::from_str::<AgOauthTokenFile>(&content)
    {
        let email = raw
            .id_token_email
            .as_deref()
            .map(str::trim)
            .unwrap_or("")
            .to_string();
        if !email.is_empty() {
            let tok = raw.token.unwrap_or(serde_json::Value::Null);
            return Some(NativeTokenInfo {
                email,
                token_path: standalone_path,
                access_token: tok
                    .get("access_token")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                refresh_token: tok
                    .get("refresh_token")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                expires_at: parse_expiry_ms(&tok),
                project_id: "aicode-consumers".to_string(),
                from_standalone_agy: true,
            });
        }
    }

    let jcode_oauth_path = jcode_dir.join("antigravity_oauth.json");
    if let Ok(content) = fs::read_to_string(&jcode_oauth_path)
        && let Ok(raw) = serde_json::from_str::<JcodeNativeOauthFile>(&content)
    {
        let email = raw
            .email
            .as_deref()
            .map(str::trim)
            .unwrap_or("")
            .to_string();
        if !email.is_empty() {
            return Some(NativeTokenInfo {
                email,
                token_path: jcode_oauth_path,
                access_token: raw.access_token.unwrap_or_default(),
                refresh_token: raw.refresh_token.unwrap_or_default(),
                expires_at: raw
                    .expires_at
                    .unwrap_or_else(|| unix_millis_now().saturating_add(3600 * 1000)),
                project_id: raw
                    .project_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("aicode-consumers")
                    .to_string(),
                from_standalone_agy: false,
            });
        }
    }

    None
}

/// Discovers the native J-Code / standalone `agy` account option (`value = "jcode"`).
///
/// Deduplicates mirrored credentials: when the token comes from `antigravity_oauth.json`
/// (`!info.from_standalone_agy`), matches an existing entry in `t3_accounts` by email, and
/// `include_placeholder` is `false`, returns `None` so T3-synced tokens do not appear twice.
/// When no native token exists and `include_placeholder` is `true`, returns an empty
/// placeholder option allowing `jcode` mode to remain selectable.
pub fn discover_native_jcode_antigravity_account(
    home_dir: &Path,
    jcode_dir: &Path,
    t3_accounts: &[AntigravityAccountOption],
    include_placeholder: bool,
) -> Option<AntigravityAccountOption> {
    if let Some(info) = read_native_antigravity_token_info(home_dir, jcode_dir) {
        let matches_t3 = t3_accounts
            .iter()
            .any(|acc| !acc.email.is_empty() && acc.email.eq_ignore_ascii_case(&info.email));
        // Avoid duplicating a T3 account that was merely mirrored into `antigravity_oauth.json`.
        if !include_placeholder && !info.from_standalone_agy && matches_t3 {
            return None;
        }
        let short_email = info
            .email
            .split('@')
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or(&info.email);
        let label = format!("J-Code Native ({short_email})");
        return Some(AntigravityAccountOption {
            value: "jcode".to_string(),
            mode: AccountMode::Jcode,
            name: label.clone(),
            description: format!("{} · J-Code / agy", info.email),
            alias: "jcode".to_string(),
            label,
            email: info.email,
            hash: String::new(),
            instance_id: "jcode-native".to_string(),
            token_path: info.token_path,
            expires_at: info.expires_at,
            project_id: info.project_id,
            access_token: info.access_token,
            refresh_token: info.refresh_token,
        });
    }

    if !include_placeholder {
        return None;
    }

    Some(AntigravityAccountOption {
        value: "jcode".to_string(),
        mode: AccountMode::Jcode,
        name: "J-Code Native".to_string(),
        description: "Use J-Code / standalone agy login".to_string(),
        alias: "jcode".to_string(),
        label: "J-Code Native".to_string(),
        email: String::new(),
        hash: String::new(),
        instance_id: "jcode-native".to_string(),
        token_path: home_dir
            .join(".gemini")
            .join("antigravity-cli")
            .join("antigravity-oauth-token"),
        expires_at: 0,
        project_id: "aicode-consumers".to_string(),
        access_token: String::new(),
        refresh_token: String::new(),
    })
}

/// Lists all selectable Antigravity account options across T3 Code and native J-Code.
///
/// Returns discovered T3 Code profiles followed by the native `jcode` option when distinct (or as
/// a placeholder if no T3 Code profiles exist).
pub fn list_selectable_antigravity_accounts(paths: &AppPaths) -> Vec<AntigravityAccountOption> {
    let mut t3_accounts = discover_t3_antigravity_accounts(&paths.t3_dir);
    let include_placeholder = t3_accounts.is_empty();
    if let Some(native) = discover_native_jcode_antigravity_account(
        &paths.home_dir,
        &paths.jcode_dir,
        &t3_accounts,
        include_placeholder,
    ) {
        t3_accounts.push(native);
    }
    t3_accounts
}

/// Lenient deserialization target for persisted `ActiveAccountState` JSON files.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawAccountState {
    /// Optional mode string (`"jcode"` or `"t3"`).
    mode: Option<String>,
    /// Optional T3 profile SHA-256 hash.
    hash: Option<String>,
    /// Optional human-readable account alias.
    alias: Option<String>,
    /// Optional Google account email address.
    email: Option<String>,
    /// Optional Unix epoch milliseconds timestamp of the last update.
    updated_at: Option<u64>,
}

/// Reads and normalizes an [`ActiveAccountState`] JSON file (`ag-active.json` or per-thread state).
///
/// Returns `None` if the file is missing/unparseable or if `mode` resolves to `"t3"` with
/// both `hash` and `email` empty. Missing or blank `alias` values are backfilled from the
/// email local part or the resolved mode string.
pub fn read_account_state_file(file_path: &Path) -> Option<ActiveAccountState> {
    let content = fs::read_to_string(file_path).ok()?;
    let raw: RawAccountState = serde_json::from_str(&content).ok()?;
    let mode = if raw.mode.as_deref() == Some("jcode") {
        "jcode".to_string()
    } else {
        "t3".to_string()
    };
    let hash = raw.hash.as_deref().map(str::trim).unwrap_or("").to_string();
    let email = raw
        .email
        .as_deref()
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    let alias_raw = raw
        .alias
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    // Reject T3 state records that identify neither a profile hash nor an account email.
    if mode == "t3" && hash.is_empty() && email.is_empty() {
        return None;
    }
    let alias = alias_raw.unwrap_or_else(|| {
        if !email.is_empty() {
            email
                .split('@')
                .next()
                .filter(|s| !s.is_empty())
                .unwrap_or("unknown")
                .to_string()
        } else {
            mode.clone()
        }
    });
    Some(ActiveAccountState {
        mode,
        hash,
        alias,
        email,
        updated_at: raw.updated_at,
    })
}

/// Atomically writes `state` as pretty JSON to `file_path` (creating parent directories if needed).
///
/// Fills empty `alias` values (`"jcode"` or `"unknown"`) and defaults `updated_at` to the
/// current UTC epoch milliseconds via [`atomic_write_json_pretty`].
pub fn write_account_state_file(
    file_path: &Path,
    state: &ActiveAccountState,
) -> std::io::Result<()> {
    let payload = ActiveAccountState {
        mode: state.mode.clone(),
        hash: state.hash.clone(),
        alias: if state.alias.is_empty() {
            if state.is_jcode() {
                "jcode".to_string()
            } else {
                "unknown".to_string()
            }
        } else {
            state.alias.clone()
        },
        email: state.email.clone(),
        updated_at: Some(state.updated_at.unwrap_or_else(unix_millis_now)),
    };
    atomic_write_json_pretty(file_path, &payload)
}

/// Returns the durable per-session Antigravity account state path under `<jcode_dir>/ag-session-accounts/`.
///
/// Keyed by `sha256(session_id)` so concurrent ACP proxy instances for different T3 threads never
/// contend on a shared file and session IDs with special characters remain filesystem-safe.
pub fn session_antigravity_account_path(jcode_dir: &Path, session_id: &str) -> PathBuf {
    let digest = sha256_hex(session_id.trim().as_bytes());
    jcode_dir
        .join("ag-session-accounts")
        .join(format!("{digest}.json"))
}

/// Reads the persisted Antigravity [`ActiveAccountState`] for a J-Code `session_id`, if present.
pub fn read_session_antigravity_account(
    jcode_dir: &Path,
    session_id: &str,
) -> Option<ActiveAccountState> {
    let trimmed = session_id.trim();
    if trimmed.is_empty() {
        return None;
    }
    read_account_state_file(&session_antigravity_account_path(jcode_dir, trimmed))
}

/// Persists the active Antigravity [`ActiveAccountState`] for `session_id` so cold `session/load`
/// or `session/resume` restores the same account after proxy idle shutdown.
pub fn write_session_antigravity_account(
    jcode_dir: &Path,
    session_id: &str,
    state: &ActiveAccountState,
) -> std::io::Result<()> {
    let trimmed = session_id.trim();
    if trimmed.is_empty() || !state.has_identity() {
        return Ok(());
    }
    write_account_state_file(&session_antigravity_account_path(jcode_dir, trimmed), state)
}

/// Returns `true` if `agy_session_id` is a safe single path segment (no separators or traversal).
fn is_safe_session_id_segment(agy_session_id: &str) -> bool {
    !agy_session_id.is_empty()
        && !agy_session_id.contains('/')
        && !agy_session_id.contains('\\')
        && !agy_session_id.contains("..")
        && agy_session_id != "."
}

/// Returns `true` if `profile_dir` holds Antigravity ACP conversation artifacts for `agy_session_id`.
///
/// Checks `antigravity-acp/conversations/<id>.db`, `antigravity-acp/brain/<id>`, and
/// `antigravity-acp/annotations/<id>.pbtxt`.
pub fn antigravity_profile_has_conversation(profile_dir: &Path, agy_session_id: &str) -> bool {
    let trimmed = agy_session_id.trim();
    if !is_safe_session_id_segment(trimmed) {
        return false;
    }
    let acp_dir = profile_dir.join("antigravity-acp");
    acp_dir
        .join("conversations")
        .join(format!("{trimmed}.db"))
        .exists()
        || acp_dir.join("brain").join(trimmed).exists()
        || acp_dir
            .join("annotations")
            .join(format!("{trimmed}.pbtxt"))
            .exists()
}

// Ref: refs/jcode/master/crates/jcode-provider-antigravity-runtime/src/transport.rs (SessionMapping)
/// Finds all J-Code `antigravity-acp-sessions/*.json` mapping files bound to `app_session_id`.
///
/// Returns `(mapping_file_path, agy_session_id)` pairs where `scope.appSessionId == app_session_id`.
pub fn find_antigravity_acp_session_mappings(
    jcode_dir: &Path,
    app_session_id: &str,
) -> Vec<(PathBuf, String)> {
    let trimmed = app_session_id.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let sessions_dir = jcode_dir.join("antigravity-acp-sessions");
    let Ok(entries) = fs::read_dir(&sessions_dir) else {
        return Vec::new();
    };
    let mut matches = Vec::new();
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|ft| ft.is_file()) {
            continue;
        }
        let fname = entry.file_name().to_string_lossy().into_owned();
        if !fname.ends_with(".json") {
            continue;
        }
        if let Ok(content) = fs::read_to_string(entry.path())
            && let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&content)
            && parsed
                .get("scope")
                .and_then(|s| s.get("appSessionId"))
                .and_then(|v| v.as_str())
                == Some(trimmed)
        {
            let agy_sid = parsed
                .get("sessionId")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("")
                .to_string();
            matches.push((entry.path(), agy_sid));
        }
    }
    matches
}

/// Deletes all J-Code `antigravity-acp-sessions/*.json` mapping files bound to `app_session_id`.
///
/// Returns the number of mapping files successfully removed.
pub fn delete_antigravity_session_mappings(jcode_dir: &Path, app_session_id: &str) -> usize {
    let mut removed = 0;
    for (path, _) in find_antigravity_acp_session_mappings(jcode_dir, app_session_id) {
        if fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// Finds the T3 Code Antigravity account whose profile directory owns `agy_session_id`, if any.
pub fn find_t3_account_owning_conversation(
    t3_dir: &Path,
    agy_session_id: &str,
) -> Option<ActiveAccountState> {
    let trimmed = agy_session_id.trim();
    if !is_safe_session_id_segment(trimmed) {
        return None;
    }
    for acc in discover_t3_antigravity_accounts(t3_dir) {
        if let Some(dir) = find_t3_profile_dir_by_hash(&acc.hash, t3_dir)
            && antigravity_profile_has_conversation(&dir, trimmed)
        {
            return Some(ActiveAccountState {
                mode: AccountMode::T3.as_str().to_string(),
                hash: acc.hash,
                alias: acc.alias,
                email: acc.email,
                updated_at: None,
            });
        }
    }
    None
}

/// Resolves a T3 profile directory from an [`ActiveAccountState`] by `hash` first, then `email`.
fn resolve_t3_profile_dir_for_state(t3_dir: &Path, state: &ActiveAccountState) -> Option<PathBuf> {
    if state.is_jcode() {
        return None;
    }
    if !state.hash.is_empty()
        && let Some(dir) = find_t3_profile_dir_by_hash(&state.hash, t3_dir)
    {
        return Some(dir);
    }
    if !state.email.is_empty()
        && let Some(by_email) = find_t3_hash_by_email(&state.email, t3_dir)
        && let Some(dir) = find_t3_profile_dir_by_hash(&by_email, t3_dir)
    {
        return Some(dir);
    }
    None
}

/// Resolves the Antigravity account bound to `session_id` for cold `session/load` / `session/resume`.
///
/// Lookup order:
/// 1. Persisted `<jcode_dir>/ag-session-accounts/<sha256(session_id)>.json` (verifying that a T3
///    profile still exists on disk and refreshing its metadata from discovered profiles).
/// 2. Legacy fallback: scans `<jcode_dir>/antigravity-acp-sessions/*.json` for `session_id` and
///    matches the mapped Antigravity conversation ID against T3 profile `antigravity-acp/` stores.
pub fn resolve_stored_session_antigravity_account(
    paths: &AppPaths,
    session_id: &str,
) -> Option<ActiveAccountState> {
    if let Some(stored) = read_session_antigravity_account(&paths.jcode_dir, session_id) {
        if stored.is_jcode() {
            return Some(stored);
        }
        let accounts = discover_t3_antigravity_accounts(&paths.t3_dir);
        if let Some(matched) = accounts.iter().find(|acc| {
            (!stored.hash.is_empty() && acc.hash == stored.hash)
                || (!stored.email.is_empty() && acc.email.eq_ignore_ascii_case(&stored.email))
        }) {
            return Some(ActiveAccountState {
                mode: AccountMode::T3.as_str().to_string(),
                hash: matched.hash.clone(),
                alias: matched.alias.clone(),
                email: matched.email.clone(),
                updated_at: stored.updated_at,
            });
        }
    }

    for (_, agy_sid) in find_antigravity_acp_session_mappings(&paths.jcode_dir, session_id) {
        if let Some(owner) = find_t3_account_owning_conversation(&paths.t3_dir, &agy_sid) {
            return Some(owner);
        }
    }

    None
}

/// Removes `antigravity-acp-sessions/*.json` mappings for `app_session_id` that conflict with `active_account`.
///
/// A mapping is treated as mismatched and deleted when:
/// - `active_account` is native `jcode` mode, yet a T3 Code profile directory owns the mapped
///   Antigravity conversation ID; or
/// - `active_account` is a T3 Code profile that does not contain the mapped conversation ID AND
///   either another T3 Code profile owns it or the active profile already has a `conversations/` store.
///
/// Returns the number of stale mapping files deleted.
pub fn prune_mismatched_antigravity_session_mappings(
    paths: &AppPaths,
    app_session_id: &str,
    active_account: &ActiveAccountState,
) -> usize {
    if !active_account.has_identity() {
        return 0;
    }
    let mappings = find_antigravity_acp_session_mappings(&paths.jcode_dir, app_session_id);
    if mappings.is_empty() {
        return 0;
    }
    let active_profile_dir = resolve_t3_profile_dir_for_state(&paths.t3_dir, active_account);
    let mut removed = 0;

    for (path, agy_sid) in mappings {
        if agy_sid.is_empty() {
            continue;
        }
        let mismatched = if active_account.is_jcode() {
            find_t3_account_owning_conversation(&paths.t3_dir, &agy_sid).is_some()
        } else if let Some(ref dir) = active_profile_dir {
            if antigravity_profile_has_conversation(dir, &agy_sid) {
                false
            } else {
                find_t3_account_owning_conversation(&paths.t3_dir, &agy_sid).is_some()
                    || dir.join("antigravity-acp").join("conversations").is_dir()
            }
        } else {
            false
        };

        if mismatched && fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }

    removed
}

/// Resolves a T3 Code Antigravity profile directory by its SHA-256 `instanceId` hash.
///
/// Verifies that `<t3_dir>/userdata/providers/antigravity/<hash>/antigravity-acp/antigravity-oauth-token`
/// exists before returning `Some(profile_dir)`, which `agy-shim` passes to `agy` as `GEMINI_HOME`.
pub fn find_t3_profile_dir_by_hash(hash: &str, t3_dir: &Path) -> Option<PathBuf> {
    let trimmed = hash.trim();
    if trimmed.is_empty() {
        return None;
    }
    let dir = t3_dir
        .join("userdata")
        .join("providers")
        .join("antigravity")
        .join(trimmed);
    let tok_path = dir.join("antigravity-acp").join("antigravity-oauth-token");
    if tok_path.exists() { Some(dir) } else { None }
}

/// Looks up a T3 Code Antigravity profile hash matching `email` (case-insensitive).
///
/// Scans `<t3_dir>/userdata/providers/antigravity/*/antigravity-acp/antigravity-oauth-token`
/// and returns the directory name (`<hash>`) for the first matching `id_token_email`.
pub fn find_t3_hash_by_email(email: &str, t3_dir: &Path) -> Option<String> {
    let target = email.trim().to_ascii_lowercase();
    if target.is_empty() {
        return None;
    }
    let ag_dir = t3_dir
        .join("userdata")
        .join("providers")
        .join("antigravity");
    let entries = fs::read_dir(&ag_dir).ok()?;
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|ft| ft.is_dir()) {
            continue;
        }
        let tok_path = entry
            .path()
            .join("antigravity-acp")
            .join("antigravity-oauth-token");
        if let Ok(content) = fs::read_to_string(&tok_path)
            && let Ok(raw) = serde_json::from_str::<AgOauthTokenFile>(&content)
            && let Some(found_email) = raw.id_token_email.as_deref().map(str::trim)
            && found_email.eq_ignore_ascii_case(&target)
        {
            return Some(entry.file_name().to_string_lossy().into_owned());
        }
    }
    None
}

/// Resolves the currently active Antigravity account state across T3 Code and native J-Code.
///
/// Precedence order (highest to lowest):
/// 1. Env override `T3CODE_JCODE_AG_PROFILE_HASH` (or legacy `JCODE_AG_PROFILE_HASH`) when the hash
///    matches a discovered or on-disk T3 profile.
/// 2. Per-thread state file (`instance_state_path`), preserving both `jcode` and T3 modes.
/// 3. Global `<jcode_dir>/ag-active.json`, preserving `jcode` mode or refreshing T3
///    `hash`/`alias`/`email` from discovered T3 options when matched by hash or email.
/// 4. Email match from `<jcode_dir>/antigravity_oauth.json` against selectable options.
/// 5. First selectable account option, or a sentinel `"t3"` / `"none"` state when none exist.
pub fn resolve_active_antigravity_account(
    instance_state_path: Option<&Path>,
    paths: &AppPaths,
) -> ActiveAccountState {
    let options = list_selectable_antigravity_accounts(paths);

    // 1. Explicit env override
    if let Some(env_hash) =
        env_with_fallback("T3CODE_JCODE_AG_PROFILE_HASH", "JCODE_AG_PROFILE_HASH")
    {
        if let Some(matched) = options
            .iter()
            .find(|o| o.mode == AccountMode::T3 && o.hash == env_hash)
        {
            return ActiveAccountState {
                mode: "t3".to_string(),
                hash: matched.hash.clone(),
                alias: matched.alias.clone(),
                email: matched.email.clone(),
                updated_at: None,
            };
        }
        if find_t3_profile_dir_by_hash(&env_hash, &paths.t3_dir).is_some() {
            let short = env_hash.chars().take(8).collect();
            return ActiveAccountState {
                mode: "t3".to_string(),
                hash: env_hash,
                alias: short,
                email: String::new(),
                updated_at: None,
            };
        }
    }

    // 2. Per-thread state file (isolated per ACP proxy instance via T3CODE_JCODE_AG_STATE_PATH)
    if let Some(inst_path) = instance_state_path
        && let Some(inst) = read_account_state_file(inst_path)
    {
        return inst;
    }

    // 3. Global ag-active.json persisted by switch-ag or non-shim proxy fallback
    if let Some(active_global) = read_account_state_file(&paths.jcode_dir.join("ag-active.json")) {
        if active_global.is_jcode() {
            return active_global;
        }
        if let Some(matched) = options.iter().find(|o| {
            o.mode == AccountMode::T3
                && ((!active_global.hash.is_empty() && o.hash == active_global.hash)
                    || (!active_global.email.is_empty()
                        && o.email.eq_ignore_ascii_case(&active_global.email)))
        }) {
            return ActiveAccountState {
                mode: "t3".to_string(),
                hash: matched.hash.clone(),
                alias: matched.alias.clone(),
                email: matched.email.clone(),
                updated_at: None,
            };
        }
        return active_global;
    }

    // 4. Fallback to ~/.jcode/antigravity_oauth.json matching a discovered T3 or native account
    if let Ok(content) = fs::read_to_string(paths.jcode_dir.join("antigravity_oauth.json"))
        && let Ok(parsed) = serde_json::from_str::<JcodeNativeOauthFile>(&content)
        && let Some(email) = parsed
            .email
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        && let Some(matched) = options
            .iter()
            .find(|o| !o.email.is_empty() && o.email.eq_ignore_ascii_case(email))
    {
        return ActiveAccountState {
            mode: matched.mode.as_str().to_string(),
            hash: matched.hash.clone(),
            alias: matched.alias.clone(),
            email: matched.email.clone(),
            updated_at: None,
        };
    }

    // 5. First available option, or empty sentinel when no profiles are configured
    if let Some(first) = options.first() {
        return ActiveAccountState {
            mode: first.mode.as_str().to_string(),
            hash: first.hash.clone(),
            alias: first.alias.clone(),
            email: first.email.clone(),
            updated_at: None,
        };
    }

    ActiveAccountState {
        mode: "t3".to_string(),
        hash: String::new(),
        alias: "none".to_string(),
        email: String::new(),
        updated_at: None,
    }
}

/// Maps an optional [`ActiveAccountState`] to the matching ACP `configOptions` `value` string.
///
/// Matches native `jcode` mode first, then T3 `hash`, then case-insensitive `email`, falling
/// back to `options[0].value` (or `""` if `options` is empty).
pub fn find_account_choice_value(
    active: Option<&ActiveAccountState>,
    options: &[AntigravityAccountOption],
) -> String {
    if options.is_empty() {
        return String::new();
    }
    if let Some(act) = active {
        if act.is_jcode()
            && let Some(m) = options.iter().find(|o| o.mode == AccountMode::Jcode)
        {
            return m.value.clone();
        }
        if !act.hash.is_empty()
            && let Some(m) = options
                .iter()
                .find(|o| o.mode == AccountMode::T3 && o.hash == act.hash)
        {
            return m.value.clone();
        }
        if !act.email.is_empty()
            && let Some(m) = options
                .iter()
                .find(|o| !o.email.is_empty() && o.email.eq_ignore_ascii_case(&act.email))
        {
            return m.value.clone();
        }
    }
    options[0].value.clone()
}

/// Discovered J-Code OAuth account entry for Claude (`auth.json`) or OpenAI (`openai-auth.json`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JcodeOAuthAccountOption {
    /// Stable J-Code account label (such as `"claude-1"` or `"openai-2"`).
    pub label: String,
    /// Account email extracted from stored metadata or an OpenAI JWT `id_token` (empty if absent).
    pub email: String,
    /// Primary UI display label (prefers non-empty `email`, falling back to `label`).
    pub name: String,
    /// Concise secondary metadata (label, subscription tier, or provider fallback).
    pub description: String,
    /// `true` when this account matches the resolved active label in J-Code's auth file.
    pub is_active: bool,
}

/// Collection of J-Code OAuth accounts and the active label for a single provider.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JcodeOAuthAccountList {
    /// Discovered saved OAuth accounts in file order.
    pub accounts: Vec<JcodeOAuthAccountOption>,
    /// Active account label matching `active_*_account` or defaulting to the first account.
    pub active_label: Option<String>,
}

/// Lenient deserialization target for J-Code's multi-account `<jcode_dir>/auth.json` (Claude OAuth).
#[derive(Deserialize)]
struct ClaudeAuthFilePartial {
    /// Saved multi-account Anthropic OAuth entries.
    #[serde(default)]
    anthropic_accounts: Vec<ClaudeAccountEntryPartial>,
    /// Globally active Claude account label.
    #[serde(default)]
    active_anthropic_account: Option<String>,
    /// Legacy single-account Anthropic OAuth block migrated automatically when `anthropic_accounts` is empty.
    #[serde(default)]
    anthropic: Option<ClaudeLegacyAuthPartial>,
}

/// Single Anthropic OAuth account entry deserialized from `<jcode_dir>/auth.json`.
#[derive(Deserialize)]
struct ClaudeAccountEntryPartial {
    /// Internal J-Code account label (e.g. `"claude-1"`).
    label: Option<String>,
    /// Optional account email address.
    email: Option<String>,
    /// Optional Claude subscription tier (e.g. `"max"`, `"pro"`).
    subscription_type: Option<String>,
}

/// Legacy single-account `anthropic` block inside `<jcode_dir>/auth.json`.
#[derive(Deserialize)]
struct ClaudeLegacyAuthPartial {
    /// Stored OAuth access token; presence indicates a usable legacy login.
    access: Option<String>,
}

/// Lenient deserialization target for J-Code's `<jcode_dir>/openai-auth.json` (OpenAI/Codex OAuth).
#[derive(Deserialize)]
struct OpenAiAuthFilePartial {
    /// Saved multi-account OpenAI OAuth entries.
    #[serde(default)]
    openai_accounts: Vec<OpenAiAccountEntryPartial>,
    /// Globally active OpenAI account label.
    #[serde(default)]
    active_openai_account: Option<String>,
}

/// Single OpenAI OAuth account entry deserialized from `<jcode_dir>/openai-auth.json`.
#[derive(Deserialize)]
struct OpenAiAccountEntryPartial {
    /// Internal J-Code account label (e.g. `"openai-1"`).
    label: Option<String>,
    /// Optional cached account email address.
    email: Option<String>,
    /// Optional JWT `id_token` whose payload may carry an `"email"` claim.
    id_token: Option<String>,
}

/// Decodes a standard or URL-safe base64 string (with or without `=` padding) into raw bytes.
fn decode_base64_url(input: &str) -> Option<Vec<u8>> {
    let trimmed = input.trim().trim_end_matches('=');
    if trimmed.is_empty() || trimmed.len() % 4 == 1 {
        return None;
    }
    let mut vals = Vec::with_capacity(trimmed.len());
    for b in trimmed.bytes() {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            _ => return None,
        };
        vals.push(v);
    }
    let mut out = Vec::with_capacity((vals.len() * 3) / 4);
    for chunk in vals.chunks(4) {
        match chunk.len() {
            4 => {
                let n = ((chunk[0] as u32) << 18)
                    | ((chunk[1] as u32) << 12)
                    | ((chunk[2] as u32) << 6)
                    | (chunk[3] as u32);
                out.push((n >> 16) as u8);
                out.push((n >> 8) as u8);
                out.push(n as u8);
            }
            3 => {
                let n = ((chunk[0] as u32) << 12) | ((chunk[1] as u32) << 6) | (chunk[2] as u32);
                out.push((n >> 10) as u8);
                out.push((n >> 2) as u8);
            }
            2 => {
                let n = ((chunk[0] as u32) << 6) | (chunk[1] as u32);
                out.push((n >> 4) as u8);
            }
            _ => return None,
        }
    }
    Some(out)
}

/// Extracts the `"email"` claim from the base64url-encoded payload segment of a JWT `id_token`.
fn decode_jwt_email(id_token: &str) -> Option<String> {
    let payload_b64 = id_token.split('.').nth(1)?;
    let decoded = decode_base64_url(payload_b64)?;
    let payload: serde_json::Value = serde_json::from_slice(&decoded).ok()?;
    payload
        .get("email")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Discovers saved J-Code OAuth accounts for `"claude"` (`auth.json`) or `"openai"` (`openai-auth.json`).
///
/// Any other `provider_id` (including API-key providers such as `"anthropic-api"` and `"openai-api"`,
/// or `"antigravity"`) returns an empty [`JcodeOAuthAccountList`]. When `active_*_account` does not
/// match a discovered entry, `active_label` falls back to the first account's label.
pub fn discover_jcode_oauth_accounts(provider_id: &str, jcode_dir: &Path) -> JcodeOAuthAccountList {
    let norm = provider_id.trim().to_ascii_lowercase();
    let (mut accounts, raw_active) = match norm.as_str() {
        "claude" => {
            let Ok(content) = fs::read_to_string(jcode_dir.join("auth.json")) else {
                return JcodeOAuthAccountList::default();
            };
            let Ok(parsed) = serde_json::from_str::<ClaudeAuthFilePartial>(&content) else {
                return JcodeOAuthAccountList::default();
            };
            let mut list = Vec::new();
            for acc in parsed.anthropic_accounts {
                let label = acc.label.as_deref().map(str::trim).unwrap_or("");
                if label.is_empty() {
                    continue;
                }
                let email = acc
                    .email
                    .as_deref()
                    .map(str::trim)
                    .unwrap_or("")
                    .to_string();
                let name = if email.is_empty() {
                    label.to_string()
                } else {
                    email.clone()
                };
                let mut desc_parts = Vec::new();
                if name != label {
                    desc_parts.push(label.to_string());
                }
                if let Some(sub) = acc
                    .subscription_type
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    desc_parts.push(sub.to_string());
                }
                let description = if desc_parts.is_empty() {
                    "J-Code Claude OAuth".to_string()
                } else {
                    desc_parts.join(" · ")
                };
                list.push(JcodeOAuthAccountOption {
                    label: label.to_string(),
                    email,
                    name,
                    description,
                    is_active: false,
                });
            }
            // Synthesize `claude-1` when only the legacy single-account `anthropic` object is present.
            if list.is_empty()
                && parsed
                    .anthropic
                    .as_ref()
                    .and_then(|a| a.access.as_deref())
                    .map(str::trim)
                    .is_some_and(|s| !s.is_empty())
            {
                list.push(JcodeOAuthAccountOption {
                    label: "claude-1".to_string(),
                    email: String::new(),
                    name: "claude-1".to_string(),
                    description: "J-Code Claude OAuth".to_string(),
                    is_active: false,
                });
            }
            (list, parsed.active_anthropic_account)
        }
        "openai" => {
            let Ok(content) = fs::read_to_string(jcode_dir.join("openai-auth.json")) else {
                return JcodeOAuthAccountList::default();
            };
            let Ok(parsed) = serde_json::from_str::<OpenAiAuthFilePartial>(&content) else {
                return JcodeOAuthAccountList::default();
            };
            let mut list = Vec::new();
            for acc in parsed.openai_accounts {
                let label = acc.label.as_deref().map(str::trim).unwrap_or("");
                if label.is_empty() {
                    continue;
                }
                let email = acc
                    .email
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .or_else(|| acc.id_token.as_deref().and_then(decode_jwt_email))
                    .unwrap_or_default();
                let name = if email.is_empty() {
                    label.to_string()
                } else {
                    email.clone()
                };
                let description = if name != label {
                    label.to_string()
                } else {
                    "J-Code OpenAI OAuth".to_string()
                };
                list.push(JcodeOAuthAccountOption {
                    label: label.to_string(),
                    email,
                    name,
                    description,
                    is_active: false,
                });
            }
            (list, parsed.active_openai_account)
        }
        _ => return JcodeOAuthAccountList::default(),
    };

    if accounts.is_empty() {
        return JcodeOAuthAccountList::default();
    }

    let active_label = raw_active
        .as_deref()
        .map(str::trim)
        .filter(|lbl| !lbl.is_empty() && accounts.iter().any(|acc| acc.label == *lbl))
        .map(str::to_string)
        .or_else(|| accounts.first().map(|acc| acc.label.clone()));

    for acc in &mut accounts {
        acc.is_active = active_label.as_deref() == Some(acc.label.as_str());
    }

    JcodeOAuthAccountList {
        accounts,
        active_label,
    }
}

/// Lenient deserialization target for `<jcode_dir>/account-pool.json`.
#[derive(Deserialize, Default)]
struct AccountPoolPartial {
    /// Accounts explicitly excluded from automatic failover rotation (e.g. `"claude:claude-2"`).
    #[serde(default)]
    excluded: Vec<String>,
}

/// Strips a trailing TOML `#` comment outside single- or double-quoted strings.
fn strip_toml_comment(line: &str) -> &str {
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if in_double {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
            continue;
        }
        if in_single {
            if ch == '\'' {
                in_single = false;
            }
            continue;
        }
        match ch {
            '"' => in_double = true,
            '\'' => in_single = true,
            '#' => return &line[..idx],
            _ => {}
        }
    }
    line
}

/// Trims whitespace and removes a matching outer pair of TOML `"` or `'` quotes.
fn unquote_toml_scalar(raw: &str) -> &str {
    let trimmed = raw.trim();
    if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        &trimmed[1..trimmed.len() - 1]
    } else {
        trimmed
    }
}

/// Parses J-Code's `cross_provider_failover` mode (`true` for automatic countdown, `false` for manual).
fn parse_jcode_cross_provider_failover_auto(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "manual" | "off" | "false" | "disabled" | "none" => Some(false),
        "countdown" | "auto" | "automatic" => Some(true),
        _ => None,
    }
}

/// Parses J-Code's boolean environment variable values.
fn parse_jcode_env_bool(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

/// Reads J-Code's `[provider]` failover settings from `<jcode_dir>/config.toml` and env overrides.
fn read_jcode_provider_failover_flags(
    jcode_dir: &Path,
    cross_env: Option<&str>,
    same_env: Option<&str>,
) -> (bool, bool) {
    let mut cross_provider_auto = true;
    let mut same_provider_failover = true;

    if let Ok(content) = fs::read_to_string(jcode_dir.join("config.toml")) {
        let mut in_provider_section = false;
        for line in content.lines() {
            let trimmed = strip_toml_comment(line).trim();
            if trimmed.is_empty() {
                continue;
            }
            if trimmed.starts_with('[') && trimmed.ends_with(']') {
                in_provider_section = trimmed[1..trimmed.len() - 1].trim() == "provider";
                continue;
            }
            if !in_provider_section {
                continue;
            }
            if let Some((raw_key, raw_val)) = trimmed.split_once('=') {
                let key = raw_key.trim();
                let val = unquote_toml_scalar(raw_val);
                if key == "cross_provider_failover" {
                    if let Some(parsed) = parse_jcode_cross_provider_failover_auto(val) {
                        cross_provider_auto = parsed;
                    }
                } else if key == "same_provider_account_failover" {
                    match val.to_ascii_lowercase().as_str() {
                        "true" => same_provider_failover = true,
                        "false" => same_provider_failover = false,
                        _ => {}
                    }
                }
            }
        }
    }

    if let Some(parsed) = cross_env.and_then(parse_jcode_cross_provider_failover_auto) {
        cross_provider_auto = parsed;
    }
    if let Some(parsed) = same_env.and_then(parse_jcode_env_bool) {
        same_provider_failover = parsed;
    }

    (cross_provider_auto, same_provider_failover)
}

/// Returns whether J-Code same-provider OAuth pool failover is active for `provider_id` using
/// explicit environment override strings (unit-test friendly without mutating process env).
pub fn is_jcode_oauth_pool_failover_enabled_with_env(
    provider_id: &str,
    jcode_dir: &Path,
    list: &JcodeOAuthAccountList,
    cross_env: Option<&str>,
    same_env: Option<&str>,
) -> bool {
    let norm = provider_id.trim().to_ascii_lowercase();
    if (norm != "claude" && norm != "openai") || list.accounts.len() < 2 {
        return false;
    }
    let (cross_auto, same_provider) =
        read_jcode_provider_failover_flags(jcode_dir, cross_env, same_env);
    if !cross_auto || !same_provider {
        return false;
    }

    let pool: AccountPoolPartial = fs::read_to_string(jcode_dir.join("account-pool.json"))
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();

    let active = list
        .active_label
        .as_deref()
        .unwrap_or(list.accounts[0].label.as_str());
    let active_key = format!("{norm}:{active}");
    let active_in_pool = !pool.excluded.iter().any(|k| k == &active_key);
    if !active_in_pool {
        return false;
    }

    list.accounts.iter().any(|acc| {
        if acc.label == active {
            return false;
        }
        let alt_key = format!("{norm}:{}", acc.label);
        !pool.excluded.iter().any(|k| k == &alt_key)
    })
}

/// Returns whether J-Code same-provider OAuth pool failover is currently active for `provider_id`.
pub fn is_jcode_oauth_pool_failover_enabled(
    provider_id: &str,
    jcode_dir: &Path,
    list: &JcodeOAuthAccountList,
) -> bool {
    let cross_env = std::env::var("JCODE_CROSS_PROVIDER_FAILOVER").ok();
    let same_env = std::env::var("JCODE_SAME_PROVIDER_ACCOUNT_FAILOVER").ok();
    is_jcode_oauth_pool_failover_enabled_with_env(
        provider_id,
        jcode_dir,
        list,
        cross_env.as_deref(),
        same_env.as_deref(),
    )
}

//! Persistent ACP proxy configuration (`~/.jcode/acp-config.json`), account-source selection,
//! provider filtering/ordering preferences, and catalog cache invalidation fingerprints.

use crate::core::paths::{atomic_write_json_pretty, env_with_fallback, sha256_hex};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// Where Antigravity accounts are discovered and tracked (`auto`, `t3`, or `jcode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum AccountSource {
    /// Discover T3 Code per-instance profiles first, falling back to native J-Code OAuth
    /// credentials (`~/.jcode/antigravity_oauth.json`) when none are present.
    #[default]
    Auto,
    /// Restrict Antigravity profile discovery and `agy-shim` routing strictly to T3 Code
    /// per-instance profile directories (`<t3_dir>/userdata/providers/antigravity/...`).
    T3,
    /// Use native J-Code Antigravity credentials directly without injecting `--gemini-dir`
    /// or `--app-data-dir` in `agy-shim` (while still injecting MCP servers).
    Jcode,
}

impl AccountSource {
    /// Returns the lowercase canonical configuration string (`"auto"`, `"t3"`, or `"jcode"`).
    pub fn as_str(self) -> &'static str {
        match self {
            AccountSource::Auto => "auto",
            AccountSource::T3 => "t3",
            AccountSource::Jcode => "jcode",
        }
    }
}

/// Serialized settings stored in `~/.jcode/acp-config.json`.
///
/// Controls how the ACP proxy discovers Antigravity accounts, filters and orders J-Code
/// providers exposed to T3 Code, and whether background `models.dev` name sync is enabled.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpConfig {
    /// Selected Antigravity credential discovery mode (`auto`, `t3`, or `jcode`).
    #[serde(default)]
    pub account_source: AccountSource,
    /// Optional allowlist of lowercase provider IDs; when non-empty, only these providers are exposed.
    #[serde(default)]
    pub enabled_providers: Vec<String>,
    /// Denylist of lowercase provider IDs excluded from the exposed catalog (applied after `enabled_providers`).
    #[serde(default)]
    pub disabled_providers: Vec<String>,
    /// Preferred provider display order ahead of `DEFAULT_PROVIDER_ORDER` and alphabetical fallback.
    #[serde(default)]
    pub provider_order: Vec<String>,
    /// Whether `models-dev-names-cache.json` may refresh asynchronously in the background (`true` by default).
    #[serde(default = "default_models_dev_sync")]
    pub models_dev_sync: bool,
}

/// Serde default helper returning `true` when `modelsDevSync` is omitted from `acp-config.json`.
fn default_models_dev_sync() -> bool {
    true
}

impl Default for AcpConfig {
    /// Returns the default ACP configuration (`AccountSource::Auto`, empty provider filters, `models_dev_sync = true`).
    fn default() -> Self {
        Self {
            account_source: AccountSource::Auto,
            enabled_providers: Vec::new(),
            disabled_providers: Vec::new(),
            provider_order: Vec::new(),
            models_dev_sync: true,
        }
    }
}

/// Partial update payload passed to `update_acp_config` to modify selected fields on disk.
///
/// Fields set to `None` preserve the currently persisted value in `~/.jcode/acp-config.json`.
#[derive(Debug, Clone, Default)]
pub struct AcpConfigPatch {
    /// Replacement account source (`None` keeps the current setting).
    pub account_source: Option<AccountSource>,
    /// Replacement provider allowlist (`None` keeps the current list; normalized on write).
    pub enabled_providers: Option<Vec<String>>,
    /// Replacement provider denylist (`None` keeps the current list; normalized on write).
    pub disabled_providers: Option<Vec<String>>,
    /// Replacement preferred provider order (`None` keeps the current list; normalized on write).
    pub provider_order: Option<Vec<String>>,
    /// Replacement `models.dev` background sync flag (`None` keeps the current setting).
    pub models_dev_sync: Option<bool>,
}

/// Returns the canonical path to the persisted ACP configuration file (`<jcode_dir>/acp-config.json`).
pub fn get_acp_config_path(jcode_dir: &Path) -> PathBuf {
    jcode_dir.join("acp-config.json")
}

/// Parses a case-insensitive account source string (`"auto"`, `"t3"`, or `"jcode"`).
///
/// Leading and trailing whitespace is trimmed; unrecognized values return `None`.
pub fn normalize_account_source(value: &str) -> Option<AccountSource> {
    match value.trim().to_ascii_lowercase().as_str() {
        "auto" => Some(AccountSource::Auto),
        "t3" => Some(AccountSource::T3),
        "jcode" => Some(AccountSource::Jcode),
        _ => None,
    }
}

/// Normalizes a sequence of provider identifiers into deduplicated, trimmed, lowercase IDs,
/// preserving first-seen order and dropping empty entries.
pub fn normalize_provider_id_list<I, S>(values: I) -> Vec<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for item in values {
        let norm = item.as_ref().trim().to_ascii_lowercase();
        if norm.is_empty() || !seen.insert(norm.clone()) {
            continue;
        }
        out.push(norm);
    }
    out
}

/// Lenient intermediate representation of `acp-config.json` that keeps `account_source` as a raw
/// optional string so an invalid value degrades to `AccountSource::default()` without failing the whole file.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawAcpConfig {
    /// Unvalidated `accountSource` string from JSON.
    account_source: Option<String>,
    /// Raw `enabledProviders` array before normalization.
    enabled_providers: Option<Vec<String>>,
    /// Raw `disabledProviders` array before normalization.
    disabled_providers: Option<Vec<String>>,
    /// Raw `providerOrder` array before normalization.
    provider_order: Option<Vec<String>>,
    /// Raw `modelsDevSync` toggle (`None` defaults to `true`).
    models_dev_sync: Option<bool>,
}

/// Reads and normalizes `<jcode_dir>/acp-config.json` without applying runtime environment overrides.
///
/// Missing, unreadable, or malformed JSON files return `AcpConfig::default()`.
fn read_persisted_config(jcode_dir: &Path) -> AcpConfig {
    let cfg_path = get_acp_config_path(jcode_dir);
    let Ok(raw_str) = fs::read_to_string(cfg_path) else {
        return AcpConfig::default();
    };
    let Ok(raw) = serde_json::from_str::<RawAcpConfig>(&raw_str) else {
        return AcpConfig::default();
    };
    AcpConfig {
        account_source: raw
            .account_source
            .as_deref()
            .and_then(normalize_account_source)
            .unwrap_or_default(),
        enabled_providers: raw
            .enabled_providers
            .map(normalize_provider_id_list)
            .unwrap_or_default(),
        disabled_providers: raw
            .disabled_providers
            .map(normalize_provider_id_list)
            .unwrap_or_default(),
        provider_order: raw
            .provider_order
            .map(normalize_provider_id_list)
            .unwrap_or_default(),
        models_dev_sync: raw.models_dev_sync.unwrap_or(true),
    }
}

/// Reads the effective `AcpConfig` from `<jcode_dir>/acp-config.json` with runtime environment overrides.
///
/// Precedence rules:
/// - `T3CODE_JCODE_ACCOUNT_SOURCE` (falling back to legacy `JCODE_ACCOUNT_SOURCE`) overrides
///   `account_source` when recognized (`auto`, `t3`, or `jcode`).
/// - `T3CODE_JCODE_MODELS_DEV_OFFLINE` (falling back to legacy `JCODE_MODELS_DEV_OFFLINE`) disables
///   `models_dev_sync` when set to `"1"` or `"true"` (case-insensitive).
pub fn read_acp_config(jcode_dir: &Path) -> AcpConfig {
    let mut cfg = read_persisted_config(jcode_dir);
    if let Some(src_env) = env_with_fallback("T3CODE_JCODE_ACCOUNT_SOURCE", "JCODE_ACCOUNT_SOURCE")
        && let Some(src) = normalize_account_source(&src_env)
    {
        cfg.account_source = src;
    }
    if let Some(offline) = env_with_fallback(
        "T3CODE_JCODE_MODELS_DEV_OFFLINE",
        "JCODE_MODELS_DEV_OFFLINE",
    ) {
        let lower = offline.trim().to_ascii_lowercase();
        if lower == "1" || lower == "true" {
            cfg.models_dev_sync = false;
        }
    }
    cfg
}

/// Atomically writes a sanitized copy of `config` to `<jcode_dir>/acp-config.json` as pretty JSON.
///
/// All provider ID lists are trimmed, lowercased, and deduplicated before serialization.
pub fn write_acp_config(config: &AcpConfig, jcode_dir: &Path) -> std::io::Result<()> {
    let sanitized = AcpConfig {
        account_source: config.account_source,
        enabled_providers: normalize_provider_id_list(&config.enabled_providers),
        disabled_providers: normalize_provider_id_list(&config.disabled_providers),
        provider_order: normalize_provider_id_list(&config.provider_order),
        models_dev_sync: config.models_dev_sync,
    };
    atomic_write_json_pretty(&get_acp_config_path(jcode_dir), &sanitized)
}

/// Applies a partial `AcpConfigPatch` onto the persisted config on disk and writes the merged result.
///
/// Reads via `read_persisted_config` rather than `read_acp_config` so transient environment overrides
/// (`T3CODE_JCODE_ACCOUNT_SOURCE`, `T3CODE_JCODE_MODELS_DEV_OFFLINE`) are never accidentally persisted.
pub fn update_acp_config(patch: AcpConfigPatch, jcode_dir: &Path) -> std::io::Result<AcpConfig> {
    let cur = read_persisted_config(jcode_dir);
    let next = AcpConfig {
        account_source: patch.account_source.unwrap_or(cur.account_source),
        enabled_providers: patch
            .enabled_providers
            .map(normalize_provider_id_list)
            .unwrap_or(cur.enabled_providers),
        disabled_providers: patch
            .disabled_providers
            .map(normalize_provider_id_list)
            .unwrap_or(cur.disabled_providers),
        provider_order: patch
            .provider_order
            .map(normalize_provider_id_list)
            .unwrap_or(cur.provider_order),
        models_dev_sync: patch.models_dev_sync.unwrap_or(cur.models_dev_sync),
    };
    write_acp_config(&next, jcode_dir)?;
    Ok(next)
}

/// Returns the modification timestamp of `path` in milliseconds since `UNIX_EPOCH`, or `0` if missing.
fn file_mtime_ms(path: &Path) -> u128 {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

/// Inputs hashed by `compute_catalog_fingerprint` to detect when the cached ACP model catalog is stale.
pub struct CatalogFingerprintParams<'a> {
    /// Path to the `jcode` executable whose mtime reflects CLI/model catalog upgrades.
    pub jcode_bin: &'a Path,
    /// J-Code state directory containing `config.toml`, `acp-config.json`, `ag-active.json`, and `auth-validation.json`.
    pub jcode_dir: &'a Path,
    /// T3 Code state directory scanned under `userdata/providers/antigravity/` for OAuth token changes.
    pub t3_dir: &'a Path,
    /// Path to the cached `models.dev` display-name index (`models-dev-names-cache.json`).
    pub models_dev_cache_path: &'a Path,
    /// Active account discovery mode included in the fingerprint so mode switches invalidate caches.
    pub account_source: AccountSource,
}

/// Computes a deterministic SHA-256 hex digest across binaries, configs, `models.dev`, and
/// Antigravity OAuth token files so stale catalog caches invalidate automatically on any change.
///
/// Missing files contribute a `0` mtime, and T3 Antigravity instance directories are sorted by
/// directory name so filesystem traversal order never alters the resulting digest.
pub fn compute_catalog_fingerprint(params: &CatalogFingerprintParams<'_>) -> String {
    let mut parts = vec![
        format!("src:{}", params.account_source.as_str()),
        format!("bin:{}", file_mtime_ms(params.jcode_bin)),
        format!(
            "toml:{}",
            file_mtime_ms(&params.jcode_dir.join("config.toml"))
        ),
        format!(
            "cfg:{}",
            file_mtime_ms(&get_acp_config_path(params.jcode_dir))
        ),
        format!(
            "ag:{}",
            file_mtime_ms(&params.jcode_dir.join("ag-active.json"))
        ),
        format!(
            "auth:{}",
            file_mtime_ms(&params.jcode_dir.join("auth-validation.json"))
        ),
        format!("mdev:{}", file_mtime_ms(params.models_dev_cache_path)),
    ];

    // Include every T3 Antigravity instance token mtime, sorted by hashed instance dir name
    // so directory iteration order is deterministic across filesystems.
    let ag_dir = params
        .t3_dir
        .join("userdata")
        .join("providers")
        .join("antigravity");
    if let Ok(entries) = fs::read_dir(&ag_dir) {
        let mut items = Vec::new();
        for entry in entries.flatten() {
            if entry.file_type().is_ok_and(|ft| ft.is_dir()) {
                let name = entry.file_name().to_string_lossy().into_owned();
                let tok_path = entry
                    .path()
                    .join("antigravity-acp")
                    .join("antigravity-oauth-token");
                items.push(format!("{name}:{}", file_mtime_ms(&tok_path)));
            }
        }
        items.sort();
        parts.push(format!("t3ag:{}", items.join(",")));
    }

    sha256_hex(parts.join("|").as_bytes())
}

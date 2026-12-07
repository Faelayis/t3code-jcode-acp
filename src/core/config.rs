use crate::core::paths::{atomic_write_json_pretty, env_with_fallback, sha256_hex};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum AccountSource {
    #[default]
    Auto,
    T3,
    Jcode,
}

impl AccountSource {
    pub fn as_str(self) -> &'static str {
        match self {
            AccountSource::Auto => "auto",
            AccountSource::T3 => "t3",
            AccountSource::Jcode => "jcode",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpConfig {
    #[serde(default)]
    pub account_source: AccountSource,
    #[serde(default)]
    pub enabled_providers: Vec<String>,
    #[serde(default)]
    pub disabled_providers: Vec<String>,
    #[serde(default)]
    pub provider_order: Vec<String>,
    #[serde(default = "default_models_dev_sync")]
    pub models_dev_sync: bool,
}

fn default_models_dev_sync() -> bool {
    true
}

impl Default for AcpConfig {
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

#[derive(Debug, Clone, Default)]
pub struct AcpConfigPatch {
    pub account_source: Option<AccountSource>,
    pub enabled_providers: Option<Vec<String>>,
    pub disabled_providers: Option<Vec<String>>,
    pub provider_order: Option<Vec<String>>,
    pub models_dev_sync: Option<bool>,
}

pub fn get_acp_config_path(jcode_dir: &Path) -> PathBuf {
    jcode_dir.join("acp-config.json")
}

pub fn normalize_account_source(value: &str) -> Option<AccountSource> {
    match value.trim().to_ascii_lowercase().as_str() {
        "auto" => Some(AccountSource::Auto),
        "t3" => Some(AccountSource::T3),
        "jcode" => Some(AccountSource::Jcode),
        _ => None,
    }
}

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

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawAcpConfig {
    account_source: Option<String>,
    enabled_providers: Option<Vec<String>>,
    disabled_providers: Option<Vec<String>>,
    provider_order: Option<Vec<String>>,
    models_dev_sync: Option<bool>,
}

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

fn file_mtime_ms(path: &Path) -> u128 {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

pub struct CatalogFingerprintParams<'a> {
    pub jcode_bin: &'a Path,
    pub jcode_dir: &'a Path,
    pub t3_dir: &'a Path,
    pub models_dev_cache_path: &'a Path,
    pub account_source: AccountSource,
}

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

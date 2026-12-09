//! Persistent ACP proxy configuration (`~/.jcode/acp-config.json`), provider
//! filtering/ordering preferences, and catalog cache invalidation fingerprints.

use crate::core::paths::{atomic_write_json_pretty, env_with_fallback, sha256_hex};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// Experimental T3 Code integration flags persisted under `experiments` in `acp-config.json`.
///
/// All flags default to `false` (opt-in). Can also be enabled via `--experiment` in T3 Code's
/// `Arguments` field, `t3code-jcode-acp experiments ...`, or `T3CODE_JCODE_EXPERIMENTS`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExperimentsConfig {
    /// Master preset switch (`true` enables all experimental flags unless individually disabled).
    #[serde(default)]
    pub enabled: bool,
    /// Enable native T3 ACP subagent worker cards & lifecycle tracking (`subagent_update`).
    #[serde(default)]
    pub subagents: bool,
    /// Expose structured `subProvider` / `subProviders` model grouping in T3 Code's model picker.
    #[serde(default)]
    pub sub_providers: bool,
    /// Expand T3 `acpRegistry` bounds (models: 1024, choices: 256, descriptors: 32).
    #[serde(default)]
    pub acp_limits: bool,
    /// Enable full/proxy MCP tool exposure tuning in patched T3 `server.asar`.
    #[serde(default)]
    pub mcp_exposure: bool,
    /// Expose J-Code / cached Antigravity quota limits in T3 Code's `/usage` panel.
    #[serde(default)]
    pub quota: bool,
    /// Expose `t3code-jcode-acp` update advisories and one-click Update now / Update all in T3 Code.
    #[serde(default)]
    pub provider_updates: bool,
    /// Automatically patch T3 `server.asar` on `--experiment` launch when missing or stale.
    #[serde(default)]
    pub auto_patch: bool,
    /// Automatically patch and restart T3 Code once per T3 build on launch when unpatched.
    #[serde(default)]
    pub auto_restart: bool,
    /// Optional explicit path to T3 Code's `resources/` directory containing `server.asar`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub t3_resources_dir: Option<String>,
}

impl ExperimentsConfig {
    /// Returns `true` when every boolean flag is `false` and `t3_resources_dir` is unset.
    pub fn is_default(&self) -> bool {
        !self.enabled
            && !self.subagents
            && !self.sub_providers
            && !self.acp_limits
            && !self.mcp_exposure
            && !self.quota
            && !self.provider_updates
            && !self.auto_patch
            && !self.auto_restart
            && self.t3_resources_dir.is_none()
    }

    /// Enables all experimental flags including `auto_patch`.
    pub fn enable_all(&mut self) {
        self.enabled = true;
        self.subagents = true;
        self.sub_providers = true;
        self.acp_limits = true;
        self.mcp_exposure = true;
        self.quota = true;
        self.provider_updates = true;
        self.auto_patch = true;
    }

    /// Disables all experimental boolean flags while preserving `t3_resources_dir`.
    pub fn disable_all(&mut self) {
        self.enabled = false;
        self.subagents = false;
        self.sub_providers = false;
        self.acp_limits = false;
        self.mcp_exposure = false;
        self.quota = false;
        self.provider_updates = false;
        self.auto_patch = false;
        self.auto_restart = false;
    }

    /// Materializes `EffectiveExperiments` without transient env or CLI overrides.
    pub fn to_effective(&self) -> EffectiveExperiments {
        EffectiveExperiments {
            subagents: self.enabled || self.subagents,
            sub_providers: self.enabled || self.sub_providers,
            acp_limits: self.enabled || self.acp_limits,
            mcp_exposure: self.enabled || self.mcp_exposure,
            quota: self.enabled || self.quota,
            provider_updates: self.enabled || self.provider_updates,
            auto_patch: self.enabled || self.auto_patch || self.auto_restart,
            auto_restart: self.auto_restart,
            t3_resources_dir: self
                .t3_resources_dir
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
        }
    }

    /// Applies a spec string (`all`, `off`, or comma-separated flag names) onto this persisted struct.
    pub fn apply_spec(&mut self, spec: &str) -> Result<(), String> {
        let mut eff = self.to_effective();
        eff.apply_spec(spec)?;
        self.subagents = eff.subagents;
        self.sub_providers = eff.sub_providers;
        self.acp_limits = eff.acp_limits;
        self.mcp_exposure = eff.mcp_exposure;
        self.quota = eff.quota;
        self.provider_updates = eff.provider_updates;
        self.auto_patch = eff.auto_patch;
        self.auto_restart = eff.auto_restart;
        self.enabled = eff.all_features_enabled() && eff.auto_patch;
        Ok(())
    }
}

/// Resolved runtime experiment flags after merging `acp-config.json`, `T3CODE_JCODE_EXPERIMENTS`,
/// and CLI `--experiment` arguments.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EffectiveExperiments {
    /// Emit native ACP subagent metadata / cards.
    pub subagents: bool,
    /// Expose structured `subProvider` / `subProviders` metadata on models.
    pub sub_providers: bool,
    /// Expand ACP model/option bounds when T3 supports them.
    pub acp_limits: bool,
    /// Tune MCP tool exposure (`deferMcpTools: "proxy"`) in patched T3.
    pub mcp_exposure: bool,
    /// Expose J-Code / cached Antigravity quota limits in T3 Code's `/usage` panel.
    pub quota: bool,
    /// Expose `t3code-jcode-acp` update advisories and one-click Update now / Update all in T3 Code.
    pub provider_updates: bool,
    /// Auto-patch T3 `server.asar` when launching with experiments active.
    pub auto_patch: bool,
    /// Auto-patch and restart T3 Code once per T3 build when launching unpatched.
    pub auto_restart: bool,
    /// Explicit T3 `resources/` override directory, if configured.
    pub t3_resources_dir: Option<String>,
}

impl EffectiveExperiments {
    /// Returns `true` if any T3-facing experiment feature is enabled.
    pub fn needs_asar_patch(&self) -> bool {
        self.subagents
            || self.sub_providers
            || self.acp_limits
            || self.mcp_exposure
            || self.quota
            || self.provider_updates
    }

    /// Returns `true` if any experiment flag (including `auto_patch` / `auto_restart`) is enabled.
    pub fn any_enabled(&self) -> bool {
        self.needs_asar_patch() || self.auto_patch || self.auto_restart
    }

    /// Returns `true` if all six T3 feature experiments are enabled.
    pub fn all_features_enabled(&self) -> bool {
        self.subagents
            && self.sub_providers
            && self.acp_limits
            && self.mcp_exposure
            && self.quota
            && self.provider_updates
    }

    /// Sets all seven experiment flags at once.
    pub fn set_all(&mut self, val: bool) {
        self.subagents = val;
        self.sub_providers = val;
        self.acp_limits = val;
        self.mcp_exposure = val;
        self.quota = val;
        self.provider_updates = val;
        self.auto_patch = val;
        if !val {
            self.auto_restart = false;
        }
    }

    /// Deterministic sorted list of enabled feature names (for patch markers & diagnostics).
    pub fn active_feature_tags(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        if self.acp_limits {
            out.push("limits");
        }
        if self.mcp_exposure {
            out.push("mcp");
        }
        if self.quota {
            out.push("quota");
        }
        if self.subagents {
            out.push("subagents");
        }
        if self.sub_providers {
            out.push("subproviders");
        }
        if self.provider_updates {
            out.push("updates");
        }
        out
    }

    /// Applies an experiment spec (`all`, `off`, or comma-separated tokens like `subagents,-limits`).
    pub fn apply_spec(&mut self, spec: &str) -> Result<(), String> {
        for raw in spec.split([',', '+']) {
            let tok = raw.trim().to_ascii_lowercase();
            if tok.is_empty() {
                continue;
            }
            let (negated, name) = if let Some(rest) = tok.strip_prefix("no-") {
                (true, rest)
            } else if let Some(rest) = tok.strip_prefix('-') {
                (true, rest)
            } else {
                (false, tok.as_str())
            };
            let val = !negated;
            match name {
                "all" | "on" | "1" | "true" => self.set_all(val),
                "off" | "none" | "0" | "false" => self.set_all(negated),
                "subagent" | "subagents" | "swarm" => self.subagents = val,
                "subprovider" | "subproviders" | "sub-provider" | "sub-providers" | "icons" => {
                    self.sub_providers = val;
                }
                "limit" | "limits" | "acp-limits" | "acplimits" => self.acp_limits = val,
                "mcp" | "mcp-exposure" | "mcpexposure" | "tools" => self.mcp_exposure = val,
                "quota" | "usage" | "usage-limits" | "usagelimits" => self.quota = val,
                "update" | "updates" | "provider-update" | "provider-updates"
                | "providerupdates" => self.provider_updates = val,
                "autopatch" | "auto-patch" | "patch" | "asar" => self.auto_patch = val,
                "autorestart" | "auto-restart" | "restart" => {
                    self.auto_restart = val;
                    if val {
                        self.auto_patch = true;
                    }
                }
                other => return Err(format!("Unknown experiment flag '{other}'")),
            }
        }
        Ok(())
    }
}

/// Extracts `--experiment` / `--experiments` (and `=<spec>`) flags from launch args without
/// forwarding them to downstream `jcode acp` processes.
pub fn parse_experiment_args(args: &[String]) -> (Option<String>, Vec<String>) {
    let mut specs = Vec::new();
    let mut forwarded = Vec::with_capacity(args.len());
    for arg in args {
        let trimmed = arg.trim();
        if trimmed == "--experiment" || trimmed == "--experiments" {
            specs.push("all".to_string());
        } else if let Some(val) = trimmed
            .strip_prefix("--experiment=")
            .or_else(|| trimmed.strip_prefix("--experiments="))
        {
            let v = val.trim();
            specs.push(if v.is_empty() {
                "all".to_string()
            } else {
                v.to_string()
            });
        } else {
            forwarded.push(arg.clone());
        }
    }
    let merged = if specs.is_empty() {
        None
    } else {
        Some(specs.join(","))
    };
    (merged, forwarded)
}

/// Resolves effective runtime experiments by layering `acp-config.json` -> `T3CODE_JCODE_EXPERIMENTS` -> CLI flags.
pub fn resolve_effective_experiments(
    config: &AcpConfig,
    cli_spec: Option<&str>,
) -> EffectiveExperiments {
    let mut eff = config.experiments.to_effective();
    if let Some(env_val) = env_with_fallback("T3CODE_JCODE_EXPERIMENTS", "JCODE_EXPERIMENTS") {
        let _ = eff.apply_spec(&env_val);
    }
    if let Some(cli) = cli_spec {
        let _ = eff.apply_spec(cli);
    }
    // Standalone `--experiment=autorestart` enables all T3 experiment features too.
    if eff.auto_restart && !eff.needs_asar_patch() {
        eff.set_all(true);
    }
    eff
}

/// Serialized settings stored in `~/.jcode/acp-config.json`.
///
/// Controls how the ACP proxy filters and orders J-Code providers exposed to T3 Code, whether
/// background `models.dev` name sync is enabled, and opt-in experimental T3 integrations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpConfig {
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
    /// Experimental T3 integration flags (all `false` by default).
    #[serde(default, skip_serializing_if = "ExperimentsConfig::is_default")]
    pub experiments: ExperimentsConfig,
}

/// Serde default helper returning `true` when `modelsDevSync` is omitted from `acp-config.json`.
fn default_models_dev_sync() -> bool {
    true
}

impl Default for AcpConfig {
    /// Returns the default ACP configuration (empty provider filters, `models_dev_sync = true`).
    fn default() -> Self {
        Self {
            enabled_providers: Vec::new(),
            disabled_providers: Vec::new(),
            provider_order: Vec::new(),
            models_dev_sync: true,
            experiments: ExperimentsConfig::default(),
        }
    }
}

/// Partial update payload passed to `update_acp_config` to modify selected fields on disk.
///
/// Fields set to `None` preserve the currently persisted value in `~/.jcode/acp-config.json`.
#[derive(Debug, Clone, Default)]
pub struct AcpConfigPatch {
    /// Replacement provider allowlist (`None` keeps the current list; normalized on write).
    pub enabled_providers: Option<Vec<String>>,
    /// Replacement provider denylist (`None` keeps the current list; normalized on write).
    pub disabled_providers: Option<Vec<String>>,
    /// Replacement preferred provider order (`None` keeps the current list; normalized on write).
    pub provider_order: Option<Vec<String>>,
    /// Replacement `models.dev` background sync flag (`None` keeps the current setting).
    pub models_dev_sync: Option<bool>,
    /// Replacement experimental feature configuration (`None` keeps the current settings).
    pub experiments: Option<ExperimentsConfig>,
}

/// Returns the canonical path to the persisted ACP configuration file (`<jcode_dir>/acp-config.json`).
pub fn get_acp_config_path(jcode_dir: &Path) -> PathBuf {
    jcode_dir.join("acp-config.json")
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

/// Lenient intermediate representation of `acp-config.json` before provider ID normalization.
///
/// Unknown legacy fields (such as `"accountSource"`) are ignored automatically by Serde.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawAcpConfig {
    /// Raw `enabledProviders` array before normalization.
    enabled_providers: Option<Vec<String>>,
    /// Raw `disabledProviders` array before normalization.
    disabled_providers: Option<Vec<String>>,
    /// Raw `providerOrder` array before normalization.
    provider_order: Option<Vec<String>>,
    /// Raw `modelsDevSync` toggle (`None` defaults to `true`).
    models_dev_sync: Option<bool>,
    /// Raw `experiments` configuration (`None` defaults to all disabled).
    experiments: Option<ExperimentsConfig>,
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
        experiments: raw.experiments.unwrap_or_default(),
    }
}

/// Reads the effective `AcpConfig` from `<jcode_dir>/acp-config.json` with runtime environment overrides.
///
/// Precedence rules:
/// - `T3CODE_JCODE_MODELS_DEV_OFFLINE` (falling back to legacy `JCODE_MODELS_DEV_OFFLINE`) disables
///   `models_dev_sync` when set to `"1"` or `"true"` (case-insensitive).
pub fn read_acp_config(jcode_dir: &Path) -> AcpConfig {
    let mut cfg = read_persisted_config(jcode_dir);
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
        enabled_providers: normalize_provider_id_list(&config.enabled_providers),
        disabled_providers: normalize_provider_id_list(&config.disabled_providers),
        provider_order: normalize_provider_id_list(&config.provider_order),
        models_dev_sync: config.models_dev_sync,
        experiments: config.experiments.clone(),
    };
    atomic_write_json_pretty(&get_acp_config_path(jcode_dir), &sanitized)
}

/// Applies a partial `AcpConfigPatch` onto the persisted config on disk and writes the merged result.
///
/// Reads via `read_persisted_config` rather than `read_acp_config` so transient environment overrides
/// (`T3CODE_JCODE_MODELS_DEV_OFFLINE`) are never accidentally persisted.
pub fn update_acp_config(patch: AcpConfigPatch, jcode_dir: &Path) -> std::io::Result<AcpConfig> {
    let cur = read_persisted_config(jcode_dir);
    let next = AcpConfig {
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
        experiments: patch.experiments.unwrap_or(cur.experiments),
    };
    write_acp_config(&next, jcode_dir)?;
    Ok(next)
}

/// Reads T3 Code's `enableProviderUpdateChecks` setting from `<t3_dir>/userdata/settings.json`.
///
/// Defaults to `true` when the file is missing, unreadable, malformed, or omits the key,
/// matching T3 Code's `DEFAULT_SERVER_SETTINGS.enableProviderUpdateChecks`.
pub fn read_t3_provider_update_checks_enabled(t3_dir: &Path) -> bool {
    // Ref: refs/t3code/main/packages/contracts/src/settings.ts (enableProviderUpdateChecks default true)
    let settings_path = t3_dir.join("userdata").join("settings.json");
    let Ok(raw) = fs::read_to_string(&settings_path) else {
        return true;
    };
    let Ok(root) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return true;
    };
    root.get("enableProviderUpdateChecks")
        .and_then(|v| v.as_bool())
        .unwrap_or(true)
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
}

/// Computes a deterministic SHA-256 hex digest across binaries, configs, `models.dev`, and
/// Antigravity OAuth token files so stale catalog caches invalidate automatically on any change.
///
/// Missing files contribute a `0` mtime, and T3 Antigravity instance directories are sorted by
/// directory name so filesystem traversal order never alters the resulting digest.
pub fn compute_catalog_fingerprint(params: &CatalogFingerprintParams<'_>) -> String {
    let mut parts = vec![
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

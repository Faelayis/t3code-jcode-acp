//! Discovery, inspection, and idempotent pattern-based patching of T3 Code's `server.asar`.
//!
//! Unlocks full `acpRegistry` integration for `t3code-jcode-acp` when experiments are enabled:
//! - Injects `T3CODE_JCODE_PATCHED_CAPS` into spawned `t3code-jcode-acp` processes so the proxy
//!   knows whether the currently running T3 server has the patch loaded in memory.
//! - Enables `subagents` (`extractSubagentUpdate` reading `_meta["t3code.jcode/subagent"]`,
//!   `wakeOnDetachedRequest`, `enablePostSettleContinuation`, `deferFinalizeForBackgroundWork`).
//! - Enables `subProviders` passthrough from ACP `_meta.subProvider` into T3 `ServerProviderModel`
//!   and `ServerProvider.subProviders`.
//! - Expands T3 `acpRegistry` bounds (`MAX_MODELS`: 256 -> 1024, `MAX_OPTION_CHOICES`: 64 -> 256,
//!   `MAX_OPTION_DESCRIPTORS`: 16 -> 32).
//! - Tunes `mcpExposure` by removing deferred MCP tool filtering (`delete flavor.deferMcpTools`).
//! - Enables `quota` by attaching `ServerProvider.usageLimits` read from `<jcode_dir>/t3-quota.json`
//!   to matching `acpRegistry` provider snapshots for T3's sidebar `/usage` panel.
//! - Enables `providerUpdates` by attaching `ServerProvider.versionAdvisory` read from
//!   `<jcode_dir>/t3-update.json` (gated on T3's `enableProviderUpdateChecks` setting) and wiring
//!   `acpRegistry`'s `resolveMaintenance` to run `t3code-jcode-acp update` for standalone installs.

use crate::core::asar::AsarArchive;
use crate::core::compat::{
    CompatProfile, SemVer, T3CODE_MIN_VERSION, T3PatchStrategy, read_t3_version_from_asar,
};
use crate::core::config::{EffectiveExperiments, read_acp_config};
use crate::core::paths::{AppPaths, expand_home_path, non_empty_env};
use crate::core::sea::{SeaArchive, SeaAssetSpan, fit_exact_byte_len};
use regex::{Captures, Regex};
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// Path + provider instance IDs used by the `quota` experiment to inject
/// `ServerProvider.usageLimits` into T3's sidebar `/usage` panel.
#[derive(Debug, Clone)]
pub struct QuotaPatchContext {
    /// Absolute path of the `<jcode_dir>/t3-quota.json` snapshot the proxy refreshes.
    pub cache_path: PathBuf,
    /// T3 `providerInstances` ids that launch `t3code-jcode-acp` with experiments enabled.
    pub instance_ids: Vec<String>,
    /// Whether global `acp-config.json` enables experiments (fallback when no explicit instance matched).
    pub global_enabled: bool,
}

impl QuotaPatchContext {
    /// Builds the patch context from resolved host paths and T3 `userdata/settings.json`.
    pub fn from_paths(paths: &AppPaths) -> Self {
        let cfg = read_acp_config(&paths.jcode_dir);
        let quota_global_enabled = cfg.experiments.enabled || cfg.experiments.quota;
        let any_asar_experiment = cfg.experiments.to_effective().needs_asar_patch();
        Self {
            cache_path: crate::core::quota::quota_cache_path(&paths.jcode_dir),
            instance_ids: read_quota_instance_ids(&paths.t3_dir, quota_global_enabled),
            global_enabled: any_asar_experiment,
        }
    }
}

/// Path + provider instance IDs used by the `providerUpdates` experiment to attach
/// `ServerProvider.versionAdvisory` and wire `resolveMaintenance` for `t3code-jcode-acp`.
#[derive(Debug, Clone)]
pub struct ProviderUpdatesPatchContext {
    /// Absolute path of `<jcode_dir>/t3-update.json` refreshed by the proxy / `update` CLI.
    pub cache_path: PathBuf,
    /// Absolute path of `<t3_dir>/userdata/settings.json` inspected for `enableProviderUpdateChecks`.
    pub t3_settings_path: PathBuf,
    /// T3 `providerInstances` ids that launch `t3code-jcode-acp` with experiments enabled.
    pub instance_ids: Vec<String>,
}

impl ProviderUpdatesPatchContext {
    /// Builds the patch context from resolved host paths and T3 `userdata/settings.json`.
    pub fn from_paths(paths: &AppPaths) -> Self {
        let cfg = read_acp_config(&paths.jcode_dir);
        let global_enabled = cfg.experiments.enabled || cfg.experiments.provider_updates;
        Self {
            cache_path: crate::commands::update::update_cache_path(&paths.jcode_dir),
            t3_settings_path: paths.t3_dir.join("userdata").join("settings.json"),
            instance_ids: read_quota_instance_ids(&paths.t3_dir, global_enabled),
        }
    }
}

/// Reads T3 Code `providerInstances` ids that launch this binary with experiments enabled.
///
/// Non-experiment instances (no `--experiment` in `commandArgs` when global experiments are off,
/// or explicitly passing `--no-experiment`) are excluded so they stay untouched by the patch.
fn read_quota_instance_ids(t3_dir: &Path, global_quota_enabled: bool) -> Vec<String> {
    let settings_path = t3_dir.join("userdata").join("settings.json");
    let Ok(raw) = fs::read_to_string(&settings_path) else {
        return Vec::new();
    };
    let Ok(root) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return Vec::new();
    };
    let Some(instances) = root.get("providerInstances").and_then(|v| v.as_object()) else {
        return Vec::new();
    };
    let mut ids = Vec::new();
    for (id, entry) in instances {
        let Some(config) = entry.get("config") else {
            continue;
        };
        let command_stem = config
            .get("commandPath")
            .and_then(|v| v.as_str())
            .map(|p| {
                Path::new(p)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase()
            })
            .unwrap_or_default();
        let launches_this_binary =
            command_stem == "t3code-jcode-acp" || command_stem == "jcode-t3-acp";
        if !launches_this_binary {
            continue;
        }
        let args = config.get("commandArgs").and_then(|v| v.as_array());
        let passes_no_experiment = args.is_some_and(|list| {
            list.iter()
                .any(|a| a.as_str().is_some_and(|s| s.trim() == "--no-experiment"))
        });
        if passes_no_experiment {
            continue;
        }
        let passes_experiment_flag = args.is_some_and(|list| {
            list.iter().any(|a| {
                a.as_str().is_some_and(|s| {
                    let t = s.trim();
                    t == "--experiment" || t.starts_with("--experiment=")
                })
            })
        });
        if passes_experiment_flag || global_quota_enabled {
            ids.push(id.clone());
        }
    }
    ids.sort();
    ids
}

/// Prefix of the marker comment embedded at the top of patched `runtimeLayer-*.mjs` chunks.
const PATCH_MARKER_PREFIX: &str = "/*t3jcode-patched:";
/// Suffix of the marker comment embedded at the top of patched `runtimeLayer-*.mjs` chunks.
const PATCH_MARKER_SUFFIX: &str = "*/";
/// T3 Code `PortDiscovery` cmdline exclusion regex (Chromium remote-debugging listeners).
const PORT_DISCOVERY_EXCLUDE_NEEDLE: &str = r#"/(?:^|[\s\0])--remote-debugging-port=/"#;
/// Expanded `PortDiscovery` cmdline exclusion regex that also ignores `agy acp` internal listeners.
const PORT_DISCOVERY_EXCLUDE_PATCHED: &str = r#"/(?:^|[\s\0])--remote-debugging-port=|(?:^|[\\/\s\0"'])agy(?:\.exe)?["']?[\s\0]+acp(?:[\s\0]|$)/i"#;

/// Current state of T3 Code's `server.asar` relative to the desired experiment flags.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum T3PatchState {
    /// T3 Code `server.asar` was not found on this machine.
    NotFound,
    /// `server.asar` is clean upstream code with no `t3code-jcode-acp` patch marker.
    Unpatched,
    /// `server.asar` is patched and matches the requested capabilities exactly.
    Patched(Vec<String>),
    /// `server.asar` carries a patch for a different capability set than requested.
    DifferentCaps {
        /// Capabilities currently patched in `server.asar`.
        current: Vec<String>,
        /// Capabilities currently requested.
        desired: Vec<String>,
    },
}

/// Summary returned by T3 ASAR inspection, patch application, and revert operations.
#[derive(Debug, Clone)]
pub struct T3PatchReport {
    /// Path to `server.asar`, if located.
    pub asar_path: Option<PathBuf>,
    /// Path to the clean upstream backup (`server.asar.t3jcode-bak`), if computed.
    pub backup_path: Option<PathBuf>,
    /// Archive-relative chunk path inside `server.asar` (e.g. `apps/server/dist/runtimeLayer-*.mjs`).
    pub chunk_path: Option<String>,
    /// Detected state before (or after) the operation.
    pub state: T3PatchState,
    /// Whether `server.asar` on disk was modified by this call.
    pub changed: bool,
    /// Whether an existing `.t3jcode-bak` backup is present.
    pub has_backup: bool,
    /// Non-fatal notes (e.g. client-bundle model-icon patch skipped on an unexpected T3 build).
    pub warnings: Vec<String>,
}

/// Locates T3 Code's `resources/` directory containing `server.asar` (or `app.asar`).
pub fn find_t3_resources_dir(override_dir: Option<&str>) -> Option<PathBuf> {
    let paths = AppPaths::from_env();
    // When an explicit override is supplied (CLI flag, config, or `T3CODE_RESOURCES_DIR`),
    // never fall through to host-wide installation paths if that directory lacks `server.asar`.
    if let Some(dir) = override_dir.map(str::trim).filter(|s| !s.is_empty()) {
        let resolved = expand_home_path(dir, &paths.home_dir);
        return resolved.join("server.asar").is_file().then_some(resolved);
    }
    if let Some(env_dir) = non_empty_env("T3CODE_RESOURCES_DIR") {
        let resolved = expand_home_path(&env_dir, &paths.home_dir);
        return resolved.join("server.asar").is_file().then_some(resolved);
    }
    let mut candidates: Vec<PathBuf> = Vec::new();

    #[cfg(windows)]
    {
        if let Some(local_app) = non_empty_env("LOCALAPPDATA") {
            let base = PathBuf::from(local_app).join("Programs");
            for app_dir in [
                "t3code",
                "T3 Code (Nightly)",
                "T3 Code (Beta)",
                "T3 Code (Alpha)",
                "T3 Code",
            ] {
                candidates.push(base.join(app_dir).join("resources"));
            }
        }
        if let Some(prog_files) = non_empty_env("ProgramFiles") {
            for app_dir in [
                "T3 Code",
                "T3 Code (Nightly)",
                "T3 Code (Beta)",
                "T3 Code (Alpha)",
                "t3code",
            ] {
                candidates.push(PathBuf::from(&prog_files).join(app_dir).join("resources"));
            }
        }
    }

    #[cfg(target_os = "macos")]
    {
        for app_bundle in [
            "T3 Code.app",
            "T3 Code (Nightly).app",
            "T3 Code (Beta).app",
            "T3 Code (Alpha).app",
        ] {
            candidates.push(
                PathBuf::from("/Applications")
                    .join(app_bundle)
                    .join("Contents/Resources"),
            );
        }
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        candidates.push(paths.home_dir.join(".local/share/t3code/resources"));
        candidates.push(PathBuf::from("/opt/T3 Code/resources"));
        candidates.push(PathBuf::from("/opt/t3code/resources"));
        candidates.push(PathBuf::from("/usr/lib/t3code/resources"));
    }

    candidates
        .into_iter()
        .find(|dir| dir.join("server.asar").is_file())
}

/// Returns the backup path (`server.asar.t3jcode-bak`) paired with `asar_path`.
pub fn backup_path_for(asar_path: &Path) -> PathBuf {
    let name = asar_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("server.asar");
    asar_path.with_file_name(format!("{name}.t3jcode-bak"))
}

/// Returns the compact backup path (`<exe>.runtimeLayer.t3jcode-bak`) paired with a standalone SEA binary.
fn sea_backup_path_for(binary_path: &Path) -> PathBuf {
    let name = binary_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("t3");
    binary_path.with_file_name(format!("{name}.runtimeLayer.t3jcode-bak"))
}

/// Resolved T3 Code installation target (Electron `server.asar` or standalone Node SEA binary).
#[derive(Debug, Clone)]
enum T3InstallTarget {
    Asar {
        asar_path: PathBuf,
        backup_path: PathBuf,
    },
    Sea {
        binary_path: PathBuf,
        backup_path: PathBuf,
        client_assets_dir: PathBuf,
    },
}

/// Locates a standalone T3 Code Node SEA executable (`t3` / `t3.exe`) from an explicit directory
/// or `<t3_dir>/runtime/service-state.json` -> `versions/<activeVersion>/t3`.
pub fn find_t3_standalone_binary(override_dir: Option<&str>) -> Option<PathBuf> {
    let paths = AppPaths::from_env();
    let candidate_bin = |dir: &Path| -> Option<PathBuf> {
        #[cfg(windows)]
        let names = ["t3.exe", "t3"];
        #[cfg(not(windows))]
        let names = ["t3", "t3.exe"];
        names
            .into_iter()
            .map(|name| dir.join(name))
            .find(|p| p.is_file())
    };

    for raw in [
        override_dir.map(str::to_string),
        non_empty_env("T3CODE_RESOURCES_DIR"),
    ]
    .into_iter()
    .flatten()
    {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let expanded = expand_home_path(trimmed, &paths.home_dir);
        if expanded.is_file() {
            let stem = expanded
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if stem == "t3" {
                return Some(expanded);
            }
        }
        if let Some(bin) = candidate_bin(&expanded) {
            return Some(bin);
        }
    }

    let runtime_dir = paths.t3_dir.join("runtime");
    let versions_dir = runtime_dir.join("versions");
    let state_path = runtime_dir.join("service-state.json");
    if let Ok(raw) = fs::read_to_string(&state_path)
        && let Ok(root) = serde_json::from_str::<serde_json::Value>(&raw)
        && let Some(active) = root
            .get("activeVersion")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        && let Some(bin) = candidate_bin(&versions_dir.join(active))
    {
        return Some(bin);
    }

    // Fallback: pick the most recently modified installed version directory with `.install-complete`.
    let Ok(entries) = fs::read_dir(&versions_dir) else {
        return None;
    };
    let mut candidates: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() || !dir.join(".install-complete").is_file() {
            continue;
        }
        if let Some(bin) = candidate_bin(&dir) {
            let modified = fs::metadata(&bin)
                .and_then(|m| m.modified())
                .unwrap_or(std::time::UNIX_EPOCH);
            candidates.push((modified, bin));
        }
    }
    candidates.sort_by_key(|a| std::cmp::Reverse(a.0));
    candidates.into_iter().next().map(|(_, bin)| bin)
}

/// Resolves the active T3 Code patch target, checking explicit `override_dir` / `T3CODE_RESOURCES_DIR`
/// for either `server.asar` or standalone `t3` first, then host default Electron `server.asar`,
/// then `<t3_dir>/runtime/service-state.json` standalone Node SEA `t3`.
fn find_t3_target(override_dir: Option<&str>) -> Option<T3InstallTarget> {
    let paths = AppPaths::from_env();
    let sea_target = |binary_path: PathBuf| -> T3InstallTarget {
        let backup_path = sea_backup_path_for(&binary_path);
        let client_assets_dir = binary_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("client")
            .join("assets");
        T3InstallTarget::Sea {
            binary_path,
            backup_path,
            client_assets_dir,
        }
    };

    for raw in [
        override_dir.map(str::to_string),
        non_empty_env("T3CODE_RESOURCES_DIR"),
    ]
    .into_iter()
    .flatten()
    {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let expanded = expand_home_path(trimmed, &paths.home_dir);
        if expanded.join("server.asar").is_file() {
            let asar_path = expanded.join("server.asar");
            let backup_path = backup_path_for(&asar_path);
            return Some(T3InstallTarget::Asar {
                asar_path,
                backup_path,
            });
        }
        if expanded.is_file()
            && expanded
                .file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s.eq_ignore_ascii_case("t3"))
        {
            return Some(sea_target(expanded));
        }
        #[cfg(windows)]
        let names = ["t3.exe", "t3"];
        #[cfg(not(windows))]
        let names = ["t3", "t3.exe"];
        if let Some(bin) = names
            .into_iter()
            .map(|n| expanded.join(n))
            .find(|p| p.is_file())
        {
            return Some(sea_target(bin));
        }
    }

    if let Some(res_dir) = find_t3_resources_dir(None) {
        let asar_path = res_dir.join("server.asar");
        let backup_path = backup_path_for(&asar_path);
        return Some(T3InstallTarget::Asar {
            asar_path,
            backup_path,
        });
    }
    find_t3_standalone_binary(None).map(sea_target)
}

/// Returns `true` when `text` is a monolithic T3 `runtimeLayer-*.mjs` chunk (`0.1.14`–`0.1.16`)
/// hosting the adapter, probe, and discovery helpers together.
fn is_monolithic_runtime_chunk(text: &str) -> bool {
    (text.contains("makeAcpRegistryAdapterV2") || text.contains("makeAcpRegistryAdapter"))
        && text.contains("normalizeAcpRegistryLiveConfiguration")
        && text.contains("modelsFromDiscovery")
}

/// Returns `true` when `text` is a split-chunk T3 `server-*.mjs` primary chunk (`>= 0.1.17`).
fn is_split_primary_chunk(text: &str) -> bool {
    text.contains("modelsFromDiscovery")
        && text.contains("withUsageLimits")
        && text.contains("AcpRegistryDriver")
}

/// Finds the `runtimeLayer-*.mjs` asset inside a standalone Node SEA binary.
fn find_sea_runtime_layer_chunk(
    archive: &SeaArchive,
) -> Result<Option<(String, SeaAssetSpan, String)>, String> {
    let mut ordered: Vec<String> = archive
        .list_assets()
        .into_iter()
        .filter(|name| name.ends_with(".mjs"))
        .collect();
    ordered.sort_by_key(|name| (!name.starts_with("runtimeLayer"), name.clone()));
    for key in ordered {
        let Some(span) = archive.asset_span(&key) else {
            continue;
        };
        let Ok(Some(bytes)) = archive.read_asset(&key) else {
            continue;
        };
        let Ok(text) = String::from_utf8(bytes) else {
            continue;
        };
        if is_monolithic_runtime_chunk(&text) {
            return Ok(Some((key, span, text)));
        }
    }
    Ok(None)
}

/// Finds the unpacked web-client `ProviderModelPicker-*.js` file beside a standalone `t3` binary.
fn find_disk_model_picker_chunk(client_assets_dir: &Path) -> Option<(PathBuf, String)> {
    let Ok(entries) = fs::read_dir(client_assets_dir) else {
        return None;
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("js"))
        })
        .collect();
    files.sort_by_key(|p| {
        let name = p
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string();
        (!name.starts_with("ProviderModelPicker"), name)
    });
    for path in files {
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        if text.contains("displayName:")
            && text.contains(".providerDisplayName")
            && text.contains("data-chat-provider-model-picker-icon")
        {
            return Some((path, text));
        }
    }
    None
}

/// Finds the unpacked web-client `ChatView-*.js` file beside a standalone `t3` binary.
fn find_disk_chat_view_chunk(client_assets_dir: &Path) -> Option<(PathBuf, String)> {
    let Ok(entries) = fs::read_dir(client_assets_dir) else {
        return None;
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("js"))
        })
        .collect();
    files.sort_by_key(|p| {
        let name = p
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string();
        (!name.starts_with("ChatView"), name)
    });
    for path in files {
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        if text.contains("thread-details-usage-heading")
            && text.contains("modelOptionsForDispatch")
            && text.contains("usage:{providerInstanceId:")
        {
            return Some((path, text));
        }
    }
    None
}

/// Finds the primary `apps/server/dist/*.mjs` chunk inside `archive` (monolithic `runtimeLayer-*`
/// on T3 `0.1.14`–`0.1.16`, or split-chunk `server-*` on T3 `>= 0.1.17`).
fn find_runtime_layer_chunk(archive: &AsarArchive) -> Result<Option<(String, String)>, String> {
    let files = archive.list_dir("apps/server/dist");
    let mut ordered: Vec<String> = files
        .into_iter()
        .filter(|name| name.ends_with(".mjs"))
        .collect();
    ordered.sort_by_key(|name| {
        let rank = if name.starts_with("runtimeLayer") {
            0
        } else if name.starts_with("server-") {
            1
        } else {
            2
        };
        (rank, name.clone())
    });

    let mut split_fallback: Option<(String, String)> = None;
    for name in ordered {
        let rel = format!("apps/server/dist/{name}");
        let Ok(Some(bytes)) = archive.read_file(&rel) else {
            continue;
        };
        let Ok(text) = String::from_utf8(bytes) else {
            continue;
        };
        if is_monolithic_runtime_chunk(&text) {
            return Ok(Some((rel, text)));
        }
        if split_fallback.is_none() && is_split_primary_chunk(&text) {
            split_fallback = Some((rel, text));
        }
    }
    Ok(split_fallback)
}

/// Finds the first `apps/server/dist/*.mjs` chunk whose name matches `prefix_hint` first and whose
/// UTF-8 contents satisfy `predicate`.
fn find_dist_chunk(
    archive: &AsarArchive,
    prefix_hint: &str,
    predicate: impl Fn(&str) -> bool,
) -> Option<(String, String)> {
    let mut ordered: Vec<String> = archive
        .list_dir("apps/server/dist")
        .into_iter()
        .filter(|name| name.ends_with(".mjs"))
        .collect();
    ordered.sort_by_key(|name| (!name.starts_with(prefix_hint), name.clone()));
    for name in ordered {
        let rel = format!("apps/server/dist/{name}");
        let Ok(Some(bytes)) = archive.read_file(&rel) else {
            continue;
        };
        let Ok(text) = String::from_utf8(bytes) else {
            continue;
        };
        if predicate(&text) {
            return Some((rel, text));
        }
    }
    None
}

/// Extracts the sorted list of capability tags from a `/*t3jcode-patched:...*/` marker, if present.
pub fn parse_patch_marker(source: &str) -> Option<Vec<String>> {
    let start = source.find(PATCH_MARKER_PREFIX)?;
    let after_prefix = &source[start + PATCH_MARKER_PREFIX.len()..];
    let end = after_prefix.find(PATCH_MARKER_SUFFIX)?;
    let raw = &after_prefix[..end];
    let mut caps: Vec<String> = raw
        .split(',')
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty() && s != "none")
        .collect();
    caps.sort();
    caps.dedup();
    Some(caps)
}

/// Parses `T3CODE_JCODE_PATCHED_CAPS` from the live process environment (set by patched T3 server).
pub fn read_live_patched_caps_from_env() -> Option<Vec<String>> {
    let raw = non_empty_env("T3CODE_JCODE_PATCHED_CAPS")?;
    let mut caps: Vec<String> = raw
        .split(',')
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    caps.sort();
    caps.dedup();
    Some(caps)
}

/// Inspects the installed T3 `server.asar` or standalone Node SEA `t3` binary without modifying disk.
pub fn inspect_t3_patch(
    override_dir: Option<&str>,
    desired: &EffectiveExperiments,
) -> T3PatchReport {
    let Some(target) = find_t3_target(override_dir) else {
        return T3PatchReport {
            asar_path: None,
            backup_path: None,
            chunk_path: None,
            state: T3PatchState::NotFound,
            changed: false,
            has_backup: false,
            warnings: Vec::new(),
        };
    };

    let desired_caps: Vec<String> = desired
        .active_feature_tags()
        .into_iter()
        .map(str::to_string)
        .collect();

    match target {
        T3InstallTarget::Asar {
            asar_path,
            backup_path,
        } => {
            let has_backup = backup_path.is_file();
            let Ok(archive) = AsarArchive::open(&asar_path) else {
                return T3PatchReport {
                    asar_path: Some(asar_path),
                    backup_path: Some(backup_path),
                    chunk_path: None,
                    state: T3PatchState::NotFound,
                    changed: false,
                    has_backup,
                    warnings: Vec::new(),
                };
            };
            let Ok(Some((chunk_path, text))) = find_runtime_layer_chunk(&archive) else {
                return T3PatchReport {
                    asar_path: Some(asar_path),
                    backup_path: Some(backup_path),
                    chunk_path: None,
                    state: T3PatchState::Unpatched,
                    changed: false,
                    has_backup,
                    warnings: Vec::new(),
                };
            };
            let state = classify_patch_state(&text, &desired_caps);
            T3PatchReport {
                asar_path: Some(asar_path),
                backup_path: Some(backup_path),
                chunk_path: Some(chunk_path),
                state,
                changed: false,
                has_backup,
                warnings: Vec::new(),
            }
        }
        T3InstallTarget::Sea {
            binary_path,
            backup_path,
            ..
        } => {
            let has_backup = backup_path.is_file();
            let Ok(archive) = SeaArchive::open(&binary_path) else {
                return T3PatchReport {
                    asar_path: Some(binary_path),
                    backup_path: Some(backup_path),
                    chunk_path: None,
                    state: T3PatchState::NotFound,
                    changed: false,
                    has_backup,
                    warnings: Vec::new(),
                };
            };
            let Ok(Some((chunk_path, _, text))) = find_sea_runtime_layer_chunk(&archive) else {
                return T3PatchReport {
                    asar_path: Some(binary_path),
                    backup_path: Some(backup_path),
                    chunk_path: None,
                    state: T3PatchState::Unpatched,
                    changed: false,
                    has_backup,
                    warnings: Vec::new(),
                };
            };
            let state = classify_patch_state(&text, &desired_caps);
            T3PatchReport {
                asar_path: Some(binary_path),
                backup_path: Some(backup_path),
                chunk_path: Some(chunk_path),
                state,
                changed: false,
                has_backup,
                warnings: Vec::new(),
            }
        }
    }
}

fn classify_patch_state(text: &str, desired_caps: &[String]) -> T3PatchState {
    match parse_patch_marker(text) {
        None => T3PatchState::Unpatched,
        Some(current) if current == desired_caps => T3PatchState::Patched(current),
        Some(current) => T3PatchState::DifferentCaps {
            current,
            desired: desired_caps.to_vec(),
        },
    }
}

/// Helper replacing the single match of `re` using `replacer`, returning an error if `re` matched
/// zero or more than one location.
fn replace_unique(
    input: &str,
    name: &str,
    re: &Regex,
    replacer: impl Fn(&Captures<'_>) -> String,
) -> Result<String, String> {
    let matches: Vec<_> = re.find_iter(input).collect();
    if matches.len() != 1 {
        return Err(format!(
            "T3 server.asar pattern '{name}' expected 1 match, found {}",
            matches.len()
        ));
    }
    let out = re.replace(input, |caps: &Captures<'_>| replacer(caps));
    Ok(out.into_owned())
}

/// Patches one unpatched `runtimeLayer-*.mjs` JS source string according to `desired`.
pub fn patch_runtime_layer_js(
    source: &str,
    desired: &EffectiveExperiments,
    quota: Option<&QuotaPatchContext>,
) -> Result<String, String> {
    let derived_updates = if desired.provider_updates {
        quota.map(|q| {
            let cache_path = q
                .cache_path
                .parent()
                .map(|p| p.join(crate::commands::update::T3_UPDATE_CACHE_FILENAME))
                .unwrap_or_else(|| {
                    PathBuf::from(crate::commands::update::T3_UPDATE_CACHE_FILENAME)
                });
            let t3_settings_path = AppPaths::from_env()
                .t3_dir
                .join("userdata")
                .join("settings.json");
            ProviderUpdatesPatchContext {
                cache_path,
                t3_settings_path,
                instance_ids: q.instance_ids.clone(),
            }
        })
    } else {
        None
    };
    patch_runtime_layer_js_with_updates(source, desired, quota, derived_updates.as_ref())
}

/// Builds the `__t3jcodeHasExp(commandArgs)` JS gate helper so server-side hooks only affect
/// experiment-enabled instances.
fn exp_gate_helper_js(quota: Option<&QuotaPatchContext>) -> String {
    let global_default = if quota.is_some_and(|q| q.global_enabled) {
        "!0"
    } else {
        "!1"
    };
    format!(
        "const __t3jcodeHasExp=(__a)=>{{const __l=Array.isArray(__a)?__a:[];if(__l.some(__x=>typeof __x===`string`&&__x.trim()===`--no-experiment`))return !1;if(__l.some(__x=>typeof __x===`string`&&(__x.trim()===`--experiment`||__x.trim().startsWith(`--experiment=`))))return !0;return {global_default};}};"
    )
}

/// Prepends `preamble` after any leading `#!` shebang so ESM/Node parsers never see a shifted shebang.
fn prepend_js_preamble(out: &str, preamble: &str) -> String {
    if out.starts_with("#!")
        && let Some(nl) = out.find('\n')
    {
        let (shebang, rest) = out.split_at(nl + 1);
        format!("{shebang}{preamble}{rest}")
    } else {
        format!("{preamble}{out}")
    }
}

/// Injects `T3CODE_JCODE_PATCHED_CAPS` into spawned `t3code-jcode-acp` processes.
fn patch_spawn_env_js(source: &str, live_caps_csv: &str) -> Result<String, String> {
    let spawn_re = Regex::new(
        r"command:([A-Za-z0-9_$]+)\.isAbsolute\(([A-Za-z0-9_$]+)\)\?[A-Za-z0-9_$]+:`[^`]+`,args:([A-Za-z0-9_$]+)\.commandArgs,cwd:([A-Za-z0-9_$]+),env:([A-Za-z0-9_$]+),shell:!1",
    )
    .map_err(|e| e.to_string())?;
    replace_unique(source, "spawn_env", &spawn_re, |caps| {
        let full = &caps[0];
        let cmd_var = &caps[2];
        let env_var = &caps[5];
        let needle = format!(",env:{env_var},shell:!1");
        let replacement = format!(
            ",env:/(?:^|[\\\\/])(?:t3code-jcode-acp|jcode-t3-acp)(?:\\.exe)?$/i.test({cmd_var})?{{...{env_var},T3CODE_JCODE_PATCHED_CAPS:\"{live_caps_csv}\"}}:{env_var},shell:!1"
        );
        full.replacen(&needle, &replacement, 1)
    })
}

/// Patches `makeAcpRegistryAdapter[V2]` flavor for `t3code-jcode-acp` (`subagents` + `mcpExposure`).
fn patch_adapter_flavor_js(source: &str, desired: &EffectiveExperiments) -> Result<String, String> {
    let adapter_re = Regex::new(
        r"return yield\*([A-Za-z0-9_$]+)\(\{instanceId:([A-Za-z0-9_$]+)\.instanceId,flavor:([A-Za-z0-9_$]+),selfInvocation:([A-Za-z0-9_$]+)\.selfInvocation",
    )
    .map_err(|e| e.to_string())?;
    let mut snippet_parts = vec![format!(
        "{flavor}.reportsPerTurnPromptUsage=!0",
        flavor = "$3"
    )];
    if desired.subagents {
        snippet_parts.push(format!(
            "{flavor}.capabilities={{...{flavor}.capabilities,subagents:{{...{flavor}.capabilities.subagents,supportsSubagents:!0,emitsSubagentLifecycle:!0}}}};\
{flavor}.extractSubagentUpdate=(__t)=>{{const __m=__t?.data?.meta?.[\"t3code.jcode/subagent\"];return __m&&typeof __m===\"object\"&&typeof __m.nativeTaskId===\"string\"?__m:void 0}};\
{flavor}.wakeOnDetachedRequest=!0;{flavor}.enablePostSettleContinuation=!0;{flavor}.deferFinalizeForBackgroundWork=!0",
            flavor = "$3"
        ));
    }
    if desired.mcp_exposure {
        snippet_parts.push(format!("delete {flavor}.deferMcpTools", flavor = "$3"));
    }
    let body_template = snippet_parts.join(";");
    replace_unique(source, "adapter_return", &adapter_re, |caps| {
        let opt_var = &caps[2];
        let flavor_var = &caps[3];
        let body = body_template.replace("$3", flavor_var);
        format!(
            "if({opt_var}.settings.source===\"local\"&&/^(?:t3code-jcode-acp|jcode-t3-acp)(?:\\.exe)?$/i.test({opt_var}.settings.commandPath.split(/[\\\\/]/).pop()??\"\")&&__t3jcodeHasExp({opt_var}.settings.commandArgs)){{{body}}}{}",
            &caps[0]
        )
    })
}

/// Patches ACP probe model normalization (`normalizeAcpRegistryLiveConfiguration` + `normalizedModel`)
/// to preserve `_meta.subProvider`.
fn patch_probe_subproviders_js(source: &str) -> Result<String, String> {
    let mut out = source.to_string();
    let norm_live_re = Regex::new(
        r"\?\(([A-Za-z0-9_$]+)\?\.availableModels\?\?\[\]\)\.map\(([A-Za-z0-9_$]+)=>\(\{id:[A-Za-z0-9_$]+\.modelId,name:[A-Za-z0-9_$]+\.name,description:[A-Za-z0-9_$]+\.description\?\?null\}\)\):([A-Za-z0-9_$]+)\(([A-Za-z0-9_$]+)\.options\)\.map\(([A-Za-z0-9_$]+)=>\(\{id:[A-Za-z0-9_$]+\.value,name:[A-Za-z0-9_$]+\.name,description:[A-Za-z0-9_$]+\.description\?\?null\}\)\)",
    )
    .map_err(|e| e.to_string())?;
    out = replace_unique(&out, "norm_live_models", &norm_live_re, |caps| {
        let avail_var = &caps[1];
        let m1 = &caps[2];
        let flatten_fn = &caps[3];
        let opt_var = &caps[4];
        let m2 = &caps[5];
        format!(
            "?({avail_var}?.availableModels??[]).map({m1}=>({{id:{m1}.modelId,name:{m1}.name,description:{m1}.description??null,...typeof {m1}._meta?.subProvider===\"string\"&&{m1}._meta.subProvider.trim()?{{subProvider:{m1}._meta.subProvider.trim()}}:{{}}}})):{flatten_fn}({opt_var}.options).map({m2}=>({{id:{m2}.value,name:{m2}.name,description:{m2}.description??null,...typeof {m2}._meta?.subProvider===\"string\"&&{m2}._meta.subProvider.trim()?{{subProvider:{m2}._meta.subProvider.trim()}}:{{}}}}))"
        )
    })?;

    let norm_model_re = Regex::new(
        r"function normalizedModel\(([A-Za-z0-9_$]+),([A-Za-z0-9_$]+)\)\{return\{id:[A-Za-z0-9_$]+,name:boundedText\([A-Za-z0-9_$]+\.name,160\)\|\|[A-Za-z0-9_$]+,description:[A-Za-z0-9_$]+\.description===null\?null:boundedText\([A-Za-z0-9_$]+\.description,([A-Za-z0-9_$]+)\)\|\|null\}\}",
    )
    .map_err(|e| e.to_string())?;
    replace_unique(&out, "normalized_model", &norm_model_re, |caps| {
        let id_var = &caps[1];
        let obj_var = &caps[2];
        let max_desc = &caps[3];
        format!(
            "function normalizedModel({id_var},{obj_var}){{return{{id:{id_var},name:boundedText({obj_var}.name,160)||{id_var},description:{obj_var}.description===null?null:boundedText({obj_var}.description,{max_desc})||null,...typeof {obj_var}.subProvider===\"string\"&&{obj_var}.subProvider.trim()?{{subProvider:{obj_var}.subProvider.trim()}}:{{}}}}}}"
        )
    })
}

/// Patches server-side discovery/snapshot hooks (`modelsFromDiscovery`, `base_snapshot`,
/// `apply_live_cfg`, `probed_models`, `accepted_fallback`, `probe_result`) for `subProviders`.
fn patch_server_subproviders_js(source: &str) -> Result<String, String> {
    let mut out = source.to_string();

    let disc_re = Regex::new(
        r"([A-Za-z0-9_$]+)\.map\(([A-Za-z0-9_$]+)=>\(\{slug:[A-Za-z0-9_$]+\.id,name:[A-Za-z0-9_$]+\.name,isCustom:!1,\.\.\.[A-Za-z0-9_$]+\.id===([A-Za-z0-9_$]+)\?\.currentModelId\?\{isDefault:!0\}:\{\},capabilities:capabilitiesFor\([A-Za-z0-9_$]+\)\}\)\)",
    )
    .map_err(|e| e.to_string())?;
    out = replace_unique(&out, "models_from_discovery", &disc_re, |caps| {
        let arr_var = &caps[1];
        let item_var = &caps[2];
        let disc_var = &caps[3];
        format!(
            "{arr_var}.map({item_var}=>({{slug:{item_var}.id,name:{item_var}.name,isCustom:!1,...{item_var}.subProvider?{{subProvider:{item_var}.subProvider}}:{{}},...{item_var}.id==={disc_var}?.currentModelId?{{isDefault:!0}}:{{}},capabilities:capabilitiesFor({item_var})}}))"
        )
    })?;

    let base_snap_re = Regex::new(
        r"models:(?:withAudioInput\()?modelsFromDiscovery\([A-Za-z0-9_$]+\.probe\?\.probe,[A-Za-z0-9_$]+\.settings\.customModels\)(?:,[A-Za-z0-9_$]+\.probe\?\.supportsAudioInput===!0\))?",
    )
    .map_err(|e| e.to_string())?;
    out = replace_unique(&out, "base_snapshot", &base_snap_re, |caps| {
        let inner = &caps[0]["models:".len()..];
        format!("...__t3jcodeAttachSubProviders({inner})")
    })?;

    let apply_live_re = Regex::new(
        r"models:(?:withAudioInput\()?![A-Za-z0-9_$]+&&[A-Za-z0-9_$]+\.configOptions\.length===0\?withAcpRegistryDefaultModel\([A-Za-z0-9_$]+\.models,[A-Za-z0-9_$]+\):modelsFromDiscovery\([A-Za-z0-9_$]+,[A-Za-z0-9_$]+,[A-Za-z0-9_$]+\.filter\([A-Za-z0-9_$]+=>![A-Za-z0-9_$]+\.isCustom\)\)(?:,[A-Za-z0-9_$]+\.supportsAudioInput===!0\))?",
    )
    .map_err(|e| e.to_string())?;
    out = replace_unique(&out, "apply_live_cfg", &apply_live_re, |caps| {
        let inner = &caps[0]["models:".len()..];
        format!("...__t3jcodeAttachSubProviders({inner})")
    })?;

    // Preserve `subProvider` when `applyAcpRegistryLiveConfiguration` rebuilds `discovery.models`
    // from `probedModels` during options-only updates (prevents empty `0 models` subProvider groups).
    let probed_sp_re = Regex::new(
        r"models:([A-Za-z0-9_$]+)\.map\(([A-Za-z0-9_$]+)=>\(\{id:[A-Za-z0-9_$]+\.slug,name:[A-Za-z0-9_$]+\.name,description:null\}\)\)",
    )
    .map_err(|e| e.to_string())?;
    if let Ok(updated) = replace_unique(&out, "probed_models_subprovider", &probed_sp_re, |caps| {
        let arr = &caps[1];
        let m = &caps[2];
        format!(
            "models:{arr}.map({m}=>({{id:{m}.slug,name:{m}.name,description:null,...{m}.subProvider?{{subProvider:{m}.subProvider}}:{{}}}}))"
        )
    }) {
        out = updated;
    }

    // Preserve `subProviders` when `withAcceptedFallback` restores `lastAcceptedCatalog`
    // during provider refresh ("Checked just now") before a live session publishes.
    let accepted_fb_re = Regex::new(
        r"withAcpRegistryLearnedModelOptions\(\{\.\.\.([A-Za-z0-9_$]+),models:\[\.\.\.([A-Za-z0-9_$]+),\.\.\.([A-Za-z0-9_$]+)\]\},([A-Za-z0-9_$]+)\)",
    )
    .map_err(|e| e.to_string())?;
    if let Ok(updated) = replace_unique(
        &out,
        "accepted_fallback_subproviders",
        &accepted_fb_re,
        |caps| {
            let cand = &caps[1];
            let accepted = &caps[2];
            let custom = &caps[3];
            let learned = &caps[4];
            format!(
                "withAcpRegistryLearnedModelOptions({{...{cand},...__t3jcodeAttachSubProviders([...{accepted},...{custom}])}},{learned})"
            )
        },
    ) {
        out = updated;
    }

    // Preserve `subProvider` across `AcpRegistryProbeResult.make(...)` during Refresh provider
    // status (`AcpRegistryProbeModel` schema strips unknown keys like `subProvider`).
    if let Some(updated) = patch_probe_result_subprovider(&out) {
        out = updated;
    }

    Ok(out)
}

const SUBPROVIDER_HELPER_JS: &str = "const __t3jcodeSubProviders=(__m)=>{const __s=[],__seen=new Set();for(const __x of __m||[]){const __sp=typeof __x?.subProvider===\"string\"?__x.subProvider.trim():\"\";if(__sp&&!__seen.has(__sp)){__seen.add(__sp);__s.push({name:__sp});}}return __s.length>0?{subProviders:__s}:{};};\
const __t3jcodeAttachSubProviders=(__m)=>({models:__m,...__t3jcodeSubProviders(__m)});";

/// Patches one unpatched monolithic `runtimeLayer-*.mjs` JS source string with explicit `quota` and
/// `providerUpdates` contexts.
pub fn patch_runtime_layer_js_with_updates(
    source: &str,
    desired: &EffectiveExperiments,
    quota: Option<&QuotaPatchContext>,
    updates: Option<&ProviderUpdatesPatchContext>,
) -> Result<String, String> {
    if parse_patch_marker(source).is_some() {
        return Err("Source already contains a t3jcode patch marker".to_string());
    }
    let tags = desired.active_feature_tags();
    if tags.is_empty() {
        return Err("No T3 server.asar experiment flags are enabled".to_string());
    }
    let caps_csv = tags.join(",");
    let mut out = source.to_string();

    // Expand `PortDiscovery` cmdline exclusion (best-effort) so `agy acp` internal HTTP/gRPC ports
    // spawned under `jcode` are ignored while keeping `T3CODE_THREAD_ID` intact for real dev servers.
    let (live_caps_csv, out_after_pd) = match patch_port_discovery_agy_acp(&out) {
        Some(updated) => (format!("{caps_csv},portdiscovery"), updated),
        None => (caps_csv.clone(), out),
    };
    out = out_after_pd;

    // 1. Always inject `T3CODE_JCODE_PATCHED_CAPS` into spawned `t3code-jcode-acp` processes.
    out = patch_spawn_env_js(&out, &live_caps_csv)?;
    let exp_gate_helper = exp_gate_helper_js(quota);

    // 2. Patch `makeAcpRegistryAdapter[V2]` flavor for `t3code-jcode-acp` (`subagents` + `mcpExposure`).
    if desired.subagents || desired.mcp_exposure {
        out = patch_adapter_flavor_js(&out, desired)?;
    }

    // 3. Patch `subProviders` passthrough from ACP `_meta.subProvider`.
    let mut subprovider_helper: Option<&'static str> = None;
    if desired.sub_providers {
        subprovider_helper = Some(SUBPROVIDER_HELPER_JS);
        out = patch_probe_subproviders_js(&out)?;
        out = patch_server_subproviders_js(&out)?;
    }

    // 4. Patch `acpLimits` (MAX_MODELS 256 -> 1024 when capped, MAX_OPTION_CHOICES 64 -> 256, MAX_OPTION_DESCRIPTORS 16 -> 32).
    if desired.acp_limits {
        out = patch_scoped_limits(&out)?;
    }

    // 5. Patch `quota` and/or `providerUpdates` at T3's snapshot & maintenance entry points:
    let updates_helper = if desired.provider_updates {
        let ctx = updates.ok_or_else(|| {
            "Provider updates experiment needs a ProviderUpdatesPatchContext".to_string()
        })?;
        Some(provider_updates_helper_js(ctx))
    } else {
        None
    };
    if desired.quota || desired.provider_updates {
        out = patch_snapshot_and_maintenance_hooks(&out, desired.quota, desired.provider_updates)?;
    }
    let quota_helper = if desired.quota {
        let ctx = quota.ok_or_else(|| {
            "Quota experiment needs a QuotaPatchContext (cache path + T3 provider instances)"
                .to_string()
        })?;
        let include_usage_sources = out.contains("__t3jcodeAttachUsageSources(");
        Some(quota_helper_js(ctx, include_usage_sources))
    } else {
        None
    };

    // 6. Patch `AcpRegistryDriver` with `snapshotForCwd` (best-effort).
    let workspace_skills_helper = match patch_workspace_skills_snapshot(&out) {
        Some(updated) => {
            out = updated;
            Some(WORKSPACE_SKILLS_HELPER_JS)
        }
        None => None,
    };

    let mut preamble = format!("{PATCH_MARKER_PREFIX}{caps_csv}{PATCH_MARKER_SUFFIX}\n");
    preamble.push_str(&exp_gate_helper);
    preamble.push('\n');
    if let Some(helper) = workspace_skills_helper {
        preamble.push_str(helper);
        preamble.push('\n');
    }
    if let Some(helper) = subprovider_helper {
        preamble.push_str(helper);
        preamble.push('\n');
    }
    if let Some(helper) = quota_helper {
        preamble.push_str(&helper);
        preamble.push('\n');
    }
    if let Some(helper) = updates_helper {
        preamble.push_str(&helper);
        preamble.push('\n');
    }
    Ok(prepend_js_preamble(&out, &preamble))
}

/// Builds the JS preamble helper that reads the quota cache and matches provider snapshots.
fn quota_helper_js(ctx: &QuotaPatchContext, include_usage_sources: bool) -> String {
    let cache_literal = serde_json::to_string(&ctx.cache_path.to_string_lossy())
        .unwrap_or_else(|_| "\"\"".to_string());
    let ids = ctx
        .instance_ids
        .iter()
        .map(|id| serde_json::to_string(id).unwrap_or_else(|_| "\"\"".to_string()))
        .collect::<Vec<_>>()
        .join(",");
    let template = r#"const __t3jcodeQuotaCache=%CACHE%;
const __t3jcodeQuotaIds=new Set([%IDS%]);
let __t3jcodeQuotaMemo={stamp:``,value:void 0};
const __t3jcodeQuota=()=>{try{const __fsMod=process.getBuiltinModule?.(`node:fs`);if(!__fsMod)return void 0;const __st=__fsMod.statSync(__t3jcodeQuotaCache);const __stamp=String(__st.mtimeMs)+`:`+String(__st.size);if(__t3jcodeQuotaMemo.stamp===__stamp)return __t3jcodeQuotaMemo.value;const __parsed=JSON.parse(__fsMod.readFileSync(__t3jcodeQuotaCache,`utf8`));const __value=__parsed&&Array.isArray(__parsed.windows)&&__parsed.windows.length>0?__parsed:void 0;__t3jcodeQuotaMemo={stamp:__stamp,value:__value};return __value;}catch{return void 0}};
const __t3jcodeQuotaFor=(__snapshot)=>{try{return __t3jcodeQuotaIds.has(__snapshot?.instanceId)?__t3jcodeQuota():void 0;}catch{return void 0}};"#;
    let mut out = template
        .replace("%CACHE%", &cache_literal)
        .replace("%IDS%", &ids);
    if include_usage_sources {
        out.push_str("\nconst __t3jcodeAttachUsageSources=(__s)=>{try{const __q=__t3jcodeQuota(),__a=Array.isArray(__q?.accounts)?__q.accounts.filter(__x=>__x?.windows?.length>0):[],__b=Array.isArray(__s)?__s.filter(__x=>__x?.id!==`jcode-accounts`):[];if(!__a.length)return __b;const __t=__q.checkedAt||new Date().toISOString();return[...__b,{id:`jcode-accounts`,kind:`cliproxy`,label:`J-Code`,checkedAt:__t,accounts:__a.map(__x=>({id:String(__x.displayName||__x.id),driver:`acpRegistry`,...(__x.plan?{plan:__x.plan}:{}),usageLimits:{checkedAt:__t,windows:__x.windows}}))}];}catch{return __s}};");
    }
    out
}

/// Builds the JS preamble helper that reads `<jcode_dir>/t3-update.json` and T3's
/// `enableProviderUpdateChecks` setting to compute `versionAdvisory` and `resolveMaintenance`.
fn provider_updates_helper_js(ctx: &ProviderUpdatesPatchContext) -> String {
    let cache_literal = serde_json::to_string(&ctx.cache_path.to_string_lossy())
        .unwrap_or_else(|_| "\"\"".to_string());
    let settings_literal = serde_json::to_string(&ctx.t3_settings_path.to_string_lossy())
        .unwrap_or_else(|_| "\"\"".to_string());
    let ids = ctx
        .instance_ids
        .iter()
        .map(|id| serde_json::to_string(id).unwrap_or_else(|_| "\"\"".to_string()))
        .collect::<Vec<_>>()
        .join(",");
    let template = r#"const __t3jcodeUpdateCache=%CACHE%;
const __t3jcodeT3SettingsPath=%SETTINGS%;
const __t3jcodeUpdateIds=new Set([%IDS%]);
let __t3jcodeUpdateMemo={stamp:``,value:void 0};
let __t3jcodeUpdateCheckFlagMemo={stamp:``,value:!0};
const __t3jcodeProviderUpdateChecksEnabled=()=>{try{const __fsMod=process.getBuiltinModule?.(`node:fs`);if(!__fsMod)return !0;const __st=__fsMod.statSync(__t3jcodeT3SettingsPath);const __stamp=String(__st.mtimeMs)+`:`+String(__st.size);if(__t3jcodeUpdateCheckFlagMemo.stamp===__stamp)return __t3jcodeUpdateCheckFlagMemo.value;const __parsed=JSON.parse(__fsMod.readFileSync(__t3jcodeT3SettingsPath,`utf8`));const __val=__parsed?.enableProviderUpdateChecks!==!1;__t3jcodeUpdateCheckFlagMemo={stamp:__stamp,value:__val};return __val;}catch{return !0}};
const __t3jcodeUpdateData=()=>{try{const __fsMod=process.getBuiltinModule?.(`node:fs`);if(!__fsMod)return void 0;const __st=__fsMod.statSync(__t3jcodeUpdateCache);const __stamp=String(__st.mtimeMs)+`:`+String(__st.size);if(__t3jcodeUpdateMemo.stamp===__stamp)return __t3jcodeUpdateMemo.value;const __parsed=JSON.parse(__fsMod.readFileSync(__t3jcodeUpdateCache,`utf8`));const __value=__parsed&&typeof __parsed.latestVersion===`string`&&__parsed.latestVersion.trim()?__parsed:void 0;__t3jcodeUpdateMemo={stamp:__stamp,value:__value};return __value;}catch{return void 0}};
const __t3jcodeCmpSemver=(__a,__b)=>{const __p=(__v)=>{const __c=String(__v||``).trim().replace(/^[vV]/,``).split(`+`)[0];const __i=__c.indexOf(`-`);const __core=(__i>=0?__c.slice(0,__i):__c).split(`.`).map(__n=>parseInt(__n,10)||0);const __pre=__i>=0?__c.slice(__i+1):``;return[__core[0]||0,__core[1]||0,__core[2]||0,__pre]};const __pa=__p(__a),__pb=__p(__b);for(let __k=0;__k<3;__k++){if(__pa[__k]!==__pb[__k])return __pa[__k]<__pb[__k]?-1:1;}if(!__pa[3]&&!__pb[3])return 0;if(!__pa[3])return 1;if(!__pb[3])return -1;return __pa[3]<__pb[3]?-1:__pa[3]>__pb[3]?1:0;};
const __t3jcodeVersionAdvisoryFor=(__s)=>{try{if(!__s||!__t3jcodeUpdateIds.has(__s.instanceId)||!__s.enabled||!__s.installed)return void 0;const __curVer=typeof __s.installedVersion===`string`&&__s.installedVersion.trim()?__s.installedVersion.trim():typeof __s.version===`string`&&__s.version.trim()?__s.version.trim():null;if(!__t3jcodeProviderUpdateChecksEnabled()){return{status:`unknown`,currentVersion:__curVer,latestVersion:null,updateCommand:null,canUpdate:!1,canInstallVersion:!1,checkedAt:__s.checkedAt??null,message:null};}const __u=__t3jcodeUpdateData();if(!__u||!__curVer)return void 0;const __latest=__u.latestVersion.trim();const __behind=__t3jcodeCmpSemver(__curVer,__latest)<0;const __canUpdate=Boolean(__u.canUpdate);const __cmd=__u.updateCommand??__u.manualCommand??null;const __msg=__behind?(__canUpdate?`Install the update now or review provider settings.`:`A newer version (v`+__latest+`) is available. Update manually with your package manager.`):null;return{status:__behind?`behind_latest`:`current`,currentVersion:__curVer,latestVersion:__latest,updateCommand:__cmd,canUpdate:__canUpdate,canInstallVersion:!1,checkedAt:__u.checkedAt??__s.checkedAt??null,message:__msg};}catch{return void 0}};
const __t3jcodeApplyVersionAdvisory=(__s)=>{const __va=__t3jcodeVersionAdvisoryFor(__s);if(!__va)return __s;const __c=__s?.versionAdvisory;if(__c&&__c.status===__va.status&&__c.currentVersion===__va.currentVersion&&__c.latestVersion===__va.latestVersion&&__c.canUpdate===__va.canUpdate&&__c.updateCommand===__va.updateCommand&&__c.checkedAt===__va.checkedAt)return __s;return{...__s,versionAdvisory:__va};};
const __t3jcodeMaintenanceFor=(__input,__fallback)=>{try{if(!__input||!__t3jcodeUpdateIds.has(__input.instanceId)||!__t3jcodeProviderUpdateChecksEnabled())return __fallback;const __u=__t3jcodeUpdateData();const __exe=typeof __input?.settings?.commandPath===`string`&&__input.settings.commandPath.trim()?__input.settings.commandPath.trim():null;const __update=__u?.canUpdate&&__exe?{command:__u.updateCommand||(__exe+` update`),executable:__exe,args:[`update`],lockKey:`t3code-jcode-acp:`+__exe,env:__input.environment}:null;return{...__fallback,latestVersion:__u?.latestVersion??null,latestVersionCacheKey:`t3code-jcode-acp-github-release`,installPath:__exe??void 0,manualCommand:__u?.manualCommand??void 0,update:__update};}catch{return __fallback}};"#;
    template
        .replace("%CACHE%", &cache_literal)
        .replace("%SETTINGS%", &settings_literal)
        .replace("%IDS%", &ids)
}

/// Attaches `quota` (`usageLimits`) and/or `providerUpdates` (`versionAdvisory` + `resolveMaintenance`)
/// at T3's managed-provider snapshot and maintenance entry points.
fn patch_snapshot_and_maintenance_hooks(
    source: &str,
    enable_quota: bool,
    enable_updates: bool,
) -> Result<String, String> {
    let with_re =
        Regex::new(r"function withUsageLimits\(([A-Za-z0-9_$]+),([A-Za-z0-9_$]+)\)\{if\(")
            .map_err(|e| e.to_string())?;
    let mut out = replace_unique(source, "with_usage_limits", &with_re, |caps| {
        let e = &caps[1];
        let t = &caps[2];
        let mut injected = String::new();
        if enable_quota {
            injected.push_str(&format!("const __q=__t3jcodeQuotaFor({e});if(__q){t}=__q;"));
        }
        if enable_updates {
            injected.push_str(&format!("{e}=__t3jcodeApplyVersionAdvisory({e});"));
        }
        format!("function withUsageLimits({e},{t}){{{injected}if(")
    })?;

    if enable_quota {
        // Best-effort hook into `UsageLimitSources.publish` (T3 >= 0.1.16) so `/usage` pools
        // J-Code's per-account snapshots under `ACP Registry` without duplicating native Antigravity.
        let src_re = Regex::new(
            r"yield\*([A-Za-z0-9_$]+)\(keepLastGoodReadings\(yield\*([A-Za-z0-9_$]+)\(([A-Za-z0-9_$]+)\),([A-Za-z0-9_$]+)\)\)",
        )
        .map_err(|e| e.to_string())?;
        if let Ok(updated) = replace_unique(&out, "usage_limit_sources_publish", &src_re, |caps| {
            format!(
                "yield*{pub_fn}(__t3jcodeAttachUsageSources(keepLastGoodReadings(yield*{get_fn}({ref_var}),{snaps})))",
                pub_fn = &caps[1],
                get_fn = &caps[2],
                ref_var = &caps[3],
                snaps = &caps[4],
            )
        }) {
            out = updated;
        }
    }

    if enable_updates {
        // Ref: refs/t3code/main/packages/provider-acp-registry/src/server/driver.ts (resolveMaintenance + initialSnapshot)
        let maint_init_re = Regex::new(
            r"resolveMaintenance:\(\)=>([A-Za-z0-9_$]+)\(([A-Za-z0-9_$]+)\)([^}]{0,400}?)initialSnapshot:\(\)=>([A-Za-z0-9_$]+)\(([A-Za-z0-9_$]+)\)",
        )
        .map_err(|e| e.to_string())?;
        replace_unique(
            &out,
            "acp_maintenance_and_initial_snapshot",
            &maint_init_re,
            |caps| {
                let eff_fn = &caps[1];
                let maint_var = &caps[2];
                let mid = &caps[3];
                let init_fn = &caps[4];
                let init_arg = &caps[5];
                let mut init_body = format!("let __s={init_fn}({init_arg});");
                if enable_quota {
                    init_body.push_str(
                        "const __q=__t3jcodeQuotaFor(__s);if(__q)__s={...__s,usageLimits:__q};",
                    );
                }
                init_body.push_str("__s=__t3jcodeApplyVersionAdvisory(__s);return __s");
                format!(
                    "resolveMaintenance:()=>{eff_fn}(__t3jcodeMaintenanceFor({init_arg},{maint_var})){mid}initialSnapshot:()=>{{{init_body}}}"
                )
            },
        )
    } else {
        let init_re = Regex::new(r"initialSnapshot:\(\)=>([A-Za-z0-9_$]+)\(([A-Za-z0-9_$]+)\)")
            .map_err(|e| e.to_string())?;
        replace_unique(&out, "initial_snapshot_quota", &init_re, |caps| {
            format!(
                "initialSnapshot:()=>{{const __s={f}({a});const __q=__t3jcodeQuotaFor(__s);return __q?{{...__s,usageLimits:__q}}:__s}}",
                f = &caps[1],
                a = &caps[2]
            )
        })
    }
}

/// Returns the largest UTF-8 character boundary `<= index` within `s` (MSRV 1.85-safe).
fn floor_char_boundary(s: &str, index: usize) -> usize {
    let mut i = index.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// Returns the smallest UTF-8 character boundary `>= index` within `s` (MSRV 1.85-safe).
fn ceil_char_boundary(s: &str, index: usize) -> usize {
    let mut i = index.min(s.len());
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

/// Patches `normalizeModels` (`256 -> 1024`) when a 256 cap is present (T3 `<= 0.1.17`;
/// T3 `>= 0.1.18` removed `MAX_MODELS = 256` and the second `currentModelId` parameter natively).
fn patch_normalize_models_limit(source: &str) -> Result<String, String> {
    let mut out = source.to_string();
    let Some(norm_start) = out.find("function normalizeModels(") else {
        return Err("Could not find normalizeModels in server.asar".to_string());
    };
    let norm_end = ceil_char_boundary(&out, norm_start.saturating_add(500));
    let norm_slice = &out[norm_start..norm_end];
    if norm_slice.contains("===256") && norm_slice.contains("[255]=") {
        let norm_patched = norm_slice
            .replace("===256", "===1024")
            .replace("[255]=", "[1023]=");
        out.replace_range(norm_start..norm_end, &norm_patched);
        return Ok(out);
    }
    // T3 >= 0.1.18 (#60243) removed MAX_MODELS and dropped the 2nd parameter (`currentModelId`).
    let single_param = norm_slice
        .find(')')
        .is_some_and(|rp| !norm_slice[..rp].contains(','));
    if single_param && !norm_slice.contains("[255]=") {
        return Ok(out);
    }
    Err("Unexpected normalizeModels bounds in server.asar".to_string())
}

/// Patches `selectChoices` (`64 -> 256`) and `acpProviderOptionDescriptors` (`16 -> 32`).
fn patch_session_config_limits(source: &str) -> Result<String, String> {
    let mut out = source.to_string();

    // `selectChoices`: 64 -> 256 (T3 `0.1.14`–`0.1.16` uses `===64)`, T3 `>= 0.1.17` uses `>=64&&`)
    let sel_start = out
        .find("function selectChoices(")
        .ok_or_else(|| "Could not find selectChoices in server.asar".to_string())?;
    let sel_end = ceil_char_boundary(&out, sel_start.saturating_add(500));
    let sel_slice = &out[sel_start..sel_end];
    let sel_patched = if sel_slice.contains("===64)") {
        sel_slice.replacen("===64)", "===256)", 1)
    } else if sel_slice.contains(">=64&&") {
        sel_slice.replacen(">=64&&", ">=256&&", 1)
    } else {
        return Err("Unexpected selectChoices bounds in server.asar".to_string());
    };
    out.replace_range(sel_start..sel_end, &sel_patched);

    // `acpProviderOptionDescriptors`: 16 -> 32
    let desc_start = out
        .find("function acpProviderOptionDescriptors(")
        .ok_or_else(|| "Could not find acpProviderOptionDescriptors in server.asar".to_string())?;
    let desc_end = out[desc_start..]
        .find(".slice(0,16)}")
        .map(|rel| desc_start + rel + ".slice(0,16)}".len())
        .ok_or_else(|| {
            "Could not find acpProviderOptionDescriptors tail in server.asar".to_string()
        })?;
    let desc_slice = &out[desc_start..desc_end];
    if !desc_slice.contains("===16)") || !desc_slice.contains(".slice(0,16)") {
        return Err("Unexpected acpProviderOptionDescriptors bounds in server.asar".to_string());
    }
    let desc_patched = desc_slice
        .replace("===16)", "===32)")
        .replace(".slice(0,16)", ".slice(0,32)");
    out.replace_range(desc_start..desc_end, &desc_patched);

    Ok(out)
}

/// Applies expanded ACP bounds (`1024` models when capped, `256` choices, `32` descriptors)
/// within the exact helper function slices inside monolithic `runtimeLayer-*.mjs`.
fn patch_scoped_limits(source: &str) -> Result<String, String> {
    let out = patch_normalize_models_limit(source)?;
    patch_session_config_limits(&out)
}

/// Patches split-chunk T3 `>= 0.1.17` `server.asar` (`server-*.mjs`, `PtyAdapter-*.mjs`,
/// `adapter-*.mjs`, `probe-*.mjs`, `sessionConfig-*.mjs`, `PortScanner-*.mjs`, `runtimeLayer-*.mjs`).
fn patch_split_asar_chunks(
    archive: &AsarArchive,
    primary_path: &str,
    primary_source: &str,
    desired: &EffectiveExperiments,
    quota: &QuotaPatchContext,
    updates: &ProviderUpdatesPatchContext,
) -> Result<Vec<(String, String)>, String> {
    if parse_patch_marker(primary_source).is_some() {
        return Err("Source already contains a t3jcode patch marker".to_string());
    }
    let tags = desired.active_feature_tags();
    if tags.is_empty() {
        return Err("No T3 server.asar experiment flags are enabled".to_string());
    }
    let caps_csv = tags.join(",");
    let exp_gate_helper = exp_gate_helper_js(Some(quota));
    let mut chunks: Vec<(String, String)> = Vec::new();

    // Best-effort `PortDiscovery` chunk (`PortScanner-*.mjs`).
    let live_caps_csv = if let Some((pd_path, pd_src)) =
        find_dist_chunk(archive, "PortScanner-", |t| {
            t.contains(PORT_DISCOVERY_EXCLUDE_NEEDLE)
        }) {
        if let Some(patched) = patch_port_discovery_agy_acp(&pd_src) {
            verify_js_syntax(&patched, &pd_path)?;
            chunks.push((pd_path, patched));
            format!("{caps_csv},portdiscovery")
        } else {
            caps_csv.clone()
        }
    } else {
        caps_csv.clone()
    };

    // 1. Spawn chunk (`PtyAdapter-*.mjs`) for `T3CODE_JCODE_PATCHED_CAPS`.
    let (spawn_path, spawn_src) = find_dist_chunk(archive, "PtyAdapter-", |t| {
        t.contains("commandArgs") && t.contains("shell:!1") && t.contains(".isAbsolute(")
    })
    .ok_or_else(|| "Could not locate spawn_env chunk in split T3 server.asar".to_string())?;
    let spawn_patched = patch_spawn_env_js(&spawn_src, &live_caps_csv)?;
    verify_js_syntax(&spawn_patched, &spawn_path)?;
    chunks.push((spawn_path, spawn_patched));

    // 2. Adapter chunk (`adapter-*.mjs`) for `subagents` + `mcpExposure`.
    if desired.subagents || desired.mcp_exposure {
        let (adapter_path, adapter_src) = find_dist_chunk(archive, "adapter-", |t| {
            (t.contains("makeAcpRegistryAdapter") || t.contains("makeAcpRegistryAdapterV2"))
                && t.contains("selfInvocation")
        })
        .ok_or_else(|| {
            "Could not locate makeAcpRegistryAdapter chunk in split T3 server.asar".to_string()
        })?;
        let adapter_patched = patch_adapter_flavor_js(&adapter_src, desired)?;
        let adapter_out = prepend_js_preamble(&adapter_patched, &format!("{exp_gate_helper}\n"));
        verify_js_syntax(&adapter_out, &adapter_path)?;
        chunks.push((adapter_path, adapter_out));
    }

    // 3. Probe chunk (`probe-*.mjs`) for `subProviders` and optional `normalizeModels` limit.
    if desired.sub_providers || desired.acp_limits {
        let (probe_path, probe_src) = find_dist_chunk(archive, "probe-", |t| {
            t.contains("normalizeAcpRegistryLiveConfiguration")
                && t.contains("function normalizedModel(")
        })
        .ok_or_else(|| "Could not locate probe chunk in split T3 server.asar".to_string())?;
        let mut probe_patched = probe_src;
        if desired.sub_providers {
            probe_patched = patch_probe_subproviders_js(&probe_patched)?;
        }
        if desired.acp_limits {
            probe_patched = patch_normalize_models_limit(&probe_patched)?;
        }
        verify_js_syntax(&probe_patched, &probe_path)?;
        chunks.push((probe_path, probe_patched));
    }

    // 4. SessionConfig chunk (`sessionConfig-*.mjs`) for `selectChoices` & `acpProviderOptionDescriptors`.
    if desired.acp_limits {
        let (sc_path, sc_src) = find_dist_chunk(archive, "sessionConfig-", |t| {
            t.contains("function selectChoices(")
        })
        .ok_or_else(|| {
            "Could not locate sessionConfig chunk in split T3 server.asar".to_string()
        })?;
        let sc_patched = patch_session_config_limits(&sc_src)?;
        verify_js_syntax(&sc_patched, &sc_path)?;
        chunks.push((sc_path, sc_patched));
    }

    // 5. Primary server chunk (`server-*.mjs`): `subProviders`, `quota`/`providerUpdates`, `workspace_skills`, marker.
    let mut primary_out = primary_source.to_string();
    let subprovider_helper = if desired.sub_providers {
        primary_out = patch_server_subproviders_js(&primary_out)?;
        Some(SUBPROVIDER_HELPER_JS)
    } else {
        None
    };
    let updates_helper = if desired.provider_updates {
        Some(provider_updates_helper_js(updates))
    } else {
        None
    };
    if desired.quota || desired.provider_updates {
        primary_out = patch_snapshot_and_maintenance_hooks(
            &primary_out,
            desired.quota,
            desired.provider_updates,
        )?;
    }
    let quota_helper = if desired.quota {
        let include_usage_sources = primary_out.contains("__t3jcodeAttachUsageSources(");
        Some(quota_helper_js(quota, include_usage_sources))
    } else {
        None
    };
    let workspace_skills_helper = match patch_workspace_skills_snapshot(&primary_out) {
        Some(updated) => {
            primary_out = updated;
            Some(WORKSPACE_SKILLS_HELPER_JS)
        }
        None => None,
    };

    let mut preamble = format!("{PATCH_MARKER_PREFIX}{caps_csv}{PATCH_MARKER_SUFFIX}\n");
    preamble.push_str(&exp_gate_helper);
    preamble.push('\n');
    if let Some(helper) = workspace_skills_helper {
        preamble.push_str(helper);
        preamble.push('\n');
    }
    if let Some(helper) = subprovider_helper {
        preamble.push_str(helper);
        preamble.push('\n');
    }
    if let Some(helper) = quota_helper {
        preamble.push_str(&helper);
        preamble.push('\n');
    }
    if let Some(helper) = updates_helper {
        preamble.push_str(&helper);
        preamble.push('\n');
    }
    let final_primary = prepend_js_preamble(&primary_out, &preamble);
    verify_js_syntax(&final_primary, primary_path)?;
    chunks.push((primary_path.to_string(), final_primary));

    Ok(chunks)
}

/// Locates the web-client `ProviderModelPicker-*.js` chunk inside `server.asar` by content.
fn find_model_picker_chunk(archive: &AsarArchive) -> Option<(String, String)> {
    let dir = "apps/server/dist/client/assets";
    let mut files: Vec<String> = archive
        .list_dir(dir)
        .into_iter()
        .filter(|name| name.ends_with(".js"))
        .collect();
    files.sort_by_key(|name| (!name.starts_with("ProviderModelPicker"), name.clone()));
    for name in files {
        let rel = format!("{dir}/{name}");
        let Ok(Some(bytes)) = archive.read_file(&rel) else {
            continue;
        };
        let Ok(text) = String::from_utf8(bytes) else {
            continue;
        };
        if text.contains("displayName:")
            && text.contains(".providerDisplayName")
            && text.contains("data-chat-provider-model-picker-icon")
        {
            return Some((rel, text));
        }
    }
    None
}

/// Locates the web-client `ChatView-*.js` chunk inside `server.asar` by content.
fn find_chat_view_chunk(archive: &AsarArchive) -> Option<(String, String)> {
    let dir = "apps/server/dist/client/assets";
    let mut files: Vec<String> = archive
        .list_dir(dir)
        .into_iter()
        .filter(|name| name.ends_with(".js"))
        .collect();
    files.sort_by_key(|name| (!name.starts_with("ChatView"), name.clone()));
    for name in files {
        let rel = format!("{dir}/{name}");
        let Ok(Some(bytes)) = archive.read_file(&rel) else {
            continue;
        };
        let Ok(text) = String::from_utf8(bytes) else {
            continue;
        };
        if text.contains("thread-details-usage-heading")
            && text.contains("modelOptionsForDispatch")
            && text.contains("usage:{providerInstanceId:")
        {
            return Some((rel, text));
        }
    }
    None
}

/// Top-level helpers injected into `ChatView-*.js` to filter `acpRegistry` Antigravity models
/// and usage limits by the active Antigravity account in 0ms client-side.
const CHAT_VIEW_ACCOUNT_SCOPE_HELPER_JS: &str = r#"const __t3jcodeAgDesc=(__models)=>{for(const __m of __models||[]){for(const __d of __m?.capabilities?.optionDescriptors||[]){if(__d?.id===`account`&&__d?.type===`select`&&Array.isArray(__d.options)&&(__d.options.some(__o=>String(__o?.id??__o?.value??``).startsWith(`t3:`))||String(__d.description??``).toLowerCase().includes(`antigravity`)))return __d}}return null};
const __t3jcodeMatchAgProvider=(__providers,__desc,__val)=>{if(!__desc||!__val||__val===`jcode`)return null;const __lv=String(__val).trim().toLowerCase();const __opt=__desc.options.find(__o=>String(__o?.id??__o?.value??``).toLowerCase()===__lv);const __lbl=String(__opt?.label??__opt?.name??``).trim().toLowerCase();const __em=String(__opt?.description??``).split(` · `)[0].trim().toLowerCase();for(const __p of __providers||[]){if(__p?.driver!==`antigravity`)continue;if(__lbl&&String(__p.displayName??``).trim().toLowerCase()===__lbl)return __p;if(__em&&__em.includes(`@`)&&String(__p.auth?.email??``).trim().toLowerCase()===__em)return __p;if(String(__p.instanceId??``).toLowerCase()===__lv)return __p}return null};
const __t3jcodeActiveAccVal=(__desc,__opts)=>{const __sel=Array.isArray(__opts)?__opts.find(__o=>__o?.id===`account`)?.value:void 0;return typeof __sel===`string`&&__sel.trim()?__sel.trim():typeof __desc?.currentValue===`string`?__desc.currentValue.trim():``};
const __t3jcodePickFallback=(__filtered,__allowed,__prevSlug,__agModels)=>{const __agOpts=__filtered.filter(__o=>__allowed.has(String(__o.slug??``).toLowerCase()));if(__agOpts.length===0)return ``;const __parts=String(__prevSlug??``).toLowerCase().split(`-`).filter(Boolean);if(__parts.length>=2){const __p2=__parts[0]+`-`+__parts[1]+`-`;const __m2=__agOpts.find(__o=>String(__o.slug??``).toLowerCase().startsWith(__p2));if(__m2)return __m2.slug}if(__parts.length>=1){const __p1=__parts[0]+`-`;const __m1=__agOpts.find(__o=>String(__o.slug??``).toLowerCase().startsWith(__p1));if(__m1)return __m1.slug}const __defSlug=String((__agModels||[]).find(__m=>__m?.isDefault)?.slug??``).toLowerCase();if(__defSlug){const __md=__agOpts.find(__o=>String(__o.slug??``).toLowerCase()===__defSlug);if(__md)return __md.slug}return __agOpts[0].slug};
let __t3jcodeModelCache={map:null,entries:null,selId:null,selModel:null,accKey:``,out:null},__t3jcodeLastSwitch=``;
const __t3jcodeFilterModels=(__map,__entries,__selId,__selOpts,__allOpts,__selModel,__onSelect)=>{try{if(!(__map instanceof Map)||!Array.isArray(__entries))return __map;const __agSnaps=[],__allAg=new Set();for(const __e of __entries){if(__e?.driverKind===`antigravity`&&__e.snapshot){__agSnaps.push(__e.snapshot);for(const __m of __e.snapshot.models||[]){if(__m?.slug)__allAg.add(String(__m.slug).toLowerCase())}}}if(__agSnaps.length===0)return __map;const __accParts=[];for(const __e of __entries){if(__e?.driverKind!==`acpRegistry`||!__e.snapshot)continue;const __eo=__e.instanceId===__selId?__selOpts:__allOpts&&typeof __allOpts===`object`?__allOpts[__e.instanceId]:null;const __av=Array.isArray(__eo)?String(__eo.find(__o=>__o?.id===`account`)?.value??``):``;__accParts.push(__e.instanceId+`=`+__av)}const __accKey=__accParts.join(`|`);let __next=__map;if(__t3jcodeModelCache.map===__map&&__t3jcodeModelCache.entries===__entries&&__t3jcodeModelCache.selId===__selId&&__t3jcodeModelCache.selModel===__selModel&&__t3jcodeModelCache.accKey===__accKey&&__t3jcodeModelCache.out){__next=__t3jcodeModelCache.out}else{for(const __e of __entries){if(__e?.driverKind!==`acpRegistry`||!__e.snapshot)continue;const __desc=__t3jcodeAgDesc(__e.snapshot.models);if(!__desc)continue;const __eo=__e.instanceId===__selId?__selOpts:__allOpts&&typeof __allOpts===`object`?__allOpts[__e.instanceId]:null;const __val=__t3jcodeActiveAccVal(__desc,__eo);const __ag=__t3jcodeMatchAgProvider(__agSnaps,__desc,__val);if(!__ag||!Array.isArray(__ag.models)||__ag.models.length===0)continue;const __allowed=new Set(__ag.models.map(__m=>String(__m?.slug??``).toLowerCase()).filter(Boolean));const __opts=__map.get(__e.instanceId);if(!Array.isArray(__opts)||__opts.length===0)continue;const __bySlug=new Map((__e.snapshot.models||[]).map(__m=>[__m.slug,__m]));const __filtered=__opts.filter(__o=>{const __sm=__bySlug.get(__o.slug);const __ds=__sm?.capabilities?.optionDescriptors||[];const __prov=__ds.find(__d=>__d?.id===`provider`);const __pids=(__prov?.options||[]).map(__x=>String(__x?.id??__x?.value??``).toLowerCase()).filter(Boolean);if(__pids.some(__id=>__id!==`antigravity`))return !0;const __sp=String(__o.subProvider??__sm?.subProvider??``).toLowerCase();if(__sp&&!__sp.includes(`antigravity`))return !0;const __isAg=__sp.includes(`antigravity`)||(__pids.length>0&&__pids.every(__id=>__id===`antigravity`))||__ds.some(__d=>__d?.id===`account`&&String(__d.description??``).toLowerCase().includes(`antigravity`))||(__pids.length===0&&!__sp&&__allAg.has(String(__o.slug??``).toLowerCase()));return !__isAg||__allowed.has(String(__o.slug??``).toLowerCase())});if(__filtered.length>0&&__filtered.length<__opts.length){if(__next===__map)__next=new Map(__map);__next.set(__e.instanceId,__filtered);if(__e.instanceId===__selId&&__selModel){if(__filtered.some(__o=>__o.slug===__selModel)){__t3jcodeLastSwitch=``}else if(typeof __onSelect===`function`&&__opts.some(__o=>__o.slug===__selModel)){const __fb=__t3jcodePickFallback(__filtered,__allowed,__selModel,__ag.models);const __sk=__selId+`:`+__val+`:`+__selModel+`->`+(__fb??``);if(__fb&&__t3jcodeLastSwitch!==__sk){__t3jcodeLastSwitch=__sk;queueMicrotask(()=>{try{__onSelect(__selId,__fb)}catch{}})}}}}}__t3jcodeModelCache={map:__map,entries:__entries,selId:__selId,selModel:__selModel,accKey:__accKey,out:__next}}return __next}catch{return __map}};
let __t3jcodeQuotaScopeCache={providers:null,activeId:null,accKey:``,out:null};
const __t3jcodeScopeProvidersQuota=(__providers,__activeId,__activeOpts)=>{try{if(!Array.isArray(__providers)||!__activeId)return __providers;const __accKey=Array.isArray(__activeOpts)?String(__activeOpts.find(__o=>__o?.id===`account`)?.value??``):``;if(__t3jcodeQuotaScopeCache.providers===__providers&&__t3jcodeQuotaScopeCache.activeId===__activeId&&__t3jcodeQuotaScopeCache.accKey===__accKey&&__t3jcodeQuotaScopeCache.out)return __t3jcodeQuotaScopeCache.out;const __idx=__providers.findIndex(__p=>__p?.instanceId===__activeId);let __out=__providers;if(__idx>=0){const __p=__providers[__idx];if(__p?.driver===`acpRegistry`){const __desc=__t3jcodeAgDesc(__p.models);const __val=__t3jcodeActiveAccVal(__desc,__activeOpts);const __ag=__t3jcodeMatchAgProvider(__providers,__desc,__val);if(__ag?.usageLimits&&Array.isArray(__ag.usageLimits.windows)&&__ag.usageLimits.windows.length>0){const __base=Array.isArray(__p.usageLimits?.windows)?__p.usageLimits.windows.filter(__w=>!String(__w?.id??``).startsWith(`ag-`)&&!(Array.isArray(__w?.providerIds)&&__w.providerIds.includes(`antigravity`))):[];const __slugs=(__ag.models||[]).map(__m=>__m?.slug).filter(Boolean);const __agWins=__ag.usageLimits.windows.map(__w=>{const __wid=String(__w?.id??``),__wl=__wid.toLowerCase(),__lbl=String(__w?.label??``);const __fam=__wl.startsWith(`gemini`)?__slugs.filter(__s=>String(__s).toLowerCase().startsWith(`gemini`)):__wl.startsWith(`3p`)?__slugs.filter(__s=>!String(__s).toLowerCase().startsWith(`gemini`)):__slugs;const __mids=__fam.length>0?__fam:__slugs;return{...__w,id:__wid.startsWith(`ag-`)?__wid:`ag-`+__wid,label:__lbl.replace(/^Antigravity\s*·\s*/i,``)||__wid,providerIds:[`antigravity`],...(__mids.length>0?{modelIds:__mids}:{})}});__out=__providers.slice();__out[__idx]={...__p,usageLimits:{...(__p.usageLimits||{}),checkedAt:__ag.usageLimits.checkedAt||__p.usageLimits?.checkedAt||new Date().toISOString(),windows:[...__base,...__agWins]}}}}}__t3jcodeQuotaScopeCache={providers:__providers,activeId:__activeId,accKey:__accKey,out:__out};return __out}catch{return __providers}};
"#;

/// Patches `ChatView-*.js` so switching the `Account` option on `acpRegistry` providers filters
/// Antigravity models in the model picker and scopes Antigravity usage limits in 0ms client-side.
pub fn patch_chat_view_account_scope(source: &str) -> Result<String, String> {
    if source.contains("__t3jcodeFilterModels") {
        return Ok(source.to_string());
    }

    // 1. Patch `modelOptionsByInstance` in `ChatComposer` to filter Antigravity models by active account.
    let map_re = Regex::new(
        r"([A-Za-z0-9_$]+)=new Map;for\(let ([A-Za-z0-9_$]+) of ([A-Za-z0-9_$]+)\)([A-Za-z0-9_$]+)\.set\(([A-Za-z0-9_$]+)\.instanceId,[A-Za-z0-9_$]+\([A-Za-z0-9_$]+,([A-Za-z0-9_$]+),([A-Za-z0-9_$]+)\.instanceId===([A-Za-z0-9_$]+)\?([A-Za-z0-9_$]+):null(?:,[^)]{0,80})?\)\);[^\n]{0,280}?\}else ([A-Za-z0-9_$]+)=[A-Za-z0-9_$]+\[\d+\],[A-Za-z0-9_$]+=[A-Za-z0-9_$]+\[\d+\];",
    )
    .map_err(|e| e.to_string())?;
    let mut matched_map: Option<(usize, usize, String, String, String, String)> = None;
    for caps in map_re.captures_iter(source) {
        if caps[1] == caps[4]
            && caps[1] == caps[10]
            && caps[2] == caps[5]
            && caps[2] == caps[6]
            && caps[2] == caps[7]
        {
            if matched_map.is_some() {
                return Err("Expected 1 modelOptionsByInstance block, found multiple".to_string());
            }
            let m = caps.get(0).unwrap();
            matched_map = Some((
                m.start(),
                m.end(),
                caps[1].to_string(),
                caps[3].to_string(),
                caps[8].to_string(),
                caps[9].to_string(),
            ));
        }
    }
    let Some((map_start, map_end, map_var, entries_var, sel_id_var, sel_model_var)) = matched_map
    else {
        return Err("Could not locate modelOptionsByInstance block in ChatView chunk".to_string());
    };
    let opts_window_start = floor_char_boundary(source, map_start.saturating_sub(500));
    let opts_re = Regex::new(r"([A-Za-z0-9_$]+)=[A-Za-z0-9_$]+\.modelOptionsForDispatch")
        .map_err(|e| e.to_string())?;
    let opts_var = opts_re
        .captures_iter(&source[opts_window_start..map_start])
        .last()
        .map(|c| c[1].to_string())
        .ok_or_else(|| {
            "Could not locate modelOptionsForDispatch near modelOptionsByInstance".to_string()
        })?;
    let all_opts_window_start = floor_char_boundary(source, map_start.saturating_sub(4000));
    let all_opts_re =
        Regex::new(r"composerModelOptions:([A-Za-z0-9_$]+)").map_err(|e| e.to_string())?;
    let all_opts_var = all_opts_re
        .captures_iter(&source[all_opts_window_start..map_start])
        .last()
        .map(|c| c[1].to_string())
        .unwrap_or_else(|| "null".to_string());
    let select_fn_window_start = floor_char_boundary(source, map_start.saturating_sub(14000));
    let select_fn_re =
        Regex::new(r"onProviderModelSelect:([A-Za-z0-9_$]+)").map_err(|e| e.to_string())?;
    let select_fn_var = select_fn_re
        .captures_iter(&source[select_fn_window_start..map_start])
        .last()
        .map(|c| c[1].to_string())
        .unwrap_or_else(|| "null".to_string());

    let mut out =
        String::with_capacity(source.len() + CHAT_VIEW_ACCOUNT_SCOPE_HELPER_JS.len() + 512);
    out.push_str(source);
    let filter_stmt = format!(
        "{map_var}=__t3jcodeFilterModels({map_var},{entries_var},{sel_id_var},{opts_var},{all_opts_var},{sel_model_var},{select_fn_var});"
    );
    out.insert_str(map_end, &filter_stmt);

    // 2. Patch `ChatView` active usage providers for `useUsageLimitsPanel` and `ThreadDetailsPanel`.
    let sel_re = Regex::new(
        r"([A-Za-z0-9_$]+)=\[([A-Za-z0-9_$]+\?[A-Za-z0-9_$]+:null,[A-Za-z0-9_$]+\?\.modelSelection)\]\.find\(([A-Za-z0-9_$]+)=>([A-Za-z0-9_$]+)\?\.instanceId===([A-Za-z0-9_$]+)\)\?\.model\?\?null",
    )
    .map_err(|e| e.to_string())?;
    let mut matched_sel: Option<(usize, String, String, String, String)> = None;
    for caps in sel_re.captures_iter(&out) {
        if caps[3] == caps[4] {
            if matched_sel.is_some() {
                return Err("Expected 1 activeUsageModel block, found multiple".to_string());
            }
            let m = caps.get(0).unwrap();
            matched_sel = Some((
                m.end(),
                caps[1].to_string(),
                caps[2].to_string(),
                caps[3].to_string(),
                caps[5].to_string(),
            ));
        }
    }
    let Some((sel_end, lc_var, sel_arr, iter_var, ac_var)) = matched_sel else {
        return Err("Could not locate activeUsageModel block in ChatView chunk".to_string());
    };

    // 2a. Locate `providers` var from `useUsageLimitsPanel` (`providerInstanceId:ac,model:lc,providerDriver:...,providers:Ds,sources:`).
    let panel_capture_pattern = format!(
        r"(providerInstanceId:{},model:{},providerDriver:[^,]+,providers:)([A-Za-z0-9_$]+)(,sources:)",
        regex::escape(&ac_var),
        regex::escape(&lc_var),
    );
    let panel_capture_re = Regex::new(&panel_capture_pattern).map_err(|e| e.to_string())?;
    let providers_var = panel_capture_re
        .captures(&out)
        .map(|c| c[2].to_string())
        .ok_or_else(|| {
            "Could not locate useUsageLimitsPanel providers prop in ChatView chunk".to_string()
        })?;

    let scope_decl = format!(
        ",__t3jcodeUp=__t3jcodeScopeProvidersQuota({providers_var},{ac_var},[{sel_arr}].find({iter_var}=>{iter_var}?.instanceId==={ac_var})?.options)"
    );
    out.insert_str(sel_end, &scope_decl);

    // Route `useUsageLimitsPanel` (`panelKey:...,providerInstanceId:ac,model:lc,...,providers:Ds`) to `__t3jcodeUp`.
    out = replace_unique(
        &out,
        "chat_view_usage_limits_panel",
        &panel_capture_re,
        |caps| format!("{}__t3jcodeUp{}", &caps[1], &caps[3]),
    )?;

    // 2b. Route `ThreadDetailsPanel` `usage:{...,providers:Ds}` and its React Compiler memo slot
    // when present (T3 `0.1.14`–`0.1.17`; T3 `>= 0.1.18` removed `providers` from `usage` prop).
    let usage_prop_pattern = format!(
        r"usage:\{{providerInstanceId:{},model:{},providers:{},sources:",
        regex::escape(&ac_var),
        regex::escape(&lc_var),
        regex::escape(&providers_var),
    );
    let usage_prop_re = Regex::new(&usage_prop_pattern).map_err(|e| e.to_string())?;
    if let Some(usage_match) = usage_prop_re.find(&out) {
        let usage_start = usage_match.start();
        let usage_end = usage_match.end();
        let before_win_start = floor_char_boundary(&out, usage_start.saturating_sub(3500));
        let check_re = Regex::new(&format!(
            r"([A-Za-z0-9_$]+\[\d+\])!=={}",
            regex::escape(&providers_var)
        ))
        .map_err(|e| e.to_string())?;
        let memo_slot = check_re
            .captures_iter(&out[before_win_start..usage_start])
            .last()
            .map(|c| {
                let m = c.get(0).unwrap();
                (
                    before_win_start + m.start(),
                    before_win_start + m.end(),
                    c[1].to_string(),
                )
            });
        let after_win_end = ceil_char_boundary(&out, usage_end.saturating_add(2500));
        let store_span = memo_slot.as_ref().and_then(|(_, _, slot)| {
            let needle = format!("{slot}={providers_var}");
            out[usage_end..after_win_end].find(&needle).map(|rel| {
                (
                    usage_end + rel,
                    usage_end + rel + needle.len(),
                    slot.clone(),
                )
            })
        });

        // Apply edits from highest offset to lowest so earlier offsets stay valid.
        if let Some((s_start, s_end, slot)) = store_span {
            out.replace_range(s_start..s_end, &format!("{slot}=__t3jcodeUp"));
        }
        let usage_repl = format!(
            "usage:{{providerInstanceId:{ac_var},model:{lc_var},providers:__t3jcodeUp,sources:"
        );
        out.replace_range(usage_start..usage_end, &usage_repl);
        if let Some((c_start, c_end, slot)) = memo_slot {
            out.replace_range(c_start..c_end, &format!("{slot}!==__t3jcodeUp"));
        }
    }

    Ok(format!("{CHAT_VIEW_ACCOUNT_SCOPE_HELPER_JS}{out}"))
}

/// Locates T3's `UsageLimitsPooled` client chunk inside a `client/assets/` directory on disk.
fn find_disk_usage_limits_chunk(assets_dir: &Path) -> Option<(PathBuf, String)> {
    let entries = fs::read_dir(assets_dir).ok()?;
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("js"))
        .collect();
    files.sort_by_key(|path| {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        (!name.starts_with("Usage"), name.to_string())
    });
    for path in files {
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        if text.contains("No provider on the selected environments reports subscription limits.")
            && text.contains("usageLimitSources")
        {
            return Some((path, text));
        }
    }
    None
}

/// Locates T3's `UsageLimitsPooled` client chunk inside `server.asar`
/// (`apps/server/dist/client/assets/` on Electron or `dist/client/assets/` fallback).
fn find_usage_limits_chunk(archive: &AsarArchive) -> Option<(String, String)> {
    for dir in ["apps/server/dist/client/assets", "dist/client/assets"] {
        let mut files: Vec<String> = archive
            .list_dir(dir)
            .into_iter()
            .filter(|name| name.ends_with(".js"))
            .collect();
        files.sort_by_key(|name| (!name.starts_with("Usage"), name.clone()));
        for name in files {
            let rel = format!("{dir}/{name}");
            let Ok(Some(bytes)) = archive.read_file(&rel) else {
                continue;
            };
            let Ok(text) = String::from_utf8(bytes) else {
                continue;
            };
            if text
                .contains("No provider on the selected environments reports subscription limits.")
                && text.contains("usageLimitSources")
            {
                return Some((rel, text));
            }
        }
    }
    None
}

/// Top-level helper injected into `UsageAccessDialog-*.js` (`UsageLimitsPooled`) so `/usage`
/// pools J-Code's per-account snapshots (`jcode-accounts`) under `ACP Registry` without duplicating
/// native `acpRegistry` provider rows (which also carry Antigravity windows for the sidebar).
const USAGE_POOL_SCOPE_HELPER_JS: &str = "const __t3jcodeScopeUsageAccounts=(__accs)=>{try{if(!Array.isArray(__accs))return __accs;const __hasJcode=__accs.some(__a=>__a?.driver===`acpRegistry`&&Array.isArray(__a.environments)&&__a.environments.length===0&&String(__a.key??``).includes(`:jcode-accounts:`));return __hasJcode?__accs.filter(__a=>!(__a?.driver===`acpRegistry`&&Array.isArray(__a.environments)&&__a.environments.length>0)):__accs}catch{return __accs}};\n";

/// Patches T3's `UsageLimitsPooled` chunk so `/usage` displays J-Code's per-account breakdown
/// under `ACP Registry` without duplicating native provider rows.
pub fn patch_usage_limits_pooled(source: &str) -> Result<String, String> {
    if source.contains("__t3jcodeScopeUsageAccounts") {
        return Ok(source.to_string());
    }
    let anchor = source
        .find("No provider on the selected environments reports subscription limits.")
        .ok_or_else(|| "Could not locate UsageLimitsPooled anchor in client chunk".to_string())?;
    let win_start = floor_char_boundary(source, anchor.saturating_sub(600));
    let pool_re = Regex::new(
        r"let ([A-Za-z0-9_$]+)=([A-Za-z0-9_$]+)\(([A-Za-z0-9_$]+)\(([A-Za-z0-9_$]+)\),([A-Za-z0-9_$]+)\),",
    )
    .map_err(|e| e.to_string())?;
    let caps = pool_re
        .captures(&source[win_start..anchor])
        .ok_or_else(|| {
            "Could not locate collectLimitPools call in UsageLimitsPooled".to_string()
        })?;
    let m = caps.get(0).unwrap();
    let start = win_start + m.start();
    let end = win_start + m.end();
    let repl = format!(
        "let {out_var}={pools_fn}(__t3jcodeScopeUsageAccounts({accts_fn}({pres_var})),{now_var}),",
        out_var = &caps[1],
        pools_fn = &caps[2],
        accts_fn = &caps[3],
        pres_var = &caps[4],
        now_var = &caps[5],
    );
    let mut out = String::with_capacity(source.len() + USAGE_POOL_SCOPE_HELPER_JS.len() + 64);
    out.push_str(source);
    out.replace_range(start..end, &repl);
    Ok(format!("{USAGE_POOL_SCOPE_HELPER_JS}{out}"))
}

/// Top-level helper injected into `ProviderModelPicker-*.js` to map `subProvider` to built-in
/// T3 brand icons for `acpRegistry` models while leaving models without `subProvider` unchanged.
const MODEL_ICON_HELPER_JS: &str = "const __t3jcodeIconDriver=(__d,__sp)=>{if(__d!==`acpRegistry`)return __d;const __s=String(__sp??``).toLowerCase();return !__s?__d:__s.includes(`claude`)||__s.includes(`anthropic`)?`claudeAgent`:__s.includes(`openai`)||__s.includes(`gpt`)||__s.includes(`codex`)?`codex`:__s.includes(`gemini`)||__s.includes(`google`)||__s.includes(`antigravity`)?`antigravity`:__s.includes(`opencode`)?`opencode`:__s.includes(`openrouter`)?`openrouter`:__s.includes(`ollama`)?`ollama`:__d};\n";

/// Returns `true` when `runtimeLayer` still contains an unpatched `withAcceptedFallback`
/// call that restores `models:[...accepted,...custom]` without re-attaching `subProviders`.
fn has_unpatched_accepted_fallback(source: &str) -> bool {
    Regex::new(
        r"withAcpRegistryLearnedModelOptions\(\{\.\.\.[A-Za-z0-9_$]+,models:\[\.\.\.[A-Za-z0-9_$]+,\.\.\.[A-Za-z0-9_$]+\]\},[A-Za-z0-9_$]+\)",
    )
    .is_ok_and(|re| re.is_match(source))
}

/// Regex matching `acpRegistryProbeResult` before wrapping `AcpRegistryProbeResult.make(...)`
/// to preserve `subProvider` on `models` across provider status refreshes.
fn unpatched_probe_result_regex() -> Option<Regex> {
    Regex::new(
        r"function acpRegistryProbeResult\([^)]*\)\{let ([A-Za-z0-9_$]+)=[^;]+;return ([A-Za-z0-9_$]+\.make\(\{[\s\S]{0,1200}?canConfigureProviders:[^}]+\},\.\.\.([A-Za-z0-9_$]+)\}\))\}",
    )
    .ok()
}

/// Patches `acpRegistryProbeResult` so `models` keeps `subProvider` stripped by `AcpRegistryProbeModel`.
fn patch_probe_result_subprovider(source: &str) -> Option<String> {
    let re = unpatched_probe_result_regex()?;
    let caps = re.captures(source)?;
    if caps[1] != caps[3] {
        return None;
    }
    let m = caps.get(0)?;
    let cfg_var = &caps[1];
    let make_expr = &caps[2];
    let needle = format!("return {make_expr}}}");
    let replacement = format!("return {{...{make_expr},models:{cfg_var}.models}}}}");
    let patched_fn = m.as_str().replacen(&needle, &replacement, 1);
    if patched_fn == m.as_str() {
        return None;
    }
    let mut out = String::with_capacity(source.len() + 32);
    out.push_str(&source[..m.start()]);
    out.push_str(&patched_fn);
    out.push_str(&source[m.end()..]);
    Some(out)
}

/// Returns `true` when `runtimeLayer` still contains an unpatched `acpRegistryProbeResult`
/// whose `AcpRegistryProbeResult.make(...)` strips `subProvider` during provider refresh.
fn has_unpatched_probe_result(source: &str) -> bool {
    unpatched_probe_result_regex()
        .is_some_and(|re| re.captures(source).is_some_and(|caps| caps[1] == caps[3]))
}

/// Patches `ProviderModelPicker-*.js` so both `ModelListRow` (with React Compiler memo coherence)
/// and the active-model composer trigger display brand icons derived from `model.subProvider`.
pub fn patch_model_picker_model_icons(source: &str) -> Result<String, String> {
    if source.contains("__t3jcodeIconDriver") {
        return Ok(source.to_string());
    }

    // 1. Patch `ModelListRow` icon and its React Compiler memo slot together so recycled virtualized
    //    rows re-render when `subProvider` changes across models of the same `acpRegistry` instance.
    let row_re = Regex::new(
        r"([A-Za-z0-9_$]+)\[(\d+)\]!==([A-Za-z0-9_$]+)\.driverKind([^\n]{0,220}?driverKind:)([A-Za-z0-9_$]+)\.driverKind(,displayName:[A-Za-z0-9_$]+\.providerDisplayName[^\n]{0,450}?)([A-Za-z0-9_$]+)\[(\d+)\]=([A-Za-z0-9_$]+)\.driverKind",
    )
    .map_err(|e| e.to_string())?;
    let mut matched_row: Option<(usize, usize, String)> = None;
    for caps in row_re.captures_iter(source) {
        if caps[1] == caps[7] && caps[2] == caps[8] && caps[3] == caps[5] && caps[3] == caps[9] {
            if matched_row.is_some() {
                return Err("Expected 1 ModelListRow icon block, found multiple".to_string());
            }
            let full = caps.get(0).unwrap();
            let cache = &caps[1];
            let slot = &caps[2];
            let props = &caps[3];
            let mid = &caps[4];
            let tail = &caps[6];
            let expr = format!("__t3jcodeIconDriver({props}.driverKind,{props}.subProvider)");
            let repl = format!("{cache}[{slot}]!=={expr}{mid}{expr}{tail}{cache}[{slot}]={expr}");
            matched_row = Some((full.start(), full.end(), repl));
        }
    }
    let Some((start, end, repl)) = matched_row else {
        return Err(
            "Could not locate ModelListRow icon block in ProviderModelPicker chunk".to_string(),
        );
    };
    let mut out = String::with_capacity(source.len() + MODEL_ICON_HELPER_JS.len() + 256);
    out.push_str(source);
    out.replace_range(start..end, &repl);

    // 2. Patch the composer trigger button icon (best-effort; row icons still work if trigger shape shifts).
    let sel_re = Regex::new(
        r"([A-Za-z0-9_$]+)=[A-Za-z0-9_$]+\(\{driverKind:([A-Za-z0-9_$]+)\?\.driverKind,model:[A-Za-z0-9_$]+\.model,options:[A-Za-z0-9_$]+\}\)\?\?",
    )
    .map_err(|e| e.to_string())?;
    if let Some(sel_caps) = sel_re.captures(&out) {
        let sel_var = sel_caps[1].to_string();
        let entry_var = sel_caps[2].to_string();
        let trigger_pattern = format!(
            r#"("data-chat-provider-model-picker-icon":!0,className:`contents`,children:\(0,[A-Za-z0-9_$]+\.jsx\)\([A-Za-z0-9_$]+,\{{driverKind:){}\.driverKind(,displayName:{}\.displayName)"#,
            regex::escape(&entry_var),
            regex::escape(&entry_var),
        );
        if let Ok(trigger_re) = Regex::new(&trigger_pattern)
            && let Ok(updated) = replace_unique(&out, "picker_trigger_icon", &trigger_re, |caps| {
                format!(
                    "{}__t3jcodeIconDriver({entry_var}.driverKind,{sel_var}?.subProvider){}",
                    &caps[1], &caps[2]
                )
            })
        {
            out = updated;
        }
    }

    // 3. Hide the muted duplicate `subProvider` label on rows inside grouped sub-provider sections
    //    while keeping `props.subProvider` intact for `__t3jcodeIconDriver` and Search/Favorites.
    let section_call_re = Regex::new(
        r"let ([A-Za-z0-9_$]+)=([A-Za-z0-9_$]+)\.get\([A-Za-z0-9_$]+\);if\(([A-Za-z0-9_$]+)\)\{let [A-Za-z0-9_$]+=[A-Za-z0-9_$]+\.unavailableReason!==void 0;[^\n]{0,1200}?rotate-90[^\n]{0,80}?\}\)\}let ([A-Za-z0-9_$]+)=[A-Za-z0-9_$]+\.get\([A-Za-z0-9_$]+\);if\(!([A-Za-z0-9_$]+)\)return null;[^\n]{0,160}?subProvider:([A-Za-z0-9_$]+)\.subProvider,",
    )
    .map_err(|e| e.to_string())?;
    let row_sp_label_re = Regex::new(
        r#"([A-Za-z0-9_$]+)\[(\d+)\]===([A-Za-z0-9_$]+)\.subProvider\?([A-Za-z0-9_$]+)=([A-Za-z0-9_$]+)\[(\d+)\]:\(([A-Za-z0-9_$]+)=([A-Za-z0-9_$]+)\.subProvider\?(\(0,[A-Za-z0-9_$]+\.jsx\)\(`span`,\{className:`min-w-0 shrink truncate text-xs text-muted-foreground/70`,children:)([A-Za-z0-9_$]+)\.subProvider(\}\)):null,([A-Za-z0-9_$]+)\[(\d+)\]=([A-Za-z0-9_$]+)\.subProvider,([A-Za-z0-9_$]+)\[(\d+)\]=([A-Za-z0-9_$]+)\)"#,
    )
    .map_err(|e| e.to_string())?;
    let matched_call: Option<(usize, usize, String)> = {
        let mut found = None;
        let mut count = 0usize;
        for caps in section_call_re.captures_iter(&out) {
            if caps[1] == caps[3] && caps[4] == caps[5] && caps[4] == caps[6] {
                count += 1;
                if count == 1 {
                    let full = caps.get(0).unwrap();
                    let map_var = &caps[2];
                    let item_var = &caps[4];
                    let needle = format!("subProvider:{item_var}.subProvider,");
                    let replacement = format!(
                        "subProvider:{item_var}.subProvider,__t3jcodeHideSp:{map_var}.size>0,"
                    );
                    found = Some((
                        full.start(),
                        full.end(),
                        full.as_str().replacen(&needle, &replacement, 1),
                    ));
                }
            }
        }
        if count == 1 { found } else { None }
    };
    if let Some((call_start, call_end, call_repl)) = matched_call {
        let mut after_call = out.clone();
        after_call.replace_range(call_start..call_end, &call_repl);
        let mut found_row = None;
        let mut row_count = 0usize;
        for caps in row_sp_label_re.captures_iter(&after_call) {
            if caps[1] == caps[5]
                && caps[1] == caps[12]
                && caps[1] == caps[15]
                && caps[2] == caps[13]
                && caps[6] == caps[16]
                && caps[3] == caps[8]
                && caps[3] == caps[10]
                && caps[3] == caps[14]
                && caps[4] == caps[7]
                && caps[4] == caps[17]
            {
                row_count += 1;
                if row_count == 1 {
                    let full = caps.get(0).unwrap();
                    let cache = &caps[1];
                    let slot_in = &caps[2];
                    let props = &caps[3];
                    let out_var = &caps[4];
                    let slot_out = &caps[6];
                    let span_pre = &caps[9];
                    let span_post = &caps[11];
                    let expr = format!("({props}.__t3jcodeHideSp?``:{props}.subProvider)");
                    let repl = format!(
                        "{cache}[{slot_in}]==={expr}?{out_var}={cache}[{slot_out}]:({out_var}={expr}?{span_pre}{expr}{span_post}:null,{cache}[{slot_in}]={expr},{cache}[{slot_out}]={out_var})"
                    );
                    found_row = Some((full.start(), full.end(), repl));
                }
            }
        }
        if row_count == 1
            && let Some((row_start, row_end, row_repl)) = found_row
        {
            after_call.replace_range(row_start..row_end, &row_repl);
            out = after_call;
        }
    }

    Ok(format!("{MODEL_ICON_HELPER_JS}{out}"))
}

/// Scans workspace-local skill folders for `cwd` and merges them ahead of global skills.
const WORKSPACE_SKILLS_HELPER_JS: &str = r#"const __t3jcodeMergeWorkspaceSkills=(__global,__cwd)=>{try{const __g=Array.isArray(__global)?__global:[];if(typeof __cwd!==`string`||!__cwd.trim())return __g;const __fs=process.getBuiltinModule?.(`node:fs`),__path=process.getBuiltinModule?.(`node:path`);if(!__fs||!__path)return __g;const __dirs=[[`.jcode`,`skills`],[`.agents`,`skills`],[`.claude`,`skills`],[`.claude`,`commands`],[`.codex`,`skills`],[`.gemini`,`skills`],[`.cursor`,`skills`],[`.opencode`,`skills`]];const __seen=new Set(),__out=[];const __fm=(__txt)=>{const __m=/^---\r?\n([\s\S]*?)\r?\n---/.exec(__txt);if(!__m)return{};let __n=``,__d=``;for(const __ln of __m[1].split(/\r?\n/)){const __i=__ln.indexOf(`:`);if(__i<=0)continue;const __k=__ln.slice(0,__i).trim().toLowerCase(),__v=__ln.slice(__i+1).trim().replace(/^["']|["']$/g,``);if(__k===`name`&&__v)__n=__v;else if(__k===`description`&&__v)__d=__v;}return{name:__n,description:__d}};for(const __parts of __dirs){const __root=__path.join(__cwd,...__parts);let __ents;try{__ents=__fs.readdirSync(__root,{withFileTypes:!0})}catch{continue}for(const __ent of __ents){let __file=``,__fallback=``;if(__ent.isDirectory()||__ent.isSymbolicLink()){const __cand=__path.join(__root,__ent.name,`SKILL.md`);try{if(__fs.statSync(__cand).isFile()){__file=__cand;__fallback=__ent.name}}catch{}}else if(__ent.isFile()&&/\.md$/i.test(__ent.name)&&!/^(?:readme|skill)\.md$/i.test(__ent.name)){__file=__path.join(__root,__ent.name);__fallback=__ent.name.replace(/\.md$/i,``)}if(!__file)continue;let __raw=``;try{__raw=__fs.readFileSync(__file,`utf8`)}catch{continue}const __meta=__fm(__raw),__name=(__meta.name||__fallback).trim();if(!__name)continue;const __key=__name.toLowerCase();if(__seen.has(__key))continue;__seen.add(__key);__out.push({name:__name,...__meta.description?{description:__meta.description}:{},path:__file,scope:`project`,enabled:!0})}}for(const __s of __g){const __key=String(__s?.name??``).trim().toLowerCase();if(!__key||__seen.has(__key))continue;__seen.add(__key);__out.push(__s)}return __out}catch{return Array.isArray(__global)?__global:[]}};"#;

/// Expands T3 Code's `PortDiscovery` cmdline exclusion regex so `agy acp` internal HTTP/gRPC
/// listeners spawned under `jcode` are not misclassified as agent-launched dev servers.
fn patch_port_discovery_agy_acp(source: &str) -> Option<String> {
    if source.matches(PORT_DISCOVERY_EXCLUDE_NEEDLE).count() != 1 {
        return None;
    }
    Some(source.replacen(
        PORT_DISCOVERY_EXCLUDE_NEEDLE,
        PORT_DISCOVERY_EXCLUDE_PATCHED,
        1,
    ))
}

/// Attaches `snapshotForCwd` to `AcpRegistryDriver`'s returned `ProviderInstance` (gated by
/// `__t3jcodeHasExp(commandArgs)`) so experiment instances get per-project workspace skills.
fn patch_workspace_skills_snapshot(source: &str) -> Option<String> {
    let map_re = Regex::new(
        r"snapshotForCwd:[A-Za-z0-9_$]+=>[A-Za-z0-9_$]+\([A-Za-z0-9_$]+\)\.pipe\(([A-Za-z0-9_$]+)\(restamp\)\)",
    )
    .ok()?;
    let map_fn = map_re.captures(source)?.get(1)?.as_str().to_string();

    let driver_ret_re = Regex::new(
        r"(return\{instanceId:[A-Za-z0-9_$]+,driverKind:[A-Za-z0-9_$]+,continuationIdentity:[A-Za-z0-9_$]+,displayName:[A-Za-z0-9_$]+,accentColor:[A-Za-z0-9_$]+,enabled:[A-Za-z0-9_$]+,auth:[A-Za-z0-9_$]+,snapshot:\{\.\.\.([A-Za-z0-9_$]+),refresh:[^\n]{0,200}?\},)(invalidateCaches:[^\n]{0,400}?textGeneration:yield\*[A-Za-z0-9_$]+\(\{instanceId:[A-Za-z0-9_$]+,settings:([A-Za-z0-9_$]+),)",
    )
    .ok()?;
    replace_unique(source, "acp_snapshot_for_cwd", &driver_ret_re, |caps| {
        let before = &caps[1];
        let snap_var = &caps[2];
        let after = &caps[3];
        let settings_var = &caps[4];
        format!(
            "{before}...({settings_var}.source===`local`&&/^(?:t3code-jcode-acp|jcode-t3-acp)(?:\\.exe)?$/i.test({settings_var}.commandPath.split(/[\\\\/]/).pop()??``)&&__t3jcodeHasExp({settings_var}.commandArgs)?{{snapshotForCwd:__cwd=>{snap_var}.getSnapshot.pipe({map_fn}(__s=>({{...__s,skills:__t3jcodeMergeWorkspaceSkills(__s.skills,__cwd)}})))}}:{{}}),{after}"
        )
    })
    .ok()
}

/// Applies the requested T3 `server.asar` experiment patches atomically with clean upstream backup.
///
/// Always sources the clean JS from `server.asar` when unpatched (refreshing `.t3jcode-bak` whenever
/// T3 updates replaced `server.asar`), or from `.t3jcode-bak` when changing experiment flags or
/// upgrading an older patch format on an already-patched `server.asar`.
pub fn apply_t3_patch(
    override_dir: Option<&str>,
    desired: &EffectiveExperiments,
    dry_run: bool,
) -> Result<T3PatchReport, String> {
    if !desired.needs_asar_patch() {
        return Err("No server.asar experiment flags are enabled".to_string());
    }
    let Some(target) = find_t3_target(override_dir) else {
        return Err("T3 Code installation (server.asar / standalone t3) was not found".to_string());
    };
    if let T3InstallTarget::Sea {
        binary_path,
        backup_path,
        client_assets_dir,
    } = target
    {
        return apply_t3_sea_patch(
            &binary_path,
            &backup_path,
            &client_assets_dir,
            desired,
            dry_run,
        );
    }
    let inspection = inspect_t3_patch(override_dir, desired);
    let Some(asar_path) = inspection.asar_path.clone() else {
        return Err("T3 Code server.asar was not found".to_string());
    };
    if let Some((t3_ver, raw_ver)) = read_t3_version_from_asar(&asar_path) {
        let compat = CompatProfile {
            t3_version: Some(t3_ver),
            t3_version_raw: Some(raw_ver),
            ..CompatProfile::default()
        };
        if compat.t3_patch_strategy() == T3PatchStrategy::Unsupported {
            return Err(format!(
                "T3 Code v{t3_ver} is below minimum supported version {T3CODE_MIN_VERSION}; refusing to patch server.asar"
            ));
        }
    }
    let bak_path = inspection
        .backup_path
        .clone()
        .unwrap_or_else(|| backup_path_for(&asar_path));

    // Decide clean source archive: if current `server.asar` is unpatched (including after a T3 update),
    // treat it as the fresh upstream baseline and refresh `.t3jcode-bak`.
    let current_archive = AsarArchive::open(&asar_path)
        .map_err(|e| format!("Failed to open {}: {e}", asar_path.display()))?;
    let Some((chunk_path, current_text)) = find_runtime_layer_chunk(&current_archive)? else {
        return Err("Could not locate runtimeLayer chunk in T3 server.asar".to_string());
    };

    // Even if marker capabilities match, re-apply from backup when an older patch lacks the
    // non-experiment isolation guard (`__t3jcodeHasExp`), workspace-scoped skills (`__t3jcodeMergeWorkspaceSkills`),
    // or memo-safe model icon helper (`__t3jcodeIconDriver`).
    if matches!(inspection.state, T3PatchState::Patched(_)) {
        let needs_exp_gate = (desired.subagents || desired.mcp_exposure)
            && !current_text.contains("__t3jcodeHasExp");
        let needs_ws_skills = current_text.contains("restamp")
            && !current_text.contains("__t3jcodeMergeWorkspaceSkills");
        let needs_port_discovery = current_text.contains(PORT_DISCOVERY_EXCLUDE_NEEDLE);
        let needs_subprovider_live_fix = desired.sub_providers
            && (current_text.contains("description:null}))")
                || has_unpatched_accepted_fallback(&current_text)
                || has_unpatched_probe_result(&current_text));
        let needs_icon_upgrade = desired.sub_providers
            && find_model_picker_chunk(&current_archive).is_some_and(|(_, text)| {
                !text.contains("__t3jcodeIconDriver")
                    || !text.contains("?`opencode`:")
                    || (text.contains("text-muted-foreground/70")
                        && !text.contains("__t3jcodeHideSp"))
            });
        let needs_account_scope_upgrade = (desired.quota || desired.sub_providers)
            && find_chat_view_chunk(&current_archive).is_some_and(|(_, text)| {
                !text.contains("__t3jcodeFilterModels") || !text.contains("__t3jcodePickFallback")
            });
        let needs_usage_sources_upgrade = desired.quota
            && current_text.contains("UsageLimitSources.publish")
            && !current_text.contains("__t3jcodeAttachUsageSources");
        let needs_usage_pool_upgrade = desired.quota
            && find_usage_limits_chunk(&current_archive)
                .is_some_and(|(_, text)| !text.contains("__t3jcodeScopeUsageAccounts"));
        if !needs_exp_gate
            && !needs_ws_skills
            && !needs_port_discovery
            && !needs_subprovider_live_fix
            && !needs_icon_upgrade
            && !needs_account_scope_upgrade
            && !needs_usage_sources_upgrade
            && !needs_usage_pool_upgrade
        {
            return Ok(inspection);
        }
    }

    let (source_archive, source_text, need_backup_write) = if parse_patch_marker(&current_text)
        .is_none()
    {
        (current_archive, current_text, true)
    } else {
        if !bak_path.is_file() {
            return Err(format!(
                "{} is patched with an older or different capability set and backup {} is missing",
                asar_path.display(),
                bak_path.display()
            ));
        }
        let bak_archive = AsarArchive::open(&bak_path)
            .map_err(|e| format!("Failed to open backup {}: {e}", bak_path.display()))?;
        let Some((_, bak_text)) = find_runtime_layer_chunk(&bak_archive)? else {
            return Err("Backup server.asar is missing runtimeLayer chunk".to_string());
        };
        if parse_patch_marker(&bak_text).is_some() {
            return Err("Backup server.asar is unexpectedly already patched".to_string());
        }
        (bak_archive, bak_text, false)
    };

    let app_paths = AppPaths::from_env();
    let quota_ctx = QuotaPatchContext::from_paths(&app_paths);
    let updates_ctx = ProviderUpdatesPatchContext::from_paths(&app_paths);
    let patched_server_chunks: Vec<(String, String)> = if is_monolithic_runtime_chunk(&source_text)
    {
        let patched_text = patch_runtime_layer_js_with_updates(
            &source_text,
            desired,
            Some(&quota_ctx),
            Some(&updates_ctx),
        )?;
        verify_js_syntax(&patched_text, &chunk_path)?;
        vec![(chunk_path.clone(), patched_text)]
    } else {
        patch_split_asar_chunks(
            &source_archive,
            &chunk_path,
            &source_text,
            desired,
            &quota_ctx,
            &updates_ctx,
        )?
    };
    let desired_caps: Vec<String> = desired
        .active_feature_tags()
        .into_iter()
        .map(str::to_string)
        .collect();

    // Best-effort client-bundle patch for per-model brand icons when `subProviders` is enabled.
    let mut warnings: Vec<String> = Vec::new();
    let client_icon_patch = if desired.sub_providers {
        match find_model_picker_chunk(&source_archive) {
            Some((path, text)) => match patch_model_picker_model_icons(&text)
                .and_then(|patched| verify_js_syntax(&patched, &path).map(|()| patched))
            {
                Ok(patched) => Some((path, patched)),
                Err(err) => {
                    warnings.push(format!("model icons not applied: {err}"));
                    None
                }
            },
            None => {
                warnings.push(
                    "model icons not applied: T3 model picker chunk was not found".to_string(),
                );
                None
            }
        }
    } else {
        None
    };

    let client_account_scope_patch = if desired.quota || desired.sub_providers {
        match find_chat_view_chunk(&source_archive) {
            Some((path, text)) => match patch_chat_view_account_scope(&text)
                .and_then(|patched| verify_js_syntax(&patched, &path).map(|()| patched))
            {
                Ok(patched) => Some((path, patched)),
                Err(err) => {
                    warnings.push(format!("account scope not applied: {err}"));
                    None
                }
            },
            None => None,
        }
    } else {
        None
    };

    let client_usage_pool_patch = if desired.quota {
        match find_usage_limits_chunk(&source_archive) {
            Some((path, text)) => match patch_usage_limits_pooled(&text)
                .and_then(|patched| verify_js_syntax(&patched, &path).map(|()| patched))
            {
                Ok(patched) => Some((path, patched)),
                Err(err) => {
                    warnings.push(format!("usage pool scoping not applied: {err}"));
                    None
                }
            },
            None => None,
        }
    } else {
        None
    };

    if dry_run {
        let has_backup = bak_path.is_file() || need_backup_write;
        return Ok(T3PatchReport {
            asar_path: Some(asar_path),
            backup_path: Some(bak_path),
            chunk_path: Some(chunk_path),
            state: T3PatchState::Patched(desired_caps),
            changed: true,
            has_backup,
            warnings,
        });
    }

    let mut replacements = HashMap::new();
    for (rel_path, text) in patched_server_chunks {
        replacements.insert(rel_path, text.into_bytes());
    }
    if let Some((client_path, client_text)) = client_icon_patch {
        replacements.insert(client_path, client_text.into_bytes());
    }
    if let Some((chat_path, chat_text)) = client_account_scope_patch {
        replacements.insert(chat_path, chat_text.into_bytes());
    }
    if let Some((usage_path, usage_text)) = client_usage_pool_patch {
        replacements.insert(usage_path, usage_text.into_bytes());
    }
    let tmp_asar = asar_path.with_extension("asar.t3jcode-tmp");
    if let Err(err) = source_archive.rewrite_with_replacements(&replacements, &tmp_asar) {
        let _ = fs::remove_file(&tmp_asar);
        return Err(format!("Failed to pack patched server.asar: {err}"));
    }

    if need_backup_write {
        let bak_tmp = bak_path.with_extension("t3jcode-bak.tmp");
        fs::copy(&asar_path, &bak_tmp).map_err(|e| {
            let _ = fs::remove_file(&tmp_asar);
            format!("Failed to create backup {}: {e}", bak_path.display())
        })?;
        replace_file_atomically(&bak_tmp, &bak_path).map_err(|e| {
            let _ = fs::remove_file(&bak_tmp);
            let _ = fs::remove_file(&tmp_asar);
            format!("Failed to finalize backup {}: {e}", bak_path.display())
        })?;
    }

    replace_file_atomically(&tmp_asar, &asar_path).map_err(|e| {
        let _ = fs::remove_file(&tmp_asar);
        if need_backup_write {
            let _ = fs::remove_file(&bak_path);
        }
        format!(
            "Failed to replace {} (close T3 Code and retry): {e}",
            asar_path.display()
        )
    })?;

    Ok(T3PatchReport {
        asar_path: Some(asar_path),
        backup_path: Some(bak_path),
        chunk_path: Some(chunk_path),
        state: T3PatchState::Patched(desired_caps),
        changed: true,
        has_backup: true,
        warnings,
    })
}

/// Applies exact-size in-place SEA asset patches to a standalone T3 Code `t3` binary and its
/// sibling unpacked `client/assets/ProviderModelPicker-*.js`.
fn apply_t3_sea_patch(
    binary_path: &Path,
    bak_path: &Path,
    client_assets_dir: &Path,
    desired: &EffectiveExperiments,
    dry_run: bool,
) -> Result<T3PatchReport, String> {
    if let Some(raw_ver) = binary_path
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        && let Some(t3_ver) = SemVer::parse(raw_ver)
        && !t3_ver.is_placeholder()
    {
        let compat = CompatProfile {
            t3_version: Some(t3_ver),
            t3_version_raw: Some(raw_ver.to_string()),
            ..CompatProfile::default()
        };
        if compat.t3_patch_strategy() == T3PatchStrategy::Unsupported {
            return Err(format!(
                "T3 Code v{t3_ver} is below minimum supported version {T3CODE_MIN_VERSION}; refusing to patch standalone binary"
            ));
        }
    }
    let archive = SeaArchive::open(binary_path).map_err(|e| {
        format!(
            "Failed to open standalone T3 binary {}: {e}",
            binary_path.display()
        )
    })?;
    let Some((chunk_path, span, current_text)) = find_sea_runtime_layer_chunk(&archive)? else {
        return Err("Could not locate runtimeLayer chunk in standalone T3 binary".to_string());
    };

    let desired_caps: Vec<String> = desired
        .active_feature_tags()
        .into_iter()
        .map(str::to_string)
        .collect();
    let current_state = classify_patch_state(&current_text, &desired_caps);

    if matches!(current_state, T3PatchState::Patched(_)) {
        let needs_exp_gate = (desired.subagents || desired.mcp_exposure)
            && !current_text.contains("__t3jcodeHasExp");
        let needs_ws_skills = current_text.contains("restamp")
            && !current_text.contains("__t3jcodeMergeWorkspaceSkills");
        let needs_port_discovery = current_text.contains(PORT_DISCOVERY_EXCLUDE_NEEDLE);
        let needs_subprovider_live_fix = desired.sub_providers
            && (current_text.contains("description:null}))")
                || has_unpatched_accepted_fallback(&current_text)
                || has_unpatched_probe_result(&current_text));
        let needs_icon_upgrade = desired.sub_providers
            && find_disk_model_picker_chunk(client_assets_dir).is_some_and(|(_, text)| {
                !text.contains("__t3jcodeIconDriver")
                    || !text.contains("?`opencode`:")
                    || (text.contains("text-muted-foreground/70")
                        && !text.contains("__t3jcodeHideSp"))
            });
        let needs_account_scope_upgrade = (desired.quota || desired.sub_providers)
            && find_disk_chat_view_chunk(client_assets_dir).is_some_and(|(_, text)| {
                !text.contains("__t3jcodeFilterModels") || !text.contains("__t3jcodePickFallback")
            });
        let needs_usage_sources_upgrade = desired.quota
            && current_text.contains("UsageLimitSources.publish")
            && !current_text.contains("__t3jcodeAttachUsageSources");
        let needs_usage_pool_upgrade = desired.quota
            && find_disk_usage_limits_chunk(client_assets_dir)
                .is_some_and(|(_, text)| !text.contains("__t3jcodeScopeUsageAccounts"));
        if !needs_exp_gate
            && !needs_ws_skills
            && !needs_port_discovery
            && !needs_subprovider_live_fix
            && !needs_icon_upgrade
            && !needs_account_scope_upgrade
            && !needs_usage_sources_upgrade
            && !needs_usage_pool_upgrade
        {
            return Ok(T3PatchReport {
                asar_path: Some(binary_path.to_path_buf()),
                backup_path: Some(bak_path.to_path_buf()),
                chunk_path: Some(chunk_path),
                state: current_state,
                changed: false,
                has_backup: bak_path.is_file(),
                warnings: Vec::new(),
            });
        }
    }

    let (source_text, need_backup_write) = if parse_patch_marker(&current_text).is_none() {
        (current_text, true)
    } else {
        if !bak_path.is_file() {
            return Err(format!(
                "{} is patched with an older or different capability set and backup {} is missing",
                binary_path.display(),
                bak_path.display()
            ));
        }
        let bak_text = fs::read_to_string(bak_path)
            .map_err(|e| format!("Failed to read SEA backup {}: {e}", bak_path.display()))?;
        if parse_patch_marker(&bak_text).is_some() {
            return Err("Backup runtimeLayer chunk is unexpectedly already patched".to_string());
        }
        (bak_text, false)
    };

    let slot_len = usize::try_from(span.len)
        .map_err(|_| "SEA runtimeLayer asset length overflows usize".to_string())?;
    let app_paths = AppPaths::from_env();
    let quota_ctx = QuotaPatchContext::from_paths(&app_paths);
    let updates_ctx = ProviderUpdatesPatchContext::from_paths(&app_paths);
    let patched_text = patch_runtime_layer_js_with_updates(
        &source_text,
        desired,
        Some(&quota_ctx),
        Some(&updates_ctx),
    )?;
    let fitted_bytes = fit_exact_byte_len(&patched_text, slot_len)?;
    let fitted_str = std::str::from_utf8(&fitted_bytes)
        .map_err(|e| format!("Fitted SEA {chunk_path} is not valid UTF-8: {e}"))?;
    verify_js_syntax(fitted_str, &chunk_path)?;

    let mut warnings: Vec<String> = Vec::new();
    let client_icon_patch = if desired.sub_providers {
        match find_disk_model_picker_chunk(client_assets_dir) {
            Some((path, text)) => match patch_model_picker_model_icons(&text).and_then(|patched| {
                verify_js_syntax(&patched, &path.display().to_string()).map(|()| patched)
            }) {
                Ok(patched) => Some((path, text, patched)),
                Err(err) => {
                    warnings.push(format!("model icons not applied: {err}"));
                    None
                }
            },
            None => {
                warnings.push(
                    "model icons not applied: T3 model picker chunk was not found".to_string(),
                );
                None
            }
        }
    } else {
        None
    };

    let client_account_scope_patch = if desired.quota || desired.sub_providers {
        match find_disk_chat_view_chunk(client_assets_dir) {
            Some((path, text)) => match patch_chat_view_account_scope(&text).and_then(|patched| {
                verify_js_syntax(&patched, &path.display().to_string()).map(|()| patched)
            }) {
                Ok(patched) => Some((path, text, patched)),
                Err(err) => {
                    warnings.push(format!("account scope not applied: {err}"));
                    None
                }
            },
            None => None,
        }
    } else {
        None
    };

    let client_usage_pool_patch = if desired.quota {
        match find_disk_usage_limits_chunk(client_assets_dir) {
            Some((path, text)) => match patch_usage_limits_pooled(&text).and_then(|patched| {
                verify_js_syntax(&patched, &path.display().to_string()).map(|()| patched)
            }) {
                Ok(patched) => Some((path, text, patched)),
                Err(err) => {
                    warnings.push(format!("usage pool scoping not applied: {err}"));
                    None
                }
            },
            None => None,
        }
    } else {
        None
    };

    if dry_run {
        return Ok(T3PatchReport {
            asar_path: Some(binary_path.to_path_buf()),
            backup_path: Some(bak_path.to_path_buf()),
            chunk_path: Some(chunk_path),
            state: T3PatchState::Patched(desired_caps),
            changed: true,
            has_backup: bak_path.is_file() || need_backup_write,
            warnings,
        });
    }

    if need_backup_write {
        let bak_tmp = bak_path.with_extension("t3jcode-bak.tmp");
        fs::write(&bak_tmp, source_text.as_bytes())
            .map_err(|e| format!("Failed to stage SEA backup {}: {e}", bak_path.display()))?;
        replace_file_atomically(&bak_tmp, bak_path).map_err(|e| {
            let _ = fs::remove_file(&bak_tmp);
            format!("Failed to finalize SEA backup {}: {e}", bak_path.display())
        })?;
    }

    if let Err(err) = rewrite_sea_asset_atomically(binary_path, span.offset, &fitted_bytes) {
        if need_backup_write {
            let _ = fs::remove_file(bak_path);
        }
        return Err(err);
    }

    if let Some((picker_path, orig_picker, patched_picker)) = client_icon_patch
        && patched_picker != orig_picker
    {
        let picker_bak = backup_path_for(&picker_path);
        if !orig_picker.contains("__t3jcodeIconDriver") && !picker_bak.is_file() {
            let _ = fs::write(&picker_bak, orig_picker.as_bytes());
        }
        let picker_tmp = picker_path.with_extension("js.t3jcode-tmp");
        if fs::write(&picker_tmp, patched_picker.as_bytes()).is_ok()
            && let Err(err) = replace_file_atomically(&picker_tmp, &picker_path)
        {
            let _ = fs::remove_file(&picker_tmp);
            warnings.push(format!("model icons not applied: {err}"));
        }
    }

    if let Some((chat_path, orig_chat, patched_chat)) = client_account_scope_patch
        && patched_chat != orig_chat
    {
        let chat_bak = backup_path_for(&chat_path);
        if !orig_chat.contains("__t3jcodeFilterModels") && !chat_bak.is_file() {
            let _ = fs::write(&chat_bak, orig_chat.as_bytes());
        }
        let chat_tmp = chat_path.with_extension("js.t3jcode-tmp");
        if fs::write(&chat_tmp, patched_chat.as_bytes()).is_ok()
            && let Err(err) = replace_file_atomically(&chat_tmp, &chat_path)
        {
            let _ = fs::remove_file(&chat_tmp);
            warnings.push(format!("account scope not applied: {err}"));
        }
    }

    if let Some((usage_path, orig_usage, patched_usage)) = client_usage_pool_patch
        && patched_usage != orig_usage
    {
        let usage_bak = backup_path_for(&usage_path);
        if !orig_usage.contains("__t3jcodeScopeUsageAccounts") && !usage_bak.is_file() {
            let _ = fs::write(&usage_bak, orig_usage.as_bytes());
        }
        let usage_tmp = usage_path.with_extension("js.t3jcode-tmp");
        if fs::write(&usage_tmp, patched_usage.as_bytes()).is_ok()
            && let Err(err) = replace_file_atomically(&usage_tmp, &usage_path)
        {
            let _ = fs::remove_file(&usage_tmp);
            warnings.push(format!("usage pool scoping not applied: {err}"));
        }
    }

    Ok(T3PatchReport {
        asar_path: Some(binary_path.to_path_buf()),
        backup_path: Some(bak_path.to_path_buf()),
        chunk_path: Some(chunk_path),
        state: T3PatchState::Patched(desired_caps),
        changed: true,
        has_backup: true,
        warnings,
    })
}

/// Copies `binary_path` to a sibling temp file, writes `payload` at `offset`, preserves permissions,
/// and atomically replaces `binary_path` (avoiding Linux `ETXTBSY` on a running executable).
fn rewrite_sea_asset_atomically(
    binary_path: &Path,
    offset: u64,
    payload: &[u8],
) -> Result<(), String> {
    let orig_perms = fs::metadata(binary_path)
        .map(|m| m.permissions())
        .map_err(|e| format!("Failed to stat {}: {e}", binary_path.display()))?;
    let tmp_name = format!(
        "{}.t3jcode-tmp",
        binary_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("t3")
    );
    let tmp_path = binary_path.with_file_name(tmp_name);
    fs::copy(binary_path, &tmp_path)
        .map_err(|e| format!("Failed to copy {} for patching: {e}", binary_path.display()))?;
    let write_res = (|| -> std::io::Result<()> {
        let mut f = OpenOptions::new().read(true).write(true).open(&tmp_path)?;
        f.seek(SeekFrom::Start(offset))?;
        f.write_all(payload)?;
        f.flush()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!(
            "Failed to patch SEA payload in {}: {err}",
            binary_path.display()
        ));
    }
    let _ = fs::set_permissions(&tmp_path, orig_perms);
    replace_file_atomically(&tmp_path, binary_path).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        format!(
            "Failed to replace {} (close T3 Code and retry): {e}",
            binary_path.display()
        )
    })
}

/// Restores a standalone T3 Code Node SEA binary and its sibling `ProviderModelPicker-*.js` from backup.
fn revert_t3_sea_patch(
    binary_path: &Path,
    bak_path: &Path,
    client_assets_dir: &Path,
    dry_run: bool,
) -> Result<T3PatchReport, String> {
    let archive = SeaArchive::open(binary_path).map_err(|e| {
        format!(
            "Failed to open standalone T3 binary {}: {e}",
            binary_path.display()
        )
    })?;
    let Some((chunk_path, span, current_text)) = find_sea_runtime_layer_chunk(&archive)? else {
        return Ok(T3PatchReport {
            asar_path: Some(binary_path.to_path_buf()),
            backup_path: Some(bak_path.to_path_buf()),
            chunk_path: None,
            state: T3PatchState::Unpatched,
            changed: false,
            has_backup: bak_path.is_file(),
            warnings: Vec::new(),
        });
    };
    let state = classify_patch_state(&current_text, &[]);

    if !bak_path.is_file() {
        return Ok(T3PatchReport {
            asar_path: Some(binary_path.to_path_buf()),
            backup_path: Some(bak_path.to_path_buf()),
            chunk_path: Some(chunk_path),
            state,
            changed: false,
            has_backup: false,
            warnings: Vec::new(),
        });
    }

    if matches!(state, T3PatchState::Unpatched) {
        if !dry_run {
            let _ = fs::remove_file(bak_path);
        }
        return Ok(T3PatchReport {
            asar_path: Some(binary_path.to_path_buf()),
            backup_path: Some(bak_path.to_path_buf()),
            chunk_path: Some(chunk_path),
            state: T3PatchState::Unpatched,
            changed: false,
            has_backup: dry_run,
            warnings: vec![
                "standalone t3 binary is already unpatched (likely updated by T3 Code); skipped stale backup restore".to_string(),
            ],
        });
    }

    if dry_run {
        return Ok(T3PatchReport {
            asar_path: Some(binary_path.to_path_buf()),
            backup_path: Some(bak_path.to_path_buf()),
            chunk_path: Some(chunk_path),
            state: T3PatchState::Unpatched,
            changed: true,
            has_backup: true,
            warnings: Vec::new(),
        });
    }

    let orig_bytes = fs::read(bak_path)
        .map_err(|e| format!("Failed to read SEA backup {}: {e}", bak_path.display()))?;
    if orig_bytes.len() as u64 != span.len {
        return Err(format!(
            "SEA backup {} length ({}) does not match current runtimeLayer slot ({})",
            bak_path.display(),
            orig_bytes.len(),
            span.len
        ));
    }
    rewrite_sea_asset_atomically(binary_path, span.offset, &orig_bytes)?;
    let _ = fs::remove_file(bak_path);

    if let Some((picker_path, _)) = find_disk_model_picker_chunk(client_assets_dir) {
        let picker_bak = backup_path_for(&picker_path);
        if picker_bak.is_file() {
            let picker_tmp = picker_path.with_extension("js.t3jcode-restore");
            if fs::copy(&picker_bak, &picker_tmp).is_ok()
                && replace_file_atomically(&picker_tmp, &picker_path).is_ok()
            {
                let _ = fs::remove_file(&picker_bak);
            } else {
                let _ = fs::remove_file(&picker_tmp);
            }
        }
    }

    if let Some((chat_path, _)) = find_disk_chat_view_chunk(client_assets_dir) {
        let chat_bak = backup_path_for(&chat_path);
        if chat_bak.is_file() {
            let chat_tmp = chat_path.with_extension("js.t3jcode-restore");
            if fs::copy(&chat_bak, &chat_tmp).is_ok()
                && replace_file_atomically(&chat_tmp, &chat_path).is_ok()
            {
                let _ = fs::remove_file(&chat_bak);
            } else {
                let _ = fs::remove_file(&chat_tmp);
            }
        }
    }

    if let Some((usage_path, _)) = find_disk_usage_limits_chunk(client_assets_dir) {
        let usage_bak = backup_path_for(&usage_path);
        if usage_bak.is_file() {
            let usage_tmp = usage_path.with_extension("js.t3jcode-restore");
            if fs::copy(&usage_bak, &usage_tmp).is_ok()
                && replace_file_atomically(&usage_tmp, &usage_path).is_ok()
            {
                let _ = fs::remove_file(&usage_bak);
            } else {
                let _ = fs::remove_file(&usage_tmp);
            }
        }
    }

    Ok(T3PatchReport {
        asar_path: Some(binary_path.to_path_buf()),
        backup_path: Some(bak_path.to_path_buf()),
        chunk_path: Some(chunk_path),
        state: T3PatchState::Unpatched,
        changed: true,
        has_backup: false,
        warnings: Vec::new(),
    })
}

/// Restores `server.asar` or standalone Node SEA `t3` from its `.t3jcode-bak` backup if present.
pub fn revert_t3_patch(override_dir: Option<&str>, dry_run: bool) -> Result<T3PatchReport, String> {
    if let Some(T3InstallTarget::Sea {
        binary_path,
        backup_path,
        client_assets_dir,
    }) = find_t3_target(override_dir)
    {
        return revert_t3_sea_patch(&binary_path, &backup_path, &client_assets_dir, dry_run);
    }
    let inspection = inspect_t3_patch(override_dir, &EffectiveExperiments::default());
    let Some(asar_path) = inspection.asar_path.clone() else {
        return Ok(inspection);
    };
    let bak_path = inspection
        .backup_path
        .clone()
        .unwrap_or_else(|| backup_path_for(&asar_path));
    if !bak_path.is_file() {
        return Ok(T3PatchReport {
            asar_path: Some(asar_path),
            backup_path: Some(bak_path),
            chunk_path: inspection.chunk_path,
            state: inspection.state,
            changed: false,
            has_backup: false,
            warnings: Vec::new(),
        });
    }

    // Never overwrite a clean upstream `server.asar` (e.g. after a T3 update) with an older backup.
    if matches!(inspection.state, T3PatchState::Unpatched) {
        if !dry_run {
            let _ = fs::remove_file(&bak_path);
        }
        return Ok(T3PatchReport {
            asar_path: Some(asar_path),
            backup_path: Some(bak_path),
            chunk_path: inspection.chunk_path,
            state: T3PatchState::Unpatched,
            changed: false,
            has_backup: dry_run,
            warnings: vec![
                "server.asar is already unpatched (likely updated by T3 Code); skipped stale backup restore".to_string(),
            ],
        });
    }

    if dry_run {
        return Ok(T3PatchReport {
            asar_path: Some(asar_path),
            backup_path: Some(bak_path),
            chunk_path: inspection.chunk_path,
            state: T3PatchState::Unpatched,
            changed: true,
            has_backup: true,
            warnings: Vec::new(),
        });
    }

    let tmp_restore = asar_path.with_extension("asar.t3jcode-restore");
    fs::copy(&bak_path, &tmp_restore)
        .map_err(|e| format!("Failed to stage restore from {}: {e}", bak_path.display()))?;
    replace_file_atomically(&tmp_restore, &asar_path).map_err(|e| {
        let _ = fs::remove_file(&tmp_restore);
        format!(
            "Failed to restore {} (close T3 Code and retry): {e}",
            asar_path.display()
        )
    })?;
    let _ = fs::remove_file(&bak_path);

    Ok(T3PatchReport {
        asar_path: Some(asar_path),
        backup_path: Some(bak_path),
        chunk_path: inspection.chunk_path,
        state: T3PatchState::Unpatched,
        changed: true,
        has_backup: false,
        warnings: Vec::new(),
    })
}

/// Best-effort ESM syntax check via `node --input-type=module --check` on stdin.
///
/// Skips silently when `node` is unavailable (or too old for `--input-type=module`) so desktop-only
/// hosts without Node on `PATH` still work; fails closed whenever `node` reports a syntax error.
fn verify_js_syntax(source: &str, label: &str) -> Result<(), String> {
    let mut cmd = std::process::Command::new("node");
    cmd.args(["--input-type=module", "--check"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(_) => return Ok(()),
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(source.as_bytes());
    }
    let Ok(output) = child.wait_with_output() else {
        return Ok(());
    };
    if output.status.success() || output.status.code() == Some(9) {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let summary = stderr
        .lines()
        .find(|line| line.contains("SyntaxError"))
        .or_else(|| stderr.lines().find(|line| !line.trim().is_empty()))
        .unwrap_or("JS syntax error")
        .trim();
    Err(format!("Patched {label} failed JS syntax check: {summary}"))
}

/// Replaces `dst` with `src` atomically, handling Windows existing-target semantics.
fn replace_file_atomically(src: &Path, dst: &Path) -> std::io::Result<()> {
    if fs::rename(src, dst).is_ok() {
        return Ok(());
    }
    let old = dst.with_extension("asar.t3jcode-old");
    let _ = fs::remove_file(&old);
    if dst.exists() {
        fs::rename(dst, &old)?;
    }
    match fs::rename(src, dst) {
        Ok(()) => {
            let _ = fs::remove_file(&old);
            Ok(())
        }
        Err(err) => {
            let _ = fs::rename(&old, dst);
            Err(err)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sea_patch_rejects_below_minimum_version() {
        let mut desired = EffectiveExperiments::default();
        desired.set_all(true);
        let err = apply_t3_sea_patch(
            Path::new("/tmp/runtime/versions/0.1.13/t3"),
            Path::new("/tmp/runtime/versions/0.1.13/t3.runtimeLayer.t3jcode-bak"),
            Path::new("/tmp/runtime/versions/0.1.13/client/assets"),
            &desired,
            true,
        )
        .unwrap_err();
        assert!(
            err.contains("below minimum supported version"),
            "got: {err}"
        );
    }

    #[test]
    fn port_discovery_patch_expands_remote_debugging_regex_once() {
        let src = r#"const B7=/(?:^|[\s\0])--remote-debugging-port=/;"#;
        let patched = patch_port_discovery_agy_acp(src).expect("should patch unique regex");
        assert!(patched.contains(PORT_DISCOVERY_EXCLUDE_PATCHED));
        assert!(!patched.contains(PORT_DISCOVERY_EXCLUDE_NEEDLE));
        assert!(
            patch_port_discovery_agy_acp(&patched).is_none(),
            "re-patching must be a no-op"
        );
    }

    #[test]
    fn chat_view_account_scope_patch_is_idempotent_and_rewires_memo() {
        let sample = concat!(
            "let Zi=ii.promptEffort,$i=ii.modelOptionsForDispatch,ea;",
            "let ta=ea,na=ni,ra,ia;",
            "if(t[169]!==Kr){ra=new Map;for(let e of Kr)ra.set(e.instanceId,oi(fe,e,e.instanceId===Zr?na:null));",
            "ia=(ra.get(Zr)??[]).some(e=>e.slug===na)?na:at(na,$r)??na,t[169]=Kr,t[174]=ra,t[175]=ia}",
            "else ra=t[174],ia=t[175];",
            "let ac=ec?.instanceId??null,lc=[Os?yt:null,Lr?.modelSelection].find(e=>e?.instanceId===ac)?.model??null;",
            "let p=O7({environmentId:i,threadKey:T,panelKey:$c,providerInstanceId:ac,model:lc,providerDriver:cc?.driver??null,providers:Ds,sources:Cs?.usageLimitSources??EP});",
            "if(t[817]!==Ds){x({usage:{providerInstanceId:ac,model:lc,providers:Ds,sources:Cs?.usageLimitSources??EP,contextWindow:jl}});t[817]=Ds}"
        );
        let patched = patch_chat_view_account_scope(sample).expect("should patch ChatView sample");
        assert!(patched.contains("const __t3jcodePickFallback="));
        assert!(patched.contains("selModel:__selModel"));
        assert!(patched.contains("__t3jcodeFilterModels(ra,Kr,Zr,$i,null,na,null);"));
        assert!(patched.contains("__t3jcodeUp=__t3jcodeScopeProvidersQuota(Ds,ac,"));
        assert!(patched.contains("providerDriver:cc?.driver??null,providers:__t3jcodeUp,sources:"));
        assert!(patched.contains("t[817]!==__t3jcodeUp"));
        assert!(
            patched
                .contains("usage:{providerInstanceId:ac,model:lc,providers:__t3jcodeUp,sources:")
        );
        assert!(patched.contains("t[817]=__t3jcodeUp"));
        verify_js_syntax(&patched, "chat_view_account_scope.js")
            .expect("patched ChatView sample must be valid JS");
        let again = patch_chat_view_account_scope(&patched).expect("re-patch should be idempotent");
        assert_eq!(patched, again);
    }

    #[test]
    fn chat_view_account_scope_patch_supports_keep_hidden_selection_option() {
        let sample = concat!(
            "let Bi=Xr.promptEffort,Vi=Xr.modelOptionsForDispatch,Hi;",
            "let Ui=Hi,Wi=Yr,Gi,qi;",
            "if(t[174]!==zr||t[175]!==Gr||t[176]!==Wi||t[177]!==Kr||t[178]!==fe){",
            "Gi=new Map;for(let e of zr)Gi.set(e.instanceId,mc(fe,e,e.instanceId===Gr?Wi:null,{keepHiddenSelection:!0}));",
            "qi=(Gi.get(Gr)??[]).some(e=>e.slug===Wi)?Wi:K(Wi,Kr)??Wi,t[174]=zr,t[175]=Gr,t[176]=Wi,t[177]=Kr,t[178]=fe,t[179]=Gi,t[180]=qi}",
            "else Gi=t[179],qi=t[180];",
            "let hc=ec?.instanceId??null,_c=[Os?yt:null,Lr?.modelSelection].find(e=>e?.instanceId===hc)?.model??null;",
            "let p=O7({environmentId:i,threadKey:T,panelKey:$c,providerInstanceId:hc,model:_c,providerDriver:cc?.driver??null,providers:Is,sources:Ns?.usageLimitSources??IF});",
            "if(t[817]!==Is){x({usage:{providerInstanceId:hc,model:_c,providers:Is,sources:Ns?.usageLimitSources??IF,contextWindow:Sl}});t[817]=Is}"
        );
        let patched = patch_chat_view_account_scope(sample)
            .expect("should patch 0.1.16-nightly ChatView sample");
        assert!(patched.contains("__t3jcodeFilterModels(Gi,zr,Gr,Vi,null,Wi,null);"));
        assert!(patched.contains("__t3jcodeUp=__t3jcodeScopeProvidersQuota(Is,hc,"));
        verify_js_syntax(&patched, "chat_view_account_scope_nightly.js")
            .expect("patched nightly ChatView sample must be valid JS");
    }

    #[test]
    fn probe_result_subprovider_patch_preserves_models_and_is_idempotent() {
        let sample = "function acpRegistryProbeResult(e,t,n=null,r,i){let a=i??normalizeAcpRegistryLiveConfiguration(t.sessionSetupResult.configOptions??[],parseSessionModeState(t.sessionSetupResult),t.sessionSetupResult.models);return br.make({instanceId:e,ready:!0,icon:n,sessionManagement:{canList:!0,canConfigureProviders:!1},...a})}";
        assert!(has_unpatched_probe_result(sample));
        let patched =
            patch_probe_result_subprovider(sample).expect("should patch acpRegistryProbeResult");
        assert!(patched.contains("return {...br.make({instanceId:e,ready:!0,icon:n,sessionManagement:{canList:!0,canConfigureProviders:!1},...a}),models:a.models}}"));
        assert!(!has_unpatched_probe_result(&patched));
        assert!(patch_probe_result_subprovider(&patched).is_none());
        verify_js_syntax(&patched, "probe_result_subprovider.mjs")
            .expect("patched acpRegistryProbeResult must be valid JS");
    }

    #[test]
    fn usage_limits_pooled_patch_is_idempotent() {
        let sample = "function yt(e){let e=A(E(n),r),g=k(n);return `No provider on the selected environments reports subscription limits.`;}";
        let patched = patch_usage_limits_pooled(sample).expect("should patch UsageLimitsPooled");
        assert!(patched.contains("const __t3jcodeScopeUsageAccounts="));
        assert!(patched.contains("let e=A(__t3jcodeScopeUsageAccounts(E(n)),r),"));
        let again = patch_usage_limits_pooled(&patched).expect("re-patch should be idempotent");
        assert_eq!(patched, again);
    }

    #[test]
    fn utf8_char_boundary_helpers_and_usage_limits_chunk_discovery_work() {
        use std::time::{SystemTime, UNIX_EPOCH};
        let sample = format!(
            "{}function yt(e){{let e=A(E(n),r),g=k(n);return `No provider on the selected environments reports subscription limits. usageLimitSources`;}}",
            "·—…ไทย".repeat(80)
        );
        // Must not panic when saturating_sub(600) lands inside a multi-byte UTF-8 character.
        let patched = patch_usage_limits_pooled(&sample)
            .expect("UsageLimitsPooled patch should handle multibyte UTF-8");
        assert!(patched.contains("__t3jcodeScopeUsageAccounts"));

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let asar_path = std::env::temp_dir().join(format!(
            "t3j-usage-chunk-{}-{nanos}.asar",
            std::process::id()
        ));
        crate::core::asar::write_minimal_asar(
            &[(
                "apps/server/dist/client/assets/UsageAccessDialog-test.js",
                sample.as_bytes(),
                false,
            )],
            &asar_path,
        )
        .expect("write test asar");
        let archive = AsarArchive::open(&asar_path).expect("open test asar");
        let found = find_usage_limits_chunk(&archive);
        assert!(
            found.is_some(),
            "find_usage_limits_chunk must locate apps/server/dist/client/assets/UsageAccessDialog-*.js"
        );
        let _ = fs::remove_file(&asar_path);
    }

    #[test]
    fn quota_patch_context_activates_for_individual_experiments() {
        use std::time::{SystemTime, UNIX_EPOCH};
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let tmp =
            std::env::temp_dir().join(format!("t3j-quota-ctx-{}-{nanos}", std::process::id()));
        let jcode_dir = tmp.join(".jcode");
        let t3_dir = tmp.join(".t3");
        fs::create_dir_all(&jcode_dir).unwrap();
        fs::create_dir_all(t3_dir.join("userdata")).unwrap();
        fs::write(
            jcode_dir.join("acp-config.json"),
            r#"{"experiments":{"enabled":false,"quota":true,"subagents":false,"limits":false,"subProviders":false,"mcp":false,"providerUpdates":false,"autoPatch":false}}"#,
        )
        .unwrap();
        fs::write(
            t3_dir.join("userdata").join("settings.json"),
            r#"{"providerInstances":{"jcode":{"config":{"commandPath":"t3code-jcode-acp","commandArgs":[]}}}}"#,
        )
        .unwrap();

        let mut paths = AppPaths::from_env();
        paths.home_dir = tmp.clone();
        paths.jcode_dir = jcode_dir;
        paths.t3_dir = t3_dir;
        let ctx = QuotaPatchContext::from_paths(&paths);
        assert!(ctx.global_enabled);
        assert_eq!(ctx.instance_ids, vec!["jcode".to_string()]);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn verify_js_syntax_accepts_valid_esm_and_rejects_broken_js() {
        verify_js_syntax("#!/usr/bin/env node\nexport const ok = 1;\n", "valid.mjs")
            .expect("valid ESM should pass");
        if std::process::Command::new("node")
            .arg("--version")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
        {
            let err = verify_js_syntax("export const broken = (;\n", "broken.mjs")
                .expect_err("broken JS should fail syntax check when node is installed");
            assert!(err.contains("SyntaxError"), "got: {err}");
        }
    }
}

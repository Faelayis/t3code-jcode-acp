//! T3 Code version tiers, host installation version probing, and `server.asar` patch strategy.

use super::{SemVer, T3CODE_MIN_VERSION};
use crate::core::asar::AsarArchive;
use crate::core::paths::non_empty_env;
use serde_json::Value;
use std::fs;
use std::path::Path;

/// Coarse T3 Code version tier for version-gated logic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum T3VersionTier {
    /// `< 0.1.14` (unsupported).
    LegacyUnsupported,
    /// `0.1.14` (minimum supported baseline).
    V0_1_14,
    /// `0.1.15` (latest verified stable release).
    V0_1_15,
    /// `>= 0.1.16` (nightly / `main`).
    V0_1_16Plus,
    /// Unknown version (falls back to safe `0.1.14` baseline + runtime capability checks).
    Unknown,
}

/// Strategy used by `t3_patch` when patching T3 Code's `server.asar` or SEA bundle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum T3PatchStrategy {
    /// T3 Code `< 0.1.14` is unsupported for patching.
    Unsupported,
    /// Standard `runtimeLayer-*.mjs` pattern patcher for T3 Code `>= 0.1.14` (or unknown).
    StandardV014Plus,
}

/// Classifies an optional detected T3 Code version into a coarse [`T3VersionTier`].
pub fn classify_t3_tier(version: Option<SemVer>) -> T3VersionTier {
    match version {
        None => T3VersionTier::Unknown,
        Some(v) if v < T3CODE_MIN_VERSION => T3VersionTier::LegacyUnsupported,
        Some(v) if v == SemVer::new(0, 1, 14) => T3VersionTier::V0_1_14,
        Some(v) if v == SemVer::new(0, 1, 15) => T3VersionTier::V0_1_15,
        Some(_) => T3VersionTier::V0_1_16Plus,
    }
}

/// Selects the `server.asar` / SEA patch strategy for a [`T3VersionTier`].
pub fn patch_strategy_for_tier(tier: T3VersionTier) -> T3PatchStrategy {
    match tier {
        T3VersionTier::LegacyUnsupported => T3PatchStrategy::Unsupported,
        T3VersionTier::V0_1_14
        | T3VersionTier::V0_1_15
        | T3VersionTier::V0_1_16Plus
        | T3VersionTier::Unknown => T3PatchStrategy::StandardV014Plus,
    }
}

/// Detects the installed T3 Code version from:
/// 1. `T3CODE_JCODE_T3_VERSION` env override
/// 2. `<t3_dir>/runtime/service-state.json` (`activeVersion`, standalone SEA installs)
/// 3. `<resources_dir>/server.asar` (`apps/server/package.json` / `package.json`)
/// 4. `<resources_dir>/package.json`
pub fn detect_installed_t3_version(
    resources_dir: Option<&Path>,
    t3_dir: &Path,
) -> Option<(SemVer, String)> {
    if let Some(raw) = non_empty_env("T3CODE_JCODE_T3_VERSION")
        && let Some(ver) = SemVer::parse(&raw)
    {
        return Some((ver, raw));
    }

    let state_path = t3_dir.join("runtime").join("service-state.json");
    if let Ok(raw) = fs::read_to_string(&state_path)
        && let Ok(root) = serde_json::from_str::<Value>(&raw)
        && let Some(active) = root
            .get("activeVersion")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        && let Some(ver) = SemVer::parse(active)
        && !ver.is_placeholder()
    {
        return Some((ver, active.to_string()));
    }

    if let Some(res_dir) = resources_dir {
        let asar_path = res_dir.join("server.asar");
        if asar_path.is_file()
            && let Some(found) = read_t3_version_from_asar(&asar_path)
        {
            return Some(found);
        }
        let pkg_path = res_dir.join("package.json");
        if let Ok(raw) = fs::read_to_string(&pkg_path)
            && let Some(found) = parse_package_json_version(&raw)
        {
            return Some(found);
        }
    }

    None
}

/// Reads T3 Code's version from `package.json` inside `server.asar`.
pub fn read_t3_version_from_asar(asar_path: &Path) -> Option<(SemVer, String)> {
    let archive = AsarArchive::open(asar_path).ok()?;
    for candidate in ["apps/server/package.json", "package.json"] {
        if let Ok(Some(bytes)) = archive.read_file(candidate)
            && let Ok(text) = String::from_utf8(bytes)
            && let Some(found) = parse_package_json_version(&text)
        {
            return Some(found);
        }
    }
    None
}

fn parse_package_json_version(raw: &str) -> Option<(SemVer, String)> {
    let root: Value = serde_json::from_str(raw).ok()?;
    let ver_str = root.get("version").and_then(Value::as_str)?.trim();
    let ver = SemVer::parse(ver_str)?;
    if ver.is_placeholder() {
        return None;
    }
    Some((ver, ver_str.to_string()))
}

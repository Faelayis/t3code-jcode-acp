//! J-Code version tiers, per-version compatibility specs, and CLI version probing.

pub mod v1_4;
pub mod v1_5;

use super::{JCODE_MIN_VERSION, SemVer};
use crate::core::paths::non_empty_env;
use std::process::{Command, Stdio};

/// Coarse J-Code version tier for version-gated logic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JCodeVersionTier {
    /// `< 1.4.0` (unsupported; lacks `agy acp` / `JCODE_ANTIGRAVITY_CLI`).
    LegacyUnsupported,
    /// `1.4.x` (minimum supported baseline).
    V1_4,
    /// `>= 1.5.0` (latest verified stable release / `master`).
    V1_5Plus,
    /// Unknown version (falls back to safe `1.4.0` baseline).
    Unknown,
}

/// Declarative per-version compatibility specification for J-Code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JCodeCompatSpec {
    /// Whether `JCODE_ACP_PROFILE=extended` server-event streaming is supported.
    pub supports_extended_acp_profile: bool,
    /// Whether OAuth multi-account pool failover & `set_model_on_saved_account` are supported.
    pub supports_oauth_account_pools: bool,
    /// Whether `1.5.0+` provider catalog entries (`moonshotai`, `302ai`, `celeris`) are present upstream.
    pub supports_v1_5_catalog_providers: bool,
}

/// Unsupported legacy spec (`< 1.4.0`).
const LEGACY_UNSUPPORTED_SPEC: JCodeCompatSpec = JCodeCompatSpec {
    supports_extended_acp_profile: false,
    supports_oauth_account_pools: false,
    supports_v1_5_catalog_providers: false,
};

/// Classifies an optional detected J-Code version into a coarse [`JCodeVersionTier`].
pub fn classify_jcode_tier(version: Option<SemVer>) -> JCodeVersionTier {
    match version {
        None => JCodeVersionTier::Unknown,
        Some(v) if v < JCODE_MIN_VERSION => JCodeVersionTier::LegacyUnsupported,
        Some(v) if v < SemVer::new(1, 5, 0) => JCodeVersionTier::V1_4,
        Some(_) => JCodeVersionTier::V1_5Plus,
    }
}

/// Resolves the [`JCodeCompatSpec`] for a given [`JCodeVersionTier`].
pub fn spec_for_tier(tier: JCodeVersionTier) -> &'static JCodeCompatSpec {
    match tier {
        JCodeVersionTier::LegacyUnsupported => &LEGACY_UNSUPPORTED_SPEC,
        JCodeVersionTier::V1_4 | JCodeVersionTier::Unknown => &v1_4::SPEC,
        JCodeVersionTier::V1_5Plus => &v1_5::SPEC,
    }
}

/// Whether J-Code supports `JCODE_ACP_PROFILE=extended` server-event streaming (`>= 1.4.0`).
pub fn supports_extended_acp_profile(tier: JCodeVersionTier) -> bool {
    spec_for_tier(tier).supports_extended_acp_profile
}

/// Whether J-Code supports OAuth multi-account pool failover & `set_model_on_saved_account` (`>= 1.4.0` or unknown).
pub fn supports_oauth_account_pools(tier: JCodeVersionTier) -> bool {
    spec_for_tier(tier).supports_oauth_account_pools
}

/// Probes `jcode --version` synchronously (used by CLI diagnostics such as `doctor`).
pub fn detect_jcode_cli_version(jcode_bin: &str) -> Option<(SemVer, String)> {
    if let Some(raw) = non_empty_env("T3CODE_JCODE_JCODE_VERSION")
        && let Some(ver) = SemVer::parse(&raw)
    {
        return Some((ver, raw));
    }
    let output = Command::new(jcode_bin)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let ver = SemVer::parse(&text)?;
    Some((ver, text))
}

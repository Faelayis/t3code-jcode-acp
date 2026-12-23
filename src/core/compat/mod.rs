//! Centralized upstream version detection and version-gated compatibility profiles
//! for T3 Code (`>= 0.1.14`, tested `v0.1.17`) and J-Code (`>= 1.4.0`, tested `v1.11.8`).
//!
//! All version-dependent branching across the proxy, `server.asar` patcher, and `doctor`
//! diagnostics flows through [`CompatProfile`] so newer upstream behavior never breaks
//! older supported releases.

pub mod jcode;
pub mod t3code;

pub use jcode::{JCodeCompatSpec, JCodeVersionTier, detect_jcode_cli_version};
pub use t3code::{
    T3CompatSpec, T3PatchStrategy, T3VersionTier, detect_installed_t3_version,
    read_t3_version_from_asar,
};

use crate::core::paths::non_empty_env;
use serde_json::Value;
use std::fmt;
use std::path::Path;

/// Minimum supported T3 Code version (kept in sync with `Cargo.toml` `[package.metadata.compatibility]`).
pub const T3CODE_MIN_VERSION: SemVer = SemVer::new(0, 1, 14);
/// Latest verified T3 Code release tag.
pub const T3CODE_TESTED_VERSION: SemVer = SemVer::new(0, 1, 17);
/// Minimum supported J-Code version (kept in sync with `Cargo.toml` `[package.metadata.compatibility]`).
pub const JCODE_MIN_VERSION: SemVer = SemVer::new(1, 4, 0);
/// Latest verified J-Code release tag.
pub const JCODE_TESTED_VERSION: SemVer = SemVer::new(1, 11, 8);
/// Minimum supported optional Antigravity CLI (`agy`) version.
pub const AGY_MIN_VERSION: SemVer = SemVer::new(1, 5, 22);
/// Latest verified Antigravity CLI (`agy`) version.
pub const AGY_TESTED_VERSION: SemVer = SemVer::new(1, 6, 2);

/// Numeric `major.minor.patch` semantic version used for compatibility comparisons.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
}

impl SemVer {
    /// Constructs a `SemVer` from numeric components.
    pub const fn new(major: u64, minor: u64, patch: u64) -> Self {
        Self {
            major,
            minor,
            patch,
        }
    }

    /// Returns `true` for placeholder `0.0.0` (e.g. T3 Code's hardcoded `clientInfo.version`).
    pub const fn is_placeholder(self) -> bool {
        self.major == 0 && self.minor == 0 && self.patch == 0
    }

    /// Parses the first `major.minor.patch` triplet found in `raw` (accepts leading `v`,
    /// prerelease/build suffixes, or CLI output like `"jcode 1.5.0 (abc1234)"`).
    pub fn parse(raw: &str) -> Option<Self> {
        for token in raw.split(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | ',' | ';')) {
            let trimmed = token.trim().trim_start_matches(['v', 'V']);
            if trimmed.is_empty() {
                continue;
            }
            let core = trimmed.split(['-', '+']).next().unwrap_or("");
            let mut parts = core.split('.');
            let (Some(maj), Some(min), Some(pat)) = (parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            if parts.next().is_some() {
                continue;
            }
            if let (Ok(major), Ok(minor), Ok(patch)) =
                (maj.parse::<u64>(), min.parse::<u64>(), pat.parse::<u64>())
            {
                return Some(Self {
                    major,
                    minor,
                    patch,
                });
            }
        }
        None
    }
}

impl fmt::Display for SemVer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// Compatibility classification of a detected upstream version against its supported floor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VersionStatus {
    /// Detected version meets or exceeds the minimum supported release.
    Supported,
    /// Detected version is older than the minimum supported release.
    BelowMinimum { detected: SemVer, minimum: SemVer },
    /// Upstream version could not be determined (safe baseline behavior is used).
    Unknown,
}

/// Runtime compatibility profile tracking detected T3 Code and J-Code versions.
#[derive(Debug, Clone, Default)]
pub struct CompatProfile {
    pub t3_version: Option<SemVer>,
    pub t3_version_raw: Option<String>,
    pub jcode_version: Option<SemVer>,
    pub jcode_version_raw: Option<String>,
}

impl CompatProfile {
    /// Creates a profile seeded from environment overrides (`T3CODE_JCODE_T3_VERSION`,
    /// `T3CODE_JCODE_JCODE_VERSION`) and optional host detection.
    pub fn detect(resources_dir: Option<&Path>, t3_dir: &Path) -> Self {
        let mut profile = Self::default();
        if let Some((ver, raw)) = detect_installed_t3_version(resources_dir, t3_dir) {
            profile.t3_version = Some(ver);
            profile.t3_version_raw = Some(raw);
        }
        if let Some(raw) = non_empty_env("T3CODE_JCODE_JCODE_VERSION")
            && let Some(ver) = SemVer::parse(&raw)
        {
            profile.jcode_version = Some(ver);
            profile.jcode_version_raw = Some(raw);
        }
        profile
    }

    /// Updates the T3 Code version from ACP `initialize.params.clientInfo.version` unless
    /// an explicit env override is set or the reported version is a `0.0.0` placeholder.
    pub fn update_t3_from_client_info(&mut self, params: &serde_json::Map<String, Value>) {
        if non_empty_env("T3CODE_JCODE_T3_VERSION").is_some() {
            return;
        }
        let Some(raw) = params
            .get("clientInfo")
            .and_then(|v| v.get("version"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return;
        };
        if let Some(ver) = SemVer::parse(raw)
            && !ver.is_placeholder()
        {
            self.t3_version = Some(ver);
            self.t3_version_raw = Some(raw.to_string());
        }
    }

    /// Updates the J-Code version from ACP `initialize.result.agentInfo.version` unless
    /// an explicit env override is set.
    pub fn update_jcode_from_agent_info(&mut self, version_str: &str) {
        if non_empty_env("T3CODE_JCODE_JCODE_VERSION").is_some() {
            return;
        }
        let trimmed = version_str.trim();
        if let Some(ver) = SemVer::parse(trimmed)
            && !ver.is_placeholder()
        {
            self.jcode_version = Some(ver);
            self.jcode_version_raw = Some(trimmed.to_string());
        }
    }

    /// Returns the coarse T3 Code version tier.
    pub fn t3_tier(&self) -> T3VersionTier {
        t3code::classify_t3_tier(self.t3_version)
    }

    /// Returns the coarse J-Code version tier.
    pub fn jcode_tier(&self) -> JCodeVersionTier {
        jcode::classify_jcode_tier(self.jcode_version)
    }

    /// Evaluates T3 Code version support against [`T3CODE_MIN_VERSION`].
    pub fn t3_status(&self) -> VersionStatus {
        match self.t3_version {
            None => VersionStatus::Unknown,
            Some(v) if v < T3CODE_MIN_VERSION => VersionStatus::BelowMinimum {
                detected: v,
                minimum: T3CODE_MIN_VERSION,
            },
            Some(_) => VersionStatus::Supported,
        }
    }

    /// Evaluates J-Code version support against [`JCODE_MIN_VERSION`].
    pub fn jcode_status(&self) -> VersionStatus {
        match self.jcode_version {
            None => VersionStatus::Unknown,
            Some(v) if v < JCODE_MIN_VERSION => VersionStatus::BelowMinimum {
                detected: v,
                minimum: JCODE_MIN_VERSION,
            },
            Some(_) => VersionStatus::Supported,
        }
    }

    /// Returns the declarative [`T3CompatSpec`] resolved for the detected T3 Code version.
    pub fn t3_spec(&self) -> &'static T3CompatSpec {
        t3code::spec_for_tier(self.t3_tier())
    }

    /// Returns the declarative [`JCodeCompatSpec`] resolved for the detected J-Code version.
    pub fn jcode_spec(&self) -> &'static JCodeCompatSpec {
        jcode::spec_for_tier(self.jcode_tier())
    }

    /// Whether J-Code supports `JCODE_ACP_PROFILE=extended` server-event streaming (`>= 1.4.0`).
    pub fn jcode_supports_extended_acp_profile(&self) -> bool {
        jcode::supports_extended_acp_profile(self.jcode_tier())
    }

    /// Whether J-Code supports OAuth multi-account pool failover & `set_model_on_saved_account` (`>= 1.4.0` or unknown).
    pub fn jcode_supports_oauth_account_pools(&self) -> bool {
        jcode::supports_oauth_account_pools(self.jcode_tier())
    }

    /// Selects the `server.asar` / SEA patch strategy for the detected T3 Code version.
    pub fn t3_patch_strategy(&self) -> T3PatchStrategy {
        t3code::patch_strategy_for_tier(self.t3_tier())
    }

    /// Formats concise T3 Code compatibility text for `/version` and `doctor`.
    pub fn format_t3_label(&self) -> String {
        let base = match (&self.t3_version, &self.t3_version_raw) {
            (Some(v), Some(raw)) if raw != &v.to_string() => format!("v{v} ({raw})"),
            (Some(v), _) => format!("v{v}"),
            (None, _) => "unknown".to_string(),
        };
        match self.t3_status() {
            VersionStatus::Supported => format!(
                "{base} (supported >= {T3CODE_MIN_VERSION}, tested v{T3CODE_TESTED_VERSION})"
            ),
            VersionStatus::BelowMinimum { detected, minimum } => {
                format!("{base} [warn: < min {minimum} (detected {detected})]")
            }
            VersionStatus::Unknown => format!(
                "{base} (requires >= {T3CODE_MIN_VERSION}, tested v{T3CODE_TESTED_VERSION})"
            ),
        }
    }

    /// Formats concise J-Code compatibility text for `/version` and `doctor`.
    pub fn format_jcode_label(&self) -> String {
        let base = match (&self.jcode_version, &self.jcode_version_raw) {
            (Some(v), Some(raw)) if raw != &v.to_string() => format!("v{v} ({raw})"),
            (Some(v), _) => format!("v{v}"),
            (None, _) => "unknown".to_string(),
        };
        match self.jcode_status() {
            VersionStatus::Supported => {
                format!("{base} (supported >= {JCODE_MIN_VERSION}, tested v{JCODE_TESTED_VERSION})")
            }
            VersionStatus::BelowMinimum { detected, minimum } => {
                format!("{base} [warn: < min {minimum} (detected {detected})]")
            }
            VersionStatus::Unknown => {
                format!("{base} (requires >= {JCODE_MIN_VERSION}, tested v{JCODE_TESTED_VERSION})")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_semver_variants() {
        assert_eq!(SemVer::parse("v0.1.14"), Some(SemVer::new(0, 1, 14)));
        assert_eq!(
            SemVer::parse("0.1.15-nightly.20261208.5887"),
            Some(SemVer::new(0, 1, 15))
        );
        assert_eq!(
            SemVer::parse("jcode 1.5.0 (c905e92)"),
            Some(SemVer::new(1, 5, 0))
        );
        assert_eq!(
            SemVer::parse("0.0.0").map(SemVer::is_placeholder),
            Some(true)
        );
        assert_eq!(SemVer::parse("not-a-version"), None);
    }

    #[test]
    fn ignores_placeholder_client_info_version() {
        let mut profile = CompatProfile::default();
        let params = json!({ "clientInfo": { "name": "t3-code", "version": "0.0.0" } });
        profile.update_t3_from_client_info(params.as_object().unwrap());
        assert_eq!(profile.t3_version, None);
        assert_eq!(profile.t3_tier(), T3VersionTier::Unknown);

        let params_real = json!({ "clientInfo": { "name": "t3-code", "version": "0.1.15" } });
        profile.update_t3_from_client_info(params_real.as_object().unwrap());
        assert_eq!(profile.t3_version, Some(SemVer::new(0, 1, 15)));
        assert_eq!(profile.t3_tier(), T3VersionTier::V0_1_15);
    }

    #[test]
    fn classifies_version_tiers_and_statuses() {
        let mut p = CompatProfile {
            t3_version: Some(SemVer::new(0, 1, 13)),
            t3_version_raw: Some("0.1.13".into()),
            jcode_version: Some(SemVer::new(1, 3, 2)),
            jcode_version_raw: Some("1.3.2".into()),
        };
        assert_eq!(p.t3_tier(), T3VersionTier::LegacyUnsupported);
        assert_eq!(p.jcode_tier(), JCodeVersionTier::LegacyUnsupported);
        assert_eq!(p.t3_patch_strategy(), T3PatchStrategy::Unsupported);
        assert!(!p.jcode_supports_extended_acp_profile());
        assert!(!p.jcode_supports_oauth_account_pools());

        p.t3_version = Some(SemVer::new(0, 1, 14));
        p.jcode_version = Some(SemVer::new(1, 4, 0));
        assert_eq!(p.t3_tier(), T3VersionTier::V0_1_14);
        assert_eq!(p.jcode_tier(), JCodeVersionTier::V1_4);
        assert_eq!(p.t3_status(), VersionStatus::Supported);
        assert_eq!(p.jcode_status(), VersionStatus::Supported);
        assert_eq!(p.t3_patch_strategy(), T3PatchStrategy::StandardV014Plus);
        assert!(p.jcode_supports_extended_acp_profile());
        assert!(p.jcode_supports_oauth_account_pools());

        p.t3_version = Some(SemVer::new(0, 1, 15));
        p.jcode_version = Some(SemVer::new(1, 5, 0));
        assert_eq!(p.t3_tier(), T3VersionTier::V0_1_15);
        assert_eq!(p.jcode_tier(), JCodeVersionTier::V1_5Plus);
        assert!(p.jcode_supports_oauth_account_pools());
        assert!(p.jcode_spec().supports_v1_5_catalog_providers);

        let unknown = CompatProfile::default();
        assert_eq!(unknown.t3_spec(), &t3code::v0_1_14::SPEC);
        assert_eq!(unknown.jcode_spec(), &jcode::v1_4::SPEC);
        assert!(!unknown.jcode_spec().supports_v1_5_catalog_providers);

        p.t3_version = Some(SemVer::new(0, 1, 16));
        assert_eq!(p.t3_tier(), T3VersionTier::V0_1_16_17);
        assert_eq!(p.t3_spec().max_models_unpatched, Some(256));

        p.t3_version = Some(SemVer::new(0, 1, 18));
        assert_eq!(p.t3_tier(), T3VersionTier::V0_1_18Plus);
        assert_eq!(p.t3_spec(), &t3code::next::SPEC);
        assert_eq!(p.t3_spec().max_models_unpatched, None);
    }
}

//! J-Code `v1.4.x` baseline compatibility specification (minimum supported release).
//!
//! Ref: refs/jcode/v1.4.0/src/cli/acp.rs

use super::JCodeCompatSpec;

/// Baseline capabilities and quirks for J-Code `1.4.x` (and `Unknown` safe fallback).
pub const SPEC: JCodeCompatSpec = JCodeCompatSpec {
    supports_extended_acp_profile: true,
    supports_oauth_account_pools: true,
    supports_v1_5_catalog_providers: false,
};

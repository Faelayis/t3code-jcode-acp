//! T3 Code `v0.1.15` compatibility specification (latest verified stable release).
//!
//! Inherits baseline behavior from `v0.1.14` and overrides only version-specific deltas.
//! Ref: refs/t3code/v0.1.15/packages/provider-acp/src/server/adapter.ts

use super::T3CompatSpec;

/// Capabilities and quirks for T3 Code `0.1.15`.
pub const SPEC: T3CompatSpec = T3CompatSpec {
    ..super::v0_1_14::SPEC
};

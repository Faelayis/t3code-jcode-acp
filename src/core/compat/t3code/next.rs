//! T3 Code `>= 0.1.16` (`main` / nightly) compatibility specification.
//!
//! Inherits verified behavior from `v0.1.15` and overrides only forward-looking deltas.
//! Ref: refs/t3code/main/packages/provider-acp/src/server/adapter.ts

use super::T3CompatSpec;

/// Capabilities and quirks for T3 Code `>= 0.1.16` (`main` / nightly).
pub const SPEC: T3CompatSpec = T3CompatSpec {
    ..super::v0_1_15::SPEC
};

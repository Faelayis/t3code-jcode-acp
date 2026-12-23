//! T3 Code `v0.1.14` baseline compatibility specification (minimum supported release).
//!
//! Ref: refs/t3code/v0.1.14/packages/provider-acp/src/server/adapter.ts

use super::{T3CompatSpec, T3PatchStrategy};

/// Baseline capabilities and quirks for T3 Code `0.1.14` (and `Unknown` safe fallback).
pub const SPEC: T3CompatSpec = T3CompatSpec {
    patch_strategy: T3PatchStrategy::StandardV014Plus,
    client_info_version_placeholder: true,
    supports_form_elicitation: true,
    max_models_unpatched: Some(256),
};

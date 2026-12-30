//! T3 Code `>= 0.1.18` (`v0.1.18` / `main`) compatibility specification.
//!
//! Inherits verified behavior from `v0.1.15` and overrides only version-specific deltas:
//! - `MAX_MODELS = 256` cap removed (`probe.ts` / `acpRegistry.ts`), so unpatched T3 keeps all models.
//!
//! Ref: refs/t3code/v0.1.18/packages/provider-acp-registry/src/server/probe.ts

use super::T3CompatSpec;

/// Capabilities and quirks for T3 Code `>= 0.1.18` (`v0.1.18` / `main`).
pub const SPEC: T3CompatSpec = T3CompatSpec {
    max_models_unpatched: None,
    ..super::v0_1_15::SPEC
};

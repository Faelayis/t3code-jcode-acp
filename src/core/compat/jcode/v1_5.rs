//! J-Code `>= 1.5.0` (`v1.5.0` / `master`) compatibility specification.
//!
//! Inherits baseline behavior from `v1.4.x` and enables `1.5.0+` catalog/runtime additions.
//! Ref: refs/jcode/v1.5.0/crates/jcode-provider-metadata/src/catalog.rs

use super::JCodeCompatSpec;

/// Capabilities and quirks for J-Code `>= 1.5.0` (`v1.5.0` / `master`).
pub const SPEC: JCodeCompatSpec = JCodeCompatSpec {
    supports_v1_5_catalog_providers: true,
    ..super::v1_4::SPEC
};

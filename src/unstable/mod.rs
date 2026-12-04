//! Unstable, MSC-gated helpers.
//!
//! These modules are intentionally outside the stable auth/state APIs until the
//! corresponding MSC is accepted and a room version opts in.

#[cfg(feature = "unstable-msc00dd")]
pub mod msc00dd;
pub mod msc4511;

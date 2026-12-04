//! MSC4511C helpers.
//!
//! A room version that adopts MSC4511C must call these explicitly; base auth
//! does not enforce MSC4511 rules for older room versions.

#[cfg(feature = "unstable-msc4511-checkpoint")]
pub mod checkpoint;
pub mod depth;

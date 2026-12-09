//! macOS `.app` bundling, icon rendering, code signing, notarization, and
//! `v0.2.0` `ShipIt` trampoline support for Normie.

pub mod bundle;
pub mod error;
pub mod icon;
pub mod plist;
pub mod shipit;
mod shipit_core;
pub mod sign;

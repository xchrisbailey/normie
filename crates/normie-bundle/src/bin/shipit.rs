//! Minimal `ShipIt` trampoline binary for `v0.1.x` -> `v0.2.0` Squirrel self-update relaunch.

use std::process::ExitCode;

fn main() -> ExitCode {
    normie_bundle::shipit::main_entry()
}

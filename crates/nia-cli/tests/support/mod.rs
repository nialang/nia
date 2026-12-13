// SPDX-License-Identifier: GPL-3.0-or-later
//! CLI-specific helpers that use the compiler binary built by Cargo.
pub(crate) mod call_matrix;
use std::process::Command;

/// The compiler under test, using this checkout's toolchain resources.
pub(crate) fn nia_command() -> Command {
    nia_test_support::nia_command(env!("CARGO_BIN_EXE_nia"))
}

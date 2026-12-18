// SPDX-License-Identifier: GPL-3.0-or-later
//! CLI-specific helpers that use the compiler binary built by Cargo.
pub(crate) mod call_matrix;
use std::process::Command;

/// The compiler under test, using this checkout's toolchain resources.
pub(crate) fn nia_command() -> Command {
    static COMPILER: std::sync::LazyLock<nia_test_support::TestCompiler> =
        std::sync::LazyLock::new(|| nia_test_support::TestCompiler::new(env!("CARGO_BIN_EXE_nia")));
    COMPILER.command()
}

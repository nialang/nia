// SPDX-License-Identifier: GPL-3.0-or-later
//! The stack compiler work runs on.
//!
//! Compiler passes recurse over syntax trees and the IR derived from them,
//! as deep as the parser's syntax-tree depth limit allows. A thread's own
//! stack is whatever its creator chose: the main thread's is fixed by the
//! platform, and other threads get the runtime default. Every entry into
//! compiler work, a driver request or a query task on any thread, therefore
//! starts with at least [`COMPILER_STACK_MINIMUM`] bytes of stack, switching
//! to a fresh segment when less remains. Query workers are created with
//! [`COMPILER_THREAD_STACK`], so their tasks start on the thread's own stack
//! instead of mapping a segment each.

/// Stack guaranteed to compiler work when it starts.
///
/// Measured on 2026-12-09 with an unoptimized build, whose frames are the
/// largest: a pass over a tree at the syntax-tree depth limit used up to
/// 32 MiB (a chain of 1019 field accesses under `nia check`). The minimum
/// keeps twice that, so optimized builds have a wide margin too.
pub const COMPILER_STACK_MINIMUM: usize = 64 * 1024 * 1024;

/// Size of a fresh stack segment and of a query worker's stack. It is
/// reserved address space; only the pages work touches are committed.
pub(crate) const COMPILER_THREAD_STACK: usize = 2 * COMPILER_STACK_MINIMUM;

/// Runs `work` with at least [`COMPILER_STACK_MINIMUM`] bytes of stack.
pub fn with_compiler_stack<T>(work: impl FnOnce() -> T) -> T {
    stacker::maybe_grow(COMPILER_STACK_MINIMUM, COMPILER_THREAD_STACK, work)
}

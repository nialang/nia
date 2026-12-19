// SPDX-License-Identifier: GPL-3.0-or-later
//! Relocation-independent package identities and stable compiler type graphs.
//!
//! A [`PackageId`] names a package by namespace, name, and version, and the
//! toolchain standard library has a canonical identity of its own. A
//! [`PackageSourceIdentity`] fingerprints only the declared package content:
//! files are selected by [`PackageSourceSelection`], recorded by normalized
//! relative path, and hashed with BLAKE3, so moving a checkout does not change
//! the identity. Package manifests and their dependencies resolve into a
//! bounded [`PackageGraph`] without loading source modules; a
//! [`DependencyScope`] policy decides which declared edges are selected, and
//! [`PackageGraphReport`] explains those decisions.
//!
//! Stable module and definition identities, and the canonical
//! [`StableTypeGraph`], are the session-independent forms that compiler-owned
//! sections embed for cross-package linkage and caches. Their encoders and
//! decoders are strict and bounded, and every payload is tied to the protocol
//! epoch.
//!
//! The version, registry, lockfile, and source-identity contract is specified
//! in this crate's `README.md`.

mod compiler;
pub mod library;
mod package;
pub use compiler::compiler_image_digest;
pub use package::*;

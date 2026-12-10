// SPDX-License-Identifier: GPL-3.0-or-later
//! Private bounded configuration for one generated build runner.
//!
//! The runner receives one invocation-qualified file rather than reconstructing
//! package, toolchain, target, optimization, or step state from positional
//! arguments. The registered format is checksummed and removed with the runner.

use std::path::Path;

use nia_compat::formats::RUNNER_CONFIG;
use nia_target::{SUPPORTED_TARGETS, TargetConfig};

use nia_package_metadata::{ArtifactKind, ArtifactRuntime};

use crate::{BuildError, BuildInvocation, BuildStepSelection, OptimizationMode};

pub(crate) const RUNNER_CONFIG_MAX_BYTES: usize = 1024 * 1024;

pub(crate) fn encode(invocation: &BuildInvocation) -> Result<Vec<u8>, BuildError> {
    let mut payload = Vec::new();
    write_path(&mut payload, "package root", &invocation.package_root)?;
    write_path(&mut payload, "build directory", &invocation.build_dir)?;
    write_path(&mut payload, "cache directory", &invocation.cache_dir)?;
    write_path(
        &mut payload,
        "toolchain executable",
        invocation.toolchain.compiler_executable(),
    )?;
    write_path(
        &mut payload,
        "toolchain resource root",
        invocation.toolchain.resource_root(),
    )?;
    write_targets(
        &mut payload,
        invocation.toolchain.host_target(),
        invocation.toolchain.artifact_target(),
    )?;
    write_u32(&mut payload, optimization_tag(invocation.optimization));
    write_path(&mut payload, "build-plan draft", &invocation.plan_draft)?;
    match &invocation.step {
        BuildStepSelection::Default => payload.push(0),
        BuildStepSelection::List => payload.push(2),
        BuildStepSelection::Named(step) => {
            payload.push(1);
            write_text(&mut payload, "requested step", step)?;
        }
    }
    let library = invocation.manifest_library.iter();
    write_u32(
        &mut payload,
        (invocation.manifest_artifacts.len() + library.len()) as u32,
    );
    // The library goes first, as kind 2 with no name and the bare runtime;
    // the runner checks it with step `library`.
    for library in library {
        payload.push(2);
        write_text(&mut payload, "library name", "")?;
        write_text(&mut payload, "library path", library)?;
        payload.push(0);
    }
    for artifact in &invocation.manifest_artifacts {
        payload.push(match artifact.kind {
            ArtifactKind::Executable => 0,
            ArtifactKind::Test => 1,
        });
        write_text(&mut payload, "artifact name", &artifact.name)?;
        write_text(&mut payload, "artifact path", &artifact.path)?;
        payload.push(match artifact.runtime {
            ArtifactRuntime::Bare => 0,
            ArtifactRuntime::Freestanding => 1,
        });
    }

    if payload.len() > RUNNER_CONFIG_MAX_BYTES - 24 || payload.len() > u32::MAX as usize {
        return Err(BuildError::RunnerConfigurationTooLarge { len: payload.len() });
    }
    let mut encoded = Vec::with_capacity(24 + payload.len());
    encoded.extend_from_slice(RUNNER_CONFIG.magic);
    write_u32(&mut encoded, RUNNER_CONFIG.protocol_epoch);
    write_u32(&mut encoded, payload.len() as u32);
    write_u64(&mut encoded, payload_checksum(&payload));
    encoded.extend_from_slice(&payload);
    Ok(encoded)
}

// The runner receives the whole maintained matrix, so build scripts can select
// any target for an artifact by name, followed by the host and default
// artifact targets as indices into it.
fn write_targets(
    encoded: &mut Vec<u8>,
    host: &TargetConfig,
    artifact: &TargetConfig,
) -> Result<(), BuildError> {
    write_u32(encoded, SUPPORTED_TARGETS.len() as u32);
    for target in &SUPPORTED_TARGETS {
        write_target(encoded, target)?;
    }
    write_u32(encoded, host.matrix_index() as u32);
    write_u32(encoded, artifact.matrix_index() as u32);
    Ok(())
}

fn write_target(encoded: &mut Vec<u8>, target: &TargetConfig) -> Result<(), BuildError> {
    // Build scripts read architecture, vendor, OS and environment as the
    // name's components; the toolchain supplies the facts a name cannot spell.
    write_text(encoded, "target name", &target.name())?;
    write_text(encoded, "target endianness", target.endian().name())?;
    write_u32(encoded, target.pointer_width());
    Ok(())
}

fn write_path(encoded: &mut Vec<u8>, role: &'static str, path: &Path) -> Result<(), BuildError> {
    let text = path.to_str().ok_or_else(|| BuildError::NonUtf8Path {
        role,
        path: path.to_path_buf(),
    })?;
    write_text(encoded, role, text)
}

fn write_text(encoded: &mut Vec<u8>, role: &'static str, value: &str) -> Result<(), BuildError> {
    if value.len() > u32::MAX as usize {
        return Err(BuildError::RunnerConfigurationFieldTooLarge {
            role,
            len: value.len(),
        });
    }
    write_u32(encoded, value.len() as u32);
    encoded.extend_from_slice(value.as_bytes());
    Ok(())
}

fn optimization_tag(optimization: OptimizationMode) -> u32 {
    match optimization {
        OptimizationMode::O0 => 0,
        OptimizationMode::O1 => 1,
        OptimizationMode::O2 => 2,
        OptimizationMode::O3 => 3,
        OptimizationMode::Os => 4,
        OptimizationMode::Oz => 5,
    }
}

fn write_u32(encoded: &mut Vec<u8>, value: u32) {
    encoded.extend_from_slice(&value.to_le_bytes());
}

fn write_u64(encoded: &mut Vec<u8>, value: u64) {
    encoded.extend_from_slice(&value.to_le_bytes());
}

fn payload_checksum(bytes: &[u8]) -> u64 {
    let mut first = 1u32;
    let mut second = 0u32;
    for byte in bytes {
        first = (first + u32::from(*byte)) % 65_521;
        second = (second + first) % 65_521;
    }
    (u64::from(second) << 32) | u64::from(first)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::Arc;

    #[derive(Debug, PartialEq, Eq)]
    struct DecodedConfig {
        package_root: String,
        build_dir: String,
        cache_dir: String,
        toolchain_executable: String,
        toolchain_resource_root: String,
        host_target: TargetConfig,
        artifact_target: TargetConfig,
        optimization: u32,
        plan_draft: String,
        step: Option<String>,
        list: bool,
        artifacts: Vec<(u8, String, String, u8)>,
    }

    #[derive(Debug, PartialEq, Eq)]
    enum DecodeError {
        Magic,
        Version,
        Length,
        Checksum,
        Truncated,
        Utf8,
        Tag,
        Trailing,
    }

    #[test]
    fn round_trip_preserves_typed_runner_configuration() {
        let mut invocation = invocation(BuildStepSelection::Named("install".to_string()));
        invocation
            .manifest_artifacts
            .push(nia_package_metadata::ManifestArtifact {
                kind: ArtifactKind::Test,
                name: "unit".into(),
                path: "tests/unit.nia".into(),
                runtime: ArtifactRuntime::Bare,
            });
        let decoded = decode(&encode(&invocation).expect("encode runner configuration"))
            .expect("decode runner configuration");
        assert_eq!(
            decoded.artifacts,
            [(1, "unit".to_string(), "tests/unit.nia".to_string(), 0)]
        );

        assert_eq!(decoded.package_root, "/workspace/package");
        assert_eq!(decoded.build_dir, "/workspace/package/build/out");
        assert_eq!(decoded.cache_dir, "/workspace/package/build/cache");
        assert_eq!(decoded.host_target, *invocation.toolchain.host_target());
        assert_eq!(
            decoded.artifact_target,
            *invocation.toolchain.artifact_target()
        );
        assert_eq!(decoded.optimization, 5);
        assert_eq!(decoded.step.as_deref(), Some("install"));
    }

    #[test]
    fn default_step_is_an_explicit_protocol_value() {
        let invocation = invocation(BuildStepSelection::Default);
        let decoded = decode(&encode(&invocation).expect("encode default selection"))
            .expect("decode default selection");
        assert_eq!(decoded.step, None);
        assert!(!decoded.list);
    }

    #[test]
    fn forwarded_arguments_do_not_change_configure_or_runner_identity() {
        let mut first = invocation(BuildStepSelection::Named("run-app".to_owned()));
        first.run_arguments = vec!["--format".to_owned(), "json".to_owned()];
        let mut second = first.clone();
        second.run_arguments[1] = "text".to_owned();
        assert_eq!(
            crate::invocation_identity(&first),
            crate::invocation_identity(&second)
        );
        assert_eq!(
            super::encode(&first).unwrap(),
            super::encode(&second).unwrap()
        );
    }

    #[test]
    fn listing_is_an_explicit_protocol_value() {
        let invocation = invocation(BuildStepSelection::List);
        let decoded =
            decode(&encode(&invocation).expect("encode listing")).expect("decode listing");
        assert_eq!(decoded.step, None);
        assert!(decoded.list);
    }

    #[test]
    fn decoder_rejects_header_payload_and_tag_damage() {
        let invocation = invocation(BuildStepSelection::Named("install".to_string()));
        let baseline = encode(&invocation).expect("encode runner configuration");

        let mut bad_magic = baseline.clone();
        bad_magic[0] ^= 1;
        assert_eq!(decode(&bad_magic), Err(DecodeError::Magic));

        let mut bad_version = baseline.clone();
        bad_version[8..12].copy_from_slice(&(RUNNER_CONFIG.protocol_epoch + 1).to_le_bytes());
        assert_eq!(decode(&bad_version), Err(DecodeError::Version));

        let mut bad_length = baseline.clone();
        bad_length[12..16].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(decode(&bad_length), Err(DecodeError::Length));

        let mut bad_checksum = baseline.clone();
        bad_checksum[16] ^= 1;
        assert_eq!(decode(&bad_checksum), Err(DecodeError::Checksum));

        assert_eq!(
            decode(&baseline[..baseline.len() - 1]),
            Err(DecodeError::Length)
        );

        let mut envelope_trailing = baseline.clone();
        envelope_trailing.push(0);
        assert_eq!(decode(&envelope_trailing), Err(DecodeError::Length));

        let mut payload_trailing = baseline.clone();
        payload_trailing.push(0);
        let payload_len = payload_trailing.len() - 24;
        payload_trailing[12..16].copy_from_slice(&(payload_len as u32).to_le_bytes());
        rewrite_checksum(&mut payload_trailing);
        assert_eq!(decode(&payload_trailing), Err(DecodeError::Trailing));

        let mut bad_utf8 = baseline.clone();
        bad_utf8[28] = 0xff;
        rewrite_checksum(&mut bad_utf8);
        assert_eq!(decode(&bad_utf8), Err(DecodeError::Utf8));

        let mut bad_tag = baseline.clone();
        let last_step_tag = locate_step_tag(&baseline);
        bad_tag[last_step_tag] = 3;
        rewrite_checksum(&mut bad_tag);
        assert_eq!(decode(&bad_tag), Err(DecodeError::Tag));
    }

    fn invocation(step: BuildStepSelection) -> BuildInvocation {
        let toolchain = crate::tests::test_toolchain_layout_for(crate::tests::foreign_target());
        BuildInvocation {
            toolchain: Arc::clone(&toolchain),
            package_root: PathBuf::from("/workspace/package"),
            package_source_fingerprint: [0; 32],
            package_graph_report: nia_package_metadata::PackageGraphReport {
                resolved: Vec::new(),
                declared: Vec::new(),
            },
            build_script: PathBuf::from("/workspace/package/build.nia"),
            manifest_package: None,
            manifest_artifacts: Vec::new(),
            manifest_library: None,
            build_dir: PathBuf::from("/workspace/package/build/out"),
            cache_dir: PathBuf::from("/workspace/package/build/cache"),
            artifact_cache_dir: PathBuf::from("/workspace/package/build/cache"),
            tmp_dir: PathBuf::from("/workspace/package/build/tmp"),
            runner_executable: PathBuf::from("/workspace/package/build/tmp/runner"),
            runner_config: PathBuf::from("/workspace/package/build/tmp/runner.config"),
            plan_draft: PathBuf::from("/workspace/package/build/tmp/plan.draft"),
            plan_path: PathBuf::from("/workspace/package/build/out/build-plan.bin"),
            step,
            run_arguments: Vec::new(),
            keep_going: false,
            forward_output: true,
            timings: nia_driver::TimingMode::Off,
            timing_format: nia_timing::TimingFormat::Text,
            max_parallel_actions: None,
            optimization: OptimizationMode::Oz,
            profile: nia_target_config::BuildProfile::Debug,
            link_time_optimization: nia_driver::LinkTimeOptimization::Off,
            cpu: None,
            profile_cpu: None,
        }
    }

    fn rewrite_checksum(encoded: &mut [u8]) {
        let checksum = payload_checksum(&encoded[24..]);
        encoded[16..24].copy_from_slice(&checksum.to_le_bytes());
    }

    fn locate_step_tag(encoded: &[u8]) -> usize {
        let mut cursor = Cursor::new(&encoded[24..]);
        for _ in 0..5 {
            let _ = cursor.text().unwrap();
        }
        let _ = cursor.targets().unwrap();
        let _ = cursor.u32().unwrap();
        let _ = cursor.text().unwrap();
        24 + cursor.position
    }

    fn decode(encoded: &[u8]) -> Result<DecodedConfig, DecodeError> {
        if encoded.len() < 24 {
            return Err(DecodeError::Truncated);
        }
        if &encoded[..8] != RUNNER_CONFIG.magic {
            return Err(DecodeError::Magic);
        }
        let version = u32::from_le_bytes(encoded[8..12].try_into().unwrap());
        if version != RUNNER_CONFIG.protocol_epoch {
            return Err(DecodeError::Version);
        }
        let payload_len = u32::from_le_bytes(encoded[12..16].try_into().unwrap()) as usize;
        let Some(expected_len) = 24usize.checked_add(payload_len) else {
            return Err(DecodeError::Length);
        };
        if encoded.len() > RUNNER_CONFIG_MAX_BYTES || encoded.len() != expected_len {
            return Err(DecodeError::Length);
        }
        let checksum = u64::from_le_bytes(encoded[16..24].try_into().unwrap());
        let payload = &encoded[24..];
        if checksum != payload_checksum(payload) {
            return Err(DecodeError::Checksum);
        }
        let mut cursor = Cursor::new(payload);
        let package_root = cursor.text()?;
        let build_dir = cursor.text()?;
        let cache_dir = cursor.text()?;
        let toolchain_executable = cursor.text()?;
        let toolchain_resource_root = cursor.text()?;
        let (host_target, artifact_target) = cursor.targets()?;
        let optimization = cursor.u32()?;
        if optimization > 5 {
            return Err(DecodeError::Tag);
        }
        let plan_draft = cursor.text()?;
        let (step, list) = match cursor.byte()? {
            0 => (None, false),
            1 => (Some(cursor.text()?), false),
            2 => (None, true),
            _ => return Err(DecodeError::Tag),
        };
        let mut artifacts = Vec::new();
        for _ in 0..cursor.u32()? {
            let kind = cursor.byte()?;
            let name = cursor.text()?;
            let path = cursor.text()?;
            let runtime = cursor.byte()?;
            if kind > 1 || runtime > 1 {
                return Err(DecodeError::Tag);
            }
            artifacts.push((kind, name, path, runtime));
        }
        if cursor.position != payload.len() {
            return Err(DecodeError::Trailing);
        }
        Ok(DecodedConfig {
            package_root,
            build_dir,
            cache_dir,
            toolchain_executable,
            toolchain_resource_root,
            host_target,
            artifact_target,
            optimization,
            plan_draft,
            step,
            list,
            artifacts,
        })
    }

    struct Cursor<'a> {
        bytes: &'a [u8],
        position: usize,
    }

    impl<'a> Cursor<'a> {
        fn new(bytes: &'a [u8]) -> Self {
            Self { bytes, position: 0 }
        }

        fn take(&mut self, len: usize) -> Result<&'a [u8], DecodeError> {
            if len > self.bytes.len().saturating_sub(self.position) {
                return Err(DecodeError::Truncated);
            }
            let start = self.position;
            self.position += len;
            Ok(&self.bytes[start..self.position])
        }

        fn byte(&mut self) -> Result<u8, DecodeError> {
            Ok(self.take(1)?[0])
        }

        fn u32(&mut self) -> Result<u32, DecodeError> {
            Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
        }

        fn text(&mut self) -> Result<String, DecodeError> {
            let len = self.u32()? as usize;
            std::str::from_utf8(self.take(len)?)
                .map(str::to_owned)
                .map_err(|_| DecodeError::Utf8)
        }

        fn target(&mut self) -> Result<TargetConfig, DecodeError> {
            let name = self.text()?;
            let target = TargetConfig::parse(&name).map_err(|_| DecodeError::Tag)?;
            if self.text()? != target.endian().name() || self.u32()? != target.pointer_width() {
                return Err(DecodeError::Tag);
            }
            Ok(target)
        }

        fn targets(&mut self) -> Result<(TargetConfig, TargetConfig), DecodeError> {
            let count = self.u32()? as usize;
            let mut targets = Vec::with_capacity(count);
            for _ in 0..count {
                targets.push(self.target()?);
            }
            if targets != SUPPORTED_TARGETS {
                return Err(DecodeError::Tag);
            }
            let host = self.u32()? as usize;
            let artifact = self.u32()? as usize;
            match (targets.get(host), targets.get(artifact)) {
                (Some(host), Some(artifact)) => Ok((*host, *artifact)),
                _ => Err(DecodeError::Tag),
            }
        }
    }
}

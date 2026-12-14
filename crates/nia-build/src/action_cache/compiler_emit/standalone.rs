// SPDX-License-Identifier: GPL-3.0-or-later
//! Standalone executable actions share the build cache's validated references.
use super::super::compiler_check::{
    CompilerInputs, optimization_tag, profile_tag, target_identity,
};
use super::*;
use nia_driver::{
    Driver, DriverError, ExecutableArtifact, ExecutableCacheRestore, LinkExecutableRequest,
    LinkTimeOptimization, NiaOptimizationLevel, RootScope, TimingMode,
};

/// Emits a standalone executable. A restored output needs no diagnostic rendering.
/// Requests for an optimization report always run the optimizer.
pub fn emit_executable(
    driver: &Driver,
    mut request: LinkExecutableRequest,
    optimization_report: bool,
) -> Result<Option<ExecutableArtifact>, DriverError> {
    let config = driver.config();
    let Some(root) = config
        .artifact_cache_dir
        .as_ref()
        .filter(|_| !optimization_report && !config.verify_frontend_cache)
    else {
        return driver.link_executable(request).result.map(Some);
    };
    if let Some(runtime) = request.check.runtime.source() {
        request.link_options.entry = Some(runtime.entry_point().linker_symbol().to_owned());
    }
    let Some(environment) = driver.executable_cache_environment_for(&request.link_options) else {
        return driver.link_executable(request).result.map(Some);
    };
    let cpu = driver.cpu_identity()?;
    let cache = CompilerEmitCache::new_with_lock_observer(root.clone(), None);
    // A development compiler can change without a version or epoch bump.
    let Some(action) = standalone_action(&request) else {
        return driver.link_executable(request).result.map(Some);
    };
    let identity = |manifest: &SourceInputManifest| {
        standalone_identity(driver, &request, &action, &cpu, environment, manifest)
    };
    let timings = request.check.timings;
    let restored = nia_timing::time_stage(
        timings,
        nia_timing::TimingLevel::Summary,
        "emit_executable_lookup",
        || {
            // Avoid replaying the loader on a cold invocation. A directory
            // only indicates a candidate, never a validated result.
            let Some(key) = action_fingerprint(&action) else {
                return false;
            };
            if !cache.key_dir(key).is_dir() {
                return false;
            }
            let Ok(manifest) = driver.source_input_manifest(&request.check).result else {
                return false;
            };
            let restore = |manifest: &SourceInputManifest| {
                let Some(key) = identity(manifest) else {
                    return false;
                };
                let Ok(CompilerEmitCacheLookup::Hit(reference)) = cache.lookup(&key) else {
                    return false;
                };
                match driver.restore_executable_cache(
                    reference,
                    &request.link_options,
                    &request.output,
                ) {
                    ExecutableCacheRestore::Hit => true,
                    _ => {
                        let _ = cache.retire(&key, reference);
                        false
                    }
                }
            };
            if restore(&manifest) {
                return true;
            }
            // The loader-only manifest is a conservative precheck. Provider
            // replay during body checking can discover more runtime modules,
            // so retry with the exact closure used by compiler emit.
            let Ok(checked) = driver
                .check_with_source_manifest(request.check.clone(), RootScope::Entry)
                .result
            else {
                return false;
            };
            restore(&checked.source_manifest)
        },
    );
    if timings != TimingMode::Off {
        nia_timing::emit_counter("build.standalone_emit_hits", u64::from(restored));
    }
    if restored {
        return Ok(None);
    }
    let linked = driver
        .link_executable_with_source_manifest(request.clone())
        .result?;
    if linked.artifact.diagnostics.is_empty()
        && let Some(reference) = linked.artifact.cache_reference
        && let Some(key) = identity(&linked.source_manifest)
        && cache.publish(&key, reference).is_err()
        && timings != TimingMode::Off
    {
        nia_timing::emit_counter("build.standalone_emit_publish_failures", 1);
    }
    Ok(Some(linked.artifact))
}

fn standalone_action(request: &LinkExecutableRequest) -> Option<Vec<u8>> {
    let mut compiler = fs::File::open(std::env::current_exe().ok()?).ok()?;
    let mut hasher = blake3::Hasher::new();
    hasher.update_reader(&mut compiler).ok()?;
    // Plan actions use ACTION_IDENTITY. Standalone actions are scoped to
    // the existing executable binding format and its compiler image.
    let mut action = COMPILER_EMIT_ENTRY.magic.to_vec();
    action.extend_from_slice(hasher.finalize().as_bytes());
    write_text(
        &mut action,
        request.check.entry_path.identity_ref().normalized_path(),
    );
    Some(action)
}

fn standalone_identity(
    driver: &Driver,
    request: &LinkExecutableRequest,
    action: &[u8],
    cpu: &str,
    environment: ExecutableCacheEnvironment,
    manifest: &SourceInputManifest,
) -> Option<CompilerEmitCacheIdentity> {
    let check = &request.check;
    let config = driver.config();
    let mut module = action.to_vec();
    let mappings = nia_compiler_query::frontend_module_map_fingerprint(&check.module_map);
    write_fingerprint(&mut module, QueryFingerprint::from_parts(mappings.parts()));
    let mut package_roots = Vec::new();
    write_text(
        &mut package_roots,
        &check
            .current_package
            .as_ref()
            .map(|id| id.canonical_text())
            .unwrap_or_default(),
    );
    if let Some(packages) = check.source_packages.fingerprint() {
        write_fingerprint(&mut package_roots, packages);
    }
    let profile = profile_tag(check.profile);
    let compilation_mode = match check.compilation_mode {
        nia_driver::CompilationMode::Normal => 0,
        nia_driver::CompilationMode::Test => 1,
    };
    let optimization = optimization_tag(match check.optimization {
        NiaOptimizationLevel::O0 => crate::OptimizationMode::O0,
        NiaOptimizationLevel::O1 => crate::OptimizationMode::O1,
        NiaOptimizationLevel::O2 => crate::OptimizationMode::O2,
        NiaOptimizationLevel::O3 => crate::OptimizationMode::O3,
        NiaOptimizationLevel::Os => crate::OptimizationMode::Os,
        NiaOptimizationLevel::Oz => crate::OptimizationMode::Oz,
    });
    let target = target_identity(&config.artifact_target, cpu);
    let runtime = u8::from(check.runtime.source().is_some());
    let mut configuration = vec![match request.link_time_optimization {
        LinkTimeOptimization::Off => 0,
        LinkTimeOptimization::Thin => 1,
        LinkTimeOptimization::Full => 2,
    }];
    if let Some(spec) = check.runtime.source() {
        write_text(&mut configuration, spec.entry_point().module_identity());
        write_text(&mut configuration, spec.entry_point().definition_name());
        for export in spec.required_exports() {
            write_text(&mut configuration, export.module_identity());
            write_text(&mut configuration, export.definition_name());
        }
    }
    if let Some(archives) = request.link_options.static_archive_inputs_fingerprint() {
        write_fingerprint(
            &mut configuration,
            QueryFingerprint::from_parts(archives.parts()),
        );
    }
    let compiler = CompilerCheckCacheIdentity::from_inputs(
        CompilerInputs {
            action: action.to_vec(),
            module,
            package_roots,
            target,
            profile,
            compilation_mode,
            optimization,
            runtime,
            configuration,
        },
        manifest,
        config.toolchain.identity(),
    )?;
    CompilerEmitCacheIdentity::from_components(
        compiler,
        action.to_vec(),
        b"exe".to_vec(),
        request.output.as_os_str().as_encoded_bytes().to_vec(),
        environment,
        &[],
    )
}

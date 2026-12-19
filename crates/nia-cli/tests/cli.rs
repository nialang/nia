// SPDX-License-Identifier: GPL-3.0-or-later
//! One libtest queue lets independent suites share compiler permits.
mod build_cases;
mod c_abi;
mod c_interop;
mod clean;
mod command_cases;
mod commands;
mod compiler_builtins;
mod const_recursion;
mod cpu_features;
mod cross_targets;
mod diagnostic_failures;
mod documentation;
mod emit_exe_aggregates;
mod emit_exe_atomic;
mod emit_exe_callables;
mod emit_exe_dead_code;
mod emit_exe_fs;
mod emit_exe_intrinsics;
mod emit_exe_io;
mod emit_exe_linux_forms;
mod emit_exe_patterns;
mod emit_exe_process;
mod emit_exe_startup;
mod emit_exe_traits;
mod emit_exe_windows;
mod enum_equality;
mod examples_run;
mod inline_always;
mod linker_cases;
mod native_library;
mod optimization_cases;
mod project_commands;
mod resource_lifetime;
mod standalone_emit;
mod std_ascii;
mod std_build_command_cache;
mod std_build_dynamic_args;
mod std_build_errors;
mod std_build_ownership;
mod std_build_probes;
mod std_build_targets;
mod std_cmp;
mod std_cpu;
mod std_diagnostics;
mod std_error;
mod std_hash_algorithms;
mod std_hash_map;
mod std_hash_set;
mod std_iter;
mod std_log;
mod std_mem_allocator_core;
mod std_mem_allocators;
mod std_mem_array_list;
mod std_mem_intrinsics;
mod std_mem_layout;
mod std_mem_pool_allocator;
mod std_numeric_contracts;
mod std_option_ok_or;
mod std_optional;
mod std_package;
mod std_slice;
mod std_sort;
mod std_string;
mod std_time;
mod std_tree_map;
mod support;
mod target_layouts;
mod test_steps;
mod toolchain_relocation;
mod trap_reports;
mod vector_abi;
mod workspace;

// Cargo's automatic discovery is off so a new suite needs a module here.
#[test]
fn every_suite_is_registered() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    for entry in std::fs::read_dir(root).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|ext| ext == "rs") && !path.ends_with("cli.rs") {
            let name = path.file_stem().unwrap().to_str().unwrap();
            let declaration = format!("mod {name};");
            assert!(
                include_str!("cli.rs")
                    .lines()
                    .any(|line| line.trim() == declaration),
                "register {} in tests/cli.rs",
                path.display()
            );
        }
    }
}

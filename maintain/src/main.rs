use std::env;
use std::path::PathBuf;
use std::process::ExitCode;

use nia_maintain::audit::{compatibility, std_build_host, system_imports};
use nia_maintain::baseline::{build, compare, competitive, compiler};
use nia_maintain::report::{crate_boundaries, llvm_ir, storage};
use nia_maintain::{MaintainResult, parse_usize, repository_root};

const USAGE: &str = "\
usage: nia-maintain <command> [options]

commands:
  audit compatibility      check compatibility identities
  audit std-build-host     check the std build-host closure
  audit system-imports     check system import descriptions against the sources
  report crate-boundaries  report workspace crate evidence
  report llvm-ir           rank generated LLVM IR modules and functions
  report storage            inventory build, test, cache, and CI storage
  baseline compiler        collect compiler performance samples
  baseline competitive     compare Nia, Rust, and Zig toolchains on fixed workloads
  baseline compare         compare compiler performance samples
  baseline build           collect the representative build baseline
  check                    run every fast repository audit";

fn take_value(arguments: &[String], index: &mut usize, option: &str) -> MaintainResult<String> {
    *index += 1;
    arguments
        .get(*index)
        .cloned()
        .ok_or_else(|| format!("{option} requires a value"))
}

fn compatibility_command(arguments: &[String]) -> MaintainResult<()> {
    let mut root = repository_root();
    let mut index = 0;
    while index < arguments.len() {
        match arguments[index].as_str() {
            "--root" => root = PathBuf::from(take_value(arguments, &mut index, "--root")?),
            option => return Err(format!("unknown compatibility audit option: {option}")),
        }
        index += 1;
    }
    compatibility::run(&root)
}

fn std_build_host_command(arguments: &[String]) -> MaintainResult<()> {
    let root = repository_root();
    let mut options = std_build_host::Options::for_repository(&root);
    let mut index = 0;
    while index < arguments.len() {
        match arguments[index].as_str() {
            "--print" => options.print = true,
            "--snapshot" => {
                options.snapshot = PathBuf::from(take_value(arguments, &mut index, "--snapshot")?)
            }
            option => return Err(format!("unknown std build-host audit option: {option}")),
        }
        index += 1;
    }
    std_build_host::run(&root, &options)
}

fn crate_boundaries_command(arguments: &[String]) -> MaintainResult<()> {
    let mut options = crate_boundaries::Options::default();
    let mut index = 0;
    while index < arguments.len() {
        let option = arguments[index].as_str();
        match option {
            "--max-rust-loc" => {
                let value = take_value(arguments, &mut index, option)?;
                options.max_rust_loc = Some(parse_usize(&value, option)?);
            }
            "--max-production-dependents" => {
                let value = take_value(arguments, &mut index, option)?;
                options.max_production_dependents = Some(parse_usize(&value, option)?);
            }
            _ => return Err(format!("unknown crate-boundaries option: {option}")),
        }
        index += 1;
    }
    crate_boundaries::run(&repository_root(), &options)
}

fn llvm_ir_command(arguments: &[String]) -> MaintainResult<()> {
    let mut input = None;
    let mut json = false;
    let mut limit = 20;
    let mut index = 0;
    while index < arguments.len() {
        let option = arguments[index].as_str();
        match option {
            "--json" => json = true,
            "--limit" => {
                let value = take_value(arguments, &mut index, option)?;
                limit = parse_usize(&value, option)?;
            }
            value if value.starts_with('-') => {
                return Err(format!("unknown llvm-ir report option: {value}"));
            }
            value if input.is_none() => input = Some(PathBuf::from(value)),
            value => return Err(format!("unexpected llvm-ir report argument: {value}")),
        }
        index += 1;
    }
    let Some(input) = input else {
        return Err("usage: nia-maintain report llvm-ir <file> [--limit N] [--json]".to_owned());
    };
    llvm_ir::run(&input, limit, json)
}

fn storage_command(arguments: &[String]) -> MaintainResult<()> {
    let root = repository_root();
    let options = storage_options(&root, arguments)?;
    storage::run(&options)
}

fn storage_options(
    root: &std::path::Path,
    arguments: &[String],
) -> MaintainResult<storage::Options> {
    let mut options = storage::Options::for_repository(root);
    let mut measure = false;
    let mut max_depth = None;
    let mut max_entries = None;
    let mut max_descendants = None;
    let mut index = 0;
    while index < arguments.len() {
        let option = arguments[index].as_str();
        match option {
            "--root" => options.root = PathBuf::from(take_value(arguments, &mut index, option)?),
            "--entry" => {
                let name = take_value(arguments, &mut index, option)?;
                if std::path::Path::new(&name).file_name() != Some(name.as_ref()) {
                    return Err("--entry requires one immediate child name".to_owned());
                }
                if options.entry.replace(name).is_some() {
                    return Err("--entry may only be given once".to_owned());
                }
            }
            "--age" => options.include_age = true,
            "--older-than-days" => {
                let value = take_value(arguments, &mut index, option)?;
                options.older_than_days = Some(parse_usize(&value, option)? as u64);
            }
            "--measure-bytes" => measure = true,
            "--group-cargo" => options.group_cargo = true,
            "--max-depth" => {
                let value = take_value(arguments, &mut index, option)?;
                max_depth = Some(parse_usize(&value, option)?);
            }
            "--max-entries" => {
                let value = take_value(arguments, &mut index, option)?;
                max_entries = Some(parse_usize(&value, option)?);
            }
            "--max-descendants" => {
                let value = take_value(arguments, &mut index, option)?;
                max_descendants = Some(parse_usize(&value, option)?);
            }
            "--json" => options.json = true,
            _ => return Err(format!("unknown storage report option: {option}")),
        }
        index += 1;
    }
    if measure || max_depth.is_some() || max_entries.is_some() || max_descendants.is_some() {
        if !measure {
            return Err("storage traversal limits require --measure-bytes".to_owned());
        }
        let max_depth = max_depth.ok_or("--measure-bytes requires --max-depth")?;
        let max_entries = max_entries.ok_or("--measure-bytes requires --max-entries")?;
        let mut limits = storage::Measure::new(max_depth, max_entries)?;
        if let Some(cap) = max_descendants {
            limits = limits.with_descendant_limit(cap)?;
        }
        options.measure = Some(limits);
    }
    Ok(options)
}

fn parse_f64(value: &str, option: &str) -> MaintainResult<f64> {
    value
        .parse()
        .map_err(|_| format!("{option} requires a number, found {value:?}"))
}

fn compiler_baseline_command(arguments: &[String]) -> MaintainResult<()> {
    let root = repository_root();
    let mut options = compiler::Options::for_repository(&root);
    let mut index = 0;
    while index < arguments.len() {
        let option = arguments[index].as_str();
        match option {
            "--compiler" => {
                options.compiler = PathBuf::from(take_value(arguments, &mut index, option)?)
            }
            "--resource-root" => {
                options.resource_root = PathBuf::from(take_value(arguments, &mut index, option)?)
            }
            "--compiler-source-root" => {
                options.compiler_source_root =
                    PathBuf::from(take_value(arguments, &mut index, option)?)
            }
            "--output" => {
                options.output = PathBuf::from(take_value(arguments, &mut index, option)?)
            }
            "--repeat" => {
                let value = take_value(arguments, &mut index, option)?;
                options.repeat = parse_usize(&value, option)?;
            }
            "--no-build" => options.build_compiler = false,
            "--runner-class" => {
                options.runner_class = Some(take_value(arguments, &mut index, option)?)
            }
            "--workload" => options
                .workloads
                .push(take_value(arguments, &mut index, option)?),
            _ => return Err(format!("unknown compiler baseline option: {option}")),
        }
        index += 1;
    }
    compiler::run(&root, &options)
}

fn competitive_baseline_command(arguments: &[String]) -> MaintainResult<()> {
    let root = repository_root();
    let mut options = competitive::Options::for_repository(&root);
    let mut index = 0;
    while index < arguments.len() {
        let option = arguments[index].as_str();
        match option {
            "--nia" => options.nia = PathBuf::from(take_value(arguments, &mut index, option)?),
            "--rustc" => options.rustc = PathBuf::from(take_value(arguments, &mut index, option)?),
            "--cargo" => options.cargo = PathBuf::from(take_value(arguments, &mut index, option)?),
            "--zig" => options.zig = PathBuf::from(take_value(arguments, &mut index, option)?),
            "--time" => options.time = PathBuf::from(take_value(arguments, &mut index, option)?),
            "--resource-root" => {
                options.resource_root = PathBuf::from(take_value(arguments, &mut index, option)?)
            }
            "--output" => {
                options.output = Some(PathBuf::from(take_value(arguments, &mut index, option)?))
            }
            "--repeat" => {
                let value = take_value(arguments, &mut index, option)?;
                options.repeat = parse_usize(&value, option)?;
            }
            "--timeout-seconds" => {
                let value = take_value(arguments, &mut index, option)?;
                options.timeout_seconds = value.parse().map_err(|_| {
                    format!("{option} requires a non-negative integer, found {value:?}")
                })?;
            }
            "--profile" => {
                options
                    .profiles
                    .push(competitive::Profile::parse(&take_value(
                        arguments, &mut index, option,
                    )?)?);
            }
            "--workload" => options
                .workloads
                .push(take_value(arguments, &mut index, option)?),
            "--no-build" => options.build_compiler = false,
            _ => return Err(format!("unknown competitive baseline option: {option}")),
        }
        index += 1;
    }
    competitive::run(&root, &options)
}

fn compare_baseline_command(arguments: &[String]) -> MaintainResult<bool> {
    let mut positional = Vec::new();
    let mut max_wall_regression = 50.0;
    let mut max_rss_regression = 30.0;
    let mut max_query_regression = 5.0;
    let mut max_allocation_regression = 20.0;
    let mut allow_machine_mismatch = false;
    let mut index = 0;
    while index < arguments.len() {
        let option = arguments[index].as_str();
        match option {
            "--max-wall-regression" => {
                let value = take_value(arguments, &mut index, option)?;
                max_wall_regression = parse_f64(&value, option)?;
            }
            "--max-rss-regression" => {
                let value = take_value(arguments, &mut index, option)?;
                max_rss_regression = parse_f64(&value, option)?;
            }
            "--max-query-regression" => {
                let value = take_value(arguments, &mut index, option)?;
                max_query_regression = parse_f64(&value, option)?;
            }
            "--max-allocation-regression" => {
                let value = take_value(arguments, &mut index, option)?;
                max_allocation_regression = parse_f64(&value, option)?;
            }
            "--allow-machine-mismatch" => allow_machine_mismatch = true,
            value if value.starts_with('-') => {
                return Err(format!("unknown baseline comparison option: {value}"));
            }
            value => positional.push(PathBuf::from(value)),
        }
        index += 1;
    }
    let [baseline, candidate] = positional.as_slice() else {
        return Err(
            "usage: nia-maintain baseline compare <baseline.json> <candidate.json> [options]"
                .to_owned(),
        );
    };
    compare::run(&compare::Options {
        baseline: baseline.clone(),
        candidate: candidate.clone(),
        max_wall_regression,
        max_rss_regression,
        max_query_regression,
        max_allocation_regression,
        allow_machine_mismatch,
    })
}

fn build_baseline_command(arguments: &[String]) -> MaintainResult<()> {
    let root = repository_root();
    let mut options = build::Options::for_repository(&root);
    let mut index = 0;
    while index < arguments.len() {
        let option = arguments[index].as_str();
        match option {
            "--nia" => options.nia = PathBuf::from(take_value(arguments, &mut index, option)?),
            "--resource-root" => {
                options.resource_root = PathBuf::from(take_value(arguments, &mut index, option)?)
            }
            "--fixture" => {
                options.fixture = PathBuf::from(take_value(arguments, &mut index, option)?)
            }
            "--runner-fixture" => {
                options.runner_fixture = PathBuf::from(take_value(arguments, &mut index, option)?)
            }
            "--output" => {
                options.output = PathBuf::from(take_value(arguments, &mut index, option)?)
            }
            "--timeout-seconds" => {
                let value = take_value(arguments, &mut index, option)?;
                options.timeout_seconds = value.parse().map_err(|_| {
                    format!("{option} requires a non-negative integer, found {value:?}")
                })?;
            }
            "--repetitions" => {
                let value = take_value(arguments, &mut index, option)?;
                options.repetitions = parse_usize(&value, option)?;
            }
            "--keep-workspace" => options.keep_workspace = true,
            "--no-build" => options.build_compiler = false,
            _ => return Err(format!("unknown build baseline option: {option}")),
        }
        index += 1;
    }
    build::run(&root, &options)
}

fn check(arguments: &[String]) -> MaintainResult<()> {
    if !arguments.is_empty() {
        return Err("usage: nia-maintain check".to_owned());
    }
    let root = repository_root();
    compatibility::run(&root)?;
    std_build_host::run(&root, &std_build_host::Options::for_repository(&root))?;
    system_imports::run(&root)
}

fn dispatch(arguments: &[String]) -> MaintainResult<bool> {
    match arguments {
        [] => {
            println!("{USAGE}");
            Ok(true)
        }
        [help] if help == "--help" || help == "-h" => {
            println!("{USAGE}");
            Ok(true)
        }
        [first, second, rest @ ..] if first == "audit" && second == "compatibility" => {
            compatibility_command(rest).map(|()| true)
        }
        [first, second, rest @ ..] if first == "audit" && second == "std-build-host" => {
            std_build_host_command(rest).map(|()| true)
        }
        [first, second, rest @ ..] if first == "audit" && second == "system-imports" => {
            if !rest.is_empty() {
                return Err("usage: nia-maintain audit system-imports".to_owned());
            }
            system_imports::run(&repository_root()).map(|()| true)
        }
        [first, second, rest @ ..] if first == "report" && second == "crate-boundaries" => {
            crate_boundaries_command(rest).map(|()| true)
        }
        [first, second, rest @ ..] if first == "report" && second == "llvm-ir" => {
            llvm_ir_command(rest).map(|()| true)
        }
        [first, second, rest @ ..] if first == "report" && second == "storage" => {
            storage_command(rest).map(|()| true)
        }
        [first, second, rest @ ..] if first == "baseline" && second == "compiler" => {
            compiler_baseline_command(rest).map(|()| true)
        }
        [first, second, rest @ ..] if first == "baseline" && second == "competitive" => {
            competitive_baseline_command(rest).map(|()| true)
        }
        [first, second, rest @ ..] if first == "baseline" && second == "compare" => {
            compare_baseline_command(rest)
        }
        [first, second, rest @ ..] if first == "baseline" && second == "build" => {
            build_baseline_command(rest).map(|()| true)
        }
        [command, rest @ ..] if command == "check" => check(rest).map(|()| true),
        _ => Err(format!(
            "unknown maintenance command: {}\n{USAGE}",
            arguments.join(" ")
        )),
    }
}

fn main() -> ExitCode {
    let arguments = env::args().skip(1).collect::<Vec<_>>();
    match dispatch(&arguments) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_lists_owned_command_groups() {
        assert!(USAGE.contains("audit compatibility"));
        assert!(USAGE.contains("report crate-boundaries"));
        assert!(USAGE.contains("report llvm-ir"));
        assert!(USAGE.contains("report storage"));
        assert!(USAGE.contains("baseline competitive"));
        assert!(USAGE.contains("check"));
    }

    #[test]
    fn numeric_options_reject_negative_values() {
        let error = crate_boundaries_command(&["--max-rust-loc".to_owned(), "-1".to_owned()])
            .expect_err("negative source size should fail");
        assert!(error.contains("non-negative integer"));
    }

    #[test]
    fn storage_measurement_requires_explicit_bounded_limits() {
        let root = PathBuf::from("repository");
        let error = storage_options(&root, &["--measure-bytes".to_owned()])
            .expect_err("measurement requires explicit limits");
        assert!(error.contains("--max-depth"));

        let options = storage_options(
            &root,
            &[
                "--measure-bytes".to_owned(),
                "--max-depth".to_owned(),
                "2".to_owned(),
                "--max-entries".to_owned(),
                "1000".to_owned(),
            ],
        )
        .expect("valid bounded measurement options");
        assert!(options.measure.is_some());

        let error = storage_options(
            &root,
            &[
                "--measure-bytes".to_owned(),
                "--max-depth".to_owned(),
                "65".to_owned(),
                "--max-entries".to_owned(),
                "1".to_owned(),
            ],
        )
        .expect_err("depth is capped");
        assert!(error.contains("must not exceed 64"));
    }
}

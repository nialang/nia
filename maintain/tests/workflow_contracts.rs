use std::fs;
use std::path::{Path, PathBuf};

fn repository_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .canonicalize()
        .unwrap()
}

fn workflow(name: &str) -> String {
    fs::read_to_string(repository_root().join(".github/workflows").join(name)).unwrap()
}

#[test]
fn every_workflow_artifact_upload_has_explicit_retention() {
    let workflows = repository_root().join(".github/workflows");
    let mut upload_count = 0;
    for entry in fs::read_dir(&workflows).expect("read workflow directory") {
        let path = entry.expect("workflow entry").path();
        if !path
            .extension()
            .is_some_and(|extension| extension == "yml" || extension == "yaml")
        {
            continue;
        }
        let source = fs::read_to_string(&path).expect("read workflow source");
        let lines = source.lines().collect::<Vec<_>>();
        for (index, line) in lines.iter().enumerate() {
            if !line.trim().starts_with("uses: actions/upload-artifact@") {
                continue;
            }
            upload_count += 1;
            let end = lines[index + 1..]
                .iter()
                .position(|line| line.starts_with("      - name:"))
                .map_or(lines.len(), |offset| index + 1 + offset);
            let block = &lines[index..end];
            let retention = block
                .iter()
                .find_map(|line| line.trim().strip_prefix("retention-days:").map(str::trim));
            let retention = retention
                .unwrap_or_else(|| {
                    panic!(
                        "{} upload at line {} has no retention",
                        path.display(),
                        index + 1
                    )
                })
                .parse::<u32>()
                .unwrap_or_else(|_| panic!("{} upload has invalid retention", path.display()));
            assert!(
                retention > 0,
                "{} upload retention must be positive",
                path.display()
            );
        }
    }
    assert!(upload_count > 0, "expected workflow artifact upload steps");
}

#[test]
fn build_std_workflow_runs_complete_rust_maintenance_and_correctness_gates() {
    let workflow = workflow("build-std.yml");
    for path in [
        ".cargo/**",
        "Cargo.lock",
        "Cargo.toml",
        "crates/**",
        "lib/**",
        "examples/**",
        "benchmarks/build/**",
        ".github/actions/windows-editor-smoke/**",
        "editors/**",
        "assets/brand/**",
        "maintain/**",
    ] {
        assert!(
            workflow.contains(&format!("      - \"{path}\"")),
            "missing trigger {path}"
        );
    }
    for command in [
        "cargo maintain check",
        "cargo maintain baseline build",
        "cargo fmt --all -- --check",
        "cargo clippy --workspace --all-targets -- -D warnings",
        "cargo check --workspace --all-targets",
        "cargo test --workspace --no-fail-fast",
        "cargo test -p nia-cli --test cli --no-default-features -- --nocapture build_cases:: toolchain_relocation:: commands::",
    ] {
        assert!(workflow.contains(command), "missing command {command}");
    }
    // Clang is the reference for the target C calling conventions.
    assert!(workflow.contains("llvm-23-dev libpolly-23-dev lld-23 clang-23"));
    // aarch64 Linux executables run under user-mode QEMU.
    assert!(workflow.contains("qemu-user-static"));
    // Executables link with LLD by default, so its drivers must be on PATH.
    assert!(workflow.contains("echo \"/usr/lib/llvm-23/bin\" >> \"${GITHUB_PATH}\""));
    assert!(workflow.contains("uses: ./.github/actions/windows-editor-smoke"));
    assert!(workflow.contains("server: ${{ steps.editor-toolchain.outputs.server }}"));
    assert!(!workflow.contains("report[\"acceptance\"][\"passed\"]"));
    assert!(workflow.contains("actions/upload-artifact@v7"));
}

#[test]
fn build_std_workflow_runs_the_windows_static_llvm_matrix() {
    let workflow = workflow("build-std.yml");
    let build_script = fs::read_to_string(repository_root().join("tools/llvm/build-static.ps1"))
        .expect("read Windows LLVM build script");
    assert!(workflow.contains("name: Windows x64 correctness matrix"));
    assert!(workflow.contains("runs-on: windows-2022"));
    assert!(workflow.contains("tools/llvm/build-static.ps1"));
    // The cached prefix also depends on the shared Windows scripts.
    assert!(workflow.contains("hashFiles('tools/llvm/build-static.ps1', 'tools/windows/*.ps1')"));
    let verify = workflow
        .find("- name: Verify static LLVM and Windows linker")
        .unwrap();
    let save = workflow
        .find("- name: Save verified static LLVM prefix")
        .unwrap();
    let suite = workflow
        .find("- name: Run Windows workspace tests")
        .unwrap();
    assert!(verify < save && save < suite);
    assert!(workflow.contains("uses: actions/cache/restore@v6"));
    assert!(workflow.contains("uses: actions/cache/save@v6"));
    assert!(workflow.contains("VsDevCmd.bat"));
    assert!(!workflow.contains("windows-env.ps1"));
    for command in [
        "cargo maintain check",
        "cargo fmt --all -- --check",
        "cargo clippy --workspace --all-targets --no-default-features --target x86_64-pc-windows-msvc -- -D warnings",
        "cargo test --workspace --no-default-features --target x86_64-pc-windows-msvc --no-fail-fast",
        "cargo test -p nia-cli --test cli --no-default-features --target x86_64-pc-windows-msvc -- --nocapture diagnostic_failures::",
        "cargo build --release -p nia-cli --no-default-features --target x86_64-pc-windows-msvc",
    ] {
        assert!(
            workflow.contains(command),
            "missing Windows command {command}"
        );
    }
    assert!(workflow.contains("LLVM_SYS_231_PREFIX"));
    assert!(workflow.contains("LLVM_ENABLE_PROJECTS: clang;lld"));
    assert!(workflow.contains("CLANG=$env:CLANG"));
    assert!(workflow.contains("target\\x86_64-pc-windows-msvc\\release\\nia.exe"));
    assert!(!workflow.contains("-Lnative="));
    assert!(workflow.contains("llvm-toolchain-noble-23"));
    assert!(build_script.contains("CMAKE_RC_COMPILER"));
    assert!(build_script.contains("CMAKE_MT"));
}

#[test]
fn build_std_workflow_exchanges_and_executes_cross_host_artifacts() {
    let workflow = workflow("build-std.yml");
    for (job, producer, artifact, runner) in [
        (
            "run-windows-cross",
            "correctness",
            "nia-linux-built-windows",
            "windows-2022",
        ),
        (
            "run-linux-cross",
            "windows",
            "nia-windows-built-linux",
            "ubuntu-24.04",
        ),
    ] {
        let job = workflow
            .split(&format!("\n  {job}:\n"))
            .nth(1)
            .expect("cross-execution job")
            .split("\n  run-")
            .next()
            .unwrap();
        assert!(job.contains(&format!("needs: {producer}")));
        assert!(job.contains(&format!("name: {artifact}")));
        assert!(job.contains(&format!("runs-on: {runner}")));
        assert!(job.contains("actions/download-artifact@v8"));
        assert!(job.contains("cross-execution/SHA256SUMS"));
        assert!(job.contains("cross-execution/execution.txt"));
        assert!(job.contains("cross-execution-ok"));
        assert!(job.contains("run_id="));
        assert!(job.contains("job="));
    }
    for command in [
        "--target x86_64-pc-windows-msvc",
        "'x86_64-unknown-linux', 'x86-unknown-linux', 'aarch64-unknown-linux'",
        "maintain/fixtures/cross-execution.nia",
        "for optimization in 0 2",
        "foreach ($optimization in @(0, 2))",
        "Get-FileHash -Algorithm SHA256",
        "(($checksums -join \"`n\") + \"`n\")",
        "shasum -a 256 --check SHA256SUMS",
        "shasum -a 256 \"${executable}\"",
        "$process.WaitForExit(30000)",
        "$process.ExitCode -ne 0",
        "timeout 30s qemu-aarch64-static",
        "timeout 30s \"./${executable}\"",
    ] {
        assert!(workflow.contains(command), "missing command {command}");
    }
    assert!(
        repository_root()
            .join("maintain/fixtures/cross-execution.nia")
            .is_file()
    );
}

#[test]
fn build_std_workflow_exchanges_and_executes_cross_host_darwin_artifacts() {
    let workflow = workflow("build-std.yml");
    let job = workflow
        .split("\n  run-darwin-cross:\n")
        .nth(1)
        .expect("Darwin cross-execution job")
        .split("\n  run-")
        .next()
        .unwrap();
    assert!(job.contains("needs: [correctness, windows]"));
    assert!(job.contains("name: nia-linux-built-darwin"));
    assert!(job.contains("name: nia-windows-built-darwin"));
    for target in ["x86_64-apple-macos", "aarch64-apple-macos"] {
        assert!(
            workflow.contains(&format!("target: {target}")),
            "missing {target}"
        );
    }
    assert!(workflow.contains("probe-${{ matrix.target }}-O${optimization}"));
    for command in [
        "Cross-link Darwin executables on Linux",
        "Cross-link Darwin executables on Windows",
        "name: nia-linux-built-darwin",
        "name: nia-windows-built-darwin",
        "Run cross-host Darwin executables",
        "sha256sum --check SHA256SUMS",
        "sleep 30",
        "kill \"${pid}\"",
        "source=%s",
        "actions/download-artifact@v8",
        "actions/upload-artifact@v7",
    ] {
        assert!(
            workflow.contains(command),
            "missing Darwin cross-execution contract {command}"
        );
    }
    assert!(workflow.contains("runner: macos-15-intel"));
    assert!(workflow.contains("runner: macos-15"));
    assert!(workflow.contains("name: nia-darwin-cross-execution-evidence-${{ matrix.name }}"));
}

#[test]
fn performance_workflow_uses_rust_baselines_and_preserves_evidence() {
    let workflow = workflow("performance.yml");
    for command in [
        "cargo maintain check",
        "cargo maintain baseline compiler",
        "cargo maintain baseline compare",
        "--repeat 3",
        "edit_latency -- --ignored --exact",
        "lsp-edit-latency.json",
        "--runner-class github-hosted-ubuntu-24.04-x64",
    ] {
        assert!(workflow.contains(command), "missing command {command}");
    }
    assert!(!workflow.contains("--allow-machine-mismatch"));
    assert!(workflow.contains("llvm-toolchain-noble-23"));
    for command in [
        "github.event.pull_request.base.sha || github.event.before",
        "git rev-parse --verify \"${BASE_SHA}^{commit}\" 2>/dev/null || true",
        "if test -z \"${resolved_base}\"; then",
        "resolved_base=\"$(git rev-parse --verify HEAD^ 2>/dev/null || true)\"",
        "git worktree add --detach",
        "Build reference compiler",
        "Collect reference baseline on this runner",
        "--compiler \"${{ steps.main_baseline.outputs.source }}/target/release/nia\"",
        "--resource-root \"${{ steps.main_baseline.outputs.source }}/lib\"",
        "--compiler-source-root \"${{ steps.main_baseline.outputs.source }}\"",
        "reference.json",
        "reference.log",
        "rm -rf target/nia-perf",
    ] {
        assert!(
            workflow.contains(command),
            "missing paired baseline {command}"
        );
    }
    assert!(
        workflow.find("rm -rf target/nia-perf")
            < workflow.find("Collect reference baseline on this runner")
    );
    assert!(!workflow.contains("gh run download"));
    let reference = workflow
        .split("      - name: Collect reference baseline on this runner\n")
        .nth(1)
        .unwrap()
        .split("      - name:")
        .next()
        .unwrap();
    assert!(!reference.contains("working-directory:"));
    assert!(reference.contains("--no-build"));
    assert!(
        workflow.find("Build reference compiler")
            < workflow.find("Collect reference baseline on this runner")
    );
    assert!(
        workflow.find("Collect reference baseline on this runner")
            < workflow.find("Collect candidate baseline")
    );
    assert!(workflow.contains("name: nia-perf-baseline"));
    assert!(workflow.contains("steps.comparison.outcome"));
    assert!(workflow.contains("name: nia-perf-candidate"));
    assert!(workflow.contains("retention-days: 90"));
}

#[test]
fn git_fuzz_artifacts_have_bounded_failure_retention() {
    let workflow = workflow("git-fuzz.yml");
    let upload = workflow
        .split("      - name: Upload minimized crash inputs\n")
        .nth(1)
        .expect("fuzz artifact upload step")
        .split("\n      - name:")
        .next()
        .expect("fuzz upload body");
    assert!(upload.contains("if: failure()"));
    assert!(upload.contains("path: crates/nia-git/fuzz/artifacts/"));
    assert!(upload.contains("retention-days: 14"));
}

#[test]
fn git_parser_regressions_have_bounded_retention() {
    let workflow = workflow("git-parsers.yml");
    let upload = workflow
        .split("      - name: Upload minimized property cases\n")
        .nth(1)
        .expect("property artifact upload step")
        .split("\n      - name:")
        .next()
        .expect("property upload body");
    assert!(upload.contains("if: always()"));
    assert!(upload.contains("path: crates/nia-git/**/proptest-regressions/"));
    assert!(upload.contains("retention-days: 14"));
}

#[test]
fn release_workflow_publishes_the_supported_host_matrix() {
    let workflow = workflow("release.yml");
    assert!(workflow.contains("      - \"v*\""));
    assert!(workflow.contains("  workflow_dispatch:"));
    assert!(workflow.contains("permissions:\n  contents: write"));
    assert!(workflow.contains("tools/llvm/build-static.sh"));
    assert!(workflow.contains("tools/llvm/build-static.ps1"));
    assert!(workflow.contains("cargo maintain check"));
    assert!(workflow.contains("ubuntu-24.04-arm"));
    assert!(workflow.contains("Validate formal release tag"));
    assert!(workflow.contains("cmp -s \"nia-source/${workflow}\" \"release-tools/${workflow}\""));
    assert!(workflow.contains("gh workflow run release.yml --ref %s -f release_tag=%s"));
    assert!(workflow.contains("^v[0-9]+\\.[0-9]+\\.0$"));
    assert!(
        workflow.contains("github.event_name == 'workflow_dispatch' && github.sha || github.ref")
    );
    assert!(workflow.contains(
        "      - name: Check out release source\n        uses: actions/checkout@v7\n        with:\n          ref: ${{ needs.validate.outputs.tag }}\n          path: nia-source"
    ));
    assert!(workflow.contains(
        "      - name: Check out release tooling\n        uses: actions/checkout@v7\n        with:\n          ref: ${{ needs.validate.outputs.tag }}\n          path: release-tools"
    ));
    assert!(workflow.contains("../release-tools/tools/release/package.sh"));
    assert!(workflow.contains("release-tools\\tools\\release\\package.ps1"));
    for platform in [
        "linux-x86_64",
        "linux-aarch64",
        "windows-x86_64",
        "windows-aarch64",
        "darwin-x86_64",
        "darwin-aarch64",
    ] {
        assert!(
            workflow.contains(platform),
            "missing release platform {platform}"
        );
    }
    assert!(workflow.contains("uses: ./nia-source/.github/actions/windows-editor-smoke"));
    assert!(workflow.contains("server: ${{ steps.windows-archive.outputs.server }}"));
    assert!(workflow.contains("name: nia-release-${{ matrix.platform }}"));
    assert!(workflow.contains("SHA256SUMS"));
    assert!(workflow.contains("gh release upload"));
    assert!(workflow.contains("gh release create"));
    assert!(workflow.contains(
        "LLVM_ENABLE_PROJECTS: ${{ matrix.platform == 'windows-aarch64' && 'lld' || 'clang;lld' }}"
    ));
    assert!(workflow.contains("--verify-tag"));
    assert!(workflow.contains("--generate-notes"));
    assert!(workflow.contains(
        "hashFiles('release-tools/tools/llvm/build-static.ps1', 'release-tools/tools/windows/*.ps1')"
    ));
    // package.ps1 builds the executables, as package.sh does.
    assert!(!workflow.contains("cargo build --locked --release"));
}

#[test]
fn windows_release_packager_parses_cargo_pkgid_path_form() {
    let script = fs::read_to_string(repository_root().join("tools/release/package.ps1"))
        .expect("read Windows release packaging script");
    assert!(script.contains("$pkgid = & cargo pkgid -p nia-cli"));
    assert!(
        script.contains(
            "if ($LASTEXITCODE -ne 0) { throw 'failed to determine nia-cli package ID' }"
        )
    );
    assert!(
        script.contains(
            "$version = (([string]($pkgid | Select-Object -Last 1)).Trim() -split '#')[-1]"
        )
    );
    assert!(!script.contains("nia-cli@"));
    assert!(script.contains("& (Join-Path $repoRoot 'tools\\release\\build.ps1') -Target $target"));
}

#[test]
fn workflows_have_no_parallel_python_or_node_toolchain() {
    for name in ["build-std.yml", "performance.yml", "platform.yml"] {
        let workflow = workflow(name);
        for forbidden in [
            "python",
            "setup-node",
            "npm",
            "node-version",
            "package-lock.json",
        ] {
            assert!(!workflow.contains(forbidden), "{name} contains {forbidden}");
        }
    }
    let release = workflow("release.yml");
    let release_node_lines = release
        .lines()
        .filter(|line| {
            ["setup-node", "npm", "node-version"]
                .iter()
                .any(|word| line.contains(word))
        })
        .map(str::trim)
        .collect::<Vec<_>>();
    assert_eq!(
        release_node_lines,
        [
            "uses: actions/setup-node@v6",
            "node-version: '24'",
            "run: npm exec --yes --package=@vscode/vsce@4.1.1 -- vsce publish --packagePath \"$VSIX_PATH\" --skip-duplicate",
            "run: npm exec --yes --package=ovsx@0.10.0 -- ovsx publish \"$VSIX_PATH\" --pat \"$OVSX_PAT\" --skip-duplicate",
        ],
        "Node is used only for the gated marketplace publishing job"
    );
    let action = fs::read_to_string(
        repository_root().join(".github/actions/windows-editor-smoke/action.yml"),
    )
    .unwrap();
    assert!(!action.contains("python"));
    let node_lines = action
        .lines()
        .filter(|line| {
            ["setup-node", "npm", "node-version", "package-lock.json"]
                .iter()
                .any(|word| line.contains(word))
        })
        .map(str::trim)
        .collect::<Vec<_>>();
    assert_eq!(
        node_lines,
        [
            "uses: actions/setup-node@v6",
            "node-version: '24'",
            "cache: npm",
            "cache-dependency-path: ${{ inputs.source }}/editors/vscode/package-lock.json",
            "npm.cmd ci",
            "npm.cmd version $env:NIA_EXTENSION_VERSION --no-git-tag-version --allow-same-version",
            "npm.cmd exec --yes --package=@vscode/vsce@4.1.1 -- vsce package --out $env:NIA_SMOKE_VSIX",
        ],
        "Node is used only to package the VS Code extension"
    );
}

#[test]
fn marketplace_publication_is_gated_and_uses_the_verified_version() {
    let workflow = workflow("release.yml");
    let start = workflow
        .find("  publish-marketplaces:")
        .expect("marketplace job exists");
    let market = &workflow[start..];
    for contract in [
        "if: vars.NIA_PUBLISH_MARKETPLACES == 'true'",
        "needs: [validate, package, publish]",
        "contents: read",
        "VSCE_PAT: ${{ secrets.VSCE_PAT }}",
        "OVSX_PAT: ${{ secrets.OVSX_PAT }}",
        "--skip-duplicate",
    ] {
        assert!(
            market.contains(contract),
            "marketplace release misses {contract}"
        );
    }
    let action = fs::read_to_string(
        repository_root().join(".github/actions/windows-editor-smoke/action.yml"),
    )
    .unwrap();
    assert!(action.contains("extension-version:"));
    assert!(action.contains("npm.cmd version $env:NIA_EXTENSION_VERSION"));
    assert!(workflow.contains("extension-version: ${{ needs.validate.outputs.version }}"));
}

#[test]
fn vscode_comment_continuation_uses_the_language_configuration_schema() {
    let configuration =
        fs::read_to_string(repository_root().join("editors/vscode/language-configuration.json"))
            .unwrap();
    assert!(configuration.contains("\"indent\": \"none\""));
    assert!(configuration.contains("\"indent\": \"indentOutdent\""));
    assert!(!configuration.contains("indentAction"));
}

#[test]
fn platform_workflow_runs_both_darwin_execution_matrices() {
    let platform = workflow("platform.yml");
    let (_, workflow) = platform.split_once("\n  darwin:\n").expect("Darwin job");
    for runner in ["macos-15-intel", "macos-15"] {
        assert!(
            workflow
                .lines()
                .any(|line| line.trim() == format!("runner: {runner}")),
            "missing {runner}"
        );
    }
    for target in ["x86_64-apple-macos", "aarch64-apple-macos"] {
        assert!(
            workflow.contains(&format!("target: {target}")),
            "missing {target}"
        );
    }
    for command in [
        "tools/llvm/build-static.sh",
        "LLVM_TARGETS_TO_BUILD: X86;AArch64",
        "cargo maintain check",
        "cargo fmt --all -- --check",
        "cargo clippy -p nia-package-metadata -p nia-cli --tests --no-default-features --features llvm-static -- -D warnings",
        "cargo test -p nia-package-metadata -p nia-cli --tests --no-default-features --features llvm-static",
        "--no-fail-fast -- --nocapture",
        "actions/upload-artifact@v7",
        "2>&1 | tee target/platform-evidence/suite.log",
        "shell: bash",
    ] {
        assert!(workflow.contains(command), "missing command {command}");
    }
    assert!(workflow.contains("MACOSX_DEPLOYMENT_TARGET: \"15.0\""));
    assert!(workflow.contains("LLVM_ENABLE_PROJECTS: clang;lld"));
    assert!(workflow.contains("${{ env.LLVM_TARGETS_TO_BUILD }}-${{ env.LLVM_ENABLE_PROJECTS }}"));
    assert!(
        workflow.contains("CLANG: ${{ github.workspace }}/target/llvm-static/install/bin/clang")
    );
    assert!(workflow.contains("test -x \"${CLANG}\""));
    assert!(workflow.contains("ld64.lld"));
}

#[test]
fn darwin_resource_tests_run_before_packaging_and_preserve_evidence() {
    let platform = workflow("platform.yml");
    let (_, darwin) = platform.split_once("\n  darwin:\n").expect("Darwin job");
    let (before_packaging, after) = darwin.split_once("id: darwin-lsp").unwrap();
    let (_, resources) = before_packaging.split_once("id: darwin-resources").unwrap();
    let step = resources.split("\n      - name:").next().unwrap();
    for required in [
        "shell: bash",
        "cargo clippy --locked -p nia-compat -p nia-query -p nia-test-support --all-targets --no-default-features -- -D warnings",
        "cargo test --locked -p nia-compat -p nia-query -p nia-test-support --lib --no-default-features --no-fail-fast",
        "-- --show-output 2>&1 | tee -a target/platform-evidence/resources.log",
    ] {
        assert!(step.contains(required), "missing resource check {required}");
    }
    assert!(
        after.contains("printf 'resources_status=%s\\n' '${{ steps.darwin-resources.outcome }}'")
    );
    assert!(after.contains("target/platform-evidence/resources.log"));
}

#[test]
fn manual_darwin_resource_check_reuses_native_matrix_and_commands() {
    let platform = workflow("platform.yml");
    let (full, resources) = platform.split_once("\n  darwin-resources-only:\n").unwrap();
    assert!(full.contains("darwin_resources_only:\n"));
    assert!(full.contains("type: boolean\n        default: false"));
    assert_eq!(
        full.matches("if: ${{ !inputs.darwin_resources_only }}")
            .count(),
        2
    );
    assert!(full.contains("matrix: &darwin-matrix"));
    assert!(full.contains("run: &darwin-resource-checks |"));
    for required in [
        "if: inputs.darwin_resources_only",
        "matrix: *darwin-matrix",
        "runs-on: ${{ matrix.runner }}",
        "run: *darwin-resource-checks",
        "NIA_TEST_RESOURCE_TRACE: \"1\"",
        "target/platform-evidence/resources.log",
    ] {
        assert!(resources.contains(required), "missing {required}");
    }
    assert!(!resources.contains("tools/llvm/"));
    assert!(!resources.contains("tools/release/"));
}

#[test]
fn platform_workflow_runs_windows_arm64_natively() {
    let workflow = workflow("platform.yml");
    let job = workflow
        .split("\n  windows-arm64:\n")
        .nth(1)
        .expect("Windows ARM64 job")
        .split("\n  darwin:")
        .next()
        .unwrap();
    for contract in [
        "runs-on: windows-11-arm",
        "The Windows ARM64 matrix must run natively on ARM64.",
        "tools/llvm/build-static.ps1",
        "hashFiles('tools/llvm/build-static.ps1', 'tools/windows/*.ps1')",
        "Microsoft.VisualStudio.Component.VC.Tools.ARM64",
        "-arch=arm64 -host_arch=arm64",
        "LLVM_ENABLE_PROJECTS: lld",
        "cargo clippy --workspace --all-targets --no-default-features --target aarch64-pc-windows-msvc -- -D warnings",
        "cargo test --workspace --no-default-features --target aarch64-pc-windows-msvc --no-fail-fast -- --skip extern_declarations_match_clang_on_every_target",
        "actions/cache/save@v6",
        "actions/upload-artifact@v7",
        "suite_status=${{ steps.arm64-suite.outcome }}",
    ] {
        assert!(
            job.contains(contract),
            "missing Windows ARM64 contract {contract}"
        );
    }
}

#[test]
fn platform_workflow_saves_verified_llvm_before_running_nia_suites() {
    let workflow_text = workflow("platform.yml");
    let workflow = workflow_text
        .split("\n  darwin:\n")
        .nth(1)
        .expect("Darwin job");
    assert!(workflow.contains("actions/cache/restore@v6"));
    assert!(workflow.contains("actions/cache/save@v6"));
    assert!(workflow.contains("key: ${{ steps.llvm-cache.outputs.cache-primary-key }}"));
    let verify = workflow
        .find("- name: Verify static LLVM and Darwin linker")
        .unwrap();
    let save = workflow
        .find("- name: Save verified static LLVM prefix")
        .unwrap();
    let suite = workflow
        .find("- name: Run Darwin package, executable and standard-library suites")
        .unwrap();
    assert!(verify < save && save < suite);
}

#[test]
fn platform_evidence_records_suite_outcome_and_run_identity() {
    let workflow = workflow("platform.yml");
    for field in [
        "id: darwin-suite",
        "printf 'suite_status=%s\\n' '${{ steps.darwin-suite.outcome }}'",
        "printf 'commit=%s\\n' \"${GITHUB_SHA}\"",
        "printf 'run_id=%s\\n' \"${GITHUB_RUN_ID}\"",
        "printf 'job=%s\\n' \"${GITHUB_JOB}\"",
        "printf 'workflow=%s\\n' \"${GITHUB_WORKFLOW}\"",
        "printf 'clang=%s\\n' \"$(\"${CLANG}\" --version | head -n 1)\"",
        "if: always()",
        "actions/upload-artifact@v7",
    ] {
        assert!(workflow.contains(field), "missing evidence field {field}");
    }
}

#[test]
fn release_packaging_removes_partial_outputs_after_failure() {
    let root = repository_root();
    let unix = fs::read_to_string(root.join("tools/release/package.sh")).unwrap();
    for contract in [
        "trap cleanup_failed_release EXIT",
        r#"rm -rf -- "${stage_root}" "${archive}" "${checksums}""#,
        "trap - EXIT",
    ] {
        assert!(
            unix.contains(contract),
            "missing Unix cleanup contract {contract}"
        );
    }

    let windows = fs::read_to_string(root.join("tools/release/package.ps1")).unwrap();
    for contract in [
        "$releaseCompleted = $false",
        "} finally {",
        "Remove-Item -LiteralPath $output -Recurse -Force -ErrorAction SilentlyContinue",
        "$releaseCompleted = $true",
    ] {
        assert!(
            windows.contains(contract),
            "missing Windows cleanup contract {contract}"
        );
    }
}

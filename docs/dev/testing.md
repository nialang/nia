# Testing

Toolchain prerequisites for the tests (LLD, clang 23, i686 multilib, QEMU) are
listed in [Development Setup](setup.md).

## Gates

Run these before submitting a compiler change. They match the correctness jobs
in `.github/workflows/build-std.yml`.

Linux:

```sh
cargo maintain check
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Windows, from an x64 Developer PowerShell (see
[Development Setup](setup.md#windows-msvc)):

```powershell
cargo maintain check
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --no-default-features --target x86_64-pc-windows-msvc -- -D warnings
cargo test --workspace --no-default-features --target x86_64-pc-windows-msvc
```

The explicit `--target` keeps the static-CRT flags off host build scripts;
artifacts land under `target/x86_64-pc-windows-msvc/`.

`cargo maintain check` runs the fast repository audits described in
[`maintain/README.md`](../../maintain/README.md); Cargo owns compilation,
Clippy, and tests. CI does more than the gates:

- `build-std.yml` also checks the workspace for `i686-unknown-linux-gnu` and
  the portable semantic crates for `wasm32-unknown-unknown`, cross-links probe
  programs for Windows and Darwin on Linux and for Linux and Darwin on Windows,
  and runs each probe on a runner of its target system.
- On both Darwin architectures, `platform.yml` checks host memory reporting,
  temporary file and directory ownership, cache coordination and the test
  harness before packaging the language server. The native checks run the
  library tests for `nia-compat`, `nia-query` and `nia-test-support`. Each evidence
  artifact includes `resources_status` and the test output in `resources.log`
  alongside the packaged LSP smoke and package, CLI and standard-library results.
  For a quick native check from a published branch, run
  `gh workflow run platform.yml --ref <branch> -f darwin_resources_only=true`.
  This manual mode runs the same resource checks on Intel and Apple silicon
  with tracing enabled. It skips LLVM, packaging, CLI and Windows jobs.
- `formal.yml` runs `lake build` in `formal/` when a
  [formal model](../../formal/README.md) or the code tied to it changes. Run
  it locally for such a change too.
- `git-parsers.yml` and `git-fuzz.yml` exercise the `nia-git` parser
  boundaries; see [Untrusted Parser Properties](#untrusted-parser-properties).
- `performance.yml` compares compiler performance against a reference
  revision; see [`maintain/performance.md`](../../maintain/performance.md).

## Focused Before Broad

Validate from narrow to broad: owner-level tests for the changed contract, then
direct consumer and cross-phase tests, then the workspace gates, then any
relevant end-to-end, build, runtime, or performance workflow. Run a single
integration suite with, for example:

```sh
cargo test -p nia-cli --test cli -- build_cases::
cargo test -p nia-cli --test cli -- native_library::plugin::
```

On Windows, add `--no-default-features --target x86_64-pc-windows-msvc`
before the standalone `--`.

The CLI integration suites share one test executable. Cargo links it once,
and libtest can schedule work from another suite as soon as a worker is
free. Register each top-level suite in `crates/nia-cli/tests/cli.rs`.
Use `--test cli -- --list` to see the full names for filtering.

## Where Tests Live

| Location | Contents |
| --- | --- |
| `#[cfg(test)]` modules or `src/tests/` in each crate | Unit and owner tests for the owning crate and module. |
| `crates/nia-cli/tests/*.rs` | End-to-end suites for the `nia` binary: commands, `emit_exe_*` executable behavior, `std_*` standard-library behavior, C ABI and interop, cross targets, build system (`build_cases`, `std_build_*`), toolchain relocation, examples (`examples_run`), and documentation code blocks (`documentation`). |
| `crates/nia-cli/tests/cases/` | Data-driven fixture trees (`build`, `commands`, `linker`, `optimization`), each described by a `case.meta` manifest. |
| `crates/nia-driver/tests/cases/` | Driver fixtures for check, codegen, object, executable, LLVM, and persistent-cache cases. A check case's `main.snap` holds its diagnostics; `NIA_UPDATE_SNAPSHOTS=1` rewrites the changed ones instead of failing, for review as a diff. |
| `crates/nia-lsp/src/` | Language-server unit tests; see [Language Server](#language-server) for the stdio tools. |
| `crates/nia-test-support/` | Shared harness: resource accounting, command helpers, owned scratch directories, case manifests. |
| `maintain/tests/`, `maintain/fixtures/` | Maintenance tool contracts and fixtures. |
| `benchmarks/` | Performance workloads; see [`maintain/performance.md`](../../maintain/performance.md). |

Choose a test shape that makes the contract visible. Data-driven suites suit
repeated compiler matrices, edits, diagnostics, and output comparisons.
Hand-written tests suit process, filesystem, toolchain, allocator, and
startup/runtime contracts, where opaque metadata would hide the behavior under
review. Invalidation tests exercise edit sequences and compare observable
products against a clean run, not only cache hits.

In driver tests, `check_program` uses the same module scope as `nia check`.
It checks the local tree and follows dependency demand. Use `check_all_modules`
when asserting diagnostics from unrelated loaded bodies or comparing the
two scopes. Checking every loaded standard library body for each small
fixture adds substantial work and can hide missing provider demands.

## Test Profile

The `test` profile uses `opt-level = 1` because integration tests run Nia as a
compiler, not only as a command parser; debug assertions and overflow checks
stay enabled. The `dev` and `test` profiles keep line tables instead of full
variable debug information to limit disk use. Cargo does not garbage-collect
old target variants, so prune `target/` manually when it grows.

## Resource-Accounted Harness

Libtest keeps its normal platform-selected concurrency. Tests that start a
compiler, LLVM backend, generated build runner, nested build, or other
subprocess go through `nia-test-support` instead of spawning bare commands:

- Run child commands with the `CommandExt` helpers
  (`output_timeout_for_compiler`, `output_timeout_for_build`,
  `output_timeout_for_runtime`, `output_timeout_in_session`). They apply
  timeouts, bounded output, and process-tree cleanup. Each captured stream
  has a 64 MiB limit. The reader drains excess bytes so a writer can finish,
  then fails the test with the stream name and excess size. Assertions never
  receive truncated output. Waiting for pipe closure shares the command
  deadline, including when a descendant inherits a pipe. Unix commands get a
  dedicated process group that receives TERM followed by KILL. Windows
  commands get a new process group and timeout cleanup uses `taskkill /T /F`
  so descendants cannot keep captured output pipes open.
- For interactive tests, use `InteractiveChild::spawn_in_session` for a
  compiler service and `spawn_for_runtime` for a generated program.
  The latter owns a runtime slot until the child is reaped. Use
  `read_byte_and_close_stdout` for a one-byte handshake and `wait_timeout`
  for shutdown. The stderr reader retains the last 4 KiB and drains the
  final bytes within the shutdown deadline. Dropping a running child
  terminates its process tree. For a compiler with custom streams such as
  a pseudo-terminal, use `CommandStatusExt::status_timeout_for_compiler`.
- A test that issues several compiler or build commands holds one session from
  `acquire_test_resources(TestWorkload::Compiler | TestWorkload::Build)`.
  Nested helpers reuse it rather than charging twice. Unit tests that construct
  a `nia-driver` `Driver` directly acquire the same boundary.
- Use `for_each_build_case` for independent builds with distinct outputs.
  Workers hold one build session each. Use `for_each_runtime_case` for
  independent runs of an existing image with `output_timeout_for_runtime`.
  Start both helpers outside any session so a waiting parent cannot hold
  the last permit. Keep dependent cache edits and their assertions sequential.
- Use `nia_test_support::test_dir` for test scratch. Keep the guard alive
  through the last file access, including work on other threads and in child
  processes. It removes the tree on return and during unwinding. Creating a
  derived path with `join` or `canonicalize` does not extend its lifetime.
  For package tests that exercise paths outside a package, put the package
  and the external fixture in sibling paths under one guard. Delete files
  explicitly only when the test needs a state change.
- On Windows, owned scratch, resource locks and shared compiler caches
  default to `target/test-scratch/` in the active checkout. On Unix they use
  the system temporary directory so WSL tests can replace open directories
  even when the checkout is on a Windows volume.
- Set `NIA_TEST_TEMP_ROOT` to an absolute path to override this location.
  For example, run `$env:NIA_TEST_TEMP_ROOT = 'D:\NiaTestTemp'` in PowerShell
  before Cargo. Use the same root for concurrent runs so they share resource
  limits. Maintenance-tool tests use `nia-test-support::TestDir`, including its
  process lease and forced-termination recovery. Nia compiler staging files
  and maintenance baseline workspaces also use this root while the variable is
  set. Changing roots leaves previous caches in place.
- The Windows VS Code smoke script also uses NIA_TEST_TEMP_ROOT for its
  profile and workspace, then removes the owned tree on success or failure.
- `TestDir` scratch lives under a per-process directory protected by an OS
  lease. A later test process reclaims roots only after acquiring the lease,
  keeping concurrent test runs intact while recovering scratch left by forced
  termination. Registration and recovery share a registry lock. Registration
  exclusively creates and locks `process-<pid>.lease` before creating the
  corresponding directory. Recovery accepts only the exact decimal PID
  spelling and a regular lease file. It also removes unlocked orphan leases
  left before directory creation. Directories without a lease and unrelated
  files stay outside automatic reclamation.
- Treat the configured temporary base as trusted. Below it, the harness
  checks its registry, cache and pool directories before use. Keep them
  as real directories. Registry locks, resource slots and existing leases
  reject symbolic links and Windows reparse points. Opening a lease for
  recovery never creates it. Keep the base and its directories stable
  throughout a run, since directory checks and file operations are separate.
- Use `cargo maintain report storage --age` for a bounded, read-only inventory
  of the immediate children of `target`. It reports direct child counts
  without walking descendant files and labels likely Cargo build outputs, test
  scratch, caches, and CI evidence. `--older-than-days N` filters by age and
  `--json` provides structured output. The report has no deletion mode, so it
  is safe to run while builds or tests are active.
  Use `--root target/test-scratch` or pass the configured test root to
  distinguish process scratch, compiler caches and resource slots. Select
  a process namespace or cache workspace to see individual directories and
  their coordination files. Only directories with a matching regular lease
  receive a process or generation label. The report does not acquire locks,
  determine whether a process is alive or authorize cleanup.
  For Cargo outputs select a profile directory such as `target/debug` or
  `target/x86_64-unknown-linux-gnu/debug`. The report recognizes the
  sibling Cargo directories and locks and labels `build`, `deps` and
  `incremental` separately. Their contents can serve multiple builds.
  The shallow report budgets 100,000 entries. Use the following command
  to include logical file sizes within explicit depth and entry limits.

  ```sh
  cargo maintain report storage --root target/scratch --json --measure-bytes --max-depth 2 --max-entries 20000 --max-descendants 500
  ```

  Each immediate child starts at depth zero and consumes one visit before
  age filtering. A budget smaller than the top-level listing fails. Remaining
  visits cover descendants in top-level path order. Maximum depth is 64 and
  maximum budget is one million entries. Incomplete counts appear as `null`
  or `-`. Check `measurement_complete` before comparing `apparent_bytes`.
  At the depth or entry limit the walker leaves directories unopened and
  marks their sizes incomplete. Partial sizes are lower bounds.
  `measurement_status` distinguishes depth and entry limits, including
  `skipped-entry-limit` when a directory had no budget for its contents.
  In that case retry with `--entry incremental` or another exact child
  name. This preserves sibling classification and the shared root budget
  while skipping all other descendant walks.
  For a broad survey, `--max-descendants` limits the budget spent on each
  immediate child so a single deep tree cannot consume all remaining visits
  while the shared budget exceeds that cap. Omit it for a focused rescan.
  Each regular file path contributes its
  length, including hard links. Symlinks and reparse points are skipped.
  Use these figures to investigate storage, never to infer reclaimable space.
  To find the largest contributors, group a selected Cargo directory.

  ```sh
  cargo maintain report storage --root target/debug --entry incremental --group-cargo --measure-bytes --max-depth 6 --max-entries 200000 --json
  ```

  Use `build` or `deps` to inspect the corresponding artifacts. Grouping
  preserves unrecognized paths in a separate row. A stem can be shared by
  unrelated crates. Compare `members` (immediate paths) with
  `distinct_hashes` (observed hashes per stem, including nested build units).
  Several codegen objects can belong to one hash. The unknown row has a
  null hash count. With a tight budget, a build directory can remain
  unknown until a nested unit is found or the direct listing finishes.
  Raise the limit before comparing groups. Incomplete groups report lower
  bounds. Neither value
  establishes package ownership or how much disk space can be reclaimed.
- Cargo owns its [build cache](https://doc.rust-lang.org/cargo/reference/build-cache.html).
  Cargo 1.100 changed the internal layout. A checkout used by different
  versions can contain artifacts under both `build` and `deps`. Inspect
  the configured build directory separately if `CARGO_BUILD_BUILD_DIR`
  differs from `CARGO_TARGET_DIR`. In this case, group intermediates
  under the build directory. An artifact lock and `examples` identify
  final artifact storage only. Cargo's global cache cleaning schedule
  covers downloads and Git sources. Local build outputs need separate review.
  Preview one package from the same environment used to build it.

  ```sh
  cargo clean --dry-run --offline --locked -p nia-compiler-query --target x86_64-pc-windows-msvc
  ```

  Substitute the intended target and package. Use `-v` to inspect paths
  including host artifacts. Even a package-specific clean can invalidate
  multiple builds. A zero-file preview can coexist with older artifacts in
  `deps` that the current Cargo does not select. Check the profile inventory
  separately. Keep unrelated scratch and evidence under separate
  ownership and avoid deleting individual hashed directories by age.
  An explicit `--target` separates host tools in `debug` from target
  work in `<triple>/debug` even when the target matches the host.
  Inspect both profiles. To reproduce this in isolated projects, run
  `cargo test -p nia-maintain --test storage live_cargo:: -- --nocapture`.
  The fixtures compare implicit `cargo check` with an explicit-target build
  that compiles a host build script. They verify freshness events, grouped
  and ordinary measurements, feature switches and package cleanup previews.
  Editing library source alone must leave host tool storage unchanged.
  Compare consecutive warm runs within a configuration. Rustc can retain
  additional internal files after the first edit.
- Production scratch files and directories use `nia_compat::TemporaryFile`
  and `TemporaryDirectory`. Both reserve unique paths with exclusive creation
  and remove owned artifacts when their owners drop. Keep the owner alive for
  the full lifetime of APIs that reopen a file path. `TemporaryFile::write_with`
  supports bounded streaming writers while keeping the file handle private to
  the owner. Directory owners should be composed with specialized cleanup when
  staged contents need permission repair before removal. Driver executable,
  archive, and object cache staging use this streaming owner and keep their
  existing sync, atomic replacement, executable-permission, and cache-conflict
  behavior. Persistent compiler signature-cache publication also uses this
  owner across both hard-link and rename installation paths. Durable output
  recovery records use `TemporaryFile::create_at` for their protocol-defined
  paths, preserving exclusive creation and syncing contents before the owner
  persists the record for recovery.
  Native library publication uses `TemporaryDirectory` for its sibling staging
  root, so concurrent publishers receive distinct roots and abandoned
  intermediate files are reclaimed when publication returns or unwinds.
  Windows publication through `nia_compat::replace_path` supports long drive
  and UNC paths for both the staging file and its destination. External tools
  may impose their own length limits.
  Build-runner cleanup diagnostics retain the original runner failure and list
  every runner-owned path whose cleanup failed, including the executable.

Compiler and build work share a cross-process memory budget derived from the
effective CPU and memory limits: cgroup limits in containers and rental hosts,
the VM's resources under WSL, and system memory on bare Linux, Windows, and
macOS hosts. There are no per-machine test profiles; a host whose memory cannot
be read runs compiler and runtime work one at a time. The accounting details are documented in
`crates/nia-test-support/src/lib.rs`. Set `NIA_TEST_RESOURCE_TRACE=1` to print
pool sizes, per-thread queue time (`local_wait_us`), cross-process acquisition
time including memory pressure (`process_wait_us`), session duration
(`held_us`), release time (`release_us`), and per-command peak process count
and RSS. Linux walks `/proc`, Windows uses ToolHelp and process working sets,
and macOS uses libproc process and task information. `peak_usage=available`
means every sampled process supplied RSS data, `partial` means some samples
were incomplete, and `unavailable` means the process tree could not be
sampled. A measured zero RSS is reported separately from a missing measurement.
Sampling only runs when resource tracing is enabled.
Concurrent and nested durations overlap. Use suite wall time for comparisons.

Use `CommandExt::output_timeout_for_runtime` for generated programs, even
inside a build session. It acquires a runtime slot and reuses the session's
memory reservation. Keep `output_timeout_in_session` for compiler and build
work already covered by the session.

Each traced `TestDir` also emits one `scratch` line when its guard drops.
`directory` identifies the fixture by its generated name. `cleanup_us` includes
all removal attempts and retry delays. `attempts` counts calls to remove the
tree, with a maximum of five. `status=ok` includes an already absent directory.
A final failure emits `status=failed` and a warning with the full path even
if the test itself succeeded. With tracing off, only the warning remains.
Measurement does not scan the tree or count files. Test scratch and production
temporary directories share exclusive creation and bounded removal through
`nia_compat::TemporaryDirectory`.

To compare standalone signature storage, run the following with the host
target and `--no-default-features` before the test arguments.

```sh
cargo test -p nia-cli --test cli --no-default-features --target <host> -- --exact standalone_emit::standalone_restores_only_complete_matching_actions --nocapture
```

Each `signature` line reports one product directory in the owned fixture.
The bounded scan counts only its record extension. `bytes` sums file lengths
and `rounded_4k` rounds each length to a 4096-byte unit for comparison across
hosts. Actual allocation depends on the filesystem. Publication attempts
can include skipped writes. The restore phase forces compilation after
reverting the source and checks reuse separately from executable restoration.
The `signature_io` line aggregates three detail counters for the command.
`frontend.signature_history_lookup_bytes` counts complete records read for
lookup, `frontend.signature_history_merge_bytes` counts records read under
the writer lock for updates, and `frontend.signature_history_written_bytes`
counts bytes in successfully installed replacements. These are logical byte
counts. They exclude filesystem metadata, device caching, failed writes and
corruption checks during whole-file retirement. The repeat and restore phases
must read signatures without rewriting them.

Scratch, shared cache, and resource roots use a stable fingerprint of the
runtime checkout path. This keeps distinct checkouts isolated even when Cargo
reuses a test binary built from another checkout, and paths that would collapse
under separator replacement remain distinct. Each pool locks fixed slot files
under its checkout's temporary directory.
The harness explicitly unlocks slots, registries and leases when their guards
drop. A duplicated handle held during a concurrent spawn cannot extend the
reservation. Independently opened shared leases remain in force. After forced
termination the OS releases locks when the last handle closes.
Empty files are reusable slots
and must stay in place while any test process is running.
Within one test process, queued requests that need more scheduling slots keep
priority while acquiring their cross-process locks, so a stream of one-slot
compiler work cannot indefinitely starve a waiting build. OS file-lock
contention between separate test processes still uses bounded polling rather
than a globally FIFO queue.
If opening a slot fails after earlier slots were acquired, the harness releases
those OS locks and restores the in-process reservation before reporting the
failure. The failure path is covered by a regression test. Lock files remain
as reusable coordination entries and are not deleted during pruning.

`nia_test_support::TestCompiler` reads the compiler image once per test
binary and keys its shared cache by the BLAKE3 digest. The CLI and LSP suites
keep this fixture in static storage. Keep the compiler unchanged during the
suite. Use separate Cargo target directories for concurrent rebuilds.
Identical copies reuse a generation even if their timestamps differ.

Registration locks a sibling `<digest>.lease` before creating the generation.
Each registration keeps every active generation and the most recently
registered inactive one, ordered by lease modification time with digest order
as the tie breaker. Recovery needs an exclusive lock on the matching regular
lease. It removes the lease last so interrupted removal can resume. Unowned
directories and older size/timestamp layouts stay outside automatic cleanup.
Only the build runner and compiled products (objects, archives, LTO and
links) use the shared root. Both runner compilation and build actions keep
loader and compiler facts under the package's `build/cache/artifacts/frontend`.
Repeated commands within a fixture can reuse those facts. The fixture owner
removes them with the package, along with configure, action and suite caches.
This prevents a new temporary source path on every test run from adding
another set of frontend records to the same compiler generation.

Run the opt-in retention check after changing how build products are keyed
or shared. It builds and executes six packages in fresh directories against
one isolated cache. Two manifest versions exercise invalidation and reuse.
Replaying either version must preserve the shared paths and file lengths,
including the absence of frontend records. Each package directory must
disappear before the next build. The printed sizes are logical bytes.

```sh
cargo test -p nia-cli --test cli -- --ignored --exact std_package::shared_products_stabilize_across_fresh_package_roots --nocapture
```

To check recovery between test processes, run the following opt-in test
alone. It creates a private test root with its own slot files. One worker
exits with live guards. Three subsequent workers each run package, runner
cache and standalone compilation tests together. The parent verifies the
scratch registry, successful cleanup traces, runtime reservations and a
stable shared cache inventory after every round. It prints cleanup times
and logical sizes, which vary by host.

```sh
cargo test -p nia-cli --test cli -- --ignored --exact resource_lifetime::mixed_workloads_recover_and_stabilize --nocapture
```

Frontend cache writers coordinate publication and retirement using at most
16 reusable `mutation-<hex>.lock` files per product directory. The first
hex digit of a record key selects its lock. Concurrent keys can share a lock
without sharing their records. Atomic hard-link insertion can skip the lock
when the key is vacant. Leave lock files in place while the cache is active.
Use separate cache roots for concurrent development builds with different
locking protocols. Old per-key locks expire with their owning cache directory.

Tests use the same public compiler, build, and LLVM contracts as production;
the harness bounds resources but does not change production semantics.

## Language Server

`cargo test -p nia-lsp` runs the server's tests. The unit tests drive analysis
sessions and the protocol loop in process; the integration suites start the
server binary and speak to it over stdio. The user-facing feature set they
check is described in [`editors/README.md`](../../editors/README.md).

- `tests/smoke.rs` exercises the server end to end: editing and navigation,
  module and package moves, build-plan entries, source-mapped generated code,
  and long expressions.
- `tests/incremental.rs` checks that incremental analysis equals clean
  analysis. For each edit of the `workspace`, `array-list`, and `dependencies`
  workloads, one session goes from the original snapshot to the edited one and
  back, and its diagnostics, navigation results, and published semantic tokens
  are compared with fresh sessions on each snapshot. A definition request is
  canceled after each edit, and its retry must succeed.

Both suites use the `nia-lsp` and `nia` built in the workspace's test profile,
with the checkout's `lib`; build `nia-cli` first when running them alone
(`cargo test -p nia-cli --no-run`). Set `NIA_LSP_SMOKE_SERVER` to the
`bin/nia-lsp` of an unpacked release archive to test that server and the `nia`
beside it instead; the release workflow does so for every platform archive,
and `platform.yml` on Darwin.

The performance workflow runs `edit_latency` in release
mode. The `related` workload edits the same caller five times with one or
three related files open and records diagnostic, definition and semantic token
latencies. The `collections` workload opens one or three independent copies of
`examples/collections.nia`. After their initial diagnostics arrive, it edits
the same entry through three rounds of integer, identifier and operator
changes, introduces an unresolved name, then restores it. Each sample times
the versioned diagnostics and checks that the expected error appears at the
edited name and clears on recovery. The `large-library` workload alternates
between inserting and removing a digit across ten edits in the middle of a
generated 50,000-line library. The workloads write their samples to
`lsp-edit-latency.json` in the performance artifact. To print them locally, run
`cargo test --release -p nia-lsp --test incremental edit_latency -- --ignored --exact --nocapture`.

`tools/lsp-latency.py` is a local benchmark, not part of any gate; it needs
Python 3.9 or later. It measures request round trips, including the first
hover after diagnostics and repeated hovers. The report also covers versioned
diagnostic arrival, semantic tokens, rename, cancellation, and peak resident
memory. Use a release server. Benchmark edits
stay in the editor session and are never written to disk:

```sh
python tools/lsp-latency.py --server target/release/nia-lsp --resource-root lib \
  --workspace lib/std --source lib/std/collections/array_list/list.nia --symbol ArrayList
```

To measure member completion and the diagnostics that follow each edit,
replace `--symbol ArrayList` with `--member "self.len() == 0" self isEmpty`.
Each repetition types the member one character at a time and checks that the
server offers it at every prefix; the report separates the first `.` request
of the session from later ones and lists each prefix and diagnostic latency.
`--repeat 3` gives a short run. `--revision` and `--configuration` only label
the report with the commit and build settings of the server.

With `--member` or `--syntax`, use `--request-delay-ms 100` to give diagnostics
time to start before the editor request. The report gives the request round
trip separately from the time since the edit.

Set `NIA_LSP_TIMINGS=summary` to make the server print a JSON timing report
on stderr at shutdown; `NIA_LSP_TIMINGS=detail` adds individual compiler query
timings.

The Windows correctness job runs both editor smoke tests on pull requests
and on main. It stages the server built by the workspace tests with the
checkout's `lib` and installs a freshly built VSIX. The release workflow
runs the same tests against the unpacked Windows archive and also tests
Neovim on each Unix release platform.

- `tools/lsp-vscode-smoke/smoke.ps1` installs the VSIX in a temporary VS Code
  profile and checks language detection, line comments, the file icon, semantic tokens,
  folding, and a module move with its child directory. Pass the VS Code
  desktop executable and CLI, the server from an unpacked release, and the
  VSIX. Run it in a desktop session:

  ```powershell
  tools/lsp-vscode-smoke/smoke.ps1 -Code <Code.exe> -Cli <bin/code.cmd> `
    -Server <bin/nia-lsp.exe> -Vsix <nia.vsix>
  ```

- `tools/lsp-neovim-smoke.lua` runs Neovim's built-in LSP client headless
  against the server and checks highlighting, folding, cross-file rename, and
  definition navigation after saving:

  ```sh
  nvim --headless -u NONE -i NONE -l tools/lsp-neovim-smoke.lua /path/to/bin/nia-lsp
  ```

## Untrusted Parser Properties

`nia-git` uses stable `proptest` suites for parser boundaries that consume
network, repository, or credential data. The suites cover packet lines, loose
and packed objects, delta instructions, HTTP responses and chunk framing, and
SSH wire, cipher, key exchange, host-key, private-key, and agent messages.
They are bounded randomized tests, not a coverage-guided fuzz campaign or a
security proof.

Run the suite with the default sample count:

```sh
cargo test -p nia-git --lib properties
```

Increase the sample count when changing a parser boundary. CI uses 4096 cases
per property test:

```sh
PROPTEST_CASES=4096 cargo test -p nia-git --lib properties
```

On PowerShell, set `$env:PROPTEST_CASES = '4096'` for the command. Proptest
stores minimized failing cases under `proptest-regressions/`; keep those files
with the owning parser when a failure is reproducible. They replay
automatically on later runs. To repeat a randomized run, set
`PROPTEST_RNG_SEED` to the same unsigned 64-bit integer before both runs (for
example, `12345`). `.github/workflows/git-parsers.yml` runs the suite on Linux
and Windows and uploads regression files.

Coverage-guided targets live in `crates/nia-git/fuzz/` and run weekly in
`.github/workflows/git-fuzz.yml` on nightly Rust. They cover packet lines,
loose and packed objects, delta instructions, HTTP response framing, SSH agent
identities, SSH KEXINIT, OpenSSH private identities, and `known_hosts`. To run
a target locally, install `cargo-fuzz` and nightly Rust, then run from that
directory:

```sh
cargo +nightly fuzz run packet_lines -- -max_total_time=120 -max_len=1048576
```

Minimized crash inputs are written under `fuzz/artifacts/`; promote a
confirmed regression to the owning parser's deterministic tests before fixing
it.

The input limits and protocol checks these suites exercise are specified in
the [`nia-git` README](../../crates/nia-git/README.md); a change to a limit
updates that table and the owning module's tests together.

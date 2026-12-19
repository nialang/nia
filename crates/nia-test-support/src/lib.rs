// SPDX-License-Identifier: GPL-3.0-or-later
//! Resource-accounted process helpers for ordinary libtest tests.
//!
//! Libtest remains responsible for choosing and scheduling test threads. This
//! crate coordinates the expensive child processes those threads launch across
//! every test binary in one workspace: compiler and runtime pools bound their
//! distinct CPU/process pressure, while a shared memory-token pool bounds their
//! combined resident-memory estimate. File locks extend the same
//! contract across concurrently running Cargo test processes.
mod artifact_cache;
mod cases;
mod file_lock;
mod interactive;
mod usage;

pub use artifact_cache::TestCompiler;
pub use cases::{CaseManifest, case_directories, copy_case_tree, fixture_relative_path};
use file_lock::FileLock;
pub use interactive::InteractiveChild;
use nia_compat::{
    TemporaryDirectory,
    cache_namespace::{ensure_cache_directory, open_cache_lock, open_existing_lease},
    is_link_or_reparse_point,
};

use std::{
    cell::Cell,
    ffi::OsStr,
    fs::{self, File},
    io::{self, Read, Write as _},
    marker::PhantomData,
    ops::Deref,
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Output, Stdio},
    rc::Rc,
    sync::{
        Condvar, Mutex, MutexGuard, OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

const MAX_PARALLEL_COMPILERS: usize = 8;
const BUILD_SCHEDULING_SLOTS: usize = 2;
const MAX_PARALLEL_RUNTIMES: usize = 32;
const UNKNOWN_MEMORY_PARALLEL_COMPILERS: usize = 1;
const UNKNOWN_MEMORY_PARALLEL_RUNTIMES: usize = 1;
const COMPILER_MEMORY_BYTES: usize = 1024 * 1024 * 1024;
const RUNTIME_MEMORY_BYTES: usize = 256 * 1024 * 1024;
const AVAILABLE_MEMORY_HEADROOM_BYTES: usize = 512 * 1024 * 1024;
const PERMIT_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const DEFAULT_COMMAND_TIMEOUT: Duration = Duration::from_secs(420);
const RESOURCE_TRACE_ENV: &str = "NIA_TEST_RESOURCE_TRACE";

static COMPILER_POOL: OnceLock<ResourcePool> = OnceLock::new();
static RUNTIME_POOL: OnceLock<ResourcePool> = OnceLock::new();
static MEMORY_POOL: OnceLock<ResourcePool> = OnceLock::new();
static TEST_PROCESS_SCRATCH: OnceLock<ProcessScratch> = OnceLock::new();

thread_local! {
    // Explicit test-wide sessions already reserve the process budget for all
    // commands issued by that test. Command helpers must not acquire a second
    // permit while such a session is active on the same libtest worker.
    static ACTIVE_TEST_RESOURCE_SESSIONS: Cell<usize> = const { Cell::new(0) };
    // A session reserves compiler scheduling weight. Runtime children are
    // deliberately tracked by their own pool even while this marker is set;
    // otherwise a build test could launch an unbounded executable tree.
    static ACTIVE_COMPILER_SLOTS: Cell<usize> = const { Cell::new(0) };
}

/// Temporary test directory removed recursively when its guard is dropped.
pub struct TestDir {
    owner: Option<TemporaryDirectory>,
}

impl Deref for TestDir {
    type Target = Path;

    fn deref(&self) -> &Self::Target {
        self.owner.as_ref().expect("live test directory").path()
    }
}

impl AsRef<Path> for TestDir {
    fn as_ref(&self) -> &Path {
        self
    }
}

impl AsRef<OsStr> for TestDir {
    fn as_ref(&self) -> &OsStr {
        self.as_os_str()
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let Some(owner) = self.owner.take() else {
            return;
        };
        let start = resource_trace_enabled().then(Instant::now);
        let cleanup = owner.close();
        if let Some(start) = start {
            trace_resource(format_args!(
                "scratch test={} directory={} status={} attempts={} cleanup_us={}",
                thread::current().name().unwrap_or("unnamed"),
                cleanup
                    .path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy(),
                if cleanup.result.is_ok() {
                    "ok"
                } else {
                    "failed"
                },
                cleanup.attempts,
                start.elapsed().as_micros()
            ));
        }
        if let Err(error) = cleanup.result {
            let _ = writeln!(
                io::stderr().lock(),
                "warning: could not remove Nia test directory {}: {error}",
                cleanup.path.display()
            );
        }
    }
}

/// Workspace checkout containing this crate, whose `lib` directory holds the
/// toolchain resources under test.
pub fn workspace_root() -> &'static Path {
    static WORKSPACE_ROOT: OnceLock<PathBuf> = OnceLock::new();
    WORKSPACE_ROOT
        .get_or_init(|| {
            let root = checkout_path();
            root.canonicalize().unwrap_or_else(|_| root.to_path_buf())
        })
        .as_path()
}

// Keep the ordinary checkout path for scratch passed to external tools.
// Windows canonicalization produces verbatim paths with different join rules.
fn checkout_path() -> &'static Path {
    static CHECKOUT: OnceLock<PathBuf> = OnceLock::new();
    CHECKOUT.get_or_init(discover_workspace_root).as_path()
}

fn discover_workspace_root() -> PathBuf {
    let mut candidates = Vec::new();
    if let Ok(current_dir) = std::env::current_dir() {
        candidates.extend(current_dir.ancestors().map(Path::to_path_buf));
    }
    if let Ok(current_exe) = std::env::current_exe() {
        candidates.extend(current_exe.ancestors().map(Path::to_path_buf));
    }

    // Test support is shared by binaries built in different checkouts. Resolve
    // the active checkout at runtime so a reused target directory cannot keep
    // an old absolute `CARGO_MANIFEST_DIR` path alive.
    if let Some(root) = candidates
        .into_iter()
        .find(|candidate| candidate.join("lib/toolchain.meta").is_file())
    {
        return root;
    }

    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .expect("nia-test-support lives under crates/")
}

/// Every Linux target an x86_64 Linux host runs: i686 natively and aarch64
/// under user-mode QEMU.
pub const LINUX_TARGETS: [&str; 3] = [
    "x86_64-unknown-linux",
    "x86-unknown-linux",
    "aarch64-unknown-linux",
];

/// A command that runs the Linux executable `exe` built for `target` on an
/// x86_64 Linux host.
pub fn linux_target_command(target: &str, exe: &Path) -> Command {
    if !target.starts_with("aarch64") {
        return Command::new(exe);
    }
    let qemu = ["qemu-aarch64-static", "qemu-aarch64"]
        .into_iter()
        .find(|program| {
            Command::new(program)
                .arg("--version")
                .output()
                .is_ok_and(|output| output.status.success())
        })
        .expect("aarch64 Linux executables run under user-mode QEMU; install qemu-user-static");
    let mut command = Command::new(qemu);
    command.arg(exe);
    command
}

/// A `nia` invocation using `resource_root` as its toolchain resources.
///
/// `program` is the compiler under test, normally `env!("CARGO_BIN_EXE_nia")`,
/// which only integration tests of the binary crate can name.
pub fn nia_command_with_resource_root(
    program: impl AsRef<OsStr>,
    resource_root: impl Into<PathBuf>,
) -> Command {
    let mut command = Command::new(program);
    command.arg("--resource-root").arg(resource_root.into());
    command
}

/// Creates a process/thread-unique temporary directory for one test.
pub fn test_dir(name: &str) -> TestDir {
    let root = test_temp_root().join(scratch_namespace());
    let process_root = test_process_scratch_root(&root);
    let name = test_dir_component(name);
    let owner = TemporaryDirectory::create_in(process_root, &name).unwrap_or_else(|error| {
        panic!(
            "create test directory {name} in {}: {error}",
            process_root.display()
        )
    });
    TestDir { owner: Some(owner) }
}

fn scratch_namespace() -> String {
    format!("nia-{:016x}", checkout_fingerprint())
}

struct ProcessScratch {
    path: PathBuf,
    _lease: FileLock,
}

fn test_process_scratch_root(root: &Path) -> &Path {
    &TEST_PROCESS_SCRATCH
        .get_or_init(|| {
            register_process_scratch(root).unwrap_or_else(|error| {
                panic!("register test scratch in {}: {error}", root.display())
            })
        })
        .path
}

fn register_process_scratch(root: &Path) -> io::Result<ProcessScratch> {
    // The registry protects the entire interval from exclusive creation to
    // locking. A crash anywhere in this interval leaves a recoverable lease.
    let _registry = lock_registry(root)?;
    prune_test_process_roots_under_registry_lock(root);
    let path = root.join(format!("process-{}", std::process::id()));
    // Publishing a lease over an existing unowned directory would authorize
    // its deletion on the next startup, even if this registration fails.
    match fs::symlink_metadata(&path) {
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                path.display().to_string(),
            ));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let lease_path = path.with_extension("lease");
    let lease = File::create_new(&lease_path)?;
    let registration = FileLock::exclusive(lease).and_then(|lease| {
        fs::create_dir(&path)?;
        Ok(ProcessScratch {
            path,
            _lease: lease,
        })
    });
    if registration.is_err()
        && let Err(cleanup) = fs::remove_file(&lease_path)
    {
        eprintln!(
            "warning: cannot roll back {}: {cleanup}",
            lease_path.display()
        );
    }
    registration
}

fn lock_registry(root: &Path) -> io::Result<FileLock> {
    ensure_cache_directory(root, root)?;
    FileLock::exclusive(open_cache_lock(&root.join("registry.lock"))?)
}

#[cfg(test)]
fn prune_test_process_roots(root: &Path) {
    let _registry = lock_registry(root).unwrap();
    prune_test_process_roots_under_registry_lock(root);
}

fn prune_test_process_roots_under_registry_lock(root: &Path) {
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return,
        Err(error) => {
            eprintln!(
                "warning: cannot inspect test scratch root {}: {error}",
                root.display()
            );
            return;
        }
    };
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let Some(pid) = name
            .strip_prefix("process-")
            .and_then(|n| n.strip_suffix(".lease"))
            .and_then(|n| n.parse::<std::num::NonZeroU32>().ok())
        else {
            continue;
        };
        // Only the exact spelling produced by registration can own this PID.
        if name != format!("process-{pid}.lease")
            || !entry
                .metadata()
                .is_ok_and(|metadata| metadata.is_file() && !is_link_or_reparse_point(&metadata))
        {
            continue;
        }
        let process_root = path.with_extension("");
        let lease = match open_existing_lease(&path) {
            Ok(lease) => lease,
            Err(error) => {
                eprintln!(
                    "warning: cannot inspect test scratch lease {}: {error}",
                    path.display()
                );
                continue;
            }
        };
        match FileLock::try_exclusive(lease) {
            Ok(Some(lease)) => {
                match fs::symlink_metadata(&process_root) {
                    Ok(metadata) if metadata.is_dir() && !is_link_or_reparse_point(&metadata) => {
                        if let Err(error) = fs::remove_dir_all(&process_root) {
                            eprintln!(
                                "warning: cannot reclaim stale test scratch {}: {error}",
                                process_root.display()
                            );
                            continue;
                        }
                    }
                    Ok(_) => {
                        eprintln!(
                            "warning: stale test scratch path is not a directory: {}",
                            process_root.display()
                        );
                        continue;
                    }
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => {
                        eprintln!(
                            "warning: cannot inspect stale test scratch {}: {error}",
                            process_root.display()
                        );
                        continue;
                    }
                }
                drop(lease);
                if let Err(error) = fs::remove_file(&path)
                    && error.kind() != io::ErrorKind::NotFound
                {
                    eprintln!(
                        "warning: cannot remove test scratch lease {}: {error}",
                        path.display()
                    );
                }
            }
            Ok(None) => {}
            Err(error) => {
                eprintln!(
                    "warning: cannot lock test scratch lease {}: {error}",
                    path.display()
                );
            }
        }
    }
}

/// The object files `nia emit --obj` wrote into `dir`, in name order, which
/// is the program's link order.
pub fn object_files(dir: &Path) -> Vec<PathBuf> {
    let mut objects = fs::read_dir(dir)
        .unwrap_or_else(|error| panic!("read object directory {}: {error}", dir.display()))
        .map(|entry| entry.expect("read object directory entry").path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "o"))
        .collect::<Vec<_>>();
    objects.sort();
    objects
}

fn test_dir_component(name: &str) -> String {
    let component: String = name
        .chars()
        .take(64)
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '-' | '_') {
                character
            } else {
                '-'
            }
        })
        .collect();
    if component.is_empty() {
        "test".to_owned()
    } else {
        component
    }
}

/// A compiler-side test command and its heavier build variant.
///
/// `Build` reserves two compiler scheduling slots because a build may execute
/// several compiler/linker actions. The memory estimate remains one compiler
/// working set: scheduling weight and resident-memory accounting are separate
/// dimensions, so a build does not incorrectly double-charge its estimate.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TestWorkload {
    /// One compiler invocation.
    Compiler,
    /// Build orchestration with additional scheduling weight.
    Build,
}

impl TestWorkload {
    /// Returns the stable workload label used by resource tracing.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Compiler => "compiler",
            Self::Build => "build",
        }
    }

    const fn resource_request(self) -> ResourceRequest {
        match self {
            Self::Compiler => ResourceRequest::new(1, COMPILER_MEMORY_BYTES),
            Self::Build => ResourceRequest::new(BUILD_SCHEDULING_SLOTS, COMPILER_MEMORY_BYTES),
        }
    }
}

/// Reserve a compiler/build session for a test that issues several commands.
///
/// The session is registered on the current libtest worker so nested compiler
/// helpers do not acquire the same permit again. Runtime helpers intentionally
/// remain independently charged because generated executables can spawn child
/// processes while the session is alive.
pub fn acquire_test_resources(workload: TestWorkload) -> TestResourceSession<'static> {
    acquire_resources(compiler_pool(), workload.resource_request())
        .register_for_current_thread(workload)
}

/// Run independent build cases with one reservation per worker. The parent
/// must not hold a permit while joining workers on a single-slot host.
pub fn for_each_build_case<T: Sync>(cases: &[T], run: impl Fn(&T) + Sync) {
    for_each_case(
        cases,
        compiler_pool().capacity / BUILD_SCHEDULING_SLOTS,
        Some(TestWorkload::Build),
        run,
    );
}

/// Run independent programs. Each command reserves its own memory and runtime
/// slot through `output_timeout_for_runtime`.
pub fn for_each_runtime_case<T: Sync>(cases: &[T], run: impl Fn(&T) + Sync) {
    for_each_case(cases, runtime_pool().capacity, None, run);
}

fn for_each_case<T: Sync>(
    cases: &[T],
    limit: usize,
    workload: Option<TestWorkload>,
    run: impl Fn(&T) + Sync,
) {
    assert_eq!(
        ACTIVE_TEST_RESOURCE_SESSIONS.with(Cell::get),
        0,
        "case workers cannot run inside a resource session"
    );
    let index = AtomicUsize::new(0);
    let parent = thread::current();
    thread::scope(|scope| {
        for id in 0..cases.len().min(limit) {
            thread::Builder::new()
                .name(format!("{}-{id}", parent.name().unwrap_or("matrix")))
                .spawn_scoped(scope, || {
                    let _session = workload.map(acquire_test_resources);
                    while let Some(case) = cases.get(index.fetch_add(1, Ordering::Relaxed)) {
                        run(case);
                    }
                })
                .expect("start case worker");
        }
    });
}

/// Acquires a compiler/build session unless the current test worker already
/// owns one. Test helpers that construct a driver inside an explicit case
/// session can use this boundary without charging the same working set twice.
#[doc(hidden)]
pub fn acquire_test_resources_if_needed(
    workload: TestWorkload,
) -> Option<TestResourceSession<'static>> {
    (ACTIVE_TEST_RESOURCE_SESSIONS.with(Cell::get) == 0).then(|| acquire_test_resources(workload))
}

/// Timeout and resource-accounted output helpers for child commands.
pub trait CommandExt {
    /// Runs a compiler command under compiler resource accounting.
    fn output_timeout_for_compiler(&mut self, context: &str) -> Output;
    /// Runs a build command under weighted compiler resource accounting.
    fn output_timeout_for_build(&mut self, context: &str) -> Output;
    /// Runs an executable under runtime resource accounting.
    fn output_timeout_for_runtime(&mut self, context: &str) -> Output;
    /// Runs a command within an already active compiler/build session.
    fn output_timeout_in_session(&mut self, context: &str) -> Output;
}

/// Timeout helpers for commands whose output is not captured by the harness.
pub trait CommandStatusExt {
    /// Runs a runtime command with discarded output.
    fn status_timeout(&mut self, context: &str) -> ExitStatus;
    /// Runs a compiler command with caller-configured streams, such as a terminal.
    fn status_timeout_for_compiler(&mut self, context: &str) -> ExitStatus;
}

impl CommandExt for Command {
    fn output_timeout_for_compiler(&mut self, context: &str) -> Output {
        let _resources = acquire_command_resources(TestWorkload::Compiler);
        output_timeout_inner(self, context)
    }

    fn output_timeout_for_build(&mut self, context: &str) -> Output {
        let _resources = acquire_command_resources(TestWorkload::Build);
        output_timeout_inner(self, context)
    }

    fn output_timeout_for_runtime(&mut self, context: &str) -> Output {
        let _resources = acquire_runtime_resources();
        output_timeout_inner(self, context)
    }

    fn output_timeout_in_session(&mut self, context: &str) -> Output {
        assert!(
            ACTIVE_TEST_RESOURCE_SESSIONS.with(Cell::get) != 0,
            "{context}: command requires an active test resource session"
        );
        output_timeout_inner(self, context)
    }
}

fn output_timeout_inner(command: &mut Command, context: &str) -> Output {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    prepare_command(command);

    let timeout = DEFAULT_COMMAND_TIMEOUT;
    let mut child = command
        .spawn()
        .unwrap_or_else(|error| panic!("{context}: failed to spawn command: {error}"));
    let stdout = child
        .stdout
        .take()
        .expect("stdout pipe was configured before spawn");
    let stderr = child
        .stderr
        .take()
        .expect("stderr pipe was configured before spawn");
    let started = Instant::now();
    let stdout_reader = capture_pipe(stdout);
    let stderr_reader = capture_pipe(stderr);
    let wait = wait_child_timeout(&mut child, timeout, context);
    let run_time = started.elapsed();
    // A descendant may still hold either pipe after its parent exits.
    let stdout = finish_capture(stdout_reader, timeout.saturating_sub(started.elapsed()));
    let stderr = finish_capture(stderr_reader, timeout.saturating_sub(started.elapsed()));
    let status = wait.unwrap_or_else(|()| {
        let diagnostic = |stream: &io::Result<Vec<u8>>| match stream {
            Ok(bytes) => output_tail(bytes),
            Err(error) => error.to_string(),
        };
        panic!(
            "{context}: command timed out after {timeout:?}; run_time={run_time:?}\nstdout tail:\n{}\nstderr tail:\n{}",
            diagnostic(&stdout),
            diagnostic(&stderr),
        )
    });

    Output {
        status,
        stdout: stdout.unwrap_or_else(|error| panic!("{context}: stdout: {error}")),
        stderr: stderr.unwrap_or_else(|error| panic!("{context}: stderr: {error}")),
    }
}

impl CommandStatusExt for Command {
    fn status_timeout(&mut self, context: &str) -> ExitStatus {
        let _resources = acquire_runtime_resources();
        self.stdout(Stdio::null()).stderr(Stdio::null());
        status_timeout_inner(self, context)
    }

    fn status_timeout_for_compiler(&mut self, context: &str) -> ExitStatus {
        let _resources = acquire_command_resources(TestWorkload::Compiler);
        status_timeout_inner(self, context)
    }
}

fn status_timeout_inner(command: &mut Command, context: &str) -> ExitStatus {
    prepare_command(command);
    let mut child = command
        .spawn()
        .unwrap_or_else(|error| panic!("{context}: failed to spawn command: {error}"));
    wait_child_timeout(&mut child, DEFAULT_COMMAND_TIMEOUT, context).unwrap_or_else(|()| {
        panic!("{context}: command timed out after {DEFAULT_COMMAND_TIMEOUT:?}")
    })
}

fn acquire_runtime_resources() -> TestResourceSession<'static> {
    let compiler_memory_reserved = ACTIVE_COMPILER_SLOTS.with(Cell::get) != 0;
    acquire_resources(
        runtime_pool(),
        runtime_resource_request(compiler_memory_reserved),
    )
}

fn runtime_resource_request(compiler_memory_reserved: bool) -> ResourceRequest {
    // Runtime process pressure remains independently bounded, but a sequential
    // runtime command inside a compiler/build session is already covered by
    // that session's larger working-set reservation. Charging another memory
    // token would self-block when the compiler reservation exactly fills the
    // low-memory budget.
    ResourceRequest::new(
        1,
        if compiler_memory_reserved {
            0
        } else {
            RUNTIME_MEMORY_BYTES
        },
    )
}

fn acquire_command_resources(workload: TestWorkload) -> Option<TestResourceSession<'static>> {
    let requested_slots = workload.resource_request().slots;
    let active_slots = ACTIVE_COMPILER_SLOTS.with(Cell::get);
    let additional_slots = requested_slots.saturating_sub(active_slots);
    (additional_slots != 0).then(|| {
        let request = ResourceRequest::new(
            additional_slots,
            // The active session already owns the compiler working-set
            // estimate. Only the missing scheduling weight is added here;
            // charging memory again could self-block on a one-token host.
            if active_slots == 0 {
                workload.resource_request().minimum_memory_bytes
            } else {
                0
            },
        );
        acquire_resources(compiler_pool(), request)
    })
}

const MAX_CAPTURE_BYTES: usize = 64 * 1024 * 1024;

fn read_pipe<R: Read>(mut pipe: R, limit: usize) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    pipe.by_ref().take(limit as u64).read_to_end(&mut bytes)?;
    if bytes.len() == limit {
        // Keep draining a verbose child so it can finish. Never hand a
        // truncated diagnostic, IR dump or JSON message to an assertion.
        let extra = io::copy(&mut pipe, &mut io::sink())?;
        if extra != 0 {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                format!("exceeded {limit} byte capture limit by {extra} bytes"),
            ));
        }
    }
    Ok(bytes)
}

fn capture_pipe(
    pipe: impl Read + Send + 'static,
) -> std::sync::mpsc::Receiver<io::Result<Vec<u8>>> {
    let (tx, rx) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let _ = tx.send(read_pipe(pipe, MAX_CAPTURE_BYTES));
    });
    rx
}

fn finish_capture(
    reader: std::sync::mpsc::Receiver<io::Result<Vec<u8>>>,
    remaining: Duration,
) -> io::Result<Vec<u8>> {
    reader
        .recv_timeout(remaining)
        .map_err(|error| match error {
            std::sync::mpsc::RecvTimeoutError::Timeout => io::Error::new(
                io::ErrorKind::TimedOut,
                "pipe remained open past the command deadline",
            ),
            std::sync::mpsc::RecvTimeoutError::Disconnected => {
                io::Error::other("pipe reader stopped")
            }
        })?
}

#[cfg(unix)]
fn prepare_command(command: &mut Command) {
    use std::os::unix::process::CommandExt as _;
    command.process_group(0);
}

#[cfg(not(unix))]
fn prepare_command(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        command.creation_flags(CREATE_NEW_PROCESS_GROUP);
    }
    #[cfg(not(windows))]
    let _ = command;
}

fn wait_child_timeout(
    child: &mut std::process::Child,
    timeout: Duration,
    context: &str,
) -> Result<ExitStatus, ()> {
    let start = Instant::now();
    let mut trace = resource_trace_enabled().then(|| usage::UsageTrace::start(child.id()));
    let result = loop {
        if let Some(trace) = &mut trace {
            trace.sample_if_due();
        }
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) if start.elapsed() >= timeout => {
                terminate_child(child);
                let _ = child.wait();
                break Err(());
            }
            Ok(None) => thread::sleep(Duration::from_millis(10)),
            Err(error) => panic!("{context}: failed to wait for command: {error}"),
        }
    };
    if let Some(trace) = trace {
        trace.report(context, start.elapsed(), result.is_err());
    }
    result
}

fn resource_trace_enabled() -> bool {
    std::env::var_os(RESOURCE_TRACE_ENV).is_some_and(|value| value != "0")
}

fn trace_resource(message: std::fmt::Arguments<'_>) {
    let _ = writeln!(io::stderr().lock(), "[nia-test-resources] {message}");
}

fn bytes_to_mib(bytes: usize) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

const OUTPUT_TAIL_BYTES: usize = 4096;

fn output_tail(bytes: &[u8]) -> String {
    let start = bytes.len().saturating_sub(OUTPUT_TAIL_BYTES);
    String::from_utf8_lossy(&bytes[start..]).into_owned()
}

#[cfg(unix)]
fn terminate_child(child: &mut std::process::Child) {
    if let Ok(group) = i32::try_from(child.id()) {
        unsafe {
            libc::kill(-group, libc::SIGTERM);
        }
        thread::sleep(Duration::from_millis(100));
        unsafe {
            // Kill the whole group even if the leader exited on SIGTERM.
            // Descendants may ignore the graceful signal and keep pipes open.
            libc::kill(-group, libc::SIGKILL);
        }
    } else {
        let _ = child.kill();
    }
}

#[cfg(windows)]
fn terminate_child(child: &mut std::process::Child) {
    let _ = Command::new("taskkill")
        .args(["/PID", &child.id().to_string(), "/T", "/F"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _ = child.kill();
}

#[cfg(all(not(unix), not(windows)))]
fn terminate_child(child: &mut std::process::Child) {
    let _ = child.kill();
}

#[derive(Clone, Copy)]
struct ResourceRequest {
    slots: usize,
    minimum_memory_bytes: usize,
}

impl ResourceRequest {
    const fn new(slots: usize, minimum_memory_bytes: usize) -> Self {
        Self {
            slots,
            minimum_memory_bytes,
        }
    }
}

fn compiler_pool() -> &'static ResourcePool {
    COMPILER_POOL.get_or_init(|| {
        let available_cpus = std::thread::available_parallelism()
            .map(usize::from)
            .unwrap_or(1);
        let memory_limit = nia_query::effective_memory_limit_bytes();
        // The compiler pool counts scheduling weight, not compiler processes:
        // a build reserves two slots while its memory estimate is charged once
        // in the shared token pool. Keeping these dimensions separate allows
        // two memory-fitting builds to overlap on a wide host.
        let capacity = compiler_scheduler_limit(available_cpus, memory_limit);
        trace_pool("compiler", capacity, available_cpus, memory_limit);
        ResourcePool::with_memory_gate(capacity, resource_slot_root().join("compiler"), None)
    })
}

fn runtime_pool() -> &'static ResourcePool {
    RUNTIME_POOL.get_or_init(|| {
        let available_cpus = std::thread::available_parallelism()
            .map(usize::from)
            .unwrap_or(1);
        let memory_limit = nia_query::effective_memory_limit_bytes();
        let capacity = runtime_limit(available_cpus, memory_limit);
        trace_pool("runtime", capacity, available_cpus, memory_limit);
        ResourcePool::with_memory_gate(capacity, resource_slot_root().join("runtime"), None)
    })
}

fn memory_pool() -> &'static ResourcePool {
    MEMORY_POOL.get_or_init(|| {
        let memory_limit = nia_query::effective_memory_limit_bytes();
        let capacity = memory_token_capacity(memory_limit);
        trace_pool("memory", capacity, 0, memory_limit);
        ResourcePool::with_memory_gate(capacity, resource_slot_root().join("memory"), memory_limit)
    })
}

fn trace_pool(name: &str, capacity: usize, available_cpus: usize, memory_limit: Option<usize>) {
    if resource_trace_enabled() {
        trace_resource(format_args!(
            "pool={name} capacity={capacity} cpus={available_cpus} memory_limit_mib={}",
            memory_limit.map(bytes_to_mib).unwrap_or(0.0),
        ));
    }
}

fn acquire_resources(
    scheduling_pool: &'static ResourcePool,
    request: ResourceRequest,
) -> TestResourceSession<'static> {
    // Memory is reserved before a scheduling slot so queued work cannot pass
    // the shared budget merely because compiler and runtime pools are distinct.
    let memory = memory_pool().acquire(
        memory_tokens(request.minimum_memory_bytes),
        request.minimum_memory_bytes,
    );
    let scheduling = scheduling_pool.acquire(request.slots, 0);
    TestResourceSession::new([memory, scheduling])
}

fn compiler_limit(available_cpus: usize, system_memory: Option<usize>) -> usize {
    let cpu_limit = available_cpus.clamp(1, MAX_PARALLEL_COMPILERS);
    let memory_limit = system_memory
        .map(|total| {
            test_memory_budget(total)
                .checked_div(COMPILER_MEMORY_BYTES)
                .unwrap_or(0)
                .max(1)
        })
        .unwrap_or(UNKNOWN_MEMORY_PARALLEL_COMPILERS);
    cpu_limit.min(memory_limit).max(1)
}

fn compiler_scheduler_limit(available_cpus: usize, system_memory: Option<usize>) -> usize {
    compiler_limit(available_cpus, system_memory)
        .saturating_mul(BUILD_SCHEDULING_SLOTS)
        .clamp(
            BUILD_SCHEDULING_SLOTS,
            MAX_PARALLEL_COMPILERS * BUILD_SCHEDULING_SLOTS,
        )
}

fn runtime_limit(available_cpus: usize, system_memory: Option<usize>) -> usize {
    let cpu_limit = available_cpus.clamp(1, MAX_PARALLEL_RUNTIMES);
    let memory_limit = system_memory
        .map(|total| {
            test_memory_budget(total)
                .checked_div(RUNTIME_MEMORY_BYTES)
                .unwrap_or(0)
                .max(1)
        })
        .unwrap_or(UNKNOWN_MEMORY_PARALLEL_RUNTIMES);
    cpu_limit.min(memory_limit).max(1)
}

fn memory_token_capacity(system_memory: Option<usize>) -> usize {
    system_memory
        .map(|total| test_memory_budget(total) / RUNTIME_MEMORY_BYTES)
        .unwrap_or(1)
        .max(1)
}

fn memory_tokens(bytes: usize) -> usize {
    if bytes == 0 {
        return 0;
    }
    bytes
        .saturating_add(RUNTIME_MEMORY_BYTES - 1)
        .checked_div(RUNTIME_MEMORY_BYTES)
        .unwrap_or(usize::MAX)
        .max(1)
}

fn test_memory_budget(total: usize) -> usize {
    total / 2
}

struct ResourcePool {
    capacity: usize,
    state: Mutex<ResourcePoolState>,
    ready: Condvar,
    slot_root: PathBuf,
    memory_limit: Option<usize>,
}

struct ResourcePoolState {
    available: usize,
    waiting_by_weight: Vec<usize>,
}

impl ResourcePool {
    #[cfg(test)]
    fn new(capacity: usize, slot_root: PathBuf) -> Self {
        Self::with_memory_gate(capacity, slot_root, None)
    }

    fn with_memory_gate(capacity: usize, slot_root: PathBuf, memory_limit: Option<usize>) -> Self {
        Self {
            capacity,
            state: Mutex::new(ResourcePoolState {
                available: capacity,
                waiting_by_weight: vec![0; capacity.saturating_add(1)],
            }),
            ready: Condvar::new(),
            slot_root,
            memory_limit,
        }
    }

    fn acquire(
        &self,
        requested_slots: usize,
        minimum_memory_bytes: usize,
    ) -> ResourceReservation<'_> {
        if requested_slots == 0 {
            return ResourceReservation {
                pool: self,
                reserved_slots: 0,
                slots: Vec::new(),
            };
        }
        let reserved_slots = requested_slots.clamp(1, self.capacity);
        let start = resource_trace_enabled().then(Instant::now);
        let mut state = lock_unpoisoned(&self.state);
        // Keep weight priority registered until OS slots are acquired. A
        // build waiting on another test process must not lose its local
        // reservation to a stream of smaller requests while it polls.
        state.waiting_by_weight[reserved_slots] += 1;
        while state.available < reserved_slots
            || state.waiting_by_weight[reserved_slots + 1..]
                .iter()
                .any(|waiting| *waiting != 0)
        {
            state = self
                .ready
                .wait(state)
                .unwrap_or_else(|error| error.into_inner());
        }
        state.available -= reserved_slots;
        drop(state);
        let local = start.map(|start| start.elapsed());
        let minimum_available_memory = self
            .memory_limit
            .map(|limit| minimum_available_memory(limit, minimum_memory_bytes));
        let slots = match acquire_process_slots(
            &self.slot_root,
            self.capacity,
            reserved_slots,
            minimum_available_memory,
        ) {
            Ok(slots) => slots,
            Err(error) => {
                self.finish_acquisition(reserved_slots, reserved_slots);
                panic!(
                    "failed to acquire Nia test resource session in {}: {error}",
                    self.slot_root.display()
                );
            }
        };
        self.finish_acquisition(reserved_slots, 0);
        if let (Some(start), Some(local)) = (start, local) {
            trace_resource(format_args!(
                "permit test={} pool={} slots={} local_wait_us={} process_wait_us={}",
                thread::current().name().unwrap_or("unnamed"),
                self.slot_root
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy(),
                reserved_slots,
                local.as_micros(),
                (start.elapsed() - local).as_micros()
            ));
        }
        ResourceReservation {
            pool: self,
            reserved_slots,
            slots,
        }
    }

    fn release(&self, reserved_slots: usize) {
        lock_unpoisoned(&self.state).available += reserved_slots;
        self.ready.notify_all();
    }

    fn finish_acquisition(&self, weight: usize, release_slots: usize) {
        let mut state = lock_unpoisoned(&self.state);
        state.waiting_by_weight[weight] -= 1;
        state.available += release_slots;
        drop(state);
        self.ready.notify_all();
    }
}

struct ResourceReservation<'a> {
    pool: &'a ResourcePool,
    reserved_slots: usize,
    slots: Vec<FileLock>,
}

impl Drop for ResourceReservation<'_> {
    fn drop(&mut self) {
        self.slots.clear();
        self.pool.release(self.reserved_slots);
    }
}

/// Thread-affine reservation of compiler/build and memory resources.
///
/// Dropping the session releases its in-process and cross-process permits.
pub struct TestResourceSession<'a> {
    started: Option<Instant>,
    reservations: Vec<ResourceReservation<'a>>,
    registered_with_thread: bool,
    compiler_slots: usize,
    // The active-session marker is thread-local, so its guard must stay on the
    // libtest worker that acquired it.
    not_send: PhantomData<Rc<()>>,
}

impl std::fmt::Debug for TestResourceSession<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TestResourceSession")
            .field("reservations", &self.reservations.len())
            .field("registered_with_thread", &self.registered_with_thread)
            .field("compiler_slots", &self.compiler_slots)
            .finish()
    }
}

impl TestResourceSession<'_> {
    fn new<const N: usize>(reservations: [ResourceReservation<'_>; N]) -> TestResourceSession<'_> {
        TestResourceSession {
            started: resource_trace_enabled().then(Instant::now),
            reservations: Vec::from(reservations),
            registered_with_thread: false,
            compiler_slots: 0,
            not_send: PhantomData,
        }
    }

    fn register_for_current_thread(mut self, workload: TestWorkload) -> Self {
        ACTIVE_TEST_RESOURCE_SESSIONS.with(|active| active.set(active.get() + 1));
        ACTIVE_COMPILER_SLOTS.with(|active| {
            let slots = active
                .get()
                .checked_add(workload.resource_request().slots)
                .expect("active compiler scheduling weight overflow");
            active.set(slots);
        });
        self.registered_with_thread = true;
        self.compiler_slots = workload.resource_request().slots;
        self
    }
}

impl Drop for TestResourceSession<'_> {
    fn drop(&mut self) {
        let held = self.started.map(|start| start.elapsed());
        if self.registered_with_thread {
            ACTIVE_TEST_RESOURCE_SESSIONS.with(|active| {
                let count = active.get();
                debug_assert!(count != 0, "registered test resource session underflow");
                active.set(count.saturating_sub(1));
            });
            // `register_for_current_thread` only registers compiler/build
            // reservations, so the corresponding weight is released here.
            ACTIVE_COMPILER_SLOTS.with(|active| {
                let slots = active
                    .get()
                    .checked_sub(self.compiler_slots)
                    .expect("registered compiler scheduling weight underflow");
                active.set(slots);
            });
        }
        self.reservations.clear();
        if let (Some(start), Some(held)) = (self.started, held) {
            trace_resource(format_args!(
                "session test={} compiler_slots={} held_us={} release_us={}",
                thread::current().name().unwrap_or("unnamed"),
                self.compiler_slots,
                held.as_micros(),
                (start.elapsed() - held).as_micros()
            ));
        }
    }
}

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

fn resource_slot_root() -> PathBuf {
    workspace_temp_root("nia_test_resource_slots")
}

// One temporary directory per checkout, so concurrent checkouts never share
// permits or caches.
fn workspace_temp_root(kind: &str) -> PathBuf {
    // The configured temporary base may itself be a platform alias. Validate
    // every component owned by the harness below that boundary.
    let namespace = test_temp_root().join(kind);
    let root = namespace.join(format!("workspace-{:016x}", checkout_fingerprint()));
    ensure_cache_directory(&namespace, &root)
        .unwrap_or_else(|error| panic!("prepare test storage {}: {error}", root.display()));
    root
}

fn checkout_fingerprint() -> u64 {
    static FINGERPRINT: OnceLock<u64> = OnceLock::new();
    *FINGERPRINT.get_or_init(|| stable_path_fingerprint(workspace_root()))
}

fn stable_path_fingerprint(path: &Path) -> u64 {
    // Hash native path units without replacing non-Unicode names.
    #[cfg(windows)]
    let bytes = {
        use std::os::windows::ffi::OsStrExt;
        path.as_os_str().encode_wide().flat_map(u16::to_le_bytes)
    };
    #[cfg(not(windows))]
    let bytes = path.as_os_str().as_encoded_bytes().iter().copied();
    // FNV-1a keeps checkout identity independent of Rust's default hasher.
    bytes.fold(0xcbf29ce484222325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
    })
}

/// Root for test scratch directories and shared test caches.
///
/// Windows keeps test data on the checkout volume. Unix needs native temporary
/// storage even when the checkout sits on a Windows mount under WSL.
fn test_temp_root() -> PathBuf {
    match std::env::var_os("NIA_TEST_TEMP_ROOT").filter(|value| !value.is_empty()) {
        Some(value) => {
            let path = PathBuf::from(value);
            assert!(
                path.is_absolute(),
                "NIA_TEST_TEMP_ROOT must be an absolute path"
            );
            path
        }
        #[cfg(windows)]
        None => checkout_path().join("target").join("test-scratch"),
        #[cfg(not(windows))]
        None => std::env::temp_dir(),
    }
}

// Slot paths stay in place. Never unlink a locked file, since another opener
// could then lock a different file for the same slot.
fn try_slot(root: &Path, index: usize) -> io::Result<Option<FileLock>> {
    FileLock::try_exclusive(open_cache_lock(&root.join(format!("{index}.lock")))?)
}

fn acquire_process_slots(
    root: &Path,
    capacity: usize,
    requested: usize,
    minimum_available_memory: Option<usize>,
) -> io::Result<Vec<FileLock>> {
    ensure_cache_directory(root, root)?;
    let start = Instant::now();
    let mut delay = Duration::from_millis(10);
    loop {
        // Under outside memory pressure a lone holder must still make progress.
        // Establish exclusivity by locking the whole pool before yielding the
        // extra slots. Partial reservations never survive a retry.
        let required = if memory_pressure_allows(minimum_available_memory) {
            requested
        } else {
            capacity
        };
        let mut acquired = Vec::with_capacity(required);
        for index in 0..capacity {
            if let Some(file) = try_slot(root, index)? {
                acquired.push(file);
                if acquired.len() == required {
                    acquired.truncate(requested);
                    return Ok(acquired);
                }
            } else if acquired.len() + capacity - index - 1 < required {
                break;
            }
        }
        drop(acquired);
        if start.elapsed() >= PERMIT_TIMEOUT {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("timed out after {PERMIT_TIMEOUT:?}"),
            ));
        }
        let jitter = Duration::from_millis(u64::from(std::process::id() % 17));
        thread::sleep(delay + jitter);
        delay = (delay * 2).min(Duration::from_millis(250));
    }
}

fn minimum_available_memory(memory_limit: usize, workload_memory_bytes: usize) -> usize {
    let workload_memory = workload_memory_bytes.saturating_add(AVAILABLE_MEMORY_HEADROOM_BYTES);
    workload_memory.min(test_memory_budget(memory_limit))
}

fn memory_pressure_allows(minimum_available_memory: Option<usize>) -> bool {
    minimum_available_memory.is_none_or(|minimum| {
        nia_query::effective_available_memory_bytes().is_none_or(|available| available >= minimum)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    pub(super) struct TestProcess(pub(super) std::process::Child);

    impl Drop for TestProcess {
        fn drop(&mut self) {
            terminate_child(&mut self.0);
            let _ = self.0.wait();
        }
    }

    pub(super) fn spawn_test_tree(marker: &Path) -> TestProcess {
        let ready = marker.with_extension("ready");
        let mut command = Command::new(std::env::current_exe().expect("test executable"));
        command
            .args(["--exact", "tests::process_tree_parent_worker"])
            .env(TREE_MARKER, marker)
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        prepare_command(&mut command);
        let mut child = TestProcess(command.spawn().expect("spawn process-tree parent"));
        let started = Instant::now();
        while !ready.exists() {
            assert!(started.elapsed() < Duration::from_secs(10));
            assert!(
                child
                    .0
                    .try_wait()
                    .expect("check process-tree parent")
                    .is_none()
            );
            thread::sleep(Duration::from_millis(10));
        }
        child
    }

    const TREE_MARKER: &str = "NIA_TEST_PROCESS_TREE_MARKER";
    const TREE_READY: &str = "NIA_TEST_PROCESS_TREE_READY";

    #[test]
    fn process_tree_marker_worker() {
        let (Some(marker), Some(ready)) =
            (std::env::var_os(TREE_MARKER), std::env::var_os(TREE_READY))
        else {
            return;
        };
        #[cfg(unix)]
        unsafe {
            libc::signal(libc::SIGTERM, libc::SIG_IGN);
        }
        fs::write(ready, b"ready").expect("publish descendant readiness");
        thread::sleep(Duration::from_millis(900));
        fs::write(marker, b"descendant survived termination").expect("publish descendant marker");
    }

    #[test]
    fn process_tree_parent_worker() {
        let Some(marker) = std::env::var_os(TREE_MARKER) else {
            return;
        };
        let ready = PathBuf::from(&marker).with_extension("ready");
        let child = Command::new(std::env::current_exe().expect("test executable"))
            .args(["--exact", "tests::process_tree_marker_worker"])
            .env(TREE_MARKER, marker)
            .env(TREE_READY, ready)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn process-tree descendant");
        std::mem::forget(child);
        thread::sleep(Duration::from_secs(30));
    }

    #[test]
    fn capture_deadline_accepts_ready_bytes_without_waiting_for_an_open_pipe() {
        let (sender, pending) = std::sync::mpsc::channel();
        let error = finish_capture(pending, Duration::ZERO).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        drop(sender);
        let (sender, ready) = std::sync::mpsc::channel();
        sender.send(Ok(vec![42])).unwrap();
        assert_eq!(finish_capture(ready, Duration::ZERO).unwrap(), [42]);
    }

    #[test]
    fn capture_rejects_overflow_and_drains_the_writer() {
        for len in [0, 8191, 8192, 8193, 32768] {
            let bytes = vec![0x81; len];
            let mut source = bytes.as_slice();
            let result = read_pipe(&mut source, 8192);
            assert!(source.is_empty(), "left the writer blocked at {len}");
            if len <= 8192 {
                assert_eq!(result.unwrap(), bytes);
            } else {
                assert!(
                    matches!(result, Err(error) if error.kind() == io::ErrorKind::FileTooLarge)
                );
            }
        }
    }

    #[test]
    fn terminating_a_timed_out_command_reaps_its_descendants() {
        let root = test_dir("timeout-process-tree");
        let marker = root.join("descendant-survived");
        drop(spawn_test_tree(&marker));
        thread::sleep(Duration::from_millis(1_000));
        assert!(
            !marker.exists(),
            "timed-out command descendant must not outlive its process tree"
        );
    }

    #[test]
    fn test_process_scratch_worker() {
        const READY: &str = "NIA_TEST_PROCESS_SCRATCH_READY";
        const RELEASE: &str = "NIA_TEST_PROCESS_SCRATCH_RELEASE";
        let (Some(ready), Some(release)) = (std::env::var_os(READY), std::env::var_os(RELEASE))
        else {
            return;
        };
        fs::write(
            std::env::var_os("NIA_TEST_PROCESS_SCRATCH_STARTED").unwrap(),
            [],
        )
        .unwrap();
        let directory = test_dir("crash-owned-scratch");
        fs::write(directory.join("payload"), b"still owned").expect("write child scratch");
        fs::write(ready, []).expect("publish child readiness");
        let release = PathBuf::from(release);
        let started = Instant::now();
        while !release.exists() {
            assert!(started.elapsed() < Duration::from_secs(10));
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn registration_never_adopts_an_unowned_process_directory() {
        let registry = test_dir("scratch-unowned");
        let path = registry.join(format!("process-{}", std::process::id()));
        fs::create_dir(&path).unwrap();
        fs::write(path.join("keep"), []).unwrap();
        assert!(
            matches!(register_process_scratch(&registry), Err(err) if err.kind() == io::ErrorKind::AlreadyExists)
        );
        assert!(!path.with_extension("lease").exists());
        prune_test_process_roots(&registry);
        assert!(path.join("keep").exists());
    }

    #[test]
    fn duplicated_descriptors_do_not_delay_registry_or_scratch_recovery() {
        let root = test_dir("scratch-duplicated-descriptor");
        let guard = lock_registry(&root).unwrap();
        let _registry_copy = guard.duplicate().unwrap();
        drop(guard);
        let registry = open_cache_lock(&root.join("registry.lock")).unwrap();
        assert!(FileLock::try_exclusive(registry).unwrap().is_some());

        let scratch = register_process_scratch(&root).unwrap();
        let duplicate = scratch._lease.duplicate().unwrap();
        let owned = scratch.path.clone();
        prune_test_process_roots(&root);
        assert!(owned.is_dir());
        drop(scratch);
        prune_test_process_roots(&root);
        assert!(!owned.try_exists().unwrap());
        drop(duplicate);
        assert!(!owned.with_extension("lease").try_exists().unwrap());
    }

    #[test]
    fn duplicated_descriptor_does_not_reserve_a_released_slot() {
        let root = test_dir("slot-duplicated-descriptor");
        let guard = try_slot(&root, 0).unwrap().unwrap();
        let duplicate = guard.duplicate().unwrap();
        assert!(try_slot(&root, 0).unwrap().is_none());
        drop(guard);
        let replacement = try_slot(&root, 0).unwrap().unwrap();
        drop(duplicate);
        assert!(try_slot(&root, 0).unwrap().is_none());
        drop(replacement);
    }

    #[test]
    fn process_registration_waits_for_publication_and_recovers_after_exit() {
        let fixture = test_dir("scratch-registration");
        let storage = fixture.join("storage");
        let registry = storage.join(scratch_namespace());
        let ready = fixture.join("child.ready");
        let started = fixture.join("child.started");
        let guard = lock_registry(&registry).unwrap();
        let pending = registry.join(format!("process-{}.lease", std::process::id()));
        let lease = File::create_new(&pending).unwrap();
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", "tests::test_process_scratch_worker"])
            .env("NIA_TEST_TEMP_ROOT", &storage)
            .env("NIA_TEST_PROCESS_SCRATCH_READY", &ready)
            .env("NIA_TEST_PROCESS_SCRATCH_RELEASE", fixture.join("release"))
            .env("NIA_TEST_PROCESS_SCRATCH_STARTED", &started)
            .stdout(Stdio::null());
        prepare_command(&mut command);
        let mut child = TestProcess(command.spawn().unwrap());
        let start = Instant::now();
        let mut wait = |marker: &Path| {
            while !marker.exists() {
                assert!(
                    start.elapsed() < Duration::from_secs(10),
                    "waiting for {}",
                    marker.display()
                );
                assert!(child.0.try_wait().unwrap().is_none());
                thread::sleep(Duration::from_millis(10));
            }
        };
        wait(&started);
        thread::sleep(Duration::from_millis(100));
        assert!(!ready.exists());
        assert!(pending.exists());
        let lease = FileLock::exclusive(lease).unwrap();
        drop(guard);
        wait(&ready);
        assert!(pending.exists());
        let child_root = registry.join(format!("process-{}", child.0.id()));
        prune_test_process_roots(&registry);
        assert!(child_root.is_dir());
        drop(child);
        drop(lease);
        prune_test_process_roots(&registry);
        assert!(!child_root.exists());
        assert!(!pending.exists());
    }

    #[cfg(unix)]
    #[test]
    fn coordination_files_do_not_follow_links() {
        use std::os::unix::fs::symlink;
        let root = test_dir("coordination-links");
        let outside = test_dir("outside-coordination");
        for name in ["registry.lock", "0.lock"] {
            symlink(outside.join(name), root.join(name)).unwrap();
        }
        let registry = lock_registry(&root);
        let slot = try_slot(&root, 0);
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
        assert!(registry.is_err());
        assert!(slot.is_err());
    }

    #[cfg(unix)]
    #[test]
    fn coordination_directories_do_not_redirect_recovery_or_slots() {
        use std::os::unix::fs::symlink;
        let root = test_dir("registry-directory-links");
        let outside = test_dir("outside-registry");
        let registry = root.join("linked");
        symlink(&*outside, &registry).unwrap();
        let orphan = outside.join("process-42.lease");
        fs::write(&orphan, []).unwrap();
        let registration = register_process_scratch(&registry);
        let slots = acquire_process_slots(&registry, 1, 1, None);
        assert!(orphan.exists());
        assert!(registration.is_err());
        assert!(slots.is_err());
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn scratch_recovery_skips_linked_leases_and_directories() {
        use std::os::unix::fs::symlink;
        let root = test_dir("scratch-links");
        let registry = root.join("registry");
        fs::create_dir_all(registry.join("process-42")).unwrap();
        fs::write(root.join("outside"), []).unwrap();
        symlink(root.join("outside"), registry.join("process-42.lease")).unwrap();
        symlink(&*root, registry.join("process-43")).unwrap();
        fs::write(registry.join("process-43.lease"), []).unwrap();
        prune_test_process_roots(&registry);
        assert!(registry.join("process-42").is_dir());
        assert!(registry.join("process-42.lease").is_symlink());
        assert!(registry.join("process-43").is_symlink());
        assert!(registry.join("process-43.lease").exists());
    }

    #[test]
    fn scratch_recovery_requires_the_exact_lease_for_the_owned_directory() {
        let registry = test_dir("scratch-identity");
        let active = registry.join("process-42");
        fs::create_dir(&active).unwrap();
        let payload = active.join("payload");
        fs::write(&payload, b"owned").unwrap();
        let lease = File::create_new(registry.join("process-42.lease")).unwrap();
        let lease = FileLock::exclusive(lease).unwrap();
        for name in ["process-042.lease", "process-+42.lease"] {
            fs::write(registry.join(name), []).unwrap();
        }
        prune_test_process_roots(&registry);
        assert!(
            payload.exists(),
            "a different lock cannot authorize removal"
        );
        drop(lease);
        prune_test_process_roots(&registry);
        assert!(!active.exists());
        assert!(registry.join("process-042.lease").exists());
        assert!(registry.join("process-+42.lease").exists());
    }

    #[test]
    fn orphaned_process_leases_are_reclaimed_only_after_the_lock_is_free() {
        let root = test_dir("process-orphan-lease-pruning");
        let scratch_root = &*root;
        let stale = scratch_root.join("process-4294967293.lease");
        fs::write(&stale, b"stale lease without a root").unwrap();

        let active = scratch_root.join("process-4294967294.lease");
        let active_lease = File::create_new(&active).unwrap();
        let active_lease = FileLock::exclusive(active_lease).unwrap();

        prune_test_process_roots(scratch_root);

        assert!(!stale.exists(), "unlocked orphan lease is removed");
        assert!(active.exists(), "a live orphan lease is preserved");

        drop(active_lease);
        prune_test_process_roots(scratch_root);
        assert!(!active.exists(), "orphan lease is removed after unlock");
    }

    fn large_memory_limit() -> usize {
        usize::try_from(8u64 * 1024 * 1024 * 1024).unwrap_or(3usize * 1024 * 1024 * 1024)
    }

    fn very_large_memory_limit() -> usize {
        usize::try_from(32u64 * 1024 * 1024 * 1024).unwrap_or(usize::MAX)
    }

    #[test]
    fn build_workers_run_each_case_once_under_a_shared_session() {
        let counts = [const { AtomicUsize::new(0) }; 19];
        for_each_build_case(&counts, |count| {
            assert_eq!(
                ACTIVE_COMPILER_SLOTS.with(Cell::get),
                BUILD_SCHEDULING_SLOTS
            );
            assert!(acquire_command_resources(TestWorkload::Build).is_none());
            count.fetch_add(1, Ordering::Relaxed);
        });
        assert!(counts.into_iter().all(|count| count.into_inner() == 1));
        assert_eq!(ACTIVE_TEST_RESOURCE_SESSIONS.with(Cell::get), 0);
        for_each_build_case::<()>(&[], |_| panic!("empty matrix"));
    }

    #[test]
    #[should_panic(expected = "case workers cannot run inside a resource session")]
    fn case_workers_reject_a_parent_holding_their_budget() {
        let _session = acquire_test_resources(TestWorkload::Build);
        for_each_runtime_case(&[()], |_| {});
    }

    #[test]
    fn compiler_limit_reserves_memory_and_caps_cpu_parallelism() {
        let large_limit = large_memory_limit();
        let expected_large_limit = if cfg!(target_pointer_width = "64") {
            4
        } else {
            1
        };
        assert_eq!(compiler_limit(32, Some(large_limit)), expected_large_limit);
        assert_eq!(compiler_limit(32, Some(3 * 1024 * 1024 * 1024)), 1);
        assert_eq!(
            compiler_limit(2, Some(large_limit)),
            expected_large_limit.min(2)
        );
        let very_large_limit = very_large_memory_limit();
        let expected_very_large_limit = if cfg!(target_pointer_width = "64") {
            8
        } else {
            1
        };
        assert_eq!(
            compiler_limit(32, Some(very_large_limit)),
            expected_very_large_limit
        );
    }

    #[test]
    fn runtime_limit_uses_cpu_and_lightweight_memory_budget() {
        let large_limit = large_memory_limit();
        let expected_large_limit = if cfg!(target_pointer_width = "64") {
            16
        } else {
            6
        };
        assert_eq!(runtime_limit(32, Some(large_limit)), expected_large_limit);
        assert_eq!(
            runtime_limit(8, Some(large_limit)),
            expected_large_limit.min(8)
        );
        assert_eq!(runtime_limit(32, Some(1024 * 1024 * 1024)), 2);
        assert_eq!(runtime_limit(32, None), UNKNOWN_MEMORY_PARALLEL_RUNTIMES);
    }

    #[test]
    fn shared_memory_tokens_bound_mixed_workloads() {
        let large_limit = large_memory_limit();
        let expected_large_capacity = if cfg!(target_pointer_width = "64") {
            16
        } else {
            6
        };
        assert_eq!(
            memory_token_capacity(Some(large_limit)),
            expected_large_capacity
        );
        assert_eq!(memory_tokens(0), 0);
        assert_eq!(memory_tokens(COMPILER_MEMORY_BYTES), 4);
        assert_eq!(memory_tokens(RUNTIME_MEMORY_BYTES), 1);
        // A fourth compiler must wait while four runtimes use the last GiB.
        let mixed =
            3 * memory_tokens(COMPILER_MEMORY_BYTES) + 4 * memory_tokens(RUNTIME_MEMORY_BYTES);
        assert_eq!(mixed, 16);
        assert!(mixed + memory_tokens(COMPILER_MEMORY_BYTES) > 16);
    }

    #[test]
    fn test_storage_follows_the_checkout_or_explicit_override() {
        const EXPECTED: &str = "NIA_TEST_EXPECTED_STORAGE";
        if let Some(expected) = std::env::var_os(EXPECTED) {
            let expected = PathBuf::from(expected);
            assert_eq!(test_temp_root(), expected);
            if std::env::var_os("NIA_TEST_TEMP_ROOT").is_none() {
                return;
            }
            let dir = test_dir("storage-location");
            let path = dir.to_path_buf();
            assert!(path.starts_with(&expected));
            let slots = resource_slot_root();
            static COMPILER: std::sync::LazyLock<TestCompiler> =
                std::sync::LazyLock::new(|| TestCompiler::new(std::env::current_exe().unwrap()));
            let command = COMPILER.command();
            let cache = command
                .get_envs()
                .find(|(name, _)| *name == "NIA_TEST_SHARED_ARTIFACT_CACHE")
                .unwrap()
                .1
                .map(Path::new)
                .unwrap();
            let namespace = scratch_namespace();
            assert!(path.starts_with(expected.join(&namespace)));
            let namespace = namespace.strip_prefix("nia-").unwrap();
            let key = format!("workspace-{namespace}");
            assert_eq!(slots, expected.join("nia_test_resource_slots").join(&key));
            assert_eq!(
                cache.parent().unwrap(),
                expected.join("nia_test_artifact_caches").join(key)
            );
            drop(dir);
            assert!(!path.exists());
            return;
        }

        // Isolate both environment changes and checkout discovery from other tests.
        let checkout = test_dir("storage-checkout");
        fs::create_dir(checkout.join("lib")).unwrap();
        fs::write(checkout.join("lib/toolchain.meta"), []).unwrap();
        let default = if cfg!(windows) {
            checkout.join("target/test-scratch")
        } else {
            std::env::temp_dir()
        };
        let other = checkout.join("second");
        fs::create_dir_all(other.join("lib")).unwrap();
        fs::write(other.join("lib/toolchain.meta"), []).unwrap();
        let custom = checkout.join("custom scratch");
        for (cwd, configured) in [
            (&*checkout, None),
            (&*checkout, Some(custom.as_path())),
            (&other, Some(custom.as_path())),
        ] {
            let mut child = Command::new(std::env::current_exe().unwrap());
            child
                .args([
                    "--exact",
                    "tests::test_storage_follows_the_checkout_or_explicit_override",
                ])
                .current_dir(cwd)
                .env(EXPECTED, configured.unwrap_or(&default))
                .env_remove("NIA_TEST_TEMP_ROOT");
            if let Some(root) = configured {
                child.env("NIA_TEST_TEMP_ROOT", root);
            }
            let output = child.output().unwrap();
            assert!(output.status.success(), "{output:?}");
        }
        assert_eq!(
            fs::read_dir(custom.join("nia_test_artifact_caches"))
                .unwrap()
                .count(),
            2
        );
    }

    #[test]
    fn checkout_keys_preserve_native_paths() {
        assert_ne!(
            stable_path_fingerprint(Path::new(r"D:\Projects\my_repo")),
            stable_path_fingerprint(Path::new(r"D:\Projects\my\repo"))
        );
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let path = |bytes| Path::new(OsStr::from_bytes(bytes));
            assert_ne!(
                stable_path_fingerprint(path(b"a\xff")),
                stable_path_fingerprint(path(b"a\xfe"))
            );
        }
    }

    #[test]
    fn scratch_cleanup_trace_reports_one_outcome_per_directory() {
        const WORKER: &str = "NIA_TEST_SCRATCH_TRACE_WORKER";
        if std::env::var_os(WORKER).is_some() {
            let directory = test_dir("traced-cleanup");
            let path = directory.to_path_buf();
            fs::write(path.join("payload"), b"scratch").unwrap();
            drop(directory);
            assert!(!path.exists());

            // A file replacing the directory must be preserved and reported
            // after the last retry, even if resource tracing is disabled.
            let directory = test_dir("failed-cleanup");
            let path = directory.to_path_buf();
            fs::remove_dir(&path).unwrap();
            fs::write(&path, b"replacement").unwrap();
            drop(directory);
            assert_eq!(fs::read(&path).unwrap(), b"replacement");
            fs::remove_file(&path).unwrap();
            return;
        }

        let root = test_dir("scratch-trace-child");
        for enabled in [false, true] {
            let output = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "tests::scratch_cleanup_trace_reports_one_outcome_per_directory",
                    "--nocapture",
                ])
                .env(WORKER, "1")
                .env("NIA_TEST_TEMP_ROOT", root.as_os_str())
                .env(RESOURCE_TRACE_ENV, if enabled { "1" } else { "0" })
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert_eq!(
                stderr.matches("warning: could not remove").count(),
                1,
                "{stderr}"
            );
            let traces = stderr
                .lines()
                .filter_map(|line| line.strip_prefix("[nia-test-resources] scratch "))
                .collect::<Vec<_>>();
            if !enabled {
                assert!(traces.is_empty(), "{stderr}");
                continue;
            }
            assert_eq!(traces.len(), 2, "{stderr}");
            for (line, fixture, status) in [
                (traces[0], "traced-cleanup-", "ok"),
                (traces[1], "failed-cleanup-", "failed"),
            ] {
                assert!(line.contains(fixture), "{line}");
                let fields = line
                    .split_ascii_whitespace()
                    .filter_map(|field| field.split_once('='))
                    .collect::<std::collections::HashMap<_, _>>();
                assert_eq!(fields["status"], status);
                fields["cleanup_us"].parse::<u128>().unwrap();
                let attempts = fields["attempts"].parse::<usize>().unwrap();
                assert!((1..=5).contains(&attempts));
                if status == "failed" {
                    assert_eq!(attempts, 5);
                }
            }
        }
    }

    #[test]
    fn test_directories_are_removed_when_the_owner_drops() {
        let directory = test_dir("scoped-directory");
        let path = directory.to_path_buf();
        fs::write(directory.join("owned"), b"test").expect("write test directory fixture");
        drop(directory);
        assert!(!path.exists());
    }

    #[cfg(windows)]
    #[test]
    fn test_directory_drop_reclaims_read_only_files() {
        let directory = test_dir("readonly-file-cleanup");
        let root = directory.to_path_buf();
        let path = directory.join("readonly.txt");
        fs::write(&path, b"private test scratch").expect("write test directory fixture");
        let mut permissions = fs::metadata(&path)
            .expect("read test file metadata")
            .permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&path, permissions).expect("make test file read-only");

        drop(directory);

        assert!(
            !root.exists(),
            "owned TestDir must reclaim read-only descendants"
        );
    }

    #[test]
    fn test_directory_names_cannot_escape_the_configured_root() {
        assert_eq!(test_dir_component("../outside\\test"), "---outside-test");
        assert_eq!(test_dir_component(""), "test");
        assert!(test_dir_component(&"x".repeat(100)).len() <= 64);
    }

    #[test]
    fn compiler_limit_always_allows_progress() {
        assert_eq!(compiler_limit(0, Some(0)), 1);
        assert_eq!(compiler_limit(16, None), UNKNOWN_MEMORY_PARALLEL_COMPILERS);
    }

    #[test]
    fn compiler_scheduler_capacity_accounts_for_build_weight() {
        let large_limit = large_memory_limit();
        let expected_large_limit = if cfg!(target_pointer_width = "64") {
            8
        } else {
            2
        };
        assert_eq!(
            compiler_scheduler_limit(32, Some(large_limit)),
            expected_large_limit
        );
        assert_eq!(
            compiler_scheduler_limit(32, Some(3 * 1024 * 1024 * 1024)),
            2
        );
        // Unknown memory still permits one weighted build; the shared memory
        // pool remains serial because its fallback capacity is one token.
        assert_eq!(compiler_scheduler_limit(32, None), BUILD_SCHEDULING_SLOTS);
    }

    #[test]
    fn available_memory_gate_scales_down_on_small_hosts() {
        let large_limit = large_memory_limit();
        let expected_large_workload = if cfg!(target_pointer_width = "64") {
            2 * COMPILER_MEMORY_BYTES + AVAILABLE_MEMORY_HEADROOM_BYTES
        } else {
            3 * 512 * 1024 * 1024
        };
        assert_eq!(
            minimum_available_memory(large_limit, 2 * COMPILER_MEMORY_BYTES),
            expected_large_workload
        );
        assert_eq!(
            minimum_available_memory(3 * 1024 * 1024 * 1024, COMPILER_MEMORY_BYTES),
            3 * 512 * 1024 * 1024
        );
        assert_eq!(
            minimum_available_memory(large_limit, RUNTIME_MEMORY_BYTES),
            RUNTIME_MEMORY_BYTES + AVAILABLE_MEMORY_HEADROOM_BYTES
        );
    }

    #[test]
    fn explicit_sessions_cover_nested_command_helpers() {
        let root = test_slot_root("explicit-session-nesting");
        let pool = ResourcePool::new(2, root.to_path_buf());
        let session = TestResourceSession::new([pool.acquire(1, 0)])
            .register_for_current_thread(TestWorkload::Compiler);

        // Runtime commands retain an independent permit because generated
        // programs may spawn children while the compiler session is held.
        let runtime = acquire_runtime_resources();
        assert_eq!(runtime.reservations.last().unwrap().reserved_slots, 1);
        drop(runtime);
        assert!(acquire_command_resources(TestWorkload::Compiler).is_none());
        // A one-slot compiler session does not falsely cover a two-slot build;
        // the helper acquires the missing scheduling weight.
        let build = acquire_command_resources(TestWorkload::Build);
        assert!(build.is_some());
        drop(build);
        drop(session);
        ACTIVE_TEST_RESOURCE_SESSIONS.with(|active| assert_eq!(active.get(), 0));
        ACTIVE_COMPILER_SLOTS.with(|active| assert_eq!(active.get(), 0));
    }

    #[test]
    fn nested_runtime_reuses_the_compiler_memory_reservation() {
        let nested = runtime_resource_request(true);
        assert_eq!(nested.slots, 1);
        assert_eq!(nested.minimum_memory_bytes, 0);

        let standalone = runtime_resource_request(false);
        assert_eq!(standalone.slots, 1);
        assert_eq!(standalone.minimum_memory_bytes, RUNTIME_MEMORY_BYTES);
    }

    #[test]
    fn nested_test_resource_acquisition_reuses_the_outer_session() {
        let outer = acquire_test_resources(TestWorkload::Compiler);
        assert!(acquire_test_resources_if_needed(TestWorkload::Compiler).is_none());
        drop(outer);
        assert!(acquire_test_resources_if_needed(TestWorkload::Compiler).is_some());
    }

    #[test]
    fn command_scoped_sessions_do_not_clear_explicit_session_markers() {
        let root = test_slot_root("command-session-markers");
        let pool = ResourcePool::new(2, root.to_path_buf());
        let explicit = TestResourceSession::new([pool.acquire(1, 0)])
            .register_for_current_thread(TestWorkload::Compiler);
        let command = TestResourceSession::new([pool.acquire(1, 0)]);

        drop(command);
        ACTIVE_TEST_RESOURCE_SESSIONS.with(|active| assert_eq!(active.get(), 1));
        drop(explicit);
        ACTIVE_TEST_RESOURCE_SESSIONS.with(|active| assert_eq!(active.get(), 0));
    }

    #[test]
    fn weighted_sessions_return_their_full_capacity() {
        let root = test_slot_root("weighted-sessions");
        let pool = ResourcePool::new(4, root.to_path_buf());
        let session = pool.acquire(2, 0);
        assert_eq!(lock_unpoisoned(&pool.state).available, 2);
        drop(session);
        assert_eq!(lock_unpoisoned(&pool.state).available, 4);
    }

    #[test]
    fn small_requests_cannot_starve_a_waiting_build_reservation() {
        let root = test_slot_root("weighted-resource-fairness");
        let pool = std::sync::Arc::new(ResourcePool::new(2, root.to_path_buf()));
        let holder = pool.acquire(1, 0);
        let (build_acquired_tx, build_acquired_rx) = std::sync::mpsc::channel();
        let (release_build_tx, release_build_rx) = std::sync::mpsc::channel();
        let build_pool = std::sync::Arc::clone(&pool);
        let build_waiter = thread::spawn(move || {
            let build = build_pool.acquire(2, 0);
            build_acquired_tx
                .send(())
                .expect("report build reservation");
            release_build_rx.recv().expect("wait to release build");
            drop(build);
        });

        let started = Instant::now();
        loop {
            if lock_unpoisoned(&pool.state).waiting_by_weight[2] == 1 {
                break;
            }
            assert!(started.elapsed() < Duration::from_secs(2));
            thread::yield_now();
        }

        let (small_acquired_tx, small_acquired_rx) = std::sync::mpsc::channel();
        let small_pool = std::sync::Arc::clone(&pool);
        let small_waiter = thread::spawn(move || {
            let small = small_pool.acquire(1, 0);
            small_acquired_tx
                .send(())
                .expect("report small reservation");
            drop(small);
        });
        drop(holder);

        build_acquired_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("waiting build should receive its two slots first");
        assert!(
            small_acquired_rx
                .recv_timeout(Duration::from_millis(100))
                .is_err(),
            "one-slot work bypassed an admitted build reservation"
        );
        release_build_tx
            .send(())
            .expect("release build reservation");
        small_acquired_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("small request should proceed after build releases");
        build_waiter.join().expect("build waiter");
        small_waiter.join().expect("small waiter");
    }

    #[test]
    fn weighted_priority_covers_cross_process_slot_waits() {
        let root = test_slot_root("weighted-cross-process-fairness");
        let occupied = (0..3)
            .map(|index| try_slot(&root, index).unwrap().expect("hold process slot"))
            .collect::<Vec<_>>();
        let pool = std::sync::Arc::new(ResourcePool::new(4, root.to_path_buf()));
        let (build_acquired_tx, build_acquired_rx) = std::sync::mpsc::channel();
        let (release_build_tx, release_build_rx) = std::sync::mpsc::channel();
        let build_pool = std::sync::Arc::clone(&pool);
        let build_waiter = thread::spawn(move || {
            let build = build_pool.acquire(2, 0);
            build_acquired_tx
                .send(())
                .expect("report build reservation");
            release_build_rx.recv().expect("wait to release build");
            drop(build);
        });

        let started = Instant::now();
        loop {
            if lock_unpoisoned(&pool.state).waiting_by_weight[2] == 1 {
                break;
            }
            assert!(started.elapsed() < Duration::from_secs(2));
            thread::yield_now();
        }
        thread::sleep(Duration::from_millis(30));

        let (small_acquired_tx, small_acquired_rx) = std::sync::mpsc::channel();
        let small_pool = std::sync::Arc::clone(&pool);
        let small_waiter = thread::spawn(move || {
            let small = small_pool.acquire(1, 0);
            small_acquired_tx
                .send(())
                .expect("report small reservation");
            drop(small);
        });
        let started = Instant::now();
        loop {
            if lock_unpoisoned(&pool.state).waiting_by_weight[1] == 1 {
                break;
            }
            assert!(started.elapsed() < Duration::from_secs(2));
            thread::yield_now();
        }
        assert!(
            small_acquired_rx
                .recv_timeout(Duration::from_millis(100))
                .is_err(),
            "one-slot request bypassed a build waiting on process slots"
        );
        drop(occupied);
        build_acquired_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("waiting build should receive process slots");
        release_build_tx
            .send(())
            .expect("release build reservation");
        small_acquired_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("small request proceeds after build releases");
        build_waiter.join().expect("build waiter");
        small_waiter.join().expect("small waiter");
    }

    #[test]
    fn zero_weight_reservations_do_not_consume_pool_capacity() {
        let root = test_slot_root("zero-weight-session");
        let pool = ResourcePool::new(1, root.to_path_buf());
        let reservation = pool.acquire(0, 0);

        assert_eq!(lock_unpoisoned(&pool.state).available, 1);
        assert!(reservation.slots.is_empty());
    }

    #[test]
    fn scheduling_weight_does_not_inflate_memory_requirement() {
        let compiler = TestWorkload::Compiler.resource_request();
        let build = TestWorkload::Build.resource_request();
        assert!(build.slots > compiler.slots);
        assert_eq!(build.minimum_memory_bytes, compiler.minimum_memory_bytes);
        let limit = large_memory_limit();
        assert_eq!(
            minimum_available_memory(limit, build.minimum_memory_bytes),
            (COMPILER_MEMORY_BYTES + AVAILABLE_MEMORY_HEADROOM_BYTES).min(limit / 2)
        );
    }

    #[test]
    fn process_slots_coordinate_independent_pools() {
        let root = test_slot_root("cross-process-slots");
        let first = ResourcePool::new(2, root.to_path_buf());
        let second = ResourcePool::new(2, root.to_path_buf());
        let session = first.acquire(2, 0);
        assert!(try_slot(&root, 0).unwrap().is_none());
        assert!(try_slot(&root, 1).unwrap().is_none());
        drop(session);
        let second_session = second.acquire(2, 0);
        drop(second_session);
    }

    #[test]
    fn process_slots_block_independent_pools_until_release() {
        let root = test_slot_root("cross-process-blocking");
        let first = ResourcePool::new(1, root.to_path_buf());
        let waiter_root = root.to_path_buf();
        let first_session = first.acquire(1, 0);
        let (acquired_tx, acquired_rx) = std::sync::mpsc::channel();
        let waiter = std::thread::spawn(move || {
            let second = ResourcePool::new(1, waiter_root);
            let second_session = second.acquire(1, 0);
            acquired_tx.send(()).expect("report acquired process slot");
            drop(second_session);
        });

        assert!(
            acquired_rx.recv_timeout(Duration::from_millis(50)).is_err(),
            "independent pool acquired an occupied process slot"
        );
        drop(first_session);
        acquired_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("independent pool should acquire the released process slot");
        waiter.join().expect("process slot waiter");
    }

    #[test]
    fn failed_process_slot_acquisition_releases_partial_reservations() {
        let root = test_slot_root("process-slot-acquisition-failure");
        fs::create_dir(root.join("1.lock")).expect("block the second process slot");
        let pool = ResourcePool::new(2, root.to_path_buf());

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| pool.acquire(2, 0)));
        assert!(result.is_err(), "unopenable process slot fails acquisition");
        {
            let state = lock_unpoisoned(&pool.state);
            assert_eq!(state.available, 2, "local reservation is restored");
            assert_eq!(state.waiting_by_weight[2], 0, "waiter weight is cleared");
        }
        assert!(
            try_slot(&root, 0)
                .expect("reopen the first process slot")
                .is_some(),
            "partial OS reservation is released on failure"
        );
    }

    // A host whose reading never reaches the gate's minimum must still make
    // progress: memory pressure only waits while another holder can finish.
    #[test]
    fn memory_gate_admits_a_lone_holder_under_outside_pressure() {
        let root = test_slot_root("memory-gate-lone-holder");
        let start = Instant::now();
        let slots = acquire_process_slots(&root, 2, 1, Some(usize::MAX))
            .expect("a lone holder is admitted");
        assert!(start.elapsed() < Duration::from_secs(5));
        assert_eq!(slots.len(), 1);

        let (acquired_tx, acquired_rx) = std::sync::mpsc::channel();
        let waiter_root = root.to_path_buf();
        let waiter = std::thread::spawn(move || {
            let slots = acquire_process_slots(&waiter_root, 2, 1, Some(usize::MAX))
                .expect("second holder after release");
            acquired_tx.send(()).expect("report second holder");
            drop(slots);
        });
        assert!(
            acquired_rx
                .recv_timeout(Duration::from_millis(200))
                .is_err(),
            "memory pressure admitted a second holder while one was running"
        );
        drop(slots);
        acquired_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the waiter is admitted once it is alone");
        waiter.join().expect("memory gate waiter");
    }

    #[test]
    fn process_slots_survive_contention_and_unlock_on_exit() {
        const CHILD_ROOT: &str = "NIA_TEST_SLOT_CHILD_ROOT";
        if let Some(path) = std::env::var_os(CHILD_ROOT) {
            let root = Path::new(&path);
            assert!(try_slot(root, 0).unwrap().is_none());
            let _held = try_slot(root, 1).unwrap().expect("free second slot");
            // Exit without running destructors.
            std::process::exit(42);
        }
        let root = test_slot_root("exit-with-locked-slot");
        let _held = try_slot(&root, 0).unwrap().unwrap();
        let output = Command::new(std::env::current_exe().unwrap())
            .env(CHILD_ROOT, &*root)
            .args([
                "--exact",
                "tests::process_slots_survive_contention_and_unlock_on_exit",
            ])
            .output_timeout_for_runtime("test process slot lifetime");
        assert_eq!(output.status.code(), Some(42), "{output:?}");
        assert!(try_slot(&root, 1).unwrap().is_some());
        assert!(try_slot(&root, 0).unwrap().is_none());
    }

    #[test]
    fn shared_memory_slots_block_distinct_schedulers() {
        let root = test_slot_root("shared-memory-slots");
        let compiler = ResourcePool::new(2, root.join("compiler"));
        let runtime = ResourcePool::new(2, root.join("runtime"));
        let memory_owner = ResourcePool::new(2, root.join("memory"));
        let memory_waiter = ResourcePool::new(2, root.join("memory"));
        let compiler_session =
            TestResourceSession::new([memory_owner.acquire(2, 0), compiler.acquire(1, 0)]);

        let (acquired_tx, acquired_rx) = std::sync::mpsc::channel();
        let waiter = std::thread::spawn(move || {
            let runtime_session =
                TestResourceSession::new([memory_waiter.acquire(1, 0), runtime.acquire(1, 0)]);
            acquired_tx.send(()).expect("report runtime acquisition");
            drop(runtime_session);
        });

        assert!(
            acquired_rx.recv_timeout(Duration::from_millis(50)).is_err(),
            "runtime scheduler bypassed shared memory capacity"
        );
        drop(compiler_session);
        acquired_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("runtime should acquire released memory capacity");
        waiter.join().expect("shared memory waiter");
    }

    fn test_slot_root(name: &str) -> TestDir {
        test_dir(&format!("test-support-{name}"))
    }
}

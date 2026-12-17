// SPDX-License-Identifier: GPL-3.0-or-later
//! Resource-accounted process helpers for ordinary libtest tests.
//!
//! Libtest remains responsible for choosing and scheduling test threads. This
//! crate coordinates the expensive child processes those threads launch across
//! every test binary in one workspace: compiler and runtime pools bound their
//! distinct CPU/process pressure, while a shared memory-token pool bounds their
//! combined resident-memory estimate. File locks extend the same
//! contract across concurrently running Cargo test processes.
mod cases;

pub use cases::{CaseManifest, case_directories, copy_case_tree, fixture_relative_path};

use std::{
    cell::Cell,
    collections::HashMap,
    ffi::OsStr,
    fs::{self, File, OpenOptions},
    io::{self, Read},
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

#[cfg(any(windows, target_os = "macos"))]
use std::collections::HashSet;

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
static TEST_DIR_COUNTER: AtomicUsize = AtomicUsize::new(0);
static TEST_PROCESS_SCRATCH_ROOT: OnceLock<PathBuf> = OnceLock::new();
static TEST_PROCESS_SCRATCH_LEASE: OnceLock<File> = OnceLock::new();
static ARTIFACT_CACHE_LEASES: OnceLock<Mutex<HashMap<PathBuf, File>>> = OnceLock::new();
#[cfg(target_os = "linux")]
static LINUX_PAGE_SIZE: OnceLock<usize> = OnceLock::new();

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
    path: PathBuf,
}

impl Deref for TestDir {
    type Target = Path;

    fn deref(&self) -> &Self::Target {
        &self.path
    }
}

impl AsRef<Path> for TestDir {
    fn as_ref(&self) -> &Path {
        &self.path
    }
}

impl AsRef<OsStr> for TestDir {
    fn as_ref(&self) -> &OsStr {
        self.path.as_os_str()
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let mut delay = Duration::from_millis(10);
        for attempt in 0..5 {
            match fs::remove_dir_all(&self.path) {
                Ok(()) => return,
                Err(error) if error.kind() == io::ErrorKind::NotFound => return,
                Err(_) if attempt < 4 => {
                    thread::sleep(delay);
                    delay *= 2;
                }
                Err(error) => {
                    eprintln!(
                        "warning: could not remove Nia test directory {}: {error}",
                        self.path.display()
                    );
                }
            }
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

/// A `nia` invocation using this checkout's resources.
///
/// Builds share one compiler-cache root, so the build runner and the standard
/// library are compiled once per compiler binary rather than once per test
/// package. Each package keeps its own configure, action, and suite caches.
pub fn nia_command(program: impl AsRef<OsStr>) -> Command {
    let mut command = nia_command_with_resource_root(&program, workspace_root().join("lib"));
    command.env(
        SHARED_ARTIFACT_CACHE_ENV,
        shared_artifact_cache_root(program.as_ref()),
    );
    command
}

// Mirrors `nia_build::TEST_SHARED_ARTIFACT_CACHE_ENV`; the compiler under test
// is a binary dependency, so its constant is not importable here.
const SHARED_ARTIFACT_CACHE_ENV: &str = "NIA_TEST_SHARED_ARTIFACT_CACHE";

// Cache records name the compiler version, not its build, so the root is keyed
// by the executable's size and modification time: rebuilding `nia` starts a
// fresh root instead of reusing objects an older build produced.
fn shared_artifact_cache_root(program: &OsStr) -> PathBuf {
    let program = Path::new(program);
    let stamp = fs::metadata(program)
        .ok()
        .and_then(|metadata| {
            let modified = metadata
                .modified()
                .ok()?
                .duration_since(std::time::UNIX_EPOCH)
                .ok()?;
            Some(format!("{}-{}", metadata.len(), modified.as_nanos()))
        })
        .unwrap_or_else(|| "unknown".to_owned());
    let base = workspace_temp_root("nia_test_artifact_caches");
    fs::create_dir_all(&base).expect("create shared test artifact cache root");
    let registry = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(base.join("registry.lock"))
        .expect("open test artifact cache registry lock");
    registry.lock().expect("lock test artifact cache registry");

    let root = base.join(stamp);
    fs::create_dir_all(&root).expect("create shared test artifact cache");
    let leases = ARTIFACT_CACHE_LEASES.get_or_init(|| Mutex::new(HashMap::new()));
    let mut leases = leases.lock().unwrap_or_else(|error| error.into_inner());
    if !leases.contains_key(&root) {
        let lease = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(root.join("lease.lock"))
            .expect("open shared test artifact cache lease");
        lease
            .lock_shared()
            .expect("hold shared test artifact cache lease");
        leases.insert(root.clone(), lease);
    }
    prune_artifact_cache_roots(&base, &root);
    drop(leases);
    drop(registry);
    root
}

const RETAINED_ARTIFACT_CACHE_ROOTS: usize = 2;

fn prune_artifact_cache_roots(base: &Path, current: &Path) {
    let mut candidates = fs::read_dir(base)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            if path == current || !entry.file_type().ok()?.is_dir() {
                return None;
            }
            let name = entry.file_name();
            let name = name.to_str()?;
            let (size, modified) = name.split_once('-')?;
            if size.is_empty()
                || modified.is_empty()
                || !size.bytes().all(|byte| byte.is_ascii_digit())
                || !modified.bytes().all(|byte| byte.is_ascii_digit())
            {
                return None;
            }
            let modified = modified.parse::<u128>().ok()?;
            Some((modified, path))
        })
        .collect::<Vec<_>>();
    candidates.sort_by_key(|candidate| std::cmp::Reverse(candidate.0));

    let mut retained = 0;
    for (_, path) in candidates {
        if retained < RETAINED_ARTIFACT_CACHE_ROOTS - 1 {
            retained += 1;
            continue;
        }
        let lease = match OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path.join("lease.lock"))
        {
            Ok(lease) => lease,
            Err(_) => continue,
        };
        match lease.try_lock() {
            Ok(()) => {
                if let Err(error) = fs::remove_dir_all(&path) {
                    eprintln!(
                        "warning: could not remove stale Nia test artifact cache {}: {error}",
                        path.display()
                    );
                }
            }
            Err(std::fs::TryLockError::WouldBlock) => {}
            Err(std::fs::TryLockError::Error(_)) => {}
        }
    }
}

/// Creates a process/thread-unique temporary directory for one test.
pub fn test_dir(name: &str) -> TestDir {
    // Keep scratch entries out of the (potentially very large) system temp
    // directory. Use a short checkout key to leave room for linker paths.
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut key = DefaultHasher::new();
    env!("CARGO_MANIFEST_DIR").hash(&mut key);
    let root = test_temp_root().join(format!("nia-{:016x}", key.finish()));
    let process_root = test_process_scratch_root(&root);
    let name = test_dir_component(name);
    loop {
        let id = TEST_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = process_root.join(format!("{name}-{}-{id}", std::process::id()));
        match fs::create_dir(&path) {
            Ok(()) => return TestDir { path },
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => panic!("create test directory {}: {error}", path.display()),
        }
    }
}

fn test_process_scratch_root(root: &Path) -> &Path {
    TEST_PROCESS_SCRATCH_ROOT
        .get_or_init(|| {
            fs::create_dir_all(root).expect("create test scratch root");
            prune_test_process_roots(root);
            let pid = std::process::id();
            let claim = loop {
                let sequence = TEST_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
                let path = root.join(format!("process-{pid}-{sequence}.claim"));
                match OpenOptions::new().write(true).create_new(true).open(&path) {
                    Ok(file) => break (path, file),
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(error) => panic!("claim test process scratch ownership: {error}"),
                }
            };
            claim.1.lock().expect("lock test process scratch lease");
            let lease = root.join(format!("process-{pid}.lease"));
            fs::rename(&claim.0, &lease).expect("publish test process scratch lease");
            let process_root = root.join(format!("process-{pid}"));
            fs::create_dir(&process_root).expect("create process test scratch root");
            TEST_PROCESS_SCRATCH_LEASE
                .set(claim.1)
                .expect("initialize test process scratch lease once");
            process_root
        })
        .as_path()
}

fn prune_test_process_roots(root: &Path) {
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
            .and_then(|name| name.strip_suffix(".lease"))
            .and_then(|pid| pid.parse::<u32>().ok())
        else {
            continue;
        };
        let process_root = root.join(format!("process-{pid}"));
        if !process_root.is_dir() {
            continue;
        }
        let lease = match OpenOptions::new().read(true).write(true).open(&path) {
            Ok(lease) => lease,
            Err(error) => {
                eprintln!(
                    "warning: cannot inspect test scratch lease {}: {error}",
                    path.display()
                );
                continue;
            }
        };
        match lease.try_lock() {
            Ok(()) => {
                if let Err(error) = fs::remove_dir_all(&process_root) {
                    eprintln!(
                        "warning: cannot reclaim stale test scratch {}: {error}",
                        process_root.display()
                    );
                    continue;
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
            Err(std::fs::TryLockError::WouldBlock) => {}
            Err(std::fs::TryLockError::Error(error)) => {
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

/// Timeout helper for commands whose output is inherited rather than captured.
pub trait CommandStatusExt {
    /// Runs a command to completion or panics with `context` after the timeout.
    fn status_timeout(&mut self, context: &str) -> ExitStatus;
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
    let stdout_reader = thread::spawn(move || read_pipe(stdout));
    let stderr_reader = thread::spawn(move || read_pipe(stderr));

    let started = Instant::now();
    let wait = wait_child_timeout(&mut child, timeout, context);
    let run_time = started.elapsed();
    let stdout = join_reader(stdout_reader, context, "stdout");
    let stderr = join_reader(stderr_reader, context, "stderr");
    let status = match wait {
        Ok(status) => status,
        Err(()) => panic!(
            "{context}: command timed out after {timeout:?}; run_time={run_time:?}\nstdout tail:\n{}\nstderr tail:\n{}",
            output_tail(&stdout),
            output_tail(&stderr),
        ),
    };

    Output {
        status,
        stdout,
        stderr,
    }
}

impl CommandStatusExt for Command {
    fn status_timeout(&mut self, context: &str) -> ExitStatus {
        let _resources = acquire_runtime_resources();
        self.stdout(Stdio::null()).stderr(Stdio::null());
        prepare_command(self);

        let mut child = self
            .spawn()
            .unwrap_or_else(|error| panic!("{context}: failed to spawn command: {error}"));
        wait_child_timeout(&mut child, DEFAULT_COMMAND_TIMEOUT, context).unwrap_or_else(|()| {
            panic!("{context}: command timed out after {DEFAULT_COMMAND_TIMEOUT:?}");
        })
    }
}

/// A long-running child that a test drives over its standard streams, such as
/// a language server.
///
/// The child does compiler work for as long as it lives, so it runs inside the
/// test's compiler/build session rather than charging a permit of its own.
/// Standard input and output are piped for the test; standard error is
/// collected in the background so failures can show its tail. Dropping the
/// handle ends the child's process tree if it is still running, including
/// during unwinding.
pub struct InteractiveChild {
    child: std::process::Child,
    stderr: std::sync::Arc<Mutex<Vec<u8>>>,
    context: String,
}

impl InteractiveChild {
    /// Starts `command` with piped standard streams within the active
    /// compiler/build session.
    pub fn spawn_in_session(command: &mut Command, context: &str) -> Self {
        assert!(
            ACTIVE_TEST_RESOURCE_SESSIONS.with(Cell::get) != 0,
            "{context}: command requires an active test resource session"
        );
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        prepare_command(command);
        let mut child = command
            .spawn()
            .unwrap_or_else(|error| panic!("{context}: failed to spawn command: {error}"));
        let mut pipe = child
            .stderr
            .take()
            .expect("stderr pipe was configured before spawn");
        let stderr = std::sync::Arc::new(Mutex::new(Vec::new()));
        let collected = std::sync::Arc::clone(&stderr);
        thread::spawn(move || {
            let mut chunk = [0; 4096];
            while let Ok(count @ 1..) = pipe.read(&mut chunk) {
                lock_unpoisoned(&collected).extend_from_slice(&chunk[..count]);
            }
        });
        Self {
            child,
            stderr,
            context: context.to_owned(),
        }
    }

    /// The child's standard input; `None` once taken.
    pub fn take_stdin(&mut self) -> Option<std::process::ChildStdin> {
        self.child.stdin.take()
    }

    /// The child's standard output; `None` once taken.
    pub fn take_stdout(&mut self) -> Option<std::process::ChildStdout> {
        self.child.stdout.take()
    }

    /// The last few kilobytes the child wrote to standard error so far.
    pub fn stderr_tail(&self) -> String {
        output_tail(&lock_unpoisoned(&self.stderr))
    }

    /// Waits for the child to exit, ending its process tree and panicking
    /// when it is still running after `timeout`.
    pub fn wait_timeout(&mut self, timeout: Duration) -> ExitStatus {
        wait_child_timeout(&mut self.child, timeout, &self.context).unwrap_or_else(|()| {
            panic!(
                "{}: command timed out after {timeout:?}\nstderr tail:\n{}",
                self.context,
                self.stderr_tail(),
            )
        })
    }
}

impl Drop for InteractiveChild {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            terminate_child(&mut self.child);
            let _ = self.child.wait();
        }
    }
}

fn acquire_runtime_resources() -> Option<TestResourceSession<'static>> {
    let compiler_memory_reserved = ACTIVE_COMPILER_SLOTS.with(Cell::get) != 0;
    Some(acquire_resources(
        runtime_pool(),
        runtime_resource_request(compiler_memory_reserved),
    ))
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

fn read_pipe<R: Read>(mut pipe: R) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    pipe.read_to_end(&mut bytes).map(|_| bytes)
}

fn join_reader(
    reader: thread::JoinHandle<io::Result<Vec<u8>>>,
    context: &str,
    stream: &str,
) -> Vec<u8> {
    reader
        .join()
        .unwrap_or_else(|_| panic!("{context}: {stream} reader panicked"))
        .unwrap_or_else(|error| panic!("{context}: failed to read {stream}: {error}"))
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
    let mut last_sample = start;
    let mut peak_usage = ProcessUsage::default();
    if resource_trace_enabled()
        && let Some(usage) = process_group_usage(child.id())
    {
        peak_usage = usage;
    }
    loop {
        if resource_trace_enabled() && last_sample.elapsed() >= Duration::from_millis(100) {
            if let Some(usage) = process_group_usage(child.id()) {
                peak_usage.processes = peak_usage.processes.max(usage.processes);
                peak_usage.rss_bytes = peak_usage.rss_bytes.max(usage.rss_bytes);
            }
            last_sample = Instant::now();
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                if resource_trace_enabled() {
                    trace_resource(format_args!(
                        "command context={context:?} pid={} elapsed={:?} peak_usage={} peak_processes={} peak_rss_mib={:.1}",
                        child.id(),
                        start.elapsed(),
                        process_usage_status(),
                        peak_usage.processes,
                        bytes_to_mib(peak_usage.rss_bytes),
                    ));
                }
                return Ok(status);
            }
            Ok(None) if start.elapsed() >= timeout => {
                terminate_child(child);
                let _ = child.wait();
                if resource_trace_enabled() {
                    trace_resource(format_args!(
                        "command context={context:?} pid={} timed_out=true peak_usage={} peak_processes={} peak_rss_mib={:.1}",
                        child.id(),
                        process_usage_status(),
                        peak_usage.processes,
                        bytes_to_mib(peak_usage.rss_bytes),
                    ));
                }
                return Err(());
            }
            Ok(None) => thread::sleep(Duration::from_millis(10)),
            Err(error) => panic!("{context}: failed to wait for command: {error}"),
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct ProcessUsage {
    processes: usize,
    rss_bytes: usize,
}

const fn process_usage_status() -> &'static str {
    if cfg!(any(target_os = "linux", windows, target_os = "macos")) {
        "available"
    } else {
        "unavailable"
    }
}

fn resource_trace_enabled() -> bool {
    std::env::var_os(RESOURCE_TRACE_ENV).is_some_and(|value| value != "0")
}

fn trace_resource(message: std::fmt::Arguments<'_>) {
    eprintln!("[nia-test-resources] {message}");
}

fn bytes_to_mib(bytes: usize) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

#[cfg(target_os = "linux")]
fn process_group_usage(root_pid: u32) -> Option<ProcessUsage> {
    let process_group = process_group_id(root_pid)?;
    let mut usage = ProcessUsage::default();
    for entry in fs::read_dir("/proc").ok()?.flatten() {
        let Some(_) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        let Ok(stat) = fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        let Some((_, tail)) = stat.rsplit_once(") ") else {
            continue;
        };
        let fields = tail.split_whitespace().collect::<Vec<_>>();
        let Some(current_group) = fields.get(2).and_then(|field| field.parse::<u32>().ok()) else {
            continue;
        };
        if current_group != process_group {
            continue;
        }
        let Some(rss_pages) = fields.get(21).and_then(|field| field.parse::<u64>().ok()) else {
            continue;
        };
        let rss_bytes = rss_pages.saturating_mul(linux_page_size() as u64) as usize;
        usage.processes += 1;
        usage.rss_bytes = usage.rss_bytes.saturating_add(rss_bytes);
    }
    Some(usage)
}

#[cfg(windows)]
fn process_group_usage(root_pid: u32) -> Option<ProcessUsage> {
    use windows_sys::Win32::{
        Foundation::CloseHandle,
        System::{
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
                TH32CS_SNAPPROCESS,
            },
            ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
            Threading::{OpenProcess, PROCESS_QUERY_INFORMATION},
        },
    };

    // SAFETY: the snapshot is closed after enumeration. PROCESSENTRY32W is
    // initialized with the required size and reused only by ToolHelp calls.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot.is_null() || snapshot as isize == -1 {
        return None;
    }
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..unsafe { std::mem::zeroed() }
    };
    let mut processes = Vec::new();
    let mut found = unsafe { Process32FirstW(snapshot, &mut entry) } != 0;
    while found {
        processes.push((entry.th32ProcessID, entry.th32ParentProcessID));
        found = unsafe { Process32NextW(snapshot, &mut entry) } != 0;
    }
    unsafe {
        CloseHandle(snapshot);
    }
    if !processes.iter().any(|(pid, _)| *pid == root_pid) {
        return None;
    }

    let mut descendants = HashSet::from([root_pid]);
    loop {
        let previous = descendants.len();
        for (pid, parent) in &processes {
            if descendants.contains(parent) {
                descendants.insert(*pid);
            }
        }
        if descendants.len() == previous {
            break;
        }
    }

    let mut usage = ProcessUsage::default();
    for pid in descendants {
        usage.processes += 1;
        // SAFETY: a successful handle is used only for the matching process
        // status query and then closed. Processes may exit between snapshot
        // enumeration and opening, which is treated as unavailable RSS.
        let process = unsafe { OpenProcess(PROCESS_QUERY_INFORMATION, 0, pid) };
        if process.is_null() {
            continue;
        }
        let mut counters = PROCESS_MEMORY_COUNTERS {
            cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
            ..unsafe { std::mem::zeroed() }
        };
        if unsafe {
            GetProcessMemoryInfo(
                process,
                &mut counters,
                size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
            )
        } != 0
        {
            usage.rss_bytes = usage.rss_bytes.saturating_add(counters.WorkingSetSize);
        }
        unsafe {
            CloseHandle(process);
        }
    }
    Some(usage)
}

#[cfg(target_os = "linux")]
fn linux_page_size() -> usize {
    *LINUX_PAGE_SIZE.get_or_init(|| {
        // `_SC_PAGESIZE` is a process property and has no mutable aliasing or
        // lifetime requirements; sysconf returns -1 when the host cannot
        // report it, in which case Linux's documented 4 KiB default is safe
        // for diagnostics.
        let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        usize::try_from(page_size).unwrap_or(4096)
    })
}

#[cfg(target_os = "linux")]
fn process_group_id(pid: u32) -> Option<u32> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    stat.rsplit_once(") ")?
        .1
        .split_whitespace()
        .nth(2)?
        .parse()
        .ok()
}

#[cfg(target_os = "macos")]
fn process_group_usage(root_pid: u32) -> Option<ProcessUsage> {
    use std::{collections::VecDeque, ffi::c_void, mem::size_of};

    let mut process_ids = vec![0i32; 4096];
    loop {
        let buffer_bytes = process_ids.len().checked_mul(size_of::<libc::pid_t>())?;
        let buffer_bytes = i32::try_from(buffer_bytes).ok()?;
        // SAFETY: the buffer is writable for the advertised byte length. The
        // API returns the number of process identifiers written.
        let reported_count = unsafe {
            libc::proc_listallpids(process_ids.as_mut_ptr().cast::<c_void>(), buffer_bytes)
        };
        if reported_count < 0 {
            return None;
        }
        let reported_count = usize::try_from(reported_count).ok()?;
        if let Some(process_count) = completed_process_count(reported_count, process_ids.len()) {
            process_ids.truncate(process_count);
            break;
        }
        if process_ids.len() >= 1 << 18 {
            return None;
        }
        process_ids.resize(process_ids.len().saturating_mul(2), 0);
    }

    let mut children_by_pid = HashMap::<u32, Vec<u32>>::with_capacity(process_ids.len());
    let mut visible_pids = HashSet::with_capacity(process_ids.len());
    for pid in process_ids.into_iter().filter(|pid| *pid > 0) {
        let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
        // SAFETY: proc_pidinfo writes no more than the exact size supplied.
        // A process may disappear between the PID snapshot and this query.
        let written = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDTBSDINFO,
                0,
                info.as_mut_ptr().cast::<c_void>(),
                i32::try_from(size_of::<libc::proc_bsdinfo>()).ok()?,
            )
        };
        if written == i32::try_from(size_of::<libc::proc_bsdinfo>()).ok()? {
            let info = unsafe { info.assume_init() };
            visible_pids.insert(info.pbi_pid);
            children_by_pid
                .entry(info.pbi_ppid)
                .or_default()
                .push(info.pbi_pid);
        }
    }
    if !visible_pids.contains(&root_pid) {
        return None;
    }

    let mut descendants = HashSet::from([root_pid]);
    let mut pending = VecDeque::from([root_pid]);
    while let Some(parent_pid) = pending.pop_front() {
        if let Some(children) = children_by_pid.get(&parent_pid) {
            for child_pid in children {
                if descendants.insert(*child_pid) {
                    pending.push_back(*child_pid);
                }
            }
        }
    }
    let mut usage = ProcessUsage::default();
    for pid in descendants {
        usage.processes += 1;
        let Ok(pid) = i32::try_from(pid) else {
            continue;
        };
        let mut info = std::mem::MaybeUninit::<libc::proc_taskinfo>::uninit();
        // SAFETY: proc_pidinfo writes no more than the exact task-info size.
        // Some descendant processes may become inaccessible or exit.
        let written = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDTASKINFO,
                0,
                info.as_mut_ptr().cast::<c_void>(),
                i32::try_from(size_of::<libc::proc_taskinfo>()).ok()?,
            )
        };
        if written == i32::try_from(size_of::<libc::proc_taskinfo>()).ok()? {
            let info = unsafe { info.assume_init() };
            usage.rss_bytes = usage
                .rss_bytes
                .saturating_add(usize::try_from(info.pti_resident_size).unwrap_or(usize::MAX));
        }
    }
    Some(usage)
}

#[cfg(any(target_os = "macos", test))]
fn completed_process_count(reported_count: usize, capacity: usize) -> Option<usize> {
    (reported_count < capacity).then_some(reported_count)
}

#[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
fn process_group_usage(_root_pid: u32) -> Option<ProcessUsage> {
    None
}

fn output_tail(bytes: &[u8]) -> String {
    const MAX_TAIL: usize = 4096;
    let start = bytes.len().saturating_sub(MAX_TAIL);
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
    slots: Vec<fs::File>,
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
    let workspace = env!("CARGO_MANIFEST_DIR")
        .replace(['/', '\\'], "_")
        .replace(':', "_");
    test_temp_root().join(kind).join(workspace)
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
// could then lock a different file for the same slot. The OS releases locks
// when the handles close, including when a test process exits without Drop.
fn try_slot(root: &Path, index: usize) -> io::Result<Option<fs::File>> {
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.join(format!("{index}.lock")))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(fs::TryLockError::WouldBlock) => Ok(None),
        Err(fs::TryLockError::Error(error)) => Err(error),
    }
}

fn acquire_process_slots(
    root: &Path,
    capacity: usize,
    requested: usize,
    minimum_available_memory: Option<usize>,
) -> io::Result<Vec<fs::File>> {
    fs::create_dir_all(root)?;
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
    #[cfg(any(windows, target_os = "macos"))]
    use std::ops::{Deref, DerefMut};

    #[cfg(any(windows, target_os = "macos"))]
    struct TestProcess(std::process::Child);

    #[cfg(any(windows, target_os = "macos"))]
    impl Deref for TestProcess {
        type Target = std::process::Child;

        fn deref(&self) -> &Self::Target {
            &self.0
        }
    }

    #[cfg(any(windows, target_os = "macos"))]
    impl DerefMut for TestProcess {
        fn deref_mut(&mut self) -> &mut Self::Target {
            &mut self.0
        }
    }

    #[cfg(any(windows, target_os = "macos"))]
    impl Drop for TestProcess {
        fn drop(&mut self) {
            terminate_child(&mut self.0);
            let _ = self.0.wait();
        }
    }

    #[cfg(any(windows, target_os = "macos"))]
    fn spawn_test_process(command: &mut Command) -> io::Result<TestProcess> {
        prepare_command(command);
        command.spawn().map(TestProcess)
    }

    #[test]
    fn process_usage_trace_reports_platform_support() {
        assert_eq!(
            process_usage_status(),
            if cfg!(any(target_os = "linux", windows, target_os = "macos")) {
                "available"
            } else {
                "unavailable"
            }
        );
    }

    #[test]
    fn process_list_capacity_uses_pid_count_not_byte_count() {
        assert_eq!(completed_process_count(3, 4096), Some(3));
        assert_eq!(completed_process_count(4096, 4096), None);
    }

    #[cfg(windows)]
    #[test]
    fn windows_process_usage_includes_the_current_process() {
        let usage = process_group_usage(std::process::id()).expect("snapshot process tree");
        assert!(usage.processes >= 1);
        assert!(usage.rss_bytes > 0);
    }

    #[cfg(windows)]
    #[test]
    fn windows_process_usage_includes_descendants() {
        let root = test_dir("windows-process-usage-tree");
        let marker = root.join("descendant-survived");
        let ready = marker.with_extension("ready");
        let mut command = Command::new(std::env::current_exe().expect("test executable"));
        command
            .args(["--exact", "tests::process_tree_parent_worker"])
            .env(TREE_MARKER, &marker)
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut child = spawn_test_process(&mut command).expect("spawn process-tree parent");
        let started = Instant::now();
        while !ready.exists() {
            assert!(started.elapsed() < Duration::from_secs(10));
            assert!(
                child
                    .try_wait()
                    .expect("check process-tree parent")
                    .is_none()
            );
            thread::sleep(Duration::from_millis(10));
        }

        let usage = process_group_usage(child.id()).expect("snapshot descendant process tree");
        assert!(usage.processes >= 2, "expected parent and child: {usage:?}");
        assert!(usage.rss_bytes > 0);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_process_usage_includes_the_current_process() {
        let usage = process_group_usage(std::process::id()).expect("snapshot process tree");
        assert!(usage.processes >= 1);
        assert!(usage.rss_bytes > 0);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_process_usage_includes_descendants() {
        let root = test_dir("macos-process-usage-tree");
        let marker = root.join("descendant-survived");
        let ready = marker.with_extension("ready");
        let mut command = Command::new(std::env::current_exe().expect("test executable"));
        command
            .args(["--exact", "tests::process_tree_parent_worker"])
            .env(TREE_MARKER, &marker)
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut child = spawn_test_process(&mut command).expect("spawn process-tree parent");
        let started = Instant::now();
        while !ready.exists() {
            assert!(started.elapsed() < Duration::from_secs(10));
            assert!(
                child
                    .try_wait()
                    .expect("check process-tree parent")
                    .is_none()
            );
            thread::sleep(Duration::from_millis(10));
        }

        let usage = process_group_usage(child.id()).expect("snapshot descendant process tree");
        assert!(usage.processes >= 2, "expected parent and child: {usage:?}");
        assert!(usage.rss_bytes > 0);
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
    fn terminating_a_timed_out_command_reaps_its_descendants() {
        let root = test_dir("timeout-process-tree");
        let marker = root.join("descendant-survived");
        let ready = marker.with_extension("ready");
        let mut command = Command::new(std::env::current_exe().expect("test executable"));
        command
            .args(["--exact", "tests::process_tree_parent_worker"])
            .env(TREE_MARKER, &marker)
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        prepare_command(&mut command);
        let mut child = command.spawn().expect("spawn process-tree parent");
        let started = Instant::now();
        while !ready.exists() {
            assert!(started.elapsed() < Duration::from_secs(10));
            assert!(
                child
                    .try_wait()
                    .expect("check process-tree parent")
                    .is_none()
            );
            thread::sleep(Duration::from_millis(10));
        }

        terminate_child(&mut child);
        let _ = child.wait();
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
        let directory = test_dir("crash-owned-scratch");
        fs::write(directory.join("payload"), b"still owned").expect("write child scratch");
        fs::write(ready, directory.to_string_lossy().as_bytes()).expect("publish child path");
        let release = PathBuf::from(release);
        let started = Instant::now();
        while !release.exists() {
            assert!(started.elapsed() < Duration::from_secs(10));
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn stale_test_scratch_is_reclaimed_only_after_process_exit() {
        const READY: &str = "NIA_TEST_PROCESS_SCRATCH_READY";
        const RELEASE: &str = "NIA_TEST_PROCESS_SCRATCH_RELEASE";
        let root = test_dir("process-scratch-lease-test");
        let scratch_root = root.parent().unwrap().parent().unwrap().to_path_buf();
        let ready = root.join("child.ready");
        let release = root.join("child.release");
        let mut child = Command::new(std::env::current_exe().expect("test executable"))
            .args(["--exact", "tests::test_process_scratch_worker"])
            .env(READY, &ready)
            .env(RELEASE, &release)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("start scratch owner process");
        let started = Instant::now();
        while !ready.exists() {
            assert!(started.elapsed() < Duration::from_secs(10));
            assert!(child.try_wait().expect("check child").is_none());
            thread::sleep(Duration::from_millis(10));
        }
        let child_scratch =
            PathBuf::from(fs::read_to_string(&ready).expect("read child scratch path"));
        assert!(child_scratch.join("payload").exists());

        prune_test_process_roots(&scratch_root);
        assert!(
            child_scratch.exists(),
            "active process lease prevents cleanup"
        );

        child.kill().expect("terminate scratch owner");
        child.wait().expect("wait for scratch owner");
        prune_test_process_roots(&scratch_root);
        assert!(!child_scratch.exists(), "dead process scratch is reclaimed");
    }

    #[test]
    fn artifact_cache_pruning_is_bounded_and_preserves_active_roots() {
        let root = test_dir("artifact-cache-pruning");
        let base = root.join("caches");
        fs::create_dir_all(&base).unwrap();
        let current = base.join("100-100");
        let recent = base.join("90-90");
        let active = base.join("80-80");
        let stale = base.join("70-70");
        for path in [&current, &recent, &active, &stale] {
            fs::create_dir_all(path).unwrap();
        }
        let active_lease = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(active.join("lease.lock"))
            .unwrap();
        active_lease.lock_shared().unwrap();

        prune_artifact_cache_roots(&base, &current);

        assert!(recent.exists(), "one previous cache root is retained");
        assert!(active.exists(), "a cache root in active use is retained");
        assert!(!stale.exists(), "older inactive cache roots are retired");
    }

    #[test]
    fn artifact_cache_pruning_respects_cross_process_leases() {
        const CHILD_CACHE_ROOT: &str = "NIA_TEST_ARTIFACT_CACHE_CHILD_ROOT";
        const CHILD_READY: &str = "NIA_TEST_ARTIFACT_CACHE_CHILD_READY";
        const CHILD_RELEASE: &str = "NIA_TEST_ARTIFACT_CACHE_CHILD_RELEASE";

        if let Some(cache_root) = std::env::var_os(CHILD_CACHE_ROOT) {
            let cache_root = PathBuf::from(cache_root);
            let lease_path = cache_root.join("80-80/lease.lock");
            let lease = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(lease_path)
                .expect("open child cache lease");
            lease.lock_shared().expect("hold child cache lease");
            fs::write(
                std::env::var_os(CHILD_READY).expect("child ready marker path"),
                b"ready",
            )
            .expect("publish child lease readiness");
            let release =
                PathBuf::from(std::env::var_os(CHILD_RELEASE).expect("child release marker path"));
            let started = Instant::now();
            while !release.exists() {
                assert!(
                    started.elapsed() < Duration::from_secs(10),
                    "parent did not release child cache lease"
                );
                thread::sleep(Duration::from_millis(10));
            }
            return;
        }

        let root = test_dir("artifact-cache-cross-process-pruning");
        let base = root.join("caches");
        fs::create_dir_all(&base).expect("create cache root");
        let current = base.join("100-100");
        let recent = base.join("90-90");
        let active = base.join("80-80");
        let stale = base.join("70-70");
        for path in [&current, &recent, &active, &stale] {
            fs::create_dir_all(path).expect("create cache generation");
        }
        let ready = root.join("child.ready");
        let release = root.join("child.release");
        let mut child = Command::new(std::env::current_exe().expect("test executable"))
            .args([
                "--exact",
                "tests::artifact_cache_pruning_respects_cross_process_leases",
            ])
            .env(CHILD_CACHE_ROOT, &base)
            .env(CHILD_READY, &ready)
            .env(CHILD_RELEASE, &release)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("start cache lease process");

        let started = Instant::now();
        while !ready.exists() {
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "child did not acquire cache lease"
            );
            assert!(
                child
                    .try_wait()
                    .expect("check cache lease process")
                    .is_none()
            );
            thread::sleep(Duration::from_millis(10));
        }

        prune_artifact_cache_roots(&base, &current);
        assert!(recent.exists(), "one previous cache root is retained");
        assert!(active.exists(), "cross-process lease prevents pruning");
        assert!(!stale.exists(), "older inactive cache roots are retired");

        fs::write(&release, b"release").expect("release cache lease process");
        let status = child.wait().expect("wait for cache lease process");
        assert!(status.success(), "cache lease child failed: {status}");

        prune_artifact_cache_roots(&base, &current);
        assert!(!active.exists(), "released cache lease permits pruning");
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
            let dir = test_dir("storage-location");
            let path = dir.to_path_buf();
            assert!(path.starts_with(&expected));
            assert!(resource_slot_root().starts_with(&expected));
            assert!(workspace_temp_root("nia_test_artifact_caches").starts_with(&expected));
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
        let custom = checkout.join("custom scratch");
        for configured in [None, Some(custom.as_path())] {
            let mut child = Command::new(std::env::current_exe().unwrap());
            child
                .args([
                    "--exact",
                    "tests::test_storage_follows_the_checkout_or_explicit_override",
                ])
                .current_dir(&checkout)
                .env(EXPECTED, configured.unwrap_or(&default))
                .env_remove("NIA_TEST_TEMP_ROOT");
            if let Some(root) = configured {
                child.env("NIA_TEST_TEMP_ROOT", root);
            }
            let output = child.output().unwrap();
            assert!(output.status.success(), "{output:?}");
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
        assert!(runtime.is_some());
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

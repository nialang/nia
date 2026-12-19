// SPDX-License-Identifier: GPL-3.0-or-later
//! Managed process trees for tests that drive a child over its streams.

use std::{
    io::{self, Read},
    process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Stdio},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

use super::{
    ACTIVE_TEST_RESOURCE_SESSIONS, OUTPUT_TAIL_BYTES, TestResourceSession,
    acquire_runtime_resources, lock_unpoisoned, output_tail, prepare_command, terminate_child,
    wait_child_timeout,
};

/// A child driven over piped standard streams. Dropping the handle terminates
/// a running process tree, including when a test assertion unwinds.
pub struct InteractiveChild {
    child: Child,
    stderr: Arc<Mutex<Vec<u8>>>,
    drained: Option<mpsc::Receiver<io::Result<()>>>,
    context: String,
    runtime: Option<TestResourceSession<'static>>,
}

impl InteractiveChild {
    /// Run a compiler service such as the language server in a test session.
    pub fn spawn_in_session(command: &mut Command, context: &str) -> Self {
        assert!(
            ACTIVE_TEST_RESOURCE_SESSIONS.with(|active| active.get() != 0),
            "{context}: command requires an active test resource session"
        );
        Self::spawn(command, context, None)
    }

    /// Reserve a runtime slot until the generated program exits or is stopped.
    pub fn spawn_for_runtime(command: &mut Command, context: &str) -> Self {
        Self::spawn(command, context, Some(acquire_runtime_resources()))
    }

    fn spawn(
        command: &mut Command,
        context: &str,
        runtime: Option<TestResourceSession<'static>>,
    ) -> Self {
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        prepare_command(command);
        let child = command
            .spawn()
            .unwrap_or_else(|error| panic!("{context}: failed to spawn command: {error}"));
        let (done, drained) = mpsc::channel();
        let mut owner = Self {
            child,
            stderr: Arc::new(Mutex::new(Vec::with_capacity(OUTPUT_TAIL_BYTES))),
            drained: Some(drained),
            context: context.to_owned(),
            runtime,
        };
        let pipe = owner.child.stderr.take().expect("piped stderr");
        let tail = Arc::clone(&owner.stderr);
        thread::spawn(move || {
            let _ = done.send(collect_tail(pipe, &tail));
        });
        owner
    }

    /// The child's standard input, if still attached.
    pub fn take_stdin(&mut self) -> Option<ChildStdin> {
        self.child.stdin.take()
    }

    /// The child's standard output, if still attached.
    pub fn take_stdout(&mut self) -> Option<ChildStdout> {
        self.child.stdout.take()
    }

    /// Read one readiness byte and close the output pipe.
    pub fn read_byte_and_close_stdout(&mut self, timeout: Duration) -> u8 {
        let mut stdout = self.take_stdout().expect("piped stdout");
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let mut byte = [0];
            let result = stdout.read_exact(&mut byte).map(|()| byte[0]);
            drop(stdout);
            let _ = tx.send(result);
        });
        rx.recv_timeout(timeout)
            .unwrap_or_else(|error| {
                panic!(
                    "{}: waiting for stdout: {error}\n{}",
                    self.context,
                    self.stderr_tail()
                )
            })
            .unwrap_or_else(|error| {
                panic!(
                    "{}: reading stdout: {error}\n{}",
                    self.context,
                    self.stderr_tail()
                )
            })
    }

    /// The last few kilobytes the child wrote to standard error so far.
    pub fn stderr_tail(&self) -> String {
        output_tail(&lock_unpoisoned(&self.stderr))
    }

    /// Wait for exit and the final stderr bytes within a single deadline.
    pub fn wait_timeout(&mut self, timeout: Duration) -> ExitStatus {
        let start = Instant::now();
        let status =
            wait_child_timeout(&mut self.child, timeout, &self.context).unwrap_or_else(|()| {
                panic!(
                    "{}: command timed out after {timeout:?}\nstderr tail:\n{}",
                    self.context,
                    self.stderr_tail()
                )
            });
        self.runtime.take();
        if let Some(drained) = self.drained.take() {
            drained
                .recv_timeout(timeout.saturating_sub(start.elapsed()))
                .unwrap_or_else(|error| {
                    panic!(
                        "{}: draining stderr: {error}\n{}",
                        self.context,
                        self.stderr_tail()
                    )
                })
                .unwrap_or_else(|error| panic!("{}: reading stderr: {error}", self.context));
        }
        status
    }
}

fn collect_tail(mut pipe: impl Read, tail: &Mutex<Vec<u8>>) -> io::Result<()> {
    let mut chunk = [0; OUTPUT_TAIL_BYTES];
    loop {
        let count = match pipe.read(&mut chunk) {
            Ok(0) => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            result => result?,
        };
        let mut bytes = lock_unpoisoned(tail);
        let excess = (bytes.len() + count).saturating_sub(OUTPUT_TAIL_BYTES);
        bytes.drain(..excess);
        bytes.extend_from_slice(&chunk[..count]);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{TestWorkload, acquire_test_resources};
    use std::io::Write;

    #[test]
    fn interactive_stderr_retains_only_the_diagnostic_tail() {
        const CHILD: &str = "NIA_TEST_INTERACTIVE_STDERR";
        if std::env::var_os(CHILD).is_some() {
            let mut stderr = io::stderr().lock();
            for _ in 0..64 {
                stderr.write_all(&[b'a'; 4096]).unwrap();
            }
            stderr.write_all(b"last diagnostic").unwrap();
            return;
        }
        let _session = acquire_test_resources(TestWorkload::Compiler);
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "--nocapture",
                "interactive::tests::interactive_stderr_retains_only_the_diagnostic_tail",
            ])
            .env(CHILD, "1");
        let mut child = InteractiveChild::spawn_in_session(&mut command, "noisy test server");
        assert!(child.wait_timeout(Duration::from_secs(10)).success());
        assert_eq!(lock_unpoisoned(&child.stderr).len(), 4096);
        assert_eq!(
            child.stderr_tail(),
            format!("{}last diagnostic", "a".repeat(4096 - 15))
        );
    }

    #[test]
    fn interactive_runtime_releases_its_slot_after_exit() {
        let _session = acquire_test_resources(TestWorkload::Compiler);
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.arg("--list");
        let mut child = InteractiveChild::spawn_for_runtime(&mut command, "list worker tests");
        let slot = child.runtime.as_ref().unwrap().reservations.last().unwrap();
        assert_eq!(slot.reserved_slots, 1);
        assert_eq!(slot.slots.len(), 1);
        let mut stdout = child.take_stdout().unwrap();
        let reader = thread::spawn(move || io::copy(&mut stdout, &mut io::sink()).unwrap());
        assert!(child.wait_timeout(Duration::from_secs(10)).success());
        assert!(child.runtime.is_none());
        assert!(reader.join().unwrap() > 0);
    }
}

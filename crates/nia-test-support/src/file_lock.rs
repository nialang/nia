// SPDX-License-Identifier: GPL-3.0-or-later
use std::{
    fs::{self, File},
    io::{self, Write as _},
    time::SystemTime,
};

// Closing a handle need not release its lock while a duplicate exists
// (for example, between fork and exec on another thread). Each acquisition
// owns a fresh open file description and ends with an explicit unlock.
pub(super) struct FileLock(File);

impl FileLock {
    pub(super) fn exclusive(file: File) -> io::Result<Self> {
        file.lock()?;
        Ok(Self(file))
    }

    pub(super) fn shared(file: File) -> io::Result<Self> {
        file.lock_shared()?;
        Ok(Self(file))
    }

    pub(super) fn set_modified(&self, time: SystemTime) -> io::Result<()> {
        self.0.set_modified(time)
    }

    #[cfg(test)]
    pub(super) fn duplicate(&self) -> io::Result<File> {
        self.0.try_clone()
    }

    pub(super) fn try_exclusive(file: File) -> io::Result<Option<Self>> {
        match file.try_lock() {
            Ok(()) => Ok(Some(Self(file))),
            Err(fs::TryLockError::WouldBlock) => Ok(None),
            Err(fs::TryLockError::Error(error)) => Err(error),
        }
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        if let Err(error) = self.0.unlock() {
            let _ = writeln!(
                io::stderr().lock(),
                "warning: cannot unlock test file: {error}"
            );
        }
    }
}

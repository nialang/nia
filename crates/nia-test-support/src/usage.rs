// SPDX-License-Identifier: GPL-3.0-or-later
//! Best-effort per-command process and resident memory measurements.
#[cfg(target_os = "linux")]
use std::fs;
use std::{
    fmt,
    time::{Duration, Instant},
};

#[derive(Debug, Default)]
struct ProcessUsage {
    processes: usize,
    rss_bytes: Option<usize>,
    incomplete: bool,
}

impl ProcessUsage {
    #[cfg(any(target_os = "linux", windows, target_os = "macos", test))]
    fn add_process(&mut self, rss: Option<usize>) {
        self.processes += 1;
        if let Some(bytes) = rss {
            self.rss_bytes = Some(self.rss_bytes.unwrap_or_default().saturating_add(bytes));
        } else {
            self.incomplete = true;
        }
    }

    fn record(&mut self, sample: Option<Self>) {
        if let Some(sample) = sample.filter(|sample| sample.processes != 0) {
            self.processes = self.processes.max(sample.processes);
            self.rss_bytes = self.rss_bytes.max(sample.rss_bytes);
            self.incomplete |= sample.incomplete;
        } else {
            self.incomplete = true;
        }
    }
}

pub(super) struct UsageTrace {
    pid: u32,
    last_sample: Instant,
    peak: ProcessUsage,
}

impl UsageTrace {
    pub(super) fn start(pid: u32) -> Self {
        let mut peak = ProcessUsage::default();
        peak.record(process_group_usage(pid));
        Self {
            pid,
            peak,
            last_sample: Instant::now(),
        }
    }

    pub(super) fn sample_if_due(&mut self) {
        if self.last_sample.elapsed() >= Duration::from_millis(100) {
            self.peak.record(process_group_usage(self.pid));
            self.last_sample = Instant::now();
        }
    }

    pub(super) fn report(self, context: &str, elapsed: Duration, timed_out: bool) {
        super::trace_resource(format_args!(
            "command context={context:?} pid={} elapsed={elapsed:?} timed_out={timed_out} {}",
            self.pid, self.peak
        ));
    }
}

impl fmt::Display for ProcessUsage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.processes == 0 {
            return f.write_str("peak_usage=unavailable");
        }
        let status = if self.incomplete {
            "partial"
        } else {
            "available"
        };
        write!(f, "peak_usage={status} peak_processes={}", self.processes)?;
        if let Some(bytes) = self.rss_bytes {
            write!(f, " peak_rss_mib={:.1}", super::bytes_to_mib(bytes))?;
        }
        Ok(())
    }
}

// Build the adjacency list once. A snapshot may be unordered and include
// duplicate or recycled PIDs. Visit each process reachable from the root once.
#[cfg(any(windows, target_os = "macos", test))]
fn tree_usage(
    root: u32,
    processes: impl IntoIterator<Item = (u32, u32)>,
    mut read_rss: impl FnMut(u32) -> Option<usize>,
) -> Option<ProcessUsage> {
    use std::collections::{HashMap, HashSet};
    let mut children = HashMap::<_, Vec<_>>::new();
    let mut found_root = false;
    for (pid, parent) in processes {
        found_root |= pid == root;
        children.entry(parent).or_default().push(pid);
    }
    if !found_root {
        return None;
    }
    let mut usage = ProcessUsage::default();
    let mut visited = HashSet::new();
    let mut pending = vec![root];
    while let Some(pid) = pending.pop() {
        if visited.insert(pid) {
            usage.add_process(read_rss(pid));
            if let Some(next) = children.get(&pid) {
                pending.extend(next);
            }
        }
    }
    Some(usage)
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
        let mut fields = tail.split_whitespace();
        if fields.nth(2).and_then(|field| field.parse::<u32>().ok()) != Some(process_group) {
            continue;
        }
        // pgrp is field 5 and rss is field 24 in /proc/<pid>/stat.
        let rss = fields.nth(18).and_then(|field| field.parse::<usize>().ok());
        usage.add_process(rss.map(|pages| pages.saturating_mul(linux_page_size())));
    }
    (usage.processes != 0).then_some(usage)
}

#[cfg(target_os = "linux")]
fn linux_page_size() -> usize {
    use std::sync::OnceLock;
    static LINUX_PAGE_SIZE: OnceLock<usize> = OnceLock::new();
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
    tree_usage(root_pid, processes, |pid| {
        // SAFETY: a successful handle is used only for the matching process
        // status query and then closed. Processes may exit between snapshot
        // enumeration and opening, which is treated as unavailable RSS.
        let process = unsafe { OpenProcess(PROCESS_QUERY_INFORMATION, 0, pid) };
        if process.is_null() {
            return None;
        }
        let mut counters = PROCESS_MEMORY_COUNTERS {
            cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
            ..unsafe { std::mem::zeroed() }
        };
        let success = unsafe {
            GetProcessMemoryInfo(
                process,
                &mut counters,
                size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
            )
        };
        unsafe {
            CloseHandle(process);
        }
        (success != 0).then_some(counters.WorkingSetSize)
    })
}

#[cfg(target_os = "macos")]
fn process_group_usage(root_pid: u32) -> Option<ProcessUsage> {
    use std::{ffi::c_void, mem::size_of};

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

    let mut processes = Vec::with_capacity(process_ids.len());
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
            processes.push((info.pbi_pid, info.pbi_ppid));
        }
    }
    tree_usage(root_pid, processes, |pid| {
        let pid = i32::try_from(pid).ok()?;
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
            Some(usize::try_from(info.pti_resident_size).unwrap_or(usize::MAX))
        } else {
            None
        }
    })
}

#[cfg(any(target_os = "macos", test))]
fn completed_process_count(reported_count: usize, capacity: usize) -> Option<usize> {
    (reported_count < capacity).then_some(reported_count)
}

#[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
fn process_group_usage(_root_pid: u32) -> Option<ProcessUsage> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trace_omits_unobserved_values_and_keeps_measured_zero() {
        let mut peak = ProcessUsage::default();
        peak.record(process_group_usage(u32::MAX));
        peak.record(Some(ProcessUsage::default()));
        assert_eq!(peak.to_string(), "peak_usage=unavailable");

        let unavailable = tree_usage(1, [(1, 0)], |_| None).unwrap();
        assert_eq!(
            unavailable.to_string(),
            "peak_usage=partial peak_processes=1"
        );
        let measured = tree_usage(1, [(1, 0)], |_| Some(0)).unwrap();
        assert_eq!(
            measured.to_string(),
            "peak_usage=available peak_processes=1 peak_rss_mib=0.0"
        );
    }

    #[test]
    fn trace_keeps_independent_peaks_across_partial_and_failed_samples() {
        let mut peak = ProcessUsage::default();
        peak.record(tree_usage(7, [(7, 0)], |_| Some(5 << 20)));
        peak.record(None);
        peak.record(tree_usage(7, [(7, 0), (8, 7)], |pid| {
            (pid == 8).then_some(1 << 20)
        }));
        assert_eq!(
            peak.to_string(),
            "peak_usage=partial peak_processes=2 peak_rss_mib=5.0"
        );
    }

    #[test]
    fn process_tree_visits_only_reachable_pids_once() {
        let rows = [(4, 3), (2, 1), (4, 3), (3, 2), (1, 4), (9, 99)];
        assert!(tree_usage(5, rows, |_| unreachable!()).is_none());
        let sample = tree_usage(1, rows, |pid| Some(pid as usize)).unwrap();
        assert_eq!(sample.processes, 4);
        assert_eq!(sample.rss_bytes, Some(10));
    }

    #[test]
    fn process_list_capacity_uses_pid_count_not_byte_count() {
        assert_eq!(completed_process_count(3, 4096), Some(3));
        assert_eq!(completed_process_count(4096, 4096), None);
    }

    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    #[test]
    fn process_usage_includes_the_current_process() {
        let usage = process_group_usage(std::process::id()).expect("snapshot process tree");
        assert!(usage.processes >= 1);
        assert!(usage.rss_bytes.is_some_and(|bytes| bytes > 0));
    }

    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    #[test]
    fn process_usage_includes_descendants() {
        let root = super::super::test_dir("process-usage-tree");
        let child = super::super::tests::spawn_test_tree(&root.join("descendant-survived"));
        let usage = process_group_usage(child.0.id()).expect("snapshot descendant process tree");
        assert!(usage.processes >= 2, "expected parent and child: {usage:?}");
        assert!(usage.rss_bytes.is_some_and(|bytes| bytes > 0));
    }
}

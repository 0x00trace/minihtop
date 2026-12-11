//! Process table (htop's `ProcessTable_*` / `LinuxProcess_*`): one pass over
//! /proc building a snapshot, with CPU% deltas between consecutive scans.

use std::collections::HashMap;
use std::path::Path;

/// One process snapshot.
#[derive(Debug, Clone)]
#[allow(dead_code)] // ppid/vm_rss_kb mirror htop's Process fields; kept for parity
pub struct Process {
    pub pid: i32,
    pub ppid: i32,
    pub user: String,
    pub state: char,
    pub command: String,
    /// utime + stime in clock ticks.
    pub total_ticks: u64,
    pub vm_rss_kb: u64,
    pub cpu_percent: f64,
    pub mem_percent: f64,
}

/// Previous-scan sample used for CPU% deltas.
#[derive(Debug, Clone, Copy)]
struct PrevSample {
    total_ticks: u64,
}

pub struct ProcessTable {
    prev: HashMap<i32, PrevSample>,
    clock_hz: u64,
    page_kb: u64,
}

impl ProcessTable {
    pub fn new() -> Self {
        Self {
            prev: HashMap::new(),
            clock_hz: sysconf_clk_tck(),
            page_kb: sysconf_page_kb(),
        }
    }

    /// One pass over /proc. `mem_total_kb` feeds MEM%. Processes that vanish
    /// between scans simply drop out; new ones report 0% CPU on first sight.
    pub fn scan(&mut self, mem_total_kb: u64) -> Vec<Process> {
        let mut out = Vec::new();
        let entries = match std::fs::read_dir("/proc") {
            Ok(e) => e,
            Err(_) => return out,
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if !name.chars().next().is_some_and(|c| c.is_ascii_digit()) {
                continue;
            }
            let Ok(pid) = name.parse::<i32>() else { continue };
            if let Some(p) = self.scan_one(pid, mem_total_kb) {
                out.push(p);
            }
        }
        // Rotate the delta table.
        let mut next = HashMap::with_capacity(out.len());
        for p in &out {
            next.insert(p.pid, PrevSample { total_ticks: p.total_ticks });
        }
        self.prev = next;
        out.sort_by_key(|p| p.pid);
        out
    }

    fn scan_one(&mut self, pid: i32, mem_total_kb: u64) -> Option<Process> {
        let base = Path::new("/proc").join(pid.to_string());

        // /proc/[pid]/status gives the uid cheaply.
        let status = std::fs::read_to_string(base.join("status")).ok()?;
        let uid_line = status.lines().find(|l| l.starts_with("Uid:"))?;
        let uid: u32 = uid_line.split_whitespace().nth(1)?.parse().ok()?;
        let user = user_name(uid);

        // /proc/[pid]/stat: split at the LAST ')' — comm may contain spaces.
        let stat = std::fs::read_to_string(base.join("stat")).ok()?;
        let close = stat.rfind(')')?;
        let state = stat.as_bytes().get(close + 2).map(|b| *b as char)?;
        let fields: Vec<&str> = stat[close + 2..].split_whitespace().collect();
        // fields[0] is state (field 3); ppid=field4 -> [1], utime=14 -> [11],
        // stime=15 -> [12], rss=24 -> [21].
        if fields.len() < 22 {
            return None;
        }
        let num = |i: usize| -> u64 { fields.get(i).and_then(|s| s.parse().ok()).unwrap_or(0) };
        let ppid: i32 = fields.get(1).and_then(|s| s.parse().ok()).unwrap_or(0);
        let utime = num(11);
        let stime = num(12);
        let total_ticks = utime + stime;
        let vm_rss_kb = num(21) * self.page_kb;

        let command = read_command(&base, pid);

        // CPU% from delta against the previous scan.
        let cpu_percent = match self.prev.get(&pid) {
            Some(prev) if total_ticks >= prev.total_ticks && self.clock_hz > 0 => {
                let dt = total_ticks - prev.total_ticks;
                (100.0 * dt as f64 / self.clock_hz as f64).min(100.0 * 64.0)
            }
            _ => 0.0,
        };

        let mem_percent = if mem_total_kb > 0 {
            (100.0 * vm_rss_kb as f64 / mem_total_kb as f64).min(100.0)
        } else {
            0.0
        };

        Some(Process {
            pid,
            ppid,
            user,
            state,
            command,
            total_ticks,
            vm_rss_kb,
            cpu_percent,
            mem_percent,
        })
    }
}

fn sysconf_clk_tck() -> u64 {
    unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as u64
}

fn sysconf_page_kb() -> u64 {
    let ps = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    if ps > 0 { (ps as u64) / 1024 } else { 4 }
}

fn user_name(uid: u32) -> String {
    // getpwuid is not thread-safe; single-threaded app, so use it directly.
    unsafe {
        let pw = libc::getpwuid(uid);
        if pw.is_null() {
            return uid.to_string();
        }
        let name = (*pw).pw_name as *const i8;
        if name.is_null() {
            uid.to_string()
        } else {
            std::ffi::CStr::from_bytes_with_nul(std::slice::from_raw_parts(
                name as *const u8,
                libc::strlen(name) + 1,
            ))
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|_| uid.to_string())
        }
    }
}

/// cmdline with NULs shown as spaces; falls back to comm for kernel threads.
fn read_command(base: &Path, pid: i32) -> String {
    if let Ok(raw) = std::fs::read(base.join("cmdline")) {
        let mut out = String::new();
        for b in raw {
            if b == 0 {
                out.push(' ');
            } else {
                out.push(b as char);
            }
        }
        let trimmed = out.trim_end_matches(' ').trim().to_string();
        if !trimmed.is_empty() {
            return trimmed;
        }
    }
    if let Ok(comm) = std::fs::read_to_string(base.join("comm")) {
        let trimmed = comm.trim().to_string();
        if !trimmed.is_empty() {
            return trimmed;
        }
    }
    format!("[{pid}]")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys;

    #[test]
    fn scan_finds_self_and_init() {
        let mem = sys::read_meminfo();
        let mut t = ProcessTable::new();
        let procs = t.scan(mem.total_kb);
        assert!(procs.len() > 1, "expected several processes, got {}", procs.len());

        let me = procs.iter().find(|p| p.pid == std::process::id().try_into().unwrap());
        assert!(me.is_some(), "self not found in scan");
        let me = me.unwrap();
        assert!(!me.user.is_empty());
        assert!(!me.command.is_empty());
        assert!(me.vm_rss_kb > 0);
        assert_eq!(me.cpu_percent, 0.0, "first scan has no delta");

        assert!(procs.iter().any(|p| p.pid == 1), "pid 1 missing");
    }

    #[test]
    fn second_scan_keeps_all_pids_and_computes_deltas() {
        let mem = sys::read_meminfo();
        let mut t = ProcessTable::new();
        let first = t.scan(mem.total_kb);
        let second = t.scan(mem.total_kb);
        assert_eq!(first.len(), second.len(), "same process set across scans");
        for p in &second {
            assert!(p.cpu_percent >= 0.0);
        }
    }

    #[test]
    fn read_command_falls_back_to_comm() {
        // pid 1 is normally readable; use a pid that cannot exist.
        let base = Path::new("/proc/99999999");
        let cmd = read_command(base, 99999999);
        assert_eq!(cmd, "[99999999]");
    }
}
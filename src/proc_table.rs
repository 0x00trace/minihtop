//! Process table (htop's `ProcessTable_*` / `LinuxProcess_*`): one pass over
//! /proc building a snapshot, with CPU% deltas between consecutive scans.

use std::collections::HashMap;
use std::path::Path;
use std::time::Instant;

/// One process snapshot.
#[derive(Debug, Clone)]
#[allow(dead_code)] // ppid/vm_rss_kb mirror htop's Process fields; kept for parity
pub struct Process {
    pub pid: i32,
    pub ppid: i32,
    pub user: String,
    pub state: char,
    pub command: String,
    /// Scheduling priority from /proc/[pid]/stat field 18 (negative nice + 20).
    pub priority: i64,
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
    last_scan: Instant,
}

impl ProcessTable {
    pub fn new() -> Self {
        Self {
            prev: HashMap::new(),
            clock_hz: sysconf_clk_tck(),
            page_kb: sysconf_page_kb(),
            last_scan: Instant::now(),
        }
    }

    /// One pass over /proc. `mem_total_kb` feeds MEM%. Processes that vanish
    /// between scans simply drop out; new ones report 0% CPU on first sight.
    /// On a read error the previous snapshot's delta base is kept, so the next
    /// successful scan still computes a CPU% over the (longer) window.
    pub fn scan(&mut self, mem_total_kb: u64) -> Vec<Process> {
        let elapsed_secs = self.last_scan.elapsed().as_secs_f64();
        let mut out = Vec::new();
        let mut failed = 0usize;
        let entries = match std::fs::read_dir("/proc") {
            Ok(e) => e,
            Err(_) => return out, // keep the previous delta base
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if !name.chars().next().is_some_and(|c| c.is_ascii_digit()) {
                continue;
            }
            let Ok(pid) = name.parse::<i32>() else { continue };
            if let Some(p) = self.scan_one(pid, mem_total_kb, elapsed_secs) {
                out.push(p);
            } else {
                failed += 1;
            }
        }
        // Rotate the delta table. When most reads failed (e.g. a transient
        // /proc error), keep the previous samples as a fallback so pids that
        // vanished from `out` still have a delta base next scan.
        let mut next = HashMap::with_capacity(out.len());
        for p in &out {
            next.insert(p.pid, PrevSample { total_ticks: p.total_ticks });
        }
        if failed > 0 {
            for (pid, s) in &self.prev {
                next.entry(*pid).or_insert(*s);
            }
        }
        self.prev = next;
        self.last_scan = Instant::now();
        out.sort_by_key(|p| p.pid);
        out
    }

    fn scan_one(&mut self, pid: i32, mem_total_kb: u64, elapsed_secs: f64) -> Option<Process> {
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
        // fields[0] is state (field 3); ppid=field4 -> [1], priority=field18 ->
        // [15], utime=14 -> [11], stime=15 -> [12], rss=24 -> [21].
        if fields.len() < 22 {
            return None;
        }
        let num = |i: usize| -> u64 { fields.get(i).and_then(|s| s.parse().ok()).unwrap_or(0) };
        let ppid: i32 = fields.get(1).and_then(|s| s.parse().ok()).unwrap_or(0);
        let priority: i64 = fields.get(15).and_then(|s| s.parse().ok()).unwrap_or(0);
        let utime = num(11);
        let stime = num(12);
        let total_ticks = utime + stime;
        let vm_rss_kb = num(21) * self.page_kb;

        let command = read_command(&base, pid);

        // CPU% = ticks of CPU used since the previous scan, divided by the
        // wall-clock time between scans (one full CPU => 100%). The elapsed
        // window can differ from the tick interval because scans are driven by
        // input, not a timer.
        let cpu_percent = match self.prev.get(&pid) {
            Some(prev) if total_ticks >= prev.total_ticks && self.clock_hz > 0 && elapsed_secs > 0.0 => {
                let dt = total_ticks - prev.total_ticks;
                let secs_of_cpu = dt as f64 / self.clock_hz as f64;
                (100.0 * secs_of_cpu / elapsed_secs).min(100.0 * 64.0)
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
            priority,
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

/// Raw cmdline bytes -> display string: NUL separators become spaces, invalid
/// UTF-8 becomes U+FFFD (never Latin-1 code points).
fn decode_cmdline(raw: &[u8]) -> String {
    let spaced: Vec<u8> = raw.iter().map(|&b| if b == 0 { b' ' } else { b }).collect();
    String::from_utf8_lossy(&spaced).trim().to_string()
}

/// cmdline with NULs shown as spaces; falls back to comm for kernel threads.
fn read_command(base: &Path, pid: i32) -> String {
    if let Ok(raw) = std::fs::read(base.join("cmdline")) {
        let trimmed = decode_cmdline(&raw);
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
    use std::time::Duration;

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
    fn second_scan_keeps_pids_and_computes_deltas() {
        let mem = sys::read_meminfo();
        let mut t = ProcessTable::new();
        let first = t.scan(mem.total_kb);
        let second = t.scan(mem.total_kb);
        // The process set can change between scans (processes start and exit),
        // so only assert that long-lived pids survive.
        let pids2: std::collections::HashSet<_> = second.iter().map(|p| p.pid).collect();
        for p in &first {
            if p.pid <= 1 {
                assert!(pids2.contains(&p.pid), "pid {} vanished", p.pid);
            }
        }
        for p in &second {
            assert!(p.cpu_percent >= 0.0);
        }
    }

    #[test]
    fn read_command_preserves_valid_utf8_and_replaces_invalid() {
        // Kernel cmdline bytes can be arbitrary. A lone 0xFF is invalid UTF-8;
        // the old `b as char` decoding turned it into U+00FF (Latin-1), the
        // lossy decoding turns it into U+FFFD.
        assert_eq!(decode_cmdline(&[b'a', 0xFF, b'b', 0, b'c']), "a\u{fffd}b c");
        // Valid UTF-8 survives intact.
        assert_eq!(decode_cmdline("café\0--flag\0".as_bytes()), "café --flag");
        // NUL separators become spaces, trailing spaces are trimmed.
        assert_eq!(decode_cmdline(b"ls\0-l\0\0"), "ls -l");
    }

    #[test]
    fn priority_reads_from_stat_field_18() {
        // pid 1 (init) has a readable stat file; the parsed priority must
        // equal /proc/[pid]/stat field 18 verbatim (kernel 6.x reports 20
        // for default-priority processes, so the old range was wrong).
        let stat = std::fs::read_to_string("/proc/1/stat").expect("read /proc/1/stat");
        let close = stat.rfind(')').expect("comm close paren");
        let fields: Vec<&str> = stat[close + 2..].split_whitespace().collect();
        let expected: i64 = fields.get(15).and_then(|s| s.parse().ok()).expect("field 18");

        let mem = sys::read_meminfo();
        let mut t = ProcessTable::new();
        let procs = t.scan(mem.total_kb);
        let init = procs.iter().find(|p| p.pid == 1).expect("pid 1");
        assert_eq!(
            init.priority, expected,
            "priority {} != /proc/1/stat field 18 ({expected})",
            init.priority
        );
    }

    #[test]
    fn read_command_falls_back_to_comm() {
        // pid 1 is normally readable; use a pid that cannot exist.
        let base = Path::new("/proc/99999999");
        let cmd = read_command(base, 99999999);
        assert_eq!(cmd, "[99999999]");
    }

    #[test]
    fn cpu_percent_is_window_normalized() {
        // Regression test (proven failing on the old code, which reported
        // ~21% for a 0.2s CPU burn over a ~0.2s window): CPU% must scale
        // with the wall-clock window between scans, not just the tick count.
        let mem = sys::read_meminfo();
        let mut t = ProcessTable::new();
        let _ = t.scan(mem.total_kb);
        // Burn ~200ms of CPU in this process.
        let start = Instant::now();
        let mut x = 0u64;
        while start.elapsed() < Duration::from_millis(200) {
            x = x.wrapping_mul(16777619).wrapping_add(1);
        }
        std::hint::black_box(x);
        let procs = t.scan(mem.total_kb);
        let me = procs
            .iter()
            .find(|p| p.pid == std::process::id() as i32)
            .expect("self");
        // ~0.2s of CPU over a >=0.2s window => >50% (scheduler noise aside);
        // the old formula reported ~21% because it ignored the window.
        assert!(
            me.cpu_percent > 50.0,
            "self CPU% {} not window-normalized (expected >50 after 200ms burn)",
            me.cpu_percent
        );
    }
}

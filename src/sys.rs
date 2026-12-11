//! Platform layer (htop's `Platform_*`): read system state from /proc and
//! /sys. Everything here is a pure function of the filesystem — no side
//! effects, no privileges needed.

use std::time::{SystemTime, UNIX_EPOCH};

/// One CPU's cumulative jiffies, as exported by /proc/stat.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct CpuTimes {
    pub user: u64,
    pub nice: u64,
    pub system: u64,
    pub idle: u64,
    pub iowait: u64,
    pub irq: u64,
    pub softirq: u64,
    pub steal: u64,
}

impl CpuTimes {
    pub fn total(&self) -> u64 {
        self.user + self.nice + self.system + self.idle + self.iowait + self.irq + self.softirq + self.steal
    }

    pub fn idle_all(&self) -> u64 {
        self.idle + self.iowait
    }
}

/// Parse one whitespace-separated numeric line of /proc/stat into CpuTimes.
/// Accepts at least 4 fields (user nice system idle); the rest default to 0.
pub fn parse_cpu_line(fields: &[&str]) -> Option<CpuTimes> {
    let n = |i: usize| -> u64 { fields.get(i).and_then(|s| s.parse().ok()).unwrap_or(0) };
    if fields.len() < 4 {
        return None;
    }
    Some(CpuTimes {
        user: n(0),
        nice: n(1),
        system: n(2),
        idle: n(3),
        iowait: n(4),
        irq: n(5),
        softirq: n(6),
        steal: n(8),
    })
}

/// Read /proc/stat. Returns (aggregate, per_core).
pub fn read_cpu_times() -> std::io::Result<(CpuTimes, Vec<CpuTimes>)> {
    let text = std::fs::read_to_string("/proc/stat")?;
    let mut aggregate = None;
    let mut per_core = Vec::new();
    for line in text.lines() {
        if !line.starts_with("cpu") {
            break; // /proc/stat lists all cpu lines first
        }
        let mut it = line.split_whitespace();
        let name = it.next().unwrap_or("");
        let fields: Vec<&str> = it.collect();
        let times = match parse_cpu_line(&fields) {
            Some(t) => t,
            None => continue,
        };
        if name == "cpu" {
            aggregate = Some(times);
        } else {
            per_core.push(times);
        }
    }
    let aggregate = aggregate.context_like()?;
    Ok((aggregate, per_core))
}

/// Small helper so the function above reads cleanly.
trait CpuOpt {
    fn context_like(self) -> std::io::Result<CpuTimes>;
}
impl CpuOpt for Option<CpuTimes> {
    fn context_like(self) -> std::io::Result<CpuTimes> {
        self.ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::NotFound, "no aggregate cpu line in /proc/stat")
        })
    }
}

/// Percent busy between two samples (0..=100). 0 when counters didn't advance.
pub fn cpu_percent(prev: &CpuTimes, cur: &CpuTimes) -> f64 {
    let dt = cur.total().saturating_sub(prev.total());
    if dt == 0 {
        return 0.0;
    }
    let didle = cur.idle_all().saturating_sub(prev.idle_all());
    let busy = dt.saturating_sub(didle) as f64 / dt as f64;
    (busy * 100.0).clamp(0.0, 100.0)
}

#[derive(Debug, Clone, Copy, Default)]
pub struct LoadAvg {
    pub l1: f64,
    pub l5: f64,
    pub l15: f64,
}

pub fn read_loadavg() -> LoadAvg {
    std::fs::read_to_string("/proc/loadavg")
        .ok()
        .and_then(|s| {
            let mut it = s.split_whitespace();
            Some(LoadAvg {
                l1: it.next()?.parse().ok()?,
                l5: it.next()?.parse().ok()?,
                l15: it.next()?.parse().ok()?,
            })
        })
        .unwrap_or_default()
}

pub fn read_uptime() -> u64 {
    std::fs::read_to_string("/proc/uptime")
        .ok()
        .and_then(|s| s.split_whitespace().next()?.parse::<f64>().ok())
        .map(|secs| secs as u64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, Copy, Default)]
pub struct MemInfo {
    pub total_kb: u64,
    pub available_kb: u64,
    pub cached_kb: u64,
}

pub fn read_meminfo() -> MemInfo {
    let mut info = MemInfo::default();
    if let Ok(text) = std::fs::read_to_string("/proc/meminfo") {
        for line in text.lines() {
            let Some((key, val)) = line.split_once(':') else { continue };
            let Some(kb) = val.split_whitespace().next().and_then(|s| s.parse().ok()) else { continue };
            match key {
                "MemTotal" => info.total_kb = kb,
                "MemAvailable" => info.available_kb = kb,
                "Cached" => info.cached_kb = kb,
                _ => {}
            }
        }
    }
    info
}

#[allow(dead_code)] // htop parity: uptime helper for future use
pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Format a byte count as a short human string, e.g. "1.5G", "512.0M".
pub fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "K", "M", "G", "T"];
    let mut v = bytes as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{v:.0}{}", UNITS[u])
    } else {
        format!("{v:.1}{}", UNITS[u])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_cpu_line_full() {
        let t = parse_cpu_line(&["100", "5", "50", "800", "20", "1", "2", "0", "3"]).unwrap();
        assert_eq!(t.user, 100);
        assert_eq!(t.iowait, 20);
        assert_eq!(t.steal, 3);
        assert_eq!(t.total(), 100 + 5 + 50 + 800 + 20 + 1 + 2 + 3);
    }

    #[test]
    fn parse_cpu_line_short() {
        assert!(parse_cpu_line(&["1", "2"]).is_none());
        let t = parse_cpu_line(&["1", "2", "3", "4"]).unwrap();
        assert_eq!(t.iowait, 0);
        assert_eq!(t.steal, 0);
    }

    #[test]
    fn cpu_percent_busy_and_idle() {
        let a = CpuTimes { user: 0, idle: 100, ..Default::default() };
        let b = CpuTimes { user: 100, idle: 100, ..Default::default() };
        // 100 ticks elapsed, 0 idle -> 100% busy
        assert!((cpu_percent(&a, &b) - 100.0).abs() < 1e-9);

        // no progress -> 0
        assert_eq!(cpu_percent(&b, &b), 0.0);

        let d = CpuTimes { user: 125, idle: 175, ..Default::default() };
        // 100 elapsed, 75 idle -> 25% busy
        assert!((cpu_percent(&b, &d) - 25.0).abs() < 1e-9);
    }

    #[test]
    fn human_bytes_units() {
        assert_eq!(human_bytes(0), "0B");
        assert_eq!(human_bytes(999), "999B");
        assert_eq!(human_bytes(1536), "1.5K");
        assert_eq!(human_bytes(1024 * 1024), "1.0M");
        assert_eq!(human_bytes(3 * 1024 * 1024 * 1024), "3.0G");
    }

    #[test]
    fn live_proc_reads_do_not_panic() {
        let (agg, cores) = read_cpu_times().unwrap();
        assert!(agg.total() > 0);
        assert!(!cores.is_empty());
        assert!(read_meminfo().total_kb > 0);
        assert!(read_uptime() > 0);
        let _ = read_loadavg();
    }
}
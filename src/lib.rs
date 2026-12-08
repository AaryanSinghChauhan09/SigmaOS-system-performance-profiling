#![forbid(unsafe_code)]
// SPDX-License-Identifier: GPL-3.0-or-later
//! system-performance-profiling — cumulative resource profiling.
//!
//! Software profiler (no perf needed) inspired by `pidstat`/`iotop`
//! cumulative accounting:
//! - Per-process cumulative CPU (utime+stime), voluntary &
//!   nonvoluntary context switches, read/write bytes (/proc/<pid>/io),
//!   page faults, RSS.
//! - System-wide counters from /proc/stat: ctxt switches, processes,
//!   procs_running/blocked, cpu aggregate.
//! - `profile()` ranks processes by a chosen metric and reports
//!   deltas between two scans.
//! - `system_profile()` aggregates totals.
//!
//! Env: SIGMAOS_PROC (default "/proc").

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

fn proc_root() -> PathBuf {
    std::env::var("SIGMAOS_PROC")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/proc"))
}

fn read(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok()
}

/// Cumulative per-process resource counters.
#[derive(Debug, Clone, Default)]
pub struct ProcProfile {
    pub pid: u32,
    pub comm: String,
    /// utime+stime jiffies (cumulative)
    pub cpu_jiffies: u64,
    pub minflt: u64,
    pub majflt: u64,
    pub voluntary_ctx: u64,
    pub nonvoluntary_ctx: u64,
    pub read_bytes: u64,
    pub write_bytes: u64,
    pub rss_kb: u64,
    pub threads: u64,
}

/// Raw stat fields extracted from /proc/<pid>/stat.
pub type StatFields = (String, u64, u64, u64, u64, u64, u64, u64);

/// Parse a subset of /proc/<pid>/stat numeric fields we need.
/// Field numbers (1-based): 14 utime, 15 stime, 10 minflt, 12 majflt,
/// 20 num_threads, 24 rss.
pub fn parse_stat_profile(text: &str) -> Option<StatFields> {
    let close = text.rfind(')')?;
    let comm = text[text.find('(')? + 1..close].to_string();
    // toks[0]=state(field3), toks[1]=ppid(4) ... toks[i] = field i+3.
    // Keep raw tokens — numeric filter would misalign on state/ppid.
    let toks: Vec<&str> = text[close + 2..].split_whitespace().collect();
    let get = |field: usize| -> i64 {
        // field N (1-based proc stat) → toks[N-3]
        toks.get(field - 3)
            .and_then(|t| t.parse().ok())
            .unwrap_or(0)
    };
    Some((
        comm,
        (get(14) + get(15)).max(0) as u64, // utime+stime
        get(10).max(0) as u64,             // minflt
        get(12).max(0) as u64,             // majflt
        get(20).max(0) as u64,             // num_threads
        get(24).max(0) as u64,             // rss pages
        0,
        0,
    ))
}

/// Parse /proc/<pid>/status for voluntary/nonvoluntary ctxt switches.
pub fn parse_status_switches(status: &str) -> (u64, u64) {
    let mut vol = 0;
    let mut nonvol = 0;
    for line in status.lines() {
        if let Some(v) = line.strip_prefix("voluntary_ctxt_switches:") {
            vol = v
                .split_whitespace()
                .next()
                .and_then(|x| x.parse().ok())
                .unwrap_or(0);
        } else if let Some(v) = line.strip_prefix("nonvoluntary_ctxt_switches:") {
            nonvol = v
                .split_whitespace()
                .next()
                .and_then(|x| x.parse().ok())
                .unwrap_or(0);
        }
    }
    (vol, nonvol)
}

/// Parse VmRSS from status.
pub fn parse_status_rss(status: &str) -> u64 {
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            return rest
                .split_whitespace()
                .next()
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
        }
    }
    0
}

/// Parse /proc/<pid>/io read_bytes/write_bytes.
pub fn parse_io(text: &str) -> (u64, u64) {
    let mut r = 0;
    let mut w = 0;
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("read_bytes:") {
            r = v.trim().parse().unwrap_or(0);
        } else if let Some(v) = line.strip_prefix("write_bytes:") {
            w = v.trim().parse().unwrap_or(0);
        }
    }
    (r, w)
}

/// Scan all processes → cumulative profiles.
pub fn scan_profiles() -> Vec<ProcProfile> {
    let mut out = vec![];
    let Ok(rd) = fs::read_dir(proc_root()) else {
        return out;
    };
    for e in rd.flatten() {
        let fname = e.file_name();
        let Some(fname) = fname.to_str() else {
            continue;
        };
        let Ok(pid) = fname.parse::<u32>() else {
            continue;
        };
        let dir = e.path();
        let Some(stat) = read(&dir.join("stat")) else {
            continue;
        };
        let Some((comm, cpu, minflt, majflt, threads, rss_pages, _, _)) = parse_stat_profile(&stat)
        else {
            continue;
        };
        let status = read(&dir.join("status")).unwrap_or_default();
        let (vol, nonvol) = parse_status_switches(&status);
        let rss_kb = parse_status_rss(&status);
        let (rb, wb) = read(&dir.join("io"))
            .map(|t| parse_io(&t))
            .unwrap_or((0, 0));
        out.push(ProcProfile {
            pid,
            comm,
            cpu_jiffies: cpu,
            minflt,
            majflt,
            voluntary_ctx: vol,
            nonvoluntary_ctx: nonvol,
            read_bytes: rb,
            write_bytes: wb,
            rss_kb: if rss_kb > 0 { rss_kb } else { rss_pages * 4 },
            threads,
        });
    }
    out
}

/// System-wide counters from /proc/stat tail lines.
#[derive(Debug, Clone, Default)]
pub struct SystemProfile {
    pub ctxt_switches: u64,
    pub processes_forked: u64,
    pub procs_running: u64,
    pub procs_blocked: u64,
}

pub fn parse_system_stat(text: &str) -> SystemProfile {
    let mut s = SystemProfile::default();
    for line in text.lines() {
        let mut it = line.split_whitespace();
        match it.next() {
            Some("ctxt") => s.ctxt_switches = it.next().and_then(|v| v.parse().ok()).unwrap_or(0),
            Some("processes") => {
                s.processes_forked = it.next().and_then(|v| v.parse().ok()).unwrap_or(0)
            }
            Some("procs_running") => {
                s.procs_running = it.next().and_then(|v| v.parse().ok()).unwrap_or(0)
            }
            Some("procs_blocked") => {
                s.procs_blocked = it.next().and_then(|v| v.parse().ok()).unwrap_or(0)
            }
            _ => {}
        }
    }
    s
}

pub fn system_profile() -> Option<SystemProfile> {
    Some(parse_system_stat(&read(&proc_root().join("stat"))?))
}

/// What to rank processes by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Metric {
    Cpu,
    Io,
    ContextSwitches,
    Memory,
    Faults,
}

impl Metric {
    pub fn value(&self, p: &ProcProfile) -> u64 {
        match self {
            Self::Cpu => p.cpu_jiffies,
            Self::Io => p.read_bytes + p.write_bytes,
            Self::ContextSwitches => p.voluntary_ctx + p.nonvoluntary_ctx,
            Self::Memory => p.rss_kb,
            Self::Faults => p.minflt + p.majflt,
        }
    }
    pub fn name(&self) -> &'static str {
        match self {
            Self::Cpu => "cpu_jiffies",
            Self::Io => "io_bytes",
            Self::ContextSwitches => "ctx_switches",
            Self::Memory => "rss_kb",
            Self::Faults => "page_faults",
        }
    }
}

/// Rank profiles by metric descending.
pub fn rank(profiles: &[ProcProfile], metric: Metric, top: usize) -> Vec<&ProcProfile> {
    let mut v: Vec<&ProcProfile> = profiles.iter().collect();
    v.sort_by_key(|p| std::cmp::Reverse(metric.value(p)));
    v.truncate(top);
    v
}

/// Compute deltas between two scans (for rate reporting).
pub fn deltas(prev: &[ProcProfile], cur: &[ProcProfile]) -> Vec<(u32, u64, u64, u64)> {
    // returns (pid, cpu_delta, io_delta, ctx_delta)
    let prev_map: BTreeMap<u32, &ProcProfile> = prev.iter().map(|p| (p.pid, p)).collect();
    let mut out = vec![];
    for c in cur {
        if let Some(p) = prev_map.get(&c.pid) {
            out.push((
                c.pid,
                c.cpu_jiffies.saturating_sub(p.cpu_jiffies),
                (c.read_bytes + c.write_bytes).saturating_sub(p.read_bytes + p.write_bytes),
                (c.voluntary_ctx + c.nonvoluntary_ctx)
                    .saturating_sub(p.voluntary_ctx + p.nonvoluntary_ctx),
            ));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stat_profile_fields() {
        // construct: fields 3..=25 explicitly
        let mut fields: Vec<String> = vec!["S".into()]; // field3
        for i in 4..=25u32 {
            fields.push(i.to_string());
        }
        let line = format!("1 (x) {}", fields.join(" "));
        let (_, cpu, minflt, majflt, threads, rss, _, _) = parse_stat_profile(&line).unwrap();
        // field14 value "14", field15 "15" → cpu=29
        assert_eq!(cpu, 29);
        assert_eq!(minflt, 10); // field10
        assert_eq!(majflt, 12); // field12
        assert_eq!(threads, 20);
        assert_eq!(rss, 24);
    }

    #[test]
    fn status_switches() {
        let s = "Name:\tx\nvoluntary_ctxt_switches:\t100\nnonvoluntary_ctxt_switches:\t50\nVmRSS:\t1234 kB\n";
        assert_eq!(parse_status_switches(s), (100, 50));
        assert_eq!(parse_status_rss(s), 1234);
    }

    #[test]
    fn io_parse() {
        let t = "rchar: 100\nwchar: 200\nread_bytes: 300\nwrite_bytes: 400\n";
        assert_eq!(parse_io(t), (300, 400));
    }

    #[test]
    fn system_stat_parse() {
        let t = "cpu 1 2 3\nctxt 999\nprocesses 42\nprocs_running 3\nprocs_blocked 1\n";
        let s = parse_system_stat(t);
        assert_eq!(s.ctxt_switches, 999);
        assert_eq!(s.processes_forked, 42);
        assert_eq!(s.procs_running, 3);
        assert_eq!(s.procs_blocked, 1);
    }

    #[test]
    fn rank_and_delta() {
        let p1 = ProcProfile {
            pid: 1,
            comm: "a".into(),
            cpu_jiffies: 10,
            read_bytes: 100,
            write_bytes: 0,
            voluntary_ctx: 5,
            nonvoluntary_ctx: 0,
            ..Default::default()
        };
        let p2 = ProcProfile {
            pid: 2,
            comm: "b".into(),
            cpu_jiffies: 50,
            read_bytes: 0,
            write_bytes: 300,
            voluntary_ctx: 0,
            nonvoluntary_ctx: 9,
            ..Default::default()
        };
        let all = vec![p1.clone(), p2.clone()];
        assert_eq!(rank(&all, Metric::Cpu, 1)[0].pid, 2);
        assert_eq!(rank(&all, Metric::Io, 1)[0].pid, 2);
        let p2b = ProcProfile {
            pid: 2,
            comm: "b".into(),
            cpu_jiffies: 70,
            read_bytes: 0,
            write_bytes: 500,
            voluntary_ctx: 0,
            nonvoluntary_ctx: 19,
            ..Default::default()
        };
        let d = deltas(&all, &[p1.clone(), p2b]);
        let d2 = d.iter().find(|(pid, ..)| *pid == 2).unwrap();
        assert_eq!(d2.1, 20);
        assert_eq!(d2.2, 200);
        assert_eq!(d2.3, 10);
    }
}

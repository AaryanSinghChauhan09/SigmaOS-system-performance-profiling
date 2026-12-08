#![forbid(unsafe_code)]
// SPDX-License-Identifier: GPL-3.0-or-later
//! sigmaos-system-perf — cumulative resource profiler.

use std::process::ExitCode;
use std::thread::sleep;
use std::time::Duration;
use system_performance_profiling as lib;

fn usage() -> ! {
    eprintln!("usage: sigmaos-system-perf <cmd> [args]");
    eprintln!("  system              system-wide counters");
    eprintln!("  top <metric> [n]    top processes by metric (cpu|io|ctx|mem|faults)");
    eprintln!("  delta <secs> <metric>  rate over interval");
    std::process::exit(2);
}

fn metric(s: &str) -> Option<lib::Metric> {
    match s {
        "cpu" => Some(lib::Metric::Cpu),
        "io" => Some(lib::Metric::Io),
        "ctx" => Some(lib::Metric::ContextSwitches),
        "mem" => Some(lib::Metric::Memory),
        "faults" => Some(lib::Metric::Faults),
        _ => None,
    }
}

fn mib(kb: u64) -> f64 {
    kb as f64 / 1024.0
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        usage();
    }
    match args[1].as_str() {
        "system" => match lib::system_profile() {
            Some(s) => {
                println!("ctxt_switches:  {}", s.ctxt_switches);
                println!("processes:      {}", s.processes_forked);
                println!("procs_running:  {}", s.procs_running);
                println!("procs_blocked:  {}", s.procs_blocked);
                ExitCode::SUCCESS
            }
            None => ExitCode::FAILURE,
        },
        "top" if args.len() >= 3 => {
            let m = match metric(&args[2]) {
                Some(m) => m,
                None => usage(),
            };
            let n: usize = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(10);
            let profiles = lib::scan_profiles();
            println!("{} processes, ranking by {}", profiles.len(), m.name());
            println!(
                "{:>7} {:>16} {:>10} {:>8} COMM",
                "PID",
                m.name(),
                "RSS_MB",
                "THREADS"
            );
            for p in lib::rank(&profiles, m, n) {
                println!(
                    "{:>7} {:>16} {:>10.1} {:>8} {}",
                    p.pid,
                    m.value(p),
                    mib(p.rss_kb),
                    p.threads,
                    p.comm
                );
            }
            ExitCode::SUCCESS
        }
        "delta" if args.len() >= 4 => {
            let secs: u64 = args[2].parse().unwrap_or_else(|_| usage());
            let m = match metric(&args[3]) {
                Some(m) => m,
                None => usage(),
            };
            let a = lib::scan_profiles();
            sleep(Duration::from_secs(secs));
            let b = lib::scan_profiles();
            let d = lib::deltas(&a, &b);
            let mut rows: Vec<(u32, u64)> = d
                .iter()
                .map(|(pid, cpu, io, ctx)| {
                    let val = match m {
                        lib::Metric::Cpu => *cpu,
                        lib::Metric::Io => *io,
                        lib::Metric::ContextSwitches => *ctx,
                        _ => 0,
                    };
                    (*pid, val)
                })
                .collect();
            rows.sort_by_key(|r| std::cmp::Reverse(r.1));
            println!("deltas over {secs}s by {}:", m.name());
            for (pid, v) in rows.iter().take(15) {
                println!("  pid {pid}: {v}");
            }
            ExitCode::SUCCESS
        }
        _ => usage(),
    }
}

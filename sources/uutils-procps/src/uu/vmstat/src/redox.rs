// This file is part of the uutils procps package.
//
// For the full copyright and license information, please view the LICENSE
// file that was distributed with this source code.

//! Redox has no /proc: the texts vmstat reads from it are built from the
//! kernel's /scheme/sys/stat and the memory scheme (through sysinfo), in
//! the format Linux uses, so the rest of vmstat is shared with Linux.

use std::fmt::Write as _;
use std::io;
use std::time::{SystemTime, UNIX_EPOCH};

pub fn proc_text(name: &str) -> io::Result<String> {
    match name {
        "stat" => Ok(stat_text(&std::fs::read_to_string("/scheme/sys/stat")?)),
        "meminfo" => meminfo_text(),
        "uptime" => uptime_text(&std::fs::read_to_string("/scheme/sys/stat")?),
        // No swap, and no paging or per-disk counters yet.
        "vmstat" => Ok("pgpgin 0\npgpgout 0\npswpin 0\npswpout 0\n".to_string()),
        _ => Err(io::Error::from(io::ErrorKind::NotFound)),
    }
}

/// Translate /scheme/sys/stat into /proc/stat. The kernel's cpu lines are
/// "user nice kernel idle irqs [context switches]", times in milliseconds;
/// vmstat only uses their differences and ratios, so the unit does not
/// matter. The fifth field counts interrupts rather than time, so it does
/// not go into Linux's irq time (vmstat adds all the times up).
pub fn stat_text(sys: &str) -> String {
    let mut out = String::new();
    for line in sys.lines() {
        if let Some(rest) = line.strip_prefix("cpu") {
            let (id, nums) = rest.split_at(rest.find(' ').unwrap_or(rest.len()));
            let v: Vec<&str> = nums.split_whitespace().collect();
            if v.len() >= 5 {
                let sep = if id.is_empty() { "  " } else { " " };
                let _ = writeln!(
                    out,
                    "cpu{id}{sep}{} {} {} {} 0 0 0 0 0 0",
                    v[0], v[1], v[2], v[3]
                );
            }
        } else if let Some(rest) = line.strip_prefix("IRQs ") {
            let _ = writeln!(out, "intr {rest}");
        } else if let Some((key, value)) = line.split_once(": ") {
            let key = match key {
                "context_switches" => "ctxt",
                "boot_time" => "btime",
                "contexts_created" => "processes",
                "contexts_running" => "procs_running",
                _ => continue,
            };
            let _ = writeln!(out, "{key} {}", value.trim());
        }
    }
    // Linux's procs_blocked counts tasks in uninterruptible (I/O) sleep;
    // the kernel's contexts_blocked counts every waiting context, i.e. all
    // the idle daemons, which is not what vmstat's "b" column means.
    out.push_str("procs_blocked 0\n");
    out
}

fn meminfo_text() -> io::Result<String> {
    let mut sys = sysinfo::System::new();
    sys.refresh_memory();
    if sys.total_memory() == 0 {
        return Err(io::Error::other("/scheme/memory reports no memory"));
    }
    let kb = |bytes: u64| bytes / 1024;
    let used = sys.total_memory() - sys.available_memory();
    Ok(format!(
        "MemTotal: {} kB\nMemFree: {} kB\nMemAvailable: {} kB\nBuffers: 0 kB\n\
         Cached: 0 kB\nSwapCached: 0 kB\nActive: {} kB\nInactive: 0 kB\n\
         SwapTotal: {} kB\nSwapFree: {} kB\nSReclaimable: 0 kB\n",
        kb(sys.total_memory()),
        kb(sys.free_memory()),
        kb(sys.available_memory()),
        kb(used),
        kb(sys.total_swap()),
        kb(sys.free_swap()),
    ))
}

/// "<seconds since boot> <idle seconds summed over the CPUs>".
fn uptime_text(sys: &str) -> io::Result<String> {
    let mut boot = None;
    let mut idle_ms = 0u64;
    for line in sys.lines() {
        if let Some(v) = line.strip_prefix("boot_time: ") {
            boot = v.trim().parse::<f64>().ok();
        } else if let Some(rest) = line.strip_prefix("cpu ") {
            idle_ms = rest
                .split_whitespace()
                .nth(3)
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
        }
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_secs_f64();
    let boot = boot.ok_or_else(|| io::Error::other("no boot_time in /scheme/sys/stat"))?;
    Ok(format!(
        "{:.2} {:.2}\n",
        (now - boot).max(0.0),
        idle_ms as f64 / 1000.0
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn translates_sys_stat() {
        let sys = "cpu  10 0 20 300 5\ncpu0 5 0 10 150 2 77\nIRQs 42 40 2\n\
                   boot_time: 1000\ncontext_switches: 99\ncontexts_running: 2\n\
                   contexts_blocked: 30\nfutex_registries: 4\n";
        assert_eq!(
            stat_text(sys),
            "cpu  10 0 20 300 0 0 0 0 0 0\ncpu0 5 0 10 150 0 0 0 0 0 0\nintr 42 40 2\n\
             btime 1000\nctxt 99\nprocs_running 2\nprocs_blocked 0\n"
        );
    }
}

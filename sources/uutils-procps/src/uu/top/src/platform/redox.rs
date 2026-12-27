// This file is part of the uutils procps package.
//
// For the full copyright and license information, please view the LICENSE
// file that was distributed with this source code.

/// Per-CPU times from the kernel's /scheme/sys/stat, whose lines are
/// `cpuN user nice kernel idle irq-count context-switches` (and `cpu` the
/// sums); the times are in milliseconds.
pub fn get_cpu_loads() -> Vec<uu_vmstat::CpuLoadRaw> {
    let Ok(content) = std::fs::read_to_string("/scheme/sys/stat") else {
        return Vec::new();
    };

    content
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let tag = fields.next()?;
            if tag == "cpu" || !tag.starts_with("cpu") {
                return None;
            }
            let mut next = || fields.next().and_then(|it| it.parse::<u64>().ok());
            Some(uu_vmstat::CpuLoadRaw {
                user: next()?,
                nice: next()?,
                system: next()?,
                idle: next()?,
                // The fifth field counts interrupts, not time.
                hardware_interrupt: 0,
                io_wait: 0,
                software_interrupt: 0,
                steal_time: 0,
                guest: 0,
                guest_nice: 0,
            })
        })
        .collect()
}

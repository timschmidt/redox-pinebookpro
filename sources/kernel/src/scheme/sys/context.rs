use alloc::{
    borrow::ToOwned,
    string::{String, ToString},
    vec::Vec,
};
use core::fmt::Write;

use crate::{context, context::contexts, sync::CleanLockToken, syscall::error::Result};

pub fn resource(token: &mut CleanLockToken) -> Result<Vec<u8>> {
    let mut string = format!(
        "{:<6}{:<6}{:<6}{:<6}{:<6}{:<11}{:<12}{:<12}{:<8}{:<8}{}\n",
        "PID",
        "EUID",
        "EGID",
        "STAT",
        "CPU",
        "AFFINITY",
        "ACTTIME",
        "SCHTIME",
        "PRIVATE",
        "SHARED",
        "NAME"
    );

    let mut rows = Vec::new();
    {
        let mut contexts = contexts(token.downgrade());
        let (contexts, mut token) = contexts.token_split();
        for context_ref in contexts.iter() {
            let context = context_ref.read(token.token());
            let addr_space = context.addr_space().cloned();

            let affinity = context.sched_affinity.to_string();
            // TODO: sched?
            let cpu_time_s = context.active_cpu_time / crate::time::NANOS_PER_SEC;
            let cpu_time_ns = context.active_cpu_time % crate::time::NANOS_PER_SEC;
            let sch_time_s = context.sched_cpu_time / crate::time::NANOS_PER_SEC;
            let sch_time_ns = context.sched_cpu_time % crate::time::NANOS_PER_SEC;
            let mut memory = context.kfx.len();
            memory += context.kstack.len();
            let (status, cpuid) = (context.status.clone(), context.cpu_id);
            let (pid, euid, egid) = (context.pid, context.euid, context.egid);
            let (running, is_awake) = (context.running, context.wake.is_some());
            let name = context.name;
            drop(context);

            let heap = match addr_space {
                Ok(addr_space) => {
                    let addr_space_guard = addr_space.acquire_read(token.downgrade());
                    let mut private_memory = 0;
                    let mut shared_memory = 0;
                    // TODO: All user programs must have some grant in order for executable memory to even
                    // exist, but is this a good indicator of whether it is user or kernel?
                    let is_kernel = addr_space_guard.grants.is_empty();
                    for (_base, info) in addr_space_guard.grants.iter() {
                        // wrap as method?
                        match info.provider {
                            context::memory::Provider::Allocated { .. } => {
                                private_memory += info.page_count() * crate::memory::PAGE_SIZE
                            }
                            // Excluded because it is not allocable by user, whether
                            // this region is counted toward usable memory remain unknown
                            context::memory::Provider::PhysBorrowed { .. } => {}
                            _ => shared_memory += info.page_count() * crate::memory::PAGE_SIZE,
                        }
                    }
                    Some((private_memory, shared_memory, is_kernel))
                }
                Err(_) => None,
            };

            let mut stat_string = String::new();
            stat_string.push(match heap {
                Some((_, _, is_kernel)) => {
                    if is_kernel {
                        'K'
                    } else {
                        'U'
                    }
                }
                _ => 'R',
            });
            match status {
                context::Status::Runnable => {
                    stat_string.push('R');
                }
                context::Status::Blocked | context::Status::HardBlocked { .. } => {
                    if is_awake {
                        stat_string.push('S');
                    } else {
                        stat_string.push('B');
                    }
                }
                context::Status::Dead { .. } => {
                    stat_string.push('Z');
                }
            }
            if running {
                stat_string.push('+');
            }

            let cpu_string = match cpuid {
                Some(cpu_id) => {
                    format!("{cpu_id}")
                }
                _ => "?".to_owned(),
            };
            let cpu_time_string = format!(
                "{:02}:{:02}:{:02}.{:02}",
                cpu_time_s / 3600,
                (cpu_time_s / 60) % 60,
                cpu_time_s % 60,
                cpu_time_ns / 10_000_000
            );
            let sch_time_string = format!(
                "{:02}:{:02}:{:02}.{:02}",
                sch_time_s / 3600,
                (sch_time_s / 60) % 60,
                sch_time_s % 60,
                sch_time_ns / 10_000_000
            );

            let (priv_memory, shared_memory) = if let Some((privm, shrdm, _)) = heap {
                (memory + privm, shrdm)
            } else {
                (memory, 0)
            };

            rows.push((
                pid,
                euid,
                egid,
                stat_string,
                cpu_string,
                affinity,
                cpu_time_string,
                sch_time_string,
                format_bytes(priv_memory),
                format_bytes(shared_memory),
                name,
            ));
        }
    }
    rows.sort_by_key(|row| row.0);

    for (
        pid,
        euid,
        egid,
        stat_string,
        cpu_string,
        affinity,
        cpu_time_string,
        sch_time_string,
        priv_memory_string,
        shared_memory_string,
        name,
    ) in rows
    {
        let _ = writeln!(
            string,
            "{:<6}{:<6}{:<6}{:<6}{:<6}{:<11}{:<12}{:<12}{:<8}{:<8}{}",
            pid,
            euid,
            egid,
            stat_string,
            cpu_string,
            affinity,
            cpu_time_string,
            sch_time_string,
            priv_memory_string,
            shared_memory_string,
            name,
        );
    }

    Ok(string.into_bytes())
}

fn format_bytes(memory: usize) -> String {
    const GB: usize = 1024 * 1024 * 1024;
    const MB: usize = 1024 * 1024;
    const KB: usize = 1024;

    if memory > GB {
        format_bytes_inner(memory, GB, "GB")
    } else if memory > MB {
        format_bytes_inner(memory, MB, "MB")
    } else if memory > KB {
        format_bytes_inner(memory, KB, "KB")
    } else {
        format!("{memory} B")
    }
}

fn format_bytes_inner(memory: usize, divisor: usize, suffix: &'static str) -> String {
    let mut s = format!("{}", memory / divisor);
    if s.len() == 1 {
        let _ = write!(s, ".{:02}", (memory % divisor) / (divisor / 100));
    } else if s.len() == 2 {
        let _ = write!(s, ".{:01}", (memory % divisor) / (divisor / 10));
    }

    let _ = write!(s, " {suffix}");
    s
}

/// One line per userspace context: its user PC, LR and SP as saved at its
/// last entry into the kernel, followed by return addresses found by walking
/// its frame-pointer chain. For a context spinning in userspace this samples
/// where it spins (each timer interrupt saves a new frame).
#[cfg(all(feature = "sys_uregs", target_arch = "aarch64"))]
pub fn uregs(token: &mut CleanLockToken) -> Result<Vec<u8>> {
    use crate::memory::{RmmA, RmmArch, VirtualAddress};

    let mut string = String::from("ID     PID   STAT  PC               LR               SP               NAME FRAMES\n");
    let mut rows = Vec::new();
    {
        let mut contexts = contexts(token.downgrade());
        let (contexts, mut token) = contexts.token_split();
        for context_ref in contexts.iter() {
            let context = context_ref.read(token.token());
            let Some(regs) = context.regs() else {
                continue;
            };
            let status = match context.status {
                context::Status::Runnable => 'R',
                context::Status::Blocked | context::Status::HardBlocked { .. } => 'B',
                context::Status::Dead { .. } => 'Z',
            };
            let mut line = String::new();
            let _ = write!(
                line,
                "{:<7}{:<6}{}{}    {:016x} {:016x} {:016x} {}",
                context.debug_id,
                context.pid,
                status,
                if context.running { '+' } else { ' ' },
                { regs.iret.elr_el1 },
                { regs.preserved.x30 },
                { regs.iret.sp_el0 },
                context.name,
            );
            rows.push((line, context.addr_space().ok().cloned(), { regs.preserved.x29 }));
        }
    }
    for (line, addr_space, mut fp) in rows {
        string.push_str(&line);
        if let Some(addr_space) = addr_space {
            let guard = addr_space.acquire_read(token.downgrade());
            for _ in 0..12 {
                if fp == 0 || fp >= crate::USER_END_OFFSET || !fp.is_multiple_of(16) {
                    break;
                }
                // A 16-byte aligned frame record cannot cross a page.
                let Some((frame, flags)) = guard.table.utable.translate(VirtualAddress::new(fp))
                else {
                    break;
                };
                if !flags.has_user() {
                    break;
                }
                let [next_fp, ret] =
                    unsafe { ((RmmA::phys_to_virt(frame).data() + (fp & 0xfff)) as *const [usize; 2]).read() };
                let _ = write!(string, " {ret:x}");
                if next_fp <= fp {
                    break;
                }
                fp = next_fp;
            }
        }
        string.push('\n');
    }
    Ok(string.into_bytes())
}

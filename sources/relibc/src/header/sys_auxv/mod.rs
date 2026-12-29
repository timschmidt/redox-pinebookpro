//! `sys/auxv.h` implementation.
//!
//! Non-POSIX, see <https://www.man7.org/linux/man-pages/man3/getauxval.3.html>.
//!
//! As on Linux, the header includes `<elf.h>` for the `AT_*` types and, on
//! aarch64, defines the `HWCAP_*` bits of `AT_HWCAP`.

use alloc::boxed::Box;

use crate::{
    header::errno::ENOENT,
    platform::{self, types::c_ulong},
    sync::Once,
};

pub use crate::platform::auxv_defs::*;

/// The process's auxiliary vector, sorted by type (see `platform::get_auxvs`).
static AUXV: Once<Box<[[usize; 2]]>> = Once::new();

/// Keeps a copy of the auxiliary vector for [`getauxval`].
///
/// # Safety
/// `auxv` must point to the process's initial auxiliary vector, ended by
/// `AT_NULL`.
#[cfg(not(target_os = "redox"))]
pub(crate) unsafe fn init(auxv: *const usize) {
    AUXV.call_once(|| unsafe { platform::get_auxvs(auxv) });
}

/// Redox obtains the new process's IDs from the process manager, not
/// from the parent that assembled the initial stack. Snapshot them once
/// before constructors run, including for executables built by older
/// toolchains. Later changes to the process IDs must not change AT_SECURE.
#[cfg(target_os = "redox")]
pub(crate) fn init_redox(auxv: Box<[[usize; 2]]>) {
    AUXV.call_once(|| {
        let ids = redox_rt::sys::posix_getresugid();
        let secure = ids.ruid != ids.euid
            || ids.rgid != ids.egid
            || auxv
                .iter()
                .any(|&[key, value]| key == AT_SECURE && value != 0);
        let mut entries = auxv.into_vec();
        entries.retain(|&[key, _]| !matches!(key, AT_UID | AT_EUID | AT_GID | AT_EGID | AT_SECURE));
        entries.extend([
            [AT_UID, ids.ruid as usize],
            [AT_EUID, ids.euid as usize],
            [AT_GID, ids.rgid as usize],
            [AT_EGID, ids.egid as usize],
            [AT_SECURE, usize::from(secure)],
        ]);
        entries.sort_unstable_by_key(|[key, _]| *key);
        entries.into_boxed_slice()
    });
}

/// See <https://www.man7.org/linux/man-pages/man3/getauxval.3.html>.
///
/// Returns 0 and sets `errno` to `ENOENT` if the vector has no entry of type
/// `t`.
#[unsafe(no_mangle)]
pub extern "C" fn getauxval(t: c_ulong) -> c_ulong {
    // An early lookup must not install an empty vector permanently.
    let value = AUXV
        .get()
        .and_then(|auxv| platform::get_auxv(auxv, t as usize));
    #[cfg(all(target_os = "redox", target_arch = "aarch64"))]
    let value = value.or_else(|| (t as usize == AT_HWCAP).then(kernel_hwcap).flatten());
    match value {
        Some(value) => value as c_ulong,
        None => {
            platform::ERRNO.set(ENOENT);
            0
        }
    }
}

/// `AT_HWCAP`, which Redox's exec does not put in the auxiliary vector: the
/// CPU features the kernel reports in `/scheme/sys/hwcap` (user code cannot
/// read the ID registers itself), read the first time it is asked for.
#[cfg(all(target_os = "redox", target_arch = "aarch64"))]
fn kernel_hwcap() -> Option<usize> {
    use crate::{
        fs::File,
        header::fcntl::{O_CLOEXEC, O_RDONLY},
        io::Read,
    };

    static HWCAP: Once<Option<usize>> = Once::new();
    *HWCAP.call_once(|| {
        let mut file = File::open(c"/scheme/sys/hwcap".into(), O_RDONLY | O_CLOEXEC).ok()?;
        let mut buf = [0_u8; 32];
        let len = file.read(&mut buf).ok()?;
        let text = core::str::from_utf8(&buf[..len]).ok()?.trim();
        usize::from_str_radix(text.strip_prefix("0x")?, 16).ok()
    })
}

// Bits of AT_HWCAP on aarch64, with the values of Linux's <asm/hwcap.h>.
#[cfg(target_arch = "aarch64")]
pub const HWCAP_FP: c_ulong = 0x1;
#[cfg(target_arch = "aarch64")]
pub const HWCAP_ASIMD: c_ulong = 0x2;
#[cfg(target_arch = "aarch64")]
pub const HWCAP_EVTSTRM: c_ulong = 0x4;
#[cfg(target_arch = "aarch64")]
pub const HWCAP_AES: c_ulong = 0x8;
#[cfg(target_arch = "aarch64")]
pub const HWCAP_PMULL: c_ulong = 0x10;
#[cfg(target_arch = "aarch64")]
pub const HWCAP_SHA1: c_ulong = 0x20;
#[cfg(target_arch = "aarch64")]
pub const HWCAP_SHA2: c_ulong = 0x40;
#[cfg(target_arch = "aarch64")]
pub const HWCAP_CRC32: c_ulong = 0x80;
#[cfg(target_arch = "aarch64")]
pub const HWCAP_ATOMICS: c_ulong = 0x100;
#[cfg(target_arch = "aarch64")]
pub const HWCAP_FPHP: c_ulong = 0x200;
#[cfg(target_arch = "aarch64")]
pub const HWCAP_ASIMDHP: c_ulong = 0x400;
#[cfg(target_arch = "aarch64")]
pub const HWCAP_CPUID: c_ulong = 0x800;
#[cfg(target_arch = "aarch64")]
pub const HWCAP_ASIMDRDM: c_ulong = 0x1000;
#[cfg(target_arch = "aarch64")]
pub const HWCAP_JSCVT: c_ulong = 0x2000;
#[cfg(target_arch = "aarch64")]
pub const HWCAP_FCMA: c_ulong = 0x4000;
#[cfg(target_arch = "aarch64")]
pub const HWCAP_LRCPC: c_ulong = 0x8000;
#[cfg(target_arch = "aarch64")]
pub const HWCAP_DCPOP: c_ulong = 0x10000;
#[cfg(target_arch = "aarch64")]
pub const HWCAP_SHA3: c_ulong = 0x20000;
#[cfg(target_arch = "aarch64")]
pub const HWCAP_SM3: c_ulong = 0x40000;
#[cfg(target_arch = "aarch64")]
pub const HWCAP_SM4: c_ulong = 0x80000;
#[cfg(target_arch = "aarch64")]
pub const HWCAP_ASIMDDP: c_ulong = 0x100000;
#[cfg(target_arch = "aarch64")]
pub const HWCAP_SHA512: c_ulong = 0x200000;
#[cfg(target_arch = "aarch64")]
pub const HWCAP_SVE: c_ulong = 0x400000;
#[cfg(target_arch = "aarch64")]
pub const HWCAP_ASIMDFHM: c_ulong = 0x800000;
#[cfg(target_arch = "aarch64")]
pub const HWCAP_DIT: c_ulong = 0x1000000;
#[cfg(target_arch = "aarch64")]
pub const HWCAP_USCAT: c_ulong = 0x2000000;
#[cfg(target_arch = "aarch64")]
pub const HWCAP_ILRCPC: c_ulong = 0x4000000;
#[cfg(target_arch = "aarch64")]
pub const HWCAP_FLAGM: c_ulong = 0x8000000;
#[cfg(target_arch = "aarch64")]
pub const HWCAP_SSBS: c_ulong = 0x10000000;
#[cfg(target_arch = "aarch64")]
pub const HWCAP_SB: c_ulong = 0x20000000;
#[cfg(target_arch = "aarch64")]
pub const HWCAP_PACA: c_ulong = 0x40000000;
#[cfg(target_arch = "aarch64")]
pub const HWCAP_PACG: c_ulong = 0x80000000;

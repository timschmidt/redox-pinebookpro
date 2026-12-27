use alloc::vec::Vec;

use crate::{
    arch::device::cpu::cpu_info,
    sync::CleanLockToken,
    syscall::error::{Error, Result, EIO},
};

pub fn resource(_token: &mut CleanLockToken) -> Result<Vec<u8>> {
    let mut string = format!("CPUs: {}\n", crate::cpu_count());

    match cpu_info(&mut string) {
        Ok(()) => Ok(string.into_bytes()),
        Err(_) => Err(Error::new(EIO)),
    }
}

/// `getauxval(AT_HWCAP)` for relibc, as a hexadecimal number.
#[cfg(target_arch = "aarch64")]
pub fn hwcap(_token: &mut CleanLockToken) -> Result<Vec<u8>> {
    Ok(format!("{:#x}\n", crate::arch::device::cpu::hwcap()).into_bytes())
}

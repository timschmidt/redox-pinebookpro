use crate::{
    ld_so::{dso::ProgramHeader, tcb::Tcb},
    platform::types::{c_char, c_int, c_ulonglong, c_void, size_t},
};

#[repr(C)]
pub struct dl_phdr_info {
    pub dlpi_addr: usize,
    pub dlpi_name: *const c_char,
    pub dlpi_phdr: *const ProgramHeader,
    pub dlpi_phnum: u16,
    pub dlpi_adds: c_ulonglong,
    pub dlpi_subs: c_ulonglong,
    pub dlpi_tls_modid: size_t,
    pub dlpi_tls_data: *mut c_void,
}

pub type dl_iterate_phdr_callback =
    Option<unsafe extern "C" fn(info: *mut dl_phdr_info, size: usize, data: *mut c_void) -> c_int>;

/// The static executable has no Linker object. Its program headers remain
/// mapped for the lifetime of the process, including during unwinding.
pub(crate) fn static_phdr_info() -> Option<dl_phdr_info> {
    use crate::header::sys_auxv::{AT_PHDR, AT_PHENT, AT_PHNUM, getauxval};
    use object::{NativeEndian, elf, read::elf::ProgramHeader as _};

    let phdr = getauxval(AT_PHDR as _) as *const ProgramHeader;
    let phnum = u16::try_from(getauxval(AT_PHNUM as _)).ok()?;
    if phdr.is_null()
        || !phdr.is_aligned()
        || phnum == 0
        || getauxval(AT_PHENT as _) as usize != size_of::<ProgramHeader>()
    {
        return None;
    }

    // SAFETY: exec supplies AT_PHDR and AT_PHNUM for the loaded executable.
    let headers = unsafe { core::slice::from_raw_parts(phdr, usize::from(phnum)) };
    let base = headers
        .iter()
        .find(|ph| ph.p_type(NativeEndian) == elf::PT_PHDR)
        .map_or(0, |ph| {
            phdr.addr().wrapping_sub(ph.p_vaddr(NativeEndian) as usize)
        });
    Some(dl_phdr_info {
        dlpi_addr: base,
        dlpi_name: c"".as_ptr(),
        dlpi_phdr: phdr,
        dlpi_phnum: phnum,
        dlpi_adds: 1,
        dlpi_subs: 0,
        dlpi_tls_modid: 0,
        dlpi_tls_data: core::ptr::null_mut(),
    })
}

/// Non-POSIX, see <https://man7.org/linux/man-pages/man3/dl_iterate_phdr.3.html>
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dl_iterate_phdr(
    callback: dl_iterate_phdr_callback,
    data: *mut c_void,
) -> c_int {
    let Some(tcb) = (unsafe { Tcb::current() }) else {
        return 0;
    };

    if tcb.linker_ptr.is_null() {
        let (Some(cb), Some(mut info)) = (callback, static_phdr_info()) else {
            return 0;
        };
        return unsafe { cb(&raw mut info, size_of::<dl_phdr_info>(), data) };
    }

    unsafe {
        let linker = (*tcb.linker_ptr).lock();
        linker.dl_iterate_phdr(callback, data)
    }
}

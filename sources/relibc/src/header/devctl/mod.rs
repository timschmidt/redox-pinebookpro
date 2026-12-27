//! `devctl.h` implementation.
//!
//! See <https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/devctl.h.html>.

use crate::{
    header::sys_ioctl::ioctl,
    platform::{
        self,
        types::{c_int, c_ulong, c_void, size_t},
    },
};

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/posix_devctl.html>.
///
/// The command is an ioctl request: `dev_data_ptr` is its argument and
/// `dev_info_ptr` gets what it returns. `nbyte` is not needed (the request
/// says how much it reads and writes). Errors are returned, not in errno.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn posix_devctl(
    fildes: c_int,
    dcmd: c_int,
    dev_data_ptr: *mut c_void,
    _nbyte: size_t,
    dev_info_ptr: *mut c_int,
) -> c_int {
    let saved = platform::ERRNO.get();
    // The command is unsigned to ioctl (request numbers use the top bit).
    let r = unsafe { ioctl(fildes, dcmd as u32 as c_ulong, dev_data_ptr) };
    if r < 0 {
        let e = platform::ERRNO.get();
        platform::ERRNO.set(saved);
        return e;
    }
    if !dev_info_ptr.is_null() {
        unsafe { *dev_info_ptr = r };
    }
    0
}

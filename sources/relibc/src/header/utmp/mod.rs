//! `utmp.h` implementation.
//!
//! Non-POSIX, see <https://www.man7.org/linux/man-pages/man3/openpty.3.html>.

use crate::{
    header::{sys_ioctl, unistd},
    platform::types::{c_int, c_void},
};

/// See <https://www.man7.org/linux/man-pages/man3/openpty.3.html>.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn login_tty(fd: c_int) -> c_int {
    // Create a new session
    unistd::setsid();

    // Set controlling terminal. TIOCSCTTY takes the steal flag (0) as the
    // argument itself, not a pointer to it: a pointer failed with EINVAL, so
    // login_tty and forkpty always failed.
    if unsafe { sys_ioctl::ioctl(fd, sys_ioctl::TIOCSCTTY, core::ptr::null_mut::<c_void>()) }
        != 0
    {
        return -1;
    }

    // Overwrite stdio
    unistd::dup2(fd, 0);
    unistd::dup2(fd, 1);
    unistd::dup2(fd, 2);

    // Close if needed
    if fd > 2 {
        unistd::close(fd);
    }

    0
}

//! `res_init` from `resolv.h` (no header is generated: the rest of the
//! resolver interface, res_query and the like, is missing, and a
//! resolv.h would tell configure scripts it is there).
//!
//! Non-POSIX, see <https://www.man7.org/linux/man-pages/man3/resolver.3.html>.

use crate::platform::types::c_int;

/// Reloads the resolver configuration. relibc's resolver reads it (the
/// name server, `/etc/net/dns` on Redox, `/etc/resolv.conf` on Linux) at
/// every lookup, so there is nothing to reload: succeeds.
#[unsafe(no_mangle)]
pub extern "C" fn res_init() -> c_int {
    0
}

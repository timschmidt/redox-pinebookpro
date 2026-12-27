//! `net/if.h` implementation.
//!
//! See <https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/net_if.h.html>.

use alloc::{boxed::Box, string::String, vec::Vec};
use core::{
    mem,
    ptr::{self, null_mut},
};

use crate::{
    c_str::CStr,
    fs::File,
    header::{
        dirent::{closedir, opendir, readdir},
        fcntl::O_RDONLY,
        stdlib::{calloc, free, malloc},
    },
    platform::{
        ERRNO,
        types::{c_char, c_int, c_uint},
    },
};
use crate::io::Read;

use super::errno::{ENOBUFS, ENXIO};

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/net_if.h.html>.
#[repr(C)]
pub struct if_nameindex {
    /// Numeric index of the interface.
    if_index: c_uint,
    /// Null-terminated name of the interface.
    if_name: *mut c_char,
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/net_if.h.html>.
///
/// Interface name length.
pub const IF_NAMESIZE: usize = 16;

/// A netcfg file of interface `name` (`/scheme/netcfg/ifaces/<name>/<file>`).
pub(crate) fn iface_file(name: &[u8], file: &str) -> Option<String> {
    let mut path = Vec::from(&b"/scheme/netcfg/ifaces/"[..]);
    path.extend_from_slice(name);
    path.push(b'/');
    path.extend_from_slice(file.as_bytes());
    path.push(0);
    let path = CStr::from_bytes_with_nul(&path).ok()?;
    let mut text = String::new();
    File::open(path, O_RDONLY)
        .ok()?
        .read_to_string(&mut text)
        .ok()?;
    Some(text)
}

/// The interfaces, in index order (index = position + 1): the loopback
/// interface, then the network stack's adapters that are present (netcfg
/// has a node for each possible name; `mac` of an absent one reads
/// "Device not found"). The list was a single made-up "stub" interface.
pub(crate) fn interface_names() -> Vec<Vec<u8>> {
    let mut names = Vec::new();
    let dir = unsafe { opendir(c"/scheme/netcfg/ifaces".as_ptr()) };
    if !dir.is_null() {
        loop {
            let entry = readdir(unsafe { &mut *dir });
            if entry.is_null() {
                break;
            }
            let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) }.to_bytes();
            if name != b"." && name != b".." && !name.is_empty() && name.len() < IF_NAMESIZE {
                names.push(name.to_vec());
            }
        }
        closedir(unsafe { Box::from_raw(dir) });
    }
    names.sort();
    names.dedup();
    names.retain(|name| {
        name != b"lo"
            && iface_file(name, "mac").is_some_and(|mac| !mac.starts_with("Device not found"))
    });
    names.insert(0, b"lo".to_vec());
    names
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/if_freenameindex.html>.
///
/// # Safety
/// `ptr` must be a list returned by `if_nameindex()`, or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn if_freenameindex(ptr: *mut if_nameindex) {
    if ptr.is_null() {
        return;
    }
    let mut entry = ptr;
    unsafe {
        while (*entry).if_index != 0 {
            free((*entry).if_name.cast());
            entry = entry.add(1);
        }
        free(ptr.cast());
    }
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/if_indextoname.html>.
///
/// # Safety
/// `buf` must have room for `IF_NAMESIZE` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn if_indextoname(idx: c_uint, buf: *mut c_char) -> *mut c_char {
    let names = interface_names();
    let Some(name) = usize::try_from(idx)
        .ok()
        .and_then(|idx| idx.checked_sub(1))
        .and_then(|i| names.get(i))
    else {
        ERRNO.set(ENXIO);
        return null_mut();
    };
    unsafe {
        ptr::copy_nonoverlapping(name.as_ptr().cast::<c_char>(), buf, name.len());
        *buf.add(name.len()) = 0;
    }
    buf
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/if_nameindex.html>.
///
/// # Safety
/// The list must be freed with `if_freenameindex()`. It ends with an entry
/// whose if_index is 0 and if_name null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn if_nameindex() -> *mut if_nameindex {
    let names = interface_names();
    let list = unsafe { calloc(names.len() + 1, mem::size_of::<if_nameindex>()) }
        .cast::<if_nameindex>();
    if list.is_null() {
        ERRNO.set(ENOBUFS);
        return null_mut();
    }
    for (i, name) in names.iter().enumerate() {
        let copy = unsafe { malloc(name.len() + 1) }.cast::<c_char>();
        if copy.is_null() {
            unsafe { if_freenameindex(list) };
            ERRNO.set(ENOBUFS);
            return null_mut();
        }
        unsafe {
            ptr::copy_nonoverlapping(name.as_ptr().cast::<c_char>(), copy, name.len());
            *copy.add(name.len()) = 0;
            list.add(i).write(if_nameindex {
                if_index: c_uint::try_from(i + 1).unwrap_or(c_uint::MAX),
                if_name: copy,
            });
        }
    }
    list
}

/// See <https://pubs.opengroup.org/onlinepubs/9799919799/functions/if_nametoindex.html>.
///
/// # Safety
/// `name` must be a C string or null. An unknown name gives 0.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn if_nametoindex(name: *const c_char) -> c_uint {
    if name.is_null() {
        return 0;
    }
    let name = unsafe { CStr::from_ptr(name) }.to_bytes();
    interface_names()
        .iter()
        .position(|n| n.as_slice() == name)
        .and_then(|i| c_uint::try_from(i + 1).ok())
        .unwrap_or(0)
}

// Nonstandard, used alongside ifaddrs.h
// See https://man7.org/linux/man-pages/man7/netdevice.7.html

/// Interface is running.
pub const IFF_UP: c_int = 0x1;
/// Valid broadcast address set.
pub const IFF_BROADCAST: c_int = 0x2;
/// Internal debugging flag.
pub const IFF_DEBUG: c_int = 0x4;
/// Interface is a loopback interface.
pub const IFF_LOOPBACK: c_int = 0x8;
/// Interface is a point-to-point link.
pub const IFF_POINTOPOINT: c_int = 0x10;
/// Avoid use of trailers.
pub const IFF_NOTRAILERS: c_int = 0x20;
/// Resources allocated.
pub const IFF_RUNNING: c_int = 0x40;
/// No arp protocol, L2 destination address not set.
pub const IFF_NOARP: c_int = 0x80;
/// Interface is in promiscuous mode.
pub const IFF_PROMISC: c_int = 0x100;
/// Receive all multicast packets.
pub const IFF_ALLMULTI: c_int = 0x200;
/// Master of a load balancing bundle.
pub const IFF_MASTER: c_int = 0x400;
/// Slave of a load balancing bundle.
pub const IFF_SLAVE: c_int = 0x800;
/// Supports multicast.
pub const IFF_MULTICAST: c_int = 0x1000;
/// Is able to select media type via ifmap.
pub const IFF_PORTSEL: c_int = 0x2000;
/// Auto media selection active.
pub const IFF_AUTOMEDIA: c_int = 0x4000;
/// The addresses are lost when the interface goes down.
pub const IFF_DYNAMIC: c_int = 0x8000;
/// Driver signals L1 up.
pub const IFF_LOWER_UP: c_int = 0x10000;
/// Driver signals dormant.
pub const IFF_DORMANT: c_int = 0x20000;
/// Echo sent packets.
pub const IFF_ECHO: c_int = 0x40000;
pub const IFF_VOLATILE: c_int = IFF_LOOPBACK
    | IFF_POINTOPOINT
    | IFF_BROADCAST
    | IFF_ECHO
    | IFF_MASTER
    | IFF_SLAVE
    | IFF_RUNNING
    | IFF_LOWER_UP
    | IFF_DORMANT;

//! `ifaddrs.h` implementation.
//!
//! Non-POSIX, see <https://www.man7.org/linux/man-pages/man3/getifaddrs.3.html>.

use core::{mem, ptr};

use crate::{
    header::{
        bits_safamily_t::sa_family_t,
        errno,
        net_if::{
            IF_NAMESIZE, IFF_BROADCAST, IFF_LOOPBACK, IFF_MULTICAST, IFF_RUNNING, IFF_UP,
            iface_file, interface_names,
        },
        netinet_in::{in_addr, sockaddr_in},
        stdlib,
        sys_socket::{constants::AF_INET, sockaddr},
    },
    platform::{
        self,
        types::{c_char, c_int, c_uint, c_void},
    },
};

/// Either the broadcast address associated with `ifa_addr` (if applicable
/// for the address family) or the destination address of the
/// point-to-point interface.
#[repr(C)]
union ifaddrs_ifa_ifu {
    /// Broadcast address of interface.
    ifu_broadaddr: *mut sockaddr,
    /// Point-to-point destination address.
    ifu_dstaddr: *mut sockaddr,
}

/// An entry in a linked list describing the network interfaces of the local
/// system.
#[repr(C)]
pub struct ifaddrs {
    /// Next item in list.
    ifa_next: *mut ifaddrs,
    /// Name of interface.
    ifa_name: *mut c_char,
    /// Flags from `SIOCGIFFLAGS`.
    ifa_flags: c_uint,
    /// Address of interface.
    ifa_addr: *mut sockaddr,
    /// Netmask of interface.
    ifa_netmask: *mut sockaddr,
    /// Depends on the bit `IFF_BROADCAST` or `IFF_POINTOPOINT` being set in
    /// `ifa_flags`. The bits are mutually exclusive.
    ifa_ifu: ifaddrs_ifa_ifu,
    /// Address-specific data.
    ifa_data: *mut c_void,
}

/// Frees the dynamically allocated memory used by `ifa`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn freeifaddrs(mut ifa: *mut ifaddrs) {
    while !ifa.is_null() {
        let next = unsafe { (*ifa).ifa_next };
        unsafe { stdlib::free(ifa.cast()) };
        ifa = next;
    }
}

/// One list entry and what it points to, in one allocation (freeifaddrs
/// frees each entry with a single free).
#[repr(C)]
struct Entry {
    ifa: ifaddrs,
    addr: sockaddr_in,
    netmask: sockaddr_in,
    broadaddr: sockaddr_in,
    name: [c_char; IF_NAMESIZE],
}

/// An IPv4 `sockaddr_in` (address in network byte order).
fn inet(octets: [u8; 4]) -> sockaddr_in {
    sockaddr_in {
        sin_family: AF_INET as sa_family_t,
        sin_port: 0,
        sin_addr: in_addr {
            s_addr: u32::from_ne_bytes(octets),
        },
        sin_zero: [0; 8],
    }
}

/// "a.b.c.d/len" (netcfg `addr/list`) as address and prefix length.
fn parse_cidr(text: &str) -> Option<([u8; 4], u32)> {
    let (addr, len) = text.trim().split_once('/')?;
    let addr: core::net::Ipv4Addr = addr.parse().ok()?;
    let len: u32 = len.parse().ok()?;
    (len <= 32).then_some((addr.octets(), len))
}

/// Creates a linked list of structures describing the network interfaces of
/// the local system, and stores the address of the first item of the list
/// in `ifap`.
///
/// The data returned by `getifaddrs()` is dynamically allocated and should
/// be freed using `freeifaddrs()` when no longer needed.
///
/// The interfaces are those of `if_nameindex()`: the loopback interface
/// (127.0.0.1/8) and the network stack's adapters, with their IPv4 address
/// (an adapter without one has a null `ifa_addr`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn getifaddrs(ifap: *mut *mut ifaddrs) -> c_int {
    if ifap.is_null() {
        platform::ERRNO.set(errno::EFAULT);
        return -1;
    }
    let mut head: *mut ifaddrs = ptr::null_mut();
    let mut tail: *mut ifaddrs = ptr::null_mut();
    for name in interface_names() {
        let (cidr, mut flags) = if name == b"lo" {
            (Some(([127, 0, 0, 1], 8)), IFF_UP | IFF_LOOPBACK | IFF_RUNNING)
        } else {
            let cidr = iface_file(&name, "addr/list").and_then(|text| parse_cidr(&text));
            (cidr, IFF_UP | IFF_BROADCAST | IFF_MULTICAST)
        };
        let entry = unsafe { stdlib::calloc(1, mem::size_of::<Entry>()) }.cast::<Entry>();
        if entry.is_null() {
            unsafe { freeifaddrs(head) };
            platform::ERRNO.set(errno::ENOMEM);
            return -1;
        }
        unsafe {
            let e = &mut *entry;
            let len = name.len().min(IF_NAMESIZE - 1);
            ptr::copy_nonoverlapping(name.as_ptr().cast::<c_char>(), e.name.as_mut_ptr(), len);
            e.ifa.ifa_name = e.name.as_mut_ptr();
            if let Some((octets, prefix)) = cidr {
                if name != b"lo" {
                    flags |= IFF_RUNNING;
                }
                let mask = u32::MAX.checked_shl(32 - prefix).unwrap_or(0);
                let broadcast = u32::from_be_bytes(octets) | !mask;
                e.addr = inet(octets);
                e.netmask = inet(mask.to_be_bytes());
                e.ifa.ifa_addr = (&raw mut e.addr).cast::<sockaddr>();
                e.ifa.ifa_netmask = (&raw mut e.netmask).cast::<sockaddr>();
                if flags & IFF_BROADCAST != 0 {
                    e.broadaddr = inet(broadcast.to_be_bytes());
                    e.ifa.ifa_ifu.ifu_broadaddr = (&raw mut e.broadaddr).cast::<sockaddr>();
                }
            }
            e.ifa.ifa_flags = flags as c_uint;
            if tail.is_null() {
                head = &raw mut e.ifa;
            } else {
                (*tail).ifa_next = &raw mut e.ifa;
            }
            tail = &raw mut e.ifa;
        }
    }
    unsafe { *ifap = head };
    0
}

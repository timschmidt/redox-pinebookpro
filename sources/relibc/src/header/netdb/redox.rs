use crate::{
    error::Errno,
    fs::File,
    header::{errno, fcntl},
    io::Read,
};
use alloc::string::String;

/// The name server: the one netstack uses now (DHCP sets it), else the
/// configured default. /etc/net/dns alone ignored the network's own DNS
/// server, so names did not resolve where outside servers are blocked.
pub fn get_dns_server() -> Result<String, Errno> {
    for path in [c"/scheme/netcfg/resolv/nameserver", c"/etc/net/dns"] {
        let Ok(mut file) = File::open(path.into(), fcntl::O_RDONLY) else {
            continue;
        };
        let mut string = String::new();
        if file.read_to_string(&mut string).is_ok() && !string.trim().is_empty() {
            return Ok(string);
        }
    }
    Err(Errno(errno::ENOENT))
}

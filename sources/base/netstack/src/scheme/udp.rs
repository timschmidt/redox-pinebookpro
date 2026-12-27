use std::str;

use libredox::flag;
use scheme_utils::FpathWriter;
use smoltcp::iface::SocketHandle;
use smoltcp::socket::udp::{self,
    PacketBuffer as UdpSocketBuffer, PacketMetadata as UdpPacketMetadata, Socket as UdpSocket,
};
use smoltcp::wire::{IpEndpoint, IpListenEndpoint, Ipv4Address};
use syscall::{self, Error as SyscallError, Result as SyscallResult};

use super::socket::{Context, DupResult, SchemeFile, SchemeSocket, SocketFile, AUTO_SOURCE_BIT,
    SO_REUSEADDR_BIT};
use super::{parse_endpoint, SchemeWrapper, Smolnetd, SocketSet};
use crate::port_set::PortSet;

/// Takes the next datagram (or with `peek` only looks at it), copying what
/// fits in `buf`. Returns the copied length, the datagram's length and the
/// sender. recv_slice
/// fails on a datagram larger than the buffer (and drops it), and the
/// expect on it brought netstack down, and every interface with it, on a
/// read or recvmsg with a short buffer.
fn take_datagram<'a>(
    socket: &mut UdpSocket<'a>,
    buf: &mut [u8],
    peek: bool,
) -> Option<(usize, usize, IpEndpoint)> {
    let (data, endpoint) = if peek {
        let (data, meta) = socket.peek().ok()?;
        (data, meta.endpoint)
    } else {
        let (data, meta) = socket.recv().ok()?;
        (data, meta.endpoint)
    };
    let length = data.len().min(buf.len());
    buf[..length].copy_from_slice(&data[..length]);
    Some((length, data.len(), endpoint))
}
use crate::router::Router;

const SO_SNDBUF: usize = 7;
const SO_RCVBUF: usize = 8;

pub type UdpScheme = SchemeWrapper<UdpSocket<'static>>;

impl<'a> SchemeSocket for UdpSocket<'a> {
    type SchemeDataT = PortSet;
    type DataT = IpListenEndpoint;
    type SettingT = ();

    const BASE_PATH: &'static str = "/scheme/udp/";

    const AUTOBIND: bool = true;

    fn new_scheme_data() -> Self::SchemeDataT {
        PortSet::new(49_152u16, 65_535u16).expect("Wrong UDP port numbers")
    }

    fn can_send(&self) -> bool {
        self.can_send()
    }

    #[expect(
        unreachable_patterns,
        reason = "only proto-ipv4 feature enabled in smoltcp"
    )]
    fn can_recv(&mut self, data: &IpListenEndpoint) -> bool {
        loop {
            // If buffer is empty, we definitely can't recv
            if !UdpSocket::can_recv(self) {
                return false;
            }

            // If we are not connected to a specific remote, any packet is valid
            if !data.is_specified() {
                return true;
            }

            // If we are connected, peek at the packet.
            match self.peek() {
                Ok((_, meta)) => {
                    let source = meta.endpoint;
                    let connected_addr = data.addr.expect("is_specified() checked");

                    // Allow Broadcast special case (DHCP)
                    let is_broadcast = match connected_addr {
                        smoltcp::wire::IpAddress::Ipv4(ip) => {
                            ip == smoltcp::wire::Ipv4Address::BROADCAST
                        }
                        _ => false,
                    };

                    if !is_broadcast
                        && !connected_addr.is_unspecified()
                        && source.addr != connected_addr
                        || source.port != data.port
                    {
                        // Bad packet detected
                        // Remove it from the buffer immediately so poll() doesn't trigger
                        let _ = self.recv();
                        continue; // Loop again to check the next packet
                    }
                    // Packet is valid
                    return true;
                }
                Err(_) => return false,
            }
        }
    }

    fn may_recv(&self) -> bool {
        true
    }

    fn hop_limit(&self) -> u8 {
        self.hop_limit().unwrap_or(64)
    }

    fn set_hop_limit(&mut self, hop_limit: u8) {
        self.set_hop_limit(Some(hop_limit));
    }

    /// "bind-source", which relibc's connect() sends after connecting: a
    /// socket bound to the unspecified address is bound to the source
    /// address of the route to its peer, as on Linux, so that getsockname()
    /// reports the address datagrams go out from (programs learn their own
    /// address this way). sendto() connects a copy for each datagram and
    /// does not send it. Not for multicast peers or a DHCP client's
    /// broadcasts to its server, and not with datagrams
    /// queued: rebinding a smoltcp socket drops them. An address picked
    /// this way is picked again by the next connect() (127.0.0.1, then
    /// the LAN address for a peer on the LAN); one bind() gave is kept.
    fn connect_bound(
        &mut self,
        data: &mut Self::DataT,
        bool_opts: &mut u32,
        _port_set: &mut PortSet,
        path: &str,
        context: &Context,
    ) -> SyscallResult<bool> {
        if path != "bind-source" {
            return Ok(false);
        }
        let remote = *data;
        let Some(remote_addr) = remote.addr.filter(|_| remote.is_specified()) else {
            return Ok(false);
        };
        let smoltcp::wire::IpAddress::Ipv4(remote_v4) = remote_addr;
        // A DHCP client (peer port 67) stays unbound: replies come to the
        // address it is being offered, which it does not have yet.
        // Broadcasts reach a socket bound to an address anyway.
        const DHCP_SERVER_PORT: u16 = 67;
        if remote_v4.is_multicast() || (remote_v4.is_broadcast() && remote.port == DHCP_SERVER_PORT)
        {
            return Ok(false);
        }
        let local = self.endpoint();
        let picked = *bool_opts & AUTO_SOURCE_BIT != 0;
        if (local.addr.is_some() && !picked) || local.port == 0 || udp::Socket::can_recv(self) {
            return Ok(false);
        }
        let Some(src) = context
            .route_table
            .borrow()
            .lookup_src_addr(&remote_addr)
            .filter(|src| !src.is_unspecified())
        else {
            return Ok(false);
        };
        if local.addr == Some(src) {
            return Ok(true);
        }
        self.close();
        self.bind(IpListenEndpoint {
            addr: Some(src),
            port: local.port,
        })
        .map_err(|_| SyscallError::new(syscall::EINVAL))?;
        *bool_opts |= AUTO_SOURCE_BIT;
        Ok(true)
    }

    fn get_setting(
        _file: &SocketFile<Self::DataT>,
        _setting: Self::SettingT,
        _buf: &mut [u8],
    ) -> SyscallResult<usize> {
        Ok(0)
    }

    fn set_setting(
        _file: &mut SocketFile<Self::DataT>,
        _setting: Self::SettingT,
        _buf: &[u8],
    ) -> SyscallResult<usize> {
        Ok(0)
    }

    fn new_socket(
        socket_set: &mut SocketSet,
        path: &str,
        uid: u32,
        bool_opts: u32,
        port_set: &mut Self::SchemeDataT,
        context: &Context,
    ) -> SyscallResult<(SocketHandle, Self::DataT)> {
        let mut parts = path.split('/');
        let remote_endpoint = parse_endpoint(parts.next().unwrap_or(""));
        let mut local_endpoint = parse_endpoint(parts.next().unwrap_or(""));

        // Only an address of this host can be bound.
        if let Some(addr) = local_endpoint.addr {
            if !context.route_table.borrow().is_bindable(&addr) {
                return Err(SyscallError::new(syscall::EADDRNOTAVAIL));
            }
        }

        if local_endpoint.port > 0 && local_endpoint.port <= 1024 && uid != 0 {
            return Err(SyscallError::new(syscall::EACCES));
        }

        let rx_buffer = UdpSocketBuffer::new(
            vec![UdpPacketMetadata::EMPTY; Smolnetd::SOCKET_BUFFER_SIZE],
            vec![0; Router::MTU * Smolnetd::SOCKET_BUFFER_SIZE],
        );
        let tx_buffer = UdpSocketBuffer::new(
            vec![UdpPacketMetadata::EMPTY; Smolnetd::SOCKET_BUFFER_SIZE],
            vec![0; Router::MTU * Smolnetd::SOCKET_BUFFER_SIZE],
        );
        let udp_socket = UdpSocket::new(rx_buffer, tx_buffer);

        // As on Linux, sockets that all set SO_REUSEADDR can share a port
        // (on any addresses).
        let reuse = bool_opts & SO_REUSEADDR_BIT != 0;
        if local_endpoint.port == 0 {
            local_endpoint.port = port_set
                .get_port()
                .ok_or_else(|| SyscallError::new(syscall::EINVAL))?;
            if reuse {
                port_set.set_reusable(local_endpoint.port);
            }
        } else if !port_set.claim_port_shared(local_endpoint.port, reuse) {
            return Err(SyscallError::new(syscall::EADDRINUSE));
        }

        let socket_handle = socket_set.add(udp_socket);

        let udp_socket = socket_set.get_mut::<UdpSocket>(socket_handle);

        if remote_endpoint.is_specified() {
            let local_endpoint_addr = match local_endpoint.addr {
                Some(addr) => Some(addr),
                None => {
                    // local ip is 0.0.0.0, resolve it
                    let route_table = context.route_table.borrow();
                    let addr = route_table
                        .lookup_src_addr(&remote_endpoint.addr.expect("Checked in is_specified"));
                    if addr.is_none() {
                        error!("Opening a UDP connection with a probably invalid source IP as no route have been found for destination: {}", remote_endpoint);
                    }
                    addr
                }
            };
            local_endpoint = IpListenEndpoint {
                addr: local_endpoint_addr,
                port: local_endpoint.port,
            };
        }

        udp_socket
            .bind(local_endpoint)
            .expect("Can't bind udp socket to local endpoint");

        Ok((socket_handle, remote_endpoint))
    }

    /// A connected socket's datagram to a port of this host that no UDP
    /// socket holds (Linux reports the ICMP port unreachable only to
    /// connected sockets).
    fn refused_by_host(
        file: &SocketFile<Self::DataT>,
        port_set: &Self::SchemeDataT,
        context: &Context,
    ) -> bool {
        let peer = file.data;
        match peer.addr {
            Some(addr) if peer.port != 0 => {
                !port_set.is_claimed(peer.port)
                    && context.route_table.borrow().is_host_addr(&addr)
            }
            _ => false,
        }
    }

    fn close_file(
        &self,
        file: &SchemeFile<Self>,
        port_set: &mut Self::SchemeDataT,
    ) -> SyscallResult<()> {
        if let SchemeFile::Socket(_) = *file {
            port_set.release_port(self.endpoint().port);
        }
        Ok(())
    }

    fn write_buf(
        &mut self,
        file: &mut SocketFile<Self::DataT>,
        buf: &[u8],
    ) -> SyscallResult<usize> {
        if !file.data.is_specified() {
            return Err(SyscallError::new(syscall::EADDRNOTAVAIL));
        }
        if !file.write_enabled {
            return Err(SyscallError::new(syscall::EPIPE));
        }
        if self.can_send() {
            let endpoint = file.data;
            let endpoint = IpEndpoint::new(
                endpoint
                    .addr
                    .expect("If we can send, this should be specified"),
                endpoint.port,
            );
            // send_slice fails (it panicked netstack) for port 0 or an
            // unspecified address, and when the datagram does not fit:
            // EMSGSIZE if it never can, else wait for room.
            match self.send_slice(buf, endpoint) {
                Ok(()) => Ok(buf.len()),
                Err(udp::SendError::Unaddressable) => Err(SyscallError::new(syscall::EINVAL)),
                Err(udp::SendError::BufferFull) if buf.len() > self.payload_send_capacity() => {
                    Err(SyscallError::new(syscall::EMSGSIZE))
                }
                Err(udp::SendError::BufferFull) => Err(SyscallError::new(
                    if file.flags & syscall::O_NONBLOCK == syscall::O_NONBLOCK {
                        syscall::EAGAIN
                    } else {
                        syscall::EWOULDBLOCK
                    },
                )),
            }
        } else if file.flags & syscall::O_NONBLOCK == syscall::O_NONBLOCK {
            Err(SyscallError::new(syscall::EAGAIN))
        } else {
            Err(SyscallError::new(syscall::EWOULDBLOCK)) // internally scheduled to re-read
        }
    }

    fn read_buf(
        &mut self,
        file: &mut SocketFile<Self::DataT>,
        buf: &mut [u8],
    ) -> SyscallResult<usize> {
        if !file.read_enabled {
            Ok(0)
        } else if self.can_recv(&file.data) {
            let (length, _, _) =
                take_datagram(self, buf, false).ok_or(SyscallError::new(syscall::EAGAIN))?;
            Ok(length)
        } else if file.flags & syscall::O_NONBLOCK == syscall::O_NONBLOCK {
            Err(SyscallError::new(syscall::EAGAIN))
        } else {
            Err(SyscallError::new(syscall::EWOULDBLOCK)) // internally scheduled to re-read
        }
    }

    fn dup(
        socket_set: &mut SocketSet,
        file: &mut SchemeFile<Self>,
        path: &str,
        port_set: &mut Self::SchemeDataT,
    ) -> SyscallResult<DupResult<Self>> {
        let socket_handle = file.socket_handle();
        let file = match path {
            "listen" => {
                // there's no accept() for UDP
                return Err(SyscallError::new(syscall::EOPNOTSUPP));
            }
            "bind-source" => {
                // Handled by connect_bound(); the copy stays connected.
                if let SchemeFile::Socket(ref udp_handle) = *file {
                    SchemeFile::Socket(udp_handle.clone_with_data(udp_handle.data))
                } else {
                    return Err(SyscallError::new(syscall::EBADF));
                }
            }
            "disconnect" => {
                let remote_endpoint = IpListenEndpoint {
                    addr: None,
                    port: 0,
                };
                if let SchemeFile::Socket(ref udp_handle) = *file {
                    SchemeFile::Socket(udp_handle.clone_with_data(remote_endpoint))
                } else {
                    SchemeFile::Socket(SocketFile::new_with_data(socket_handle, remote_endpoint))
                }
            }
            _ => {
                let mut remote_endpoint = parse_endpoint(path);
                // As on Linux, the peer 0.0.0.0 is this host: 127.0.0.1
                // (smoltcp cannot send to 0.0.0.0).
                if remote_endpoint.addr.is_none() && path.starts_with("0.0.0.0:") {
                    remote_endpoint.addr = Some(Ipv4Address::LOCALHOST.into());
                }
                if let SchemeFile::Socket(ref udp_handle) = *file {
                    SchemeFile::Socket(udp_handle.clone_with_data(remote_endpoint))
                } else {
                    SchemeFile::Socket(SocketFile::new_with_data(socket_handle, remote_endpoint))
                }
            }
        };

        let endpoint = {
            let socket = socket_set.get::<UdpSocket>(socket_handle);
            socket.endpoint()
        };

        if let SchemeFile::Socket(_) = file {
            port_set.acquire_port(endpoint.port);
        }

        Ok(Some((file, None)))
    }

    fn fpath(&self, file: &SchemeFile<Self>, buf: &mut [u8]) -> SyscallResult<usize> {
        FpathWriter::with(buf, "udp", |w| {
            let unspecified = "0.0.0.0:0";

            // remote
            match file {
                SchemeFile::Socket(SocketFile { data: endpoint, .. }) => {
                    // The address of a peer on port 0 too.
                    if let Some(addr) = endpoint.addr {
                        write!(w, "{}:{}", addr, endpoint.port).unwrap()
                    } else {
                        write!(w, "0.0.0.0:{}", endpoint.port).unwrap()
                    }
                }
                _ => w.push_str(unspecified),
            }
            w.push_str("/");
            // local
            let endpoint = self.endpoint();
            if endpoint.is_specified() {
                write!(w, "{}", endpoint).unwrap()
            } else {
                write!(w, "0.0.0.0:{}", endpoint.port).unwrap()
            }

            Ok(())
        })
    }

    fn handle_recvmsg(
        &mut self,
        file: &mut SchemeFile<Self>,
        how: &mut [u8],
        flags: usize,
    ) -> SyscallResult<usize> {
        //there is a separate flags argument for MSG_DONTWAIT which is call specific not socket-wide like socket_file.flags
        let socket_file = match file {
            SchemeFile::Socket(ref mut sock_f) => sock_f,
            _ => return Err(SyscallError::new(syscall::EBADF)),
        };

        let usize_length = size_of::<usize>();
        if !socket_file.read_enabled {
            // End of file after shutdown(SHUT_RD): an empty reply in the
            // recvmsg format (no name, no payload). A bare 0 is not one, and
            // relibc failed it with EFAULT.
            let reply = how
                .get_mut(..2 * usize_length)
                .ok_or(SyscallError::new(syscall::EINVAL))?;
            reply.fill(0);
            Ok(2 * usize_length)
        } else if self.can_recv(&socket_file.data) {
            let prepared_name_len = usize::from_le_bytes(
                how[0..usize_length]
                    .try_into()
                    .map_err(|_| SyscallError::new(syscall::EINVAL))?,
            );
            let prepared_whole_iov_size = usize::from_le_bytes(
                how[usize_length..2 * usize_length]
                    .try_into()
                    .map_err(|_| SyscallError::new(syscall::EINVAL))?,
            );
            let prepared_msg_controllen = usize::from_le_bytes(
                how[2 * usize_length..3 * usize_length]
                    .try_into()
                    .map_err(|_| SyscallError::new(syscall::EINVAL))?,
            );
            if 3 * usize_length
                + prepared_name_len
                + prepared_msg_controllen
                + prepared_whole_iov_size
                > how.len()
            {
                //expected returned buffer size is larger than provided -> return invalid
                return Err(SyscallError::new(syscall::EINVAL));
            }

            //the relibc deserialization functions expect NO GAPS between the name and payload slices
            //so the payload must be temporarily stored during recv_slice
            let mut payload_tmp = vec![0u8; prepared_whole_iov_size];
            let peek = flags & flag::MSG_PEEK as usize != 0;
            let (copied, datagram_len, endpoint) = take_datagram(self, &mut payload_tmp, peek)
                .ok_or(SyscallError::new(syscall::EAGAIN))?;

            //Address Handling
            let address_formatted = if prepared_name_len > 0 {
                format!("{}{}:{}", Self::BASE_PATH, endpoint.addr, endpoint.port)
            } else {
                String::from("")
            };
            // The reply must fit the caller's buffer, which was sized for
            // a sockaddr rather than this path.
            let length = copied.min(
                how.len()
                    .checked_sub(2 * usize_length + address_formatted.len())
                    .ok_or(SyscallError::new(syscall::EINVAL))?,
            );
            // The datagram's own length when all that fits the caller's
            // buffers was copied: relibc sets MSG_TRUNC when it is larger.
            let reported_len = if length == copied { datagram_len } else { length };
            how[..usize_length].copy_from_slice(&address_formatted.len().to_le_bytes());
            let payload_len_index = address_formatted.len() + usize_length;
            how[usize_length..payload_len_index].copy_from_slice(address_formatted.as_bytes());

            //Payload Handling
            how[payload_len_index..payload_len_index + usize_length]
                .copy_from_slice(&reported_len.to_le_bytes());
            how[payload_len_index + usize_length..payload_len_index + usize_length + length]
                .copy_from_slice(&payload_tmp[..length]);
            Ok(payload_len_index + usize_length + length)
        } else if socket_file.flags & syscall::O_NONBLOCK == syscall::O_NONBLOCK
            || flags & flag::MSG_DONTWAIT as usize != 0
        {
            Err(SyscallError::new(syscall::EAGAIN))
        } else {
            Err(SyscallError::new(syscall::EWOULDBLOCK)) // internally scheduled to re-read
        }
    }

    fn handle_get_peer_name(
        &self,
        file: &SchemeFile<Self>,
        buf: &mut [u8],
    ) -> SyscallResult<usize> {
        let peer = match file {
            SchemeFile::Socket(SocketFile { data, .. }) => data,
            _ => return Err(SyscallError::new(syscall::EBADF)),
        };
        // As on Linux: a peer on port 0 is no peer (connect() to
        // 0.0.0.0:0 or 127.0.0.1:0 leaves the socket without one).
        if peer.port != 0 {
            self.fpath(file, buf)
        } else {
            Err(SyscallError::new(syscall::ENOTCONN))
        }
    }

    fn handle_shutdown(&mut self, file: &mut SchemeFile<Self>, how: usize) -> SyscallResult<usize> {
        let socket_file = match file {
            SchemeFile::Socket(ref mut file) => file,
            _ => return Err(SyscallError::new(syscall::EBADF)),
        };
        // As on Linux: only a connected datagram socket can be shut down.
        if !socket_file.data.is_specified() {
            return Err(SyscallError::new(syscall::ENOTCONN));
        }

        match how {
            0 => socket_file.read_enabled = false,  // SHUT_RD
            1 => socket_file.write_enabled = false, // SHUT_WR
            2 => {
                socket_file.read_enabled = false;
                socket_file.write_enabled = false;
            } // SHUT_RDWR
            _ => return Err(SyscallError::new(syscall::EINVAL)),
        }
        Ok(0)
    }

    fn get_sock_opt(
        &self,
        _file: &SchemeFile<Self>,
        name: usize,
        buf: &mut [u8],
    ) -> SyscallResult<usize> {
        match name {
            SO_RCVBUF => {
                let val = self.payload_recv_capacity() as i32;
                let bytes = val.to_ne_bytes();
                if buf.len() < bytes.len() {
                    return Err(SyscallError::new(syscall::EINVAL));
                }
                buf[..bytes.len()].copy_from_slice(&bytes);
                Ok(bytes.len())
            }
            SO_SNDBUF => {
                let val = self.payload_send_capacity() as i32;
                let bytes = val.to_ne_bytes();
                if buf.len() < bytes.len() {
                    return Err(SyscallError::new(syscall::EINVAL));
                }
                buf[..bytes.len()].copy_from_slice(&bytes);
                Ok(bytes.len())
            }
            _ => Err(SyscallError::new(syscall::ENOPROTOOPT)),
        }
    }

    fn validate_dup(path: &str) -> SyscallResult<()> {
        match path {
            "listen" => Err(SyscallError::new(syscall::EOPNOTSUPP)),
            _ => Ok(()),
        }
    }
}

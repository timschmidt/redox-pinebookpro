use std::str;
use std::time::Instant;

use libredox::flag;
use scheme_utils::FpathWriter;
use smoltcp::iface::SocketHandle;
use smoltcp::socket::tcp::{Socket as TcpSocket, SocketBuffer as TcpSocketBuffer, State as TcpState};
use smoltcp::wire::{IpEndpoint, IpListenEndpoint};
use syscall::{self, Error as SyscallError, Result as SyscallResult};

use super::socket::{Context, DupResult, SchemeFile, SchemeSocket, SocketFile};
use super::{parse_endpoint, SchemeWrapper, SocketSet};
use crate::port_set::PortSet;

/// TCP receive buffer per socket. Above 64 KiB smoltcp negotiates window
/// scaling, so the advertised window is not capped at 64 KiB and throughput
/// is no longer limited to 64 KiB per round trip.
const TCP_RX_BUFFER_SIZE: usize = 256 * 1024;

/// How long a connect waits for an answer before failing with ETIMEDOUT:
/// Linux's, with its default 6 SYN retries (1+2+4+...+64 s). Without one a
/// connect to a host that drops the SYN waited forever (CPython test_ssl
/// test_connect_ex_error hung).
const CONNECT_TIMEOUT: smoltcp::time::Duration = smoltcp::time::Duration::from_secs(127);

const SO_SNDBUF: usize = 7;
const SO_RCVBUF: usize = 8;

pub type TcpScheme = SchemeWrapper<TcpSocket<'static>>;

fn handshake_in_progress(socket: &TcpSocket) -> bool {
    matches!(socket.state(), TcpState::SynSent | TcpState::SynReceived)
}

/// The socket has a connection that got past the handshake (it may have
/// been closed since).
fn handshake_done(socket: &TcpSocket) -> bool {
    socket.is_active() && !handshake_in_progress(socket)
}

/// The handshake completed: the connect timeout no longer applies (it
/// would also abort a connection whose peer is silent for that long while
/// data waits; Linux allows such a stall about 15 minutes).
fn established(socket: &mut TcpSocket, data: &mut TcpData) {
    if data.connecting_since.take().is_some() {
        socket.set_timeout(None);
    }
}

/// What a TCP handle keeps besides its smoltcp socket: the endpoint it
/// listens on (listening handles only) and the local port it holds a
/// reference to in the PortSet. The port is kept here because smoltcp
/// forgets a connection's endpoint once it is closed or reset: releasing
/// by smoltcp's endpoint at close leaked the port (a killed sshd left port
/// 22 bound with nothing listening).
#[derive(Clone, Copy, Debug)]
pub struct TcpData {
    pub listen: Option<IpListenEndpoint>,
    pub port: u16,
    /// The handle had an established connection: once it is gone, reads
    /// and writes report a reset instead of "not connected".
    pub connected: bool,
    /// ECONNRESET was returned once; later calls see EPIPE / end of stream.
    pub reset_reported: bool,
    /// When this handle started connecting, to tell a connect that timed
    /// out (ETIMEDOUT) from one the peer refused.
    pub connecting_since: Option<Instant>,
    /// A bound handle takes connections (listen() was called, or the
    /// binder asked for the old listen-at-bind behaviour).
    pub listening: bool,
}

impl TcpData {
    fn new(listen: Option<IpListenEndpoint>, port: u16, connected: bool) -> Self {
        TcpData {
            listen,
            port,
            connected,
            reset_reported: false,
            connecting_since: None,
            listening: true,
        }
    }

    fn connect_timed_out(&self) -> bool {
        self.connecting_since
            .is_some_and(|since| since.elapsed() >= std::time::Duration::from(CONNECT_TIMEOUT))
    }

    /// The error for a read or write on a connection that is gone, or None
    /// when it ended with our own FIN (reads then see end of stream). A
    /// connection that went to CLOSED while we could still write was reset
    /// by the peer (or timed out): reported once, as other systems do.
    fn gone_error(&mut self, socket: &TcpSocket, write_enabled: bool) -> Option<i32> {
        if !self.connected {
            return Some(syscall::ENOTCONN);
        }
        if socket.state() == TcpState::Closed && write_enabled && !self.reset_reported {
            self.reset_reported = true;
            return Some(syscall::ECONNRESET);
        }
        None
    }
}

impl<'a> SchemeSocket for TcpSocket<'a> {
    type SchemeDataT = PortSet;
    type DataT = TcpData;
    type SettingT = ();

    const BASE_PATH: &'static str = "/scheme/tcp/";

    fn new_scheme_data() -> Self::SchemeDataT {
        PortSet::new(49_152u16, 65_535u16).expect("Wrong TCP port numbers")
    }

    fn can_send(&self) -> bool {
        // Writable when a write would not block: there is room, or the
        // connection is gone and the write fails at once (as on other
        // systems). A writer waiting for room after a reset was never
        // woken: asyncio's sendfile fallback, which pauses reading, hung
        // when the peer closed in the middle.
        smoltcp::socket::tcp::Socket::can_send(self)
            || (!self.may_send()
                && !handshake_in_progress(self)
                && self.state() != TcpState::Listen)
    }

    fn can_recv(&mut self, data: &Self::DataT) -> bool {
        if data.listen.is_some() {
            // A listening handle: readable once a connection can be
            // accepted, that is when its handshake has completed.
            handshake_done(self)
        } else {
            smoltcp::socket::tcp::Socket::can_recv(self)
        }
    }

    fn may_recv(&self) -> bool {
        // During the handshake smoltcp says the socket may not receive,
        // which reads would report as end of stream. It may yet. A
        // listening socket waiting for a connection is not at end of
        // stream either: it polled readable all the time, so a blocking
        // accept() after select() waited forever (CPython socketserver)
        // and non-blocking servers spun.
        self.may_recv() || handshake_in_progress(self) || self.state() == TcpState::Listen
    }

    fn hop_limit(&self) -> u8 {
        self.hop_limit().unwrap_or(64)
    }

    fn set_hop_limit(&mut self, hop_limit: u8) {
        self.set_hop_limit(Some(hop_limit));
    }

    fn apply_bool_opts(&mut self, bool_opts: u32) {
        self.set_nagle_enabled(bool_opts & super::socket::TCP_NODELAY_BIT == 0);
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
        _bool_opts: u32,
        port_set: &mut Self::SchemeDataT,
        context: &Context,
    ) -> SyscallResult<(SocketHandle, Self::DataT)> {
        trace!("TCP open {}", path);
        let mut parts = path.split('/');
        let remote_endpoint = parse_endpoint(parts.next().unwrap_or(""));
        let mut local_endpoint = parse_endpoint(parts.next().unwrap_or(""));
        // relibc binds with "/unlistened": connections are refused until
        // listen() ("listen-start"), as on other systems. Without it (older
        // programs) a bound socket listens at once.
        let unlistened = parts.next() == Some("unlistened");

        // Only an address of this host can be bound.
        if let Some(addr) = local_endpoint.addr {
            if !context.route_table.borrow().is_bindable(&addr) {
                return Err(SyscallError::new(syscall::EADDRNOTAVAIL));
            }
        }

        if local_endpoint.port > 0 && local_endpoint.port <= 1024 && uid != 0 {
            return Err(SyscallError::new(syscall::EACCES));
        }

        let rx_packets = vec![0; TCP_RX_BUFFER_SIZE];
        let tx_packets = vec![0; 0xffff];
        let rx_buffer = TcpSocketBuffer::new(rx_packets);
        let tx_buffer = TcpSocketBuffer::new(tx_packets);
        let socket = TcpSocket::new(rx_buffer, tx_buffer);

        // TODO: claim port with ethernet ip address
        if local_endpoint.port == 0 {
            local_endpoint.port = port_set
                .get_port()
                .ok_or_else(|| SyscallError::new(syscall::EINVAL))?;
        } else if !port_set.claim_port(local_endpoint.port) {
            // As with SO_REUSEADDR (which servers set, sshd among them):
            // a server may listen again on a port that connections it
            // accepted before still use. Another listener, or a connection
            // binding the port explicitly, is refused.
            if remote_endpoint.is_specified() || port_set.has_listener(local_endpoint.port) {
                return Err(SyscallError::new(syscall::EADDRINUSE));
            }
            port_set.acquire_port(local_endpoint.port);
        }
        if !remote_endpoint.is_specified() {
            port_set.add_listener(local_endpoint.port);
        }

        let socket_handle = socket_set.add(socket);

        let tcp_socket = socket_set.get_mut::<TcpSocket>(socket_handle);

        let listen_enpoint = if remote_endpoint.is_specified() {
            let local_endpoint_addr = match local_endpoint.addr {
                Some(addr) if !addr.is_unspecified() => Some(addr),
                _ => {
                    // local ip is 0.0.0.0, resolve it
                    let route_table = context.route_table.borrow();
                    let addr = route_table
                        .lookup_src_addr(&remote_endpoint.addr.expect("Checked in is_specified"));
                    if addr.is_none() {
                        error!("Opening a TCP connection with a probably invalid source IP as no route have been found for destination: {}", remote_endpoint);
                    }
                    addr
                }
            };
            let local_endpoint = IpListenEndpoint {
                addr: local_endpoint_addr,
                port: local_endpoint.port,
            };

            trace!("Connecting tcp {} {}", local_endpoint, remote_endpoint);
            tcp_socket
                .connect(
                    context.iface.borrow_mut().context(),
                    IpEndpoint::new(remote_endpoint.addr.unwrap(), remote_endpoint.port),
                    local_endpoint,
                )
                .expect("Can't connect tcp socket ");
            tcp_socket.set_timeout(Some(CONNECT_TIMEOUT));
            None
        } else {
            if !unlistened {
                trace!("Listening tcp {}", local_endpoint);
                tcp_socket
                    .listen(local_endpoint)
                    .expect("Can't listen on local endpoint");
            }
            Some(local_endpoint)
        };

        let mut data = TcpData::new(listen_enpoint, local_endpoint.port, false);
        data.listening = !unlistened;
        if listen_enpoint.is_none() {
            data.connecting_since = Some(Instant::now());
        }
        Ok((socket_handle, data))
    }

    /// A bound TCP socket listens at once (listen() does not reach
    /// netstack), and connect() then only cloned the handle: the client
    /// never sent a SYN (CPython create_connection with source_address).
    /// The listening socket now connects from its port instead.
    fn connect_bound(
        &mut self,
        data: &mut TcpData,
        _bool_opts: &mut u32,
        port_set: &mut PortSet,
        path: &str,
        context: &Context,
    ) -> SyscallResult<bool> {
        let Some(listen) = data.listen else {
            return Ok(false);
        };
        let remote = parse_endpoint(path);
        let unlistened = !data.listening && self.state() == TcpState::Closed;
        if (self.state() != TcpState::Listen && !unlistened) || !remote.is_specified() {
            return Ok(false);
        }
        let remote_addr = remote.addr.expect("checked by is_specified");
        let local_addr = match listen.addr {
            Some(addr) if !addr.is_unspecified() => Some(addr),
            _ => context.route_table.borrow().lookup_src_addr(&remote_addr),
        };
        self.abort();
        self.connect(
            context.iface.borrow_mut().context(),
            IpEndpoint::new(remote_addr, remote.port),
            IpListenEndpoint {
                addr: local_addr,
                port: listen.port,
            },
        )
        .map_err(|_| SyscallError::new(syscall::EINVAL))?;
        self.set_timeout(Some(CONNECT_TIMEOUT));
        data.connecting_since = Some(Instant::now());
        data.listen = None;
        port_set.remove_listener(data.port);
        Ok(true)
    }

    fn close_file(
        &self,
        file: &SchemeFile<Self>,
        port_set: &mut Self::SchemeDataT,
    ) -> SyscallResult<()> {
        if let SchemeFile::Socket(SocketFile { data, .. }) = *file {
            if data.port != 0 {
                port_set.release_port(data.port);
                if data.listen.is_some() {
                    port_set.remove_listener(data.port);
                }
            }
        }
        Ok(())
    }

    fn linger_on_close(&mut self) -> bool {
        // Closed with data still unread: reset the connection, as other
        // systems do (RFC 2525). A FIN left both ends stuck when the unread
        // data had closed the window: the peer could deliver neither its
        // data nor its FIN (pairs left in FIN-WAIT-2 and CLOSING with full
        // buffers through CPython's test_socket).
        if self.recv_queue() > 0 && self.is_active() {
            self.abort();
            return true;
        }
        // Like close(2) on other systems: what was written is still sent,
        // followed by a FIN. Removing the socket at once dropped unsent
        // data and left the peer waiting for an end of stream.
        match self.state() {
            TcpState::Established | TcpState::CloseWait | TcpState::SynReceived => {
                self.close();
                true
            }
            TcpState::FinWait1 | TcpState::FinWait2 | TcpState::Closing | TcpState::LastAck => {
                true
            }
            _ => false,
        }
    }

    fn done_closing(&self) -> bool {
        // An aborted socket keeps its endpoint until its RST has gone out.
        match self.state() {
            TcpState::TimeWait => true,
            TcpState::Closed => self.remote_endpoint().is_none(),
            _ => false,
        }
    }

    fn spawn_listener(&self, data: &TcpData) -> Option<Self> {
        let endpoint = data.listen?;
        if self.state() == TcpState::Listen {
            return None;
        }
        // Bound but not listening yet (a copy of the handle made before
        // listen() has the flag unset, but its socket is not Closed then).
        if !data.listening && self.state() == TcpState::Closed {
            return None;
        }
        let rx_buffer = TcpSocketBuffer::new(vec![0; TCP_RX_BUFFER_SIZE]);
        let tx_buffer = TcpSocketBuffer::new(vec![0; 0xffff]);
        let mut socket = TcpSocket::new(rx_buffer, tx_buffer);
        socket.listen(endpoint).ok()?;
        Some(socket)
    }

    fn accept_ready(&self) -> bool {
        handshake_done(self)
    }

    fn accept_dead(&self) -> bool {
        // A connection reset during its handshake goes back to listening:
        // it must not stay around to take connections.
        matches!(self.state(), TcpState::Listen | TcpState::Closed)
    }

    fn accepted_data(data: &TcpData, port_set: &mut PortSet) -> Option<TcpData> {
        // The connection's handle holds the port too.
        port_set.acquire_port(data.port);
        Some(TcpData::new(None, data.port, true))
    }

    fn write_buf(
        &mut self,
        file: &mut SocketFile<Self::DataT>,
        buf: &[u8],
    ) -> SyscallResult<usize> {
        if file.data.listen.is_none() && handshake_done(self) {
            file.data.connected = true;
            established(self, &mut file.data);
        }
        if !file.write_enabled {
            Err(SyscallError::new(syscall::EPIPE))
        } else if !self.is_active() {
            let errno = file
                .data
                .gone_error(self, file.write_enabled)
                .unwrap_or(syscall::EPIPE);
            Err(SyscallError::new(errno))
        } else if smoltcp::socket::tcp::Socket::can_send(self) {
            Ok(self.send_slice(buf).expect("Can't send slice"))
        } else if file.flags & syscall::O_NONBLOCK == syscall::O_NONBLOCK {
            Err(SyscallError::new(syscall::EAGAIN))
        } else {
            Err(SyscallError::new(syscall::EWOULDBLOCK)) // internally scheduled to re-write
        }
    }

    fn read_buf(
        &mut self,
        file: &mut SocketFile<Self::DataT>,
        buf: &mut [u8],
    ) -> SyscallResult<usize> {
        if file.data.listen.is_none() && handshake_done(self) {
            file.data.connected = true;
            established(self, &mut file.data);
        }
        if !file.read_enabled {
            Ok(0)
        } else if file.data.listen.is_none()
            && !handshake_in_progress(self)
            && smoltcp::socket::tcp::Socket::can_recv(self)
        {
            // Data left after the connection closed (TIME-WAIT) is still
            // read before the end of stream.
            let length = self.recv_slice(buf).expect("Can't receive slice");
            Ok(length)
        } else if !self.is_active() {
            match file.data.gone_error(self, file.write_enabled) {
                Some(errno) => Err(SyscallError::new(errno)),
                None => Ok(0),
            }
        } else if self.can_recv(&file.data) {
            let length = self.recv_slice(buf).expect("Can't receive slice");
            Ok(length)
        } else if !SchemeSocket::may_recv(self) {
            Ok(0)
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

        let (is_active, local_endpoint) = {
            let socket = socket_set.get::<TcpSocket>(socket_handle);
            (socket.is_active(), socket.local_endpoint())
        };

        let file: SchemeFile<Self> = match path {
            "listen" => {
                if let SchemeFile::Socket(ref tcp_handle) = *file {
                    let Some(listen_enpoint) = tcp_handle.data.listen else {
                        // This socket is not listening so we can't accept a connection
                        return Err(SyscallError::new(syscall::EINVAL));
                    };
                    if !tcp_handle.data.listening
                        && socket_set.get::<TcpSocket>(socket_handle).state() == TcpState::Closed
                    {
                        // Bound, but listen() was not called.
                        return Err(SyscallError::new(syscall::EINVAL));
                    }

                    if !is_active || !handshake_done(socket_set.get::<TcpSocket>(socket_handle)) {
                        // Socket listening but no connection received, or
                        // its handshake has not completed: handing the
                        // connection out now would make the first read
                        // see end of stream.
                        if tcp_handle.flags & syscall::O_NONBLOCK == syscall::O_NONBLOCK {
                            return Err(SyscallError::new(syscall::EAGAIN));
                        } else {
                            return Ok(None);
                        }
                    }
                    trace!("TCP creating new listening socket");
                    // We pass None as data because this new handle is to the active connection so
                    // not a listening socket
                    let new_handle = SchemeFile::Socket(tcp_handle.clone_with_data(TcpData::new(
                        None,
                        tcp_handle.data.port,
                        true,
                    )));

                    // Creating a socket to continue listening
                    let rx_packets = vec![0; TCP_RX_BUFFER_SIZE];
                    let tx_packets = vec![0; 0xffff];
                    let rx_buffer = TcpSocketBuffer::new(rx_packets);
                    let tx_buffer = TcpSocketBuffer::new(tx_packets);
                    let socket = TcpSocket::new(rx_buffer, tx_buffer);
                    let new_socket_handle = socket_set.add(socket);
                    {
                        let tcp_socket = socket_set.get_mut::<TcpSocket>(new_socket_handle);
                        tcp_socket
                            .listen(listen_enpoint)
                            .expect("Can't listen on local endpoint");
                    }
                    // The new connection's handle holds the port too.
                    port_set.acquire_port(tcp_handle.data.port);
                    return Ok(Some((new_handle, Some((new_socket_handle, tcp_handle.data)))));
                } else {
                    return Err(SyscallError::new(syscall::EBADF));
                }
            }
            "listen-start" => {
                // listen() on a bound socket: start taking connections.
                let SchemeFile::Socket(ref mut tcp_handle) = *file else {
                    return Err(SyscallError::new(syscall::EBADF));
                };
                let Some(endpoint) = tcp_handle.data.listen else {
                    // Connected (or connecting): not a socket to listen on.
                    return Err(SyscallError::new(syscall::EINVAL));
                };
                let socket = socket_set.get_mut::<TcpSocket>(socket_handle);
                if !tcp_handle.data.listening && socket.state() == TcpState::Closed {
                    socket
                        .listen(endpoint)
                        .map_err(|_| SyscallError::new(syscall::EINVAL))?;
                }
                tcp_handle.data.listening = true;
                SchemeFile::Socket(tcp_handle.clone_with_data(tcp_handle.data))
            }
            "connected" => {
                // Asked by a blocking connect(): wait for the handshake
                // that opening the socket started, and fail if it did.
                let SchemeFile::Socket(ref tcp_handle) = *file else {
                    return Err(SyscallError::new(syscall::EBADF));
                };
                let socket = socket_set.get_mut::<TcpSocket>(socket_handle);
                match socket.state() {
                    TcpState::SynSent | TcpState::SynReceived => {
                        if tcp_handle.flags & syscall::O_NONBLOCK == syscall::O_NONBLOCK {
                            return Err(SyscallError::new(syscall::EINPROGRESS));
                        }
                        // Retried as the socket changes state.
                        return Ok(None);
                    }
                    // No answer within CONNECT_TIMEOUT.
                    TcpState::Closed if tcp_handle.data.connect_timed_out() => {
                        return Err(SyscallError::new(syscall::ETIMEDOUT));
                    }
                    // Reset by the peer (or never got anywhere).
                    TcpState::Closed => return Err(SyscallError::new(syscall::ECONNREFUSED)),
                    _ => {
                        let mut data = TcpData {
                            connected: true,
                            ..tcp_handle.data
                        };
                        established(socket, &mut data);
                        SchemeFile::Socket(tcp_handle.clone_with_data(data))
                    }
                }
            }
            _ => {
                trace!("TCP dup unknown {}", path);
                if let SchemeFile::Socket(ref tcp_handle) = *file {
                    SchemeFile::Socket(tcp_handle.clone_with_data(tcp_handle.data))
                } else {
                    SchemeFile::Socket(SocketFile::new_with_data(
                        socket_handle,
                        TcpData::new(
                            None,
                            local_endpoint.map_or(0, |endpoint| endpoint.port),
                            false,
                        ),
                    ))
                }
            }
        };

        // Every handle holds a reference to its port (released in
        // close_file), listening handles included.
        if let SchemeFile::Socket(SocketFile { data, .. }) = &file {
            if data.port != 0 {
                port_set.acquire_port(data.port);
                if data.listen.is_some() {
                    port_set.add_listener(data.port);
                }
            }
        }

        Ok(Some((file, None)))
    }

    fn fpath(&self, file: &SchemeFile<Self>, buf: &mut [u8]) -> SyscallResult<usize> {
        FpathWriter::with(buf, "tcp", |w| {
            let unspecified = "0.0.0.0:0";
            match self.remote_endpoint() {
                Some(endpoint) => write!(w, "{}", endpoint).unwrap(),
                None => w.push_str(unspecified),
            }
            w.push_str("/");
            match (self.local_endpoint(), file) {
                (Some(endpoint), _) => write!(w, "{}", endpoint).unwrap(),
                (
                    None,
                    SchemeFile::Socket(SocketFile {
                        data:
                            TcpData {
                                listen: Some(endpoint),
                                ..
                            },
                        ..
                    }),
                ) => {
                    if endpoint.is_specified() {
                        write!(w, "{}", endpoint).unwrap()
                    } else {
                        write!(w, "0.0.0.0:{}", endpoint.port).unwrap()
                    }
                }
                _ => w.push_str(unspecified),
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
        let socket_file = match file {
            SchemeFile::Socket(ref mut sock_f) => sock_f,
            _ => return Err(SyscallError::new(syscall::EBADF)),
        };
        // At end of stream (the peer closed, nothing left to read) the
        // answer is an empty message, as read() returns 0. It was "would
        // block": recvmsg() after the peer closed waited forever (CPython
        // test_socket testRecvmsgEOF).
        let eof = !self.can_recv(&socket_file.data) && !SchemeSocket::may_recv(self);
        let usize_length = size_of::<usize>();
        if !socket_file.read_enabled {
            // After shutdown(SHUT_RD): an empty message in the recvmsg
            // format, not a bare 0 (relibc failed that with EFAULT).
            let reply = how
                .get_mut(..2 * usize_length)
                .ok_or(SyscallError::new(syscall::EINVAL))?;
            reply.fill(0);
            Ok(2 * usize_length)
        } else if self.can_recv(&socket_file.data) || eof {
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
            let address = match self.remote_endpoint() {
                Some(endpoint) => format!("{}{}:{}", Self::BASE_PATH, endpoint.addr, endpoint.port),
                None => format!("{}0.0.0.0:0", Self::BASE_PATH),
            };

            if 2 * usize_length + address.len() > how.len() {
                return Err(SyscallError::new(syscall::EINVAL));
            }
            how[..usize_length].copy_from_slice(&address.len().to_le_bytes());
            how[usize_length..address.len() + usize_length].copy_from_slice(address.as_bytes());
            let payload_end = (address.len() + 2 * usize_length + prepared_whole_iov_size).min(how.len());
            let payload = how
                .get_mut(address.len() + 2 * usize_length..payload_end)
                .ok_or(SyscallError::new(syscall::EINVAL))?;
            // MSG_PEEK leaves the data queued (it was ignored, so a peek
            // consumed what the next read should get).
            let payload_length = if eof {
                0
            } else if flags & flag::MSG_PEEK as usize != 0 {
                self.peek_slice(payload)
                    .map_err(|_| SyscallError::new(syscall::EAGAIN))?
            } else {
                self.recv_slice(payload)
                    .map_err(|_| SyscallError::new(syscall::EAGAIN))?
            };
            how[address.len() + usize_length..address.len() + 2 * usize_length]
                .copy_from_slice(&payload_length.to_le_bytes());

            Ok(address.len() + 2 * usize_length + prepared_whole_iov_size)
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
        // No peer while listening, closed or still connecting: ENOTCONN, as
        // Linux has it. "0.0.0.0:0" made a bound socket look connected, so
        // ssl's wrap_socket() of a server socket started a handshake and
        // hung (CPython test_ssl test_server_accept); it is also how a
        // program tells whether a non-blocking connect completed.
        if self.remote_endpoint().is_none() || self.state() == TcpState::SynSent {
            return Err(SyscallError::new(syscall::ENOTCONN));
        }
        self.fpath(file, buf)
    }

    fn handle_shutdown(&mut self, file: &mut SchemeFile<Self>, how: usize) -> SyscallResult<usize> {
        let socket_file = match file {
            SchemeFile::Socket(ref mut file) => file,
            _ => return Err(SyscallError::new(syscall::EBADF)),
        };

        match how {
            0 => socket_file.read_enabled = false, // SHUT_RD
            1 => {
                socket_file.write_enabled = false;
                self.close();
            } // SHUT_WR
            2 => {
                socket_file.read_enabled = false;
                socket_file.write_enabled = false;
                self.close();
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
                let val = self.recv_capacity() as i32;
                let bytes = val.to_ne_bytes();

                if buf.len() < bytes.len() {
                    return Err(SyscallError::new(syscall::EINVAL));
                }

                buf[0..bytes.len()].copy_from_slice(&bytes);
                Ok(bytes.len())
            }
            SO_SNDBUF => {
                let val = self.send_capacity() as i32;
                let bytes = val.to_ne_bytes();

                if buf.len() < bytes.len() {
                    return Err(SyscallError::new(syscall::EINVAL));
                }

                buf[0..bytes.len()].copy_from_slice(&bytes);
                Ok(bytes.len())
            }
            _ => Err(SyscallError::new(syscall::ENOPROTOOPT)),
        }
    }
}

//! uds scheme for handling Unix Domain Socket stream communication

use std::cell::RefCell;
use std::collections::{BTreeSet, VecDeque};
use std::rc::Rc;
use std::{cmp, slice};

use libc::{ucred, AF_UNIX};
use redox_scheme::{CallerCtx, OpenResult, RecvFdRequest};
use syscall::error::*;
use syscall::flag::*;
use syscall::schemev2::NewFdFlags;
use syscall::Error;

use crate::common::{
    get_uid_gid_from_pid, path_buf_to_str, read_msghdr_info, read_num, AncillaryData, Credential,
    DataPacket, MsgWriter, EVENT_ERR, EVENT_HUP, MIN_RECV_MSG_LEN,
};
use crate::scheme::{MsgFlags, UdsScheme};

pub type UdsStreamScheme<'sock> = UdsScheme<'sock, Socket>;

/// Unread bytes a stream socket may have queued at its peer before sends
/// block (EAGAIN when non-blocking), about Linux's default for AF_UNIX.
/// Without a limit a writer whose peer does not read grows udsd until the
/// system runs out of memory.
const SEND_LIMIT: usize = 256 * 1024;

#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct Connection {
    peer: usize,
    packets: VecDeque<DataPacket>,
    fds: VecDeque<usize>,
    /// Payload bytes in `packets` not read yet.
    queued: usize,

    is_peer_shutdown: bool,
}
impl Connection {
    fn new(peer: usize) -> Self {
        Self {
            peer,
            ..Default::default()
        }
    }

    fn drop_fds(&mut self, num_fd: usize) -> Result<()> {
        for i in 0..num_fd {
            if self.fds.pop_front().is_none() {
                eprintln!("Connection::drop_fds: Attempted to drop FD #{} of {}, but fd queue is empty. State inconsistency.", i + 1, num_fd);
                return Err(Error::new(EPROTO));
            }
        }
        Ok(())
    }

    fn can_read(&self) -> bool {
        !self.packets.is_empty() || !self.fds.is_empty() || self.is_peer_shutdown
    }

    fn serialize_to_msgstream(
        &mut self,
        scheme: &UdsScheme<Socket>,
        stream: &mut [u8],
        name_buf_size: usize,
        iov_size: usize,
        options: BTreeSet<i32>,
        peek: bool,
    ) -> Result<usize> {
        // MSG_PEEK copies without taking anything off the queue (it
        // consumed what it copied). Peeked file descriptors are not
        // passed.
        let mut name: Option<String> = None;
        let mut payload_buffer: Vec<u8> = Vec::with_capacity(iov_size);
        let mut ancillary_data_buffer: VecDeque<AncillaryData> = VecDeque::new();
        let mut total_copied_len = 0;
        let mut user_buf_offset = 0;
        let mut index = 0;

        while user_buf_offset < iov_size {
            let Some(packet) = self.packets.get_mut(index) else {
                // No more packets to read
                break;
            };

            let packet_rem_payload = &packet.payload[packet.read_offset..];

            let user_buf_rem_len = iov_size - user_buf_offset;

            let copied_len = cmp::min(packet_rem_payload.len(), user_buf_rem_len);
            if copied_len == 0 {
                // No more data to read from this packet
                break;
            }
            payload_buffer.extend_from_slice(&packet_rem_payload[..copied_len]);

            if !packet.ancillary_taken {
                if peek {
                    name = name.or_else(|| packet.ancillary_data.name.clone());
                    let mut ancillary = packet.ancillary_data.clone();
                    ancillary.num_fds = 0;
                    ancillary_data_buffer.push_back(ancillary);
                } else {
                    name = name.or_else(|| packet.ancillary_data.name.take());
                    ancillary_data_buffer.push_back(packet.ancillary_data.clone());
                    packet.ancillary_taken = true; // Mark ancillary data as taken
                }
            }

            user_buf_offset += copied_len;
            total_copied_len += copied_len;
            if peek {
                index += 1;
                continue;
            }
            packet.read_offset += copied_len;
            if packet.read_offset >= packet.payload.len() {
                // If the packet is fully read, remove it from the queue
                self.packets.pop_front();
            }
        }
        if !peek {
            self.queued = self.queued.saturating_sub(total_copied_len);
        }

        let mut msg_writer = MsgWriter::new(stream);

        msg_writer.write_name(name, name_buf_size, |path, buf| {
            scheme.fpath_inner(path, buf)
        })?;

        let full_len = cmp::min(total_copied_len, iov_size);
        msg_writer.write_payload(&payload_buffer, full_len, iov_size)?;

        let mut num_fds = 0;
        for ancillary_data in ancillary_data_buffer.iter() {
            num_fds += ancillary_data.num_fds;
        }
        if !msg_writer.write_rights(num_fds) {
            eprintln!(
                "serialize_to_msgstream: Buffer too small for SCM_RIGHTS, dropping {} FDs.",
                num_fds
            );
            self.drop_fds(num_fds)?;
        }

        for option in options {
            let result = match option {
                libc::SO_PASSCRED => {
                    let mut success = true;
                    for data in &ancillary_data_buffer {
                        if !msg_writer.write_credentials(&data.cred) {
                            success = false;
                            break;
                        }
                    }
                    success
                }
                _ => {
                    eprintln!(
                        "serialize_to_msgstream: Unsupported socket option for serialization: {}",
                        option
                    );
                    return Err(Error::new(EOPNOTSUPP));
                }
            };
            if !result {
                eprintln!("serialize_to_msgstream: Buffer too small for ancillary data, stopping further serialization.");
                break;
            }
        }

        Ok(msg_writer.len())
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum State {
    #[default]
    Unbound,
    Bound,
    Listening,
    Connecting,
    Accepted,
    Established,
    Closed,
}

#[derive(Debug)]
pub struct Socket {
    primary_id: usize,
    path: Option<String>,
    options: BTreeSet<i32>,
    flags: usize,
    state: State,
    awaiting: VecDeque<usize>,
    connection: Option<Connection>,
    ucred: ucred,
    /// shutdown(SHUT_WR) was called, or the peer has gone: further writes
    /// fail with EPIPE.
    write_shutdown: bool,
    /// The peer called shutdown(SHUT_RD): writes fail with EPIPE too, as on
    /// Linux (they were queued for a reader that would never read them).
    peer_read_shutdown: bool,
    /// Listening because bind() started it, for programs built before
    /// relibc called listen() (they never do): such a socket may still
    /// connect, as before.
    implicit_listen: bool,
    /// The peer has SEND_LIMIT unread bytes from this socket: not writable
    /// until it reads (it clears this and sends EVENT_WRITE).
    peer_full: bool,
    /// Closed while queued at a listener: kept (no fd refers to it) until
    /// accept() takes the connection or the listener closes.
    closed_before_accept: bool,
}

impl Socket {
    fn new(
        id: usize,
        path: Option<String>,
        state: State,
        options: BTreeSet<i32>,
        flags: usize,
        connection: Option<Connection>,
        ctx: &CallerCtx,
    ) -> Self {
        Self {
            primary_id: id,
            path,
            state,
            options,
            flags,
            awaiting: VecDeque::new(),
            connection,
            write_shutdown: false,
            peer_read_shutdown: false,
            implicit_listen: false,
            peer_full: false,
            closed_before_accept: false,
            //TODO: when should ucred be updated? man 7 unix for SO_PEERCRED says on connect, listen, or socketpair
            ucred: ucred {
                pid: ctx.pid as _,
                uid: ctx.uid as _,
                gid: ctx.gid as _,
            },
        }
    }

    fn events_inner(&self) -> EventFlags {
        let mut ready = EventFlags::empty();
        if let Some(connection) = &self.connection {
            if connection.can_read() {
                ready |= EVENT_READ;
            }
            if self.write_shutdown && connection.is_peer_shutdown {
                // Closed both ways (by this end's shutdown or the peer's
                // close): hang-up. It reported nothing new, so a writer
                // waiting for room at a peer that closed waited forever.
                ready |= EVENT_HUP;
            }
            // Writable also when writes fail at once (EPIPE), as on Linux
            // and the BSDs, so that no writer waits on a dead connection.
            // A hang-up is never writable (POSIX poll: POLLHUP and POLLOUT
            // are mutually exclusive); the hang-up wakes such a writer.
            if !ready.contains(EVENT_HUP)
                && (!self.peer_full || self.write_shutdown || self.peer_read_shutdown)
            {
                ready |= EVENT_WRITE;
            }
        }
        match self.state {
            State::Unbound | State::Bound if self.connection.is_none() => {
                // Not connected: reads and writes fail with ENOTCONN. It
                // reported nothing, and poll() waited.
                ready |= EVENT_ERR | EVENT_HUP;
            }
            State::Listening => {
                if !self.awaiting.is_empty() {
                    ready |= EVENT_READ;
                }
            }
            State::Closed => {
                ready |= EVENT_READ;
            }
            _ => {}
        }
        ready
    }

    fn accept(
        &mut self,
        primary_id: usize,
        awaiting_client_id: usize,
        ctx: &CallerCtx,
    ) -> Result<Self> {
        if !self.is_listening() {
            eprintln!(
                "accept(id: {}): Accept called on a non-listening socket.",
                self.primary_id
            );
            return Err(Error::new(EINVAL));
        }
        Ok(Self::new(
            primary_id,
            self.path.clone(),
            State::Established,
            self.options.clone(),
            self.flags,
            Some(Connection::new(awaiting_client_id)),
            ctx,
        ))
    }

    fn establish(&mut self, new_socket: &mut Self, peer: usize) -> Result<()> {
        if self.state != State::Connecting {
            eprintln!(
                "establish(id: {}): Cannot establish connection in state: {:?}",
                self.primary_id, self.state
            );
            return Err(Error::new(EINVAL));
        }
        self.state = State::Accepted;
        if let Some(conn) = &mut self.connection {
            if conn.peer != peer {
                // client is expecting other connection
                return Err(Error::new(EAGAIN));
            }
            conn.peer = new_socket.primary_id;
            if let Some(ref mut new_conn) = &mut new_socket.connection {
                new_conn.packets.append(&mut conn.packets);
                new_conn.fds.append(&mut conn.fds);
                new_conn.queued += std::mem::take(&mut conn.queued);
            }
        } else {
            // client is dead
            return Err(Error::new(EAGAIN));
        }
        Ok(())
    }

    fn connect(&mut self, other: &mut Socket) -> Result<()> {
        match self.state {
            State::Listening => {
                // If the socket is already listening, it can accept connections.
            }
            // Bound but listen() not called yet: refused, as on Linux.
            // (Programs built before relibc called listen() listen at bind.)
            _ => return Err(Error::new(ECONNREFUSED)),
        }
        self.connect_unchecked(other);
        Ok(())
    }

    fn connect_unchecked(&mut self, other: &mut Socket) {
        self.awaiting.push_back(other.primary_id);
        other.state = State::Connecting;
        other.connection = Some(Connection::new(self.primary_id));
    }

    fn is_listening(&self) -> bool {
        self.state == State::Listening
    }

    fn require_connection(&mut self) -> Result<&mut Connection> {
        if let Some(connection) = &mut self.connection {
            Ok(connection)
        } else {
            eprintln!(
                "Socket (id: {}): connection is None in require_connection",
                self.primary_id
            );
            Err(Error::new(EPROTO))
        }
    }

    fn require_connected_connection(&mut self, msg_flags: MsgFlags) -> Result<&mut Connection> {
        match self.state {
            State::Established | State::Accepted => self.require_connection(),
            State::Connecting => {
                if self.flags & O_NONBLOCK == O_NONBLOCK || msg_flags.nonblock() {
                    Err(Error::new(EAGAIN))
                } else {
                    Err(Error::new(EWOULDBLOCK))
                }
            }
            State::Closed => Err(Error::new(EPIPE)),
            _ => Err(Error::new(ENOTCONN)),
        }
    }

    fn start_listening(&mut self) -> Result<()> {
        if !matches!(self.state, State::Unbound | State::Bound) {
            eprintln!(
                "start_listening(id: {}): Socket cannot listen in state {:?}.",
                self.primary_id, self.state
            );
            return Err(Error::new(EINVAL));
        }
        self.state = State::Listening;
        Ok(())
    }

    fn serialize_to_msgstream(
        &mut self,
        scheme: &UdsScheme<Self>,
        msg_flags: MsgFlags,
        stream: &mut [u8],
        name_buf_size: usize,
        iov_size: usize,
    ) -> Result<usize> {
        let options = self.options.clone();
        let connection = self.require_connected_connection(msg_flags)?;
        connection.serialize_to_msgstream(
            scheme,
            stream,
            name_buf_size,
            iov_size,
            options,
            msg_flags.peek(),
        )
    }

    fn write_eof(buffer: &mut [u8]) -> Result<usize> {
        // Write EOF to the buffer
        let target = buffer.get_mut(..MIN_RECV_MSG_LEN).ok_or_else(|| {
            eprintln!("write_eof: Buffer is too small to write EOF, returning EINVAL.");
            Error::new(EINVAL)
        })?;
        target.fill(0); // Fill the buffer with zeros to indicate EOF
        Ok(MIN_RECV_MSG_LEN)
    }

    fn recvmsg_inner(
        &mut self,
        scheme: &UdsScheme<Self>,
        msg_flags: MsgFlags,
        msg_stream: &mut [u8],
    ) -> Result<usize> {
        let (prepared_name_len, prepared_whole_iov_size, _) = read_msghdr_info(msg_stream)?;

        let written_len = self.serialize_to_msgstream(
            scheme,
            msg_flags,
            msg_stream,
            prepared_name_len,
            prepared_whole_iov_size,
        )?;

        Ok(written_len)
    }

    fn accept_connection(
        scheme: &mut UdsScheme<Self>,
        listener_socket: &mut Socket,
        client_id: usize,
        ctx: &CallerCtx,
    ) -> Result<Option<OpenResult>> {
        let (new_id, new, orphan) = {
            let Ok(client_rc) = scheme.get_socket(client_id) else {
                return Ok(None); // Client socket has been closed, nothing to accept
            };
            let new_id = scheme.next_id;
            let mut new = listener_socket.accept(new_id, client_id, ctx)?;

            let mut client_socket = client_rc.borrow_mut();
            client_socket.establish(&mut new, listener_socket.primary_id)?;
            let orphan = client_socket.closed_before_accept;
            if orphan {
                // The client is gone: its data, then end of stream.
                if let Some(connection) = new.connection.as_mut() {
                    connection.is_peer_shutdown = true;
                }
                new.write_shutdown = true;
            }
            (new_id, new, orphan)
        };

        scheme.next_id += 1;
        scheme.insert_socket(new_id, Rc::new(RefCell::new(new)));
        if orphan {
            scheme.remove_socket(client_id);
        } else {
            scheme.post_fevent(client_id, EVENT_READ | EVENT_WRITE)?;
        }
        Ok(Some(OpenResult::ThisScheme {
            number: new_id,
            flags: NewFdFlags::empty(),
        }))
    }

    fn handle_accept(
        scheme: &mut UdsScheme<Self>,
        id: usize,
        socket: &mut Socket,
        ctx: &CallerCtx,
    ) -> Result<Option<OpenResult>> {
        let flags = socket.flags;
        if !socket.is_listening() {
            eprintln!(
                "socket_accept: Socket state is not Listening for id: {}",
                id
            );
            return Err(Error::new(EINVAL));
        }
        loop {
            // Try to accept a waiting connection
            let Some(client_id) = socket.awaiting.pop_front() else {
                if flags & O_NONBLOCK == O_NONBLOCK {
                    return Err(Error::new(EAGAIN));
                } else {
                    return Err(Error::new(EWOULDBLOCK));
                }
            };
            return match Self::accept_connection(scheme, socket, client_id, ctx) {
                Ok(conn) => Ok(conn),
                Err(Error { errno: EAGAIN }) => continue,
                Err(e) => Err(e),
            };
        }
    }

    // Transition a Bound or Unbound socket to the Listening state.
    fn handle_start_listening(socket_rc: &Rc<RefCell<Socket>>) -> Result<()> {
        let mut socket = socket_rc.borrow_mut();
        socket.start_listening()?;

        Ok(())
    }

    fn get_connected_peer(
        scheme: &UdsScheme<Self>,
        socket: &RefCell<Self>,
    ) -> Result<(usize, Rc<RefCell<Socket>>), Error> {
        let socket = socket.borrow();

        // Not connected: ENOTCONN, as on Linux (EPROTO, from
        // require_connection, for write and send on an unconnected socket).
        let remote_id = socket.connection.as_ref().ok_or(Error::new(ENOTCONN))?.peer;
        let remote_rc = scheme.get_socket(remote_id).map_err(|e| {
            eprintln!(
                "get_connected_peer(id: {}): Peer socket (id: {}) has vanished. Original error: {:?}",
                socket.primary_id, remote_id, e
            );
            Error::new(EPIPE)
        })?;

        if remote_rc.borrow().state == State::Closed {
            eprintln!(
                "get_connected_peer(id: {}): Attempted to interact with a closed peer (id: {}).",
                socket.primary_id, remote_id
            );
            return Err(Error::new(ECONNREFUSED));
        }

        Ok((remote_id, remote_rc.clone()))
    }
}

impl super::scheme::Socket for Socket {
    fn handle_unnamed_socket(scheme: &mut UdsScheme<Self>, flags: usize, ctx: &CallerCtx) -> usize {
        let new_id = scheme.next_id;
        let new = Socket::new(
            new_id,
            None,
            State::Unbound,
            BTreeSet::new(),
            flags,
            None,
            ctx,
        );
        scheme.insert_socket(new_id, Rc::new(RefCell::new(new)));
        scheme.next_id += 1;
        new_id
    }

    fn handle_bind(
        scheme: &mut UdsScheme<Self>,
        id: usize,
        path_buf: &[u8],
        listen_later: bool,
    ) -> Result<usize> {
        let path = path_buf_to_str(path_buf)?;

        let socket_rc = scheme.get_socket(id)?.clone();
        let path_owned: String;
        {
            let mut socket = socket_rc.borrow_mut();

            if socket.state != State::Unbound {
                eprintln!(
                    "handle_bind(id: {}): Socket is already bound or connected (state: {:?})",
                    id, socket.state
                );
                return Err(Error::new(EINVAL));
            }

            path_owned = path.to_string();
            socket.path = Some(path_owned.clone());
            socket.state = State::Bound;

            if !listen_later {
                // Built before relibc called listen(): listen now.
                socket.start_listening()?;
            }
            socket.implicit_listen = !listen_later;
        }

        Ok(0)
    }

    fn handle_connect(
        scheme: &UdsScheme<Self>,
        client_rc: &RefCell<Self>,
        listener_rc: &RefCell<Self>,
    ) -> Result<usize> {
        // connect() completes once the connection is queued at the
        // listener, as on Linux: it waited for accept(), so a program that
        // connects before its server thread accepts (CPython's
        // test_socket Unix stream tests) deadlocked. Until the accept,
        // writes are parked for the listener and reads wait.
        let listener_id = {
            let mut client = client_rc.borrow_mut();

            // Phase 1: listener is bound but not yet listening
            let mut listener = listener_rc.borrow_mut();
            let listener_id = listener.primary_id;

            match client.state {
                State::Connecting => {
                    if client
                        .connection
                        .as_ref()
                        .is_some_and(|c| c.peer == listener_id)
                    {
                        return Err(Error::new(EISCONN));
                    }
                }
                State::Established | State::Accepted => {
                    return Err(Error::new(EISCONN));
                }
                // A listening socket does not connect (EOPNOTSUPP, as on
                // Linux): it became a client, leaving its queue behind.
                State::Listening if !client.implicit_listen => {
                    return Err(Error::new(EOPNOTSUPP));
                }
                _ => {}
            }

            // Phase 2: listener is now listening
            listener.connect(&mut client)?;

            listener_id
        };
        // smoltcp sends writeable whenever a listener gets a
        // client, we'll do the same too (but also readable, why
        // not)
        scheme.post_fevent(listener_id, EVENT_READ | EVENT_WRITE)?;
        Ok(0)
    }

    fn handle_setsockopt(&mut self, option: i32, value_slice: &[u8]) -> Result<usize> {
        match option {
            libc::SO_PASSCRED => {
                let value = read_num::<i32>(value_slice)?;
                if value != 0 {
                    self.options.insert(libc::SO_PASSCRED);
                } else {
                    self.options.remove(&libc::SO_PASSCRED);
                }
                Ok(value_slice.len())
            }
            // Buffer sizes are hints (unread data is bounded by SEND_LIMIT).
            // Node sets SO_RCVBUF on every child-process pipe.
            libc::SO_SNDBUF | libc::SO_RCVBUF => {
                // FIXME: implement
                Ok(0)
            }
            // Accepted and ignored for AF_UNIX, as on Linux: CPython's
            // multiprocessing sets SO_REUSEADDR on every listener.
            libc::SO_REUSEADDR | libc::SO_REUSEPORT | libc::SO_KEEPALIVE => {
                if read_num::<i32>(value_slice)? != 0 {
                    self.options.insert(option);
                } else {
                    self.options.remove(&option);
                }
                Ok(value_slice.len())
            }
            _ => {
                eprintln!(
                    "socket_setsockopt(id: {}): Unsupported option: {}",
                    self.primary_id, option
                );
                Err(Error::new(ENOPROTOOPT))
            }
        }
    }

    fn handle_getsockopt(
        scheme: &UdsScheme<Self>,
        socket: &RefCell<Self>,
        option: i32,
        payload: &mut [u8],
    ) -> Result<usize> {
        let mut write_value = |value: &[u8]| -> Result<usize> {
            if payload.len() < value.len() {
                eprintln!(
                    "socket_getsockopt(id: {}, option: {}): payload buffer is too small. len: {} < {}",
                    socket.borrow().primary_id,
                    option,
                    payload.len(),
                    value.len()
                );
                return Err(Error::new(ENOBUFS));
            }
            payload.fill(0);
            payload[..value.len()].copy_from_slice(value);
            Ok(value.len())
        };
        match option {
            libc::SO_DOMAIN => write_value(&AF_UNIX.to_le_bytes()),
            libc::SO_PEERCRED => {
                let (_, remote_rc) = Socket::get_connected_peer(scheme, socket)?;
                let remote = remote_rc.borrow();
                write_value(unsafe {
                    slice::from_raw_parts(
                        &remote.ucred as *const ucred as *const u8,
                        size_of::<ucred>(),
                    )
                })
            }
            libc::SO_SNDBUF => {
                //TODO: default value on Linux, should we use something else?
                let value: libc::c_int = 212992;
                write_value(&value.to_le_bytes())
            }
            libc::SO_REUSEADDR | libc::SO_REUSEPORT | libc::SO_KEEPALIVE => {
                let value = libc::c_int::from(socket.borrow().options.contains(&option));
                write_value(&value.to_le_bytes())
            }
            _ => {
                eprintln!(
                    "socket_getsockopt(id: {}): Unsupported option: {}",
                    socket.borrow().primary_id,
                    option
                );
                Err(Error::new(ENOPROTOOPT))
            }
        }
    }

    fn handle_sendmsg(
        scheme: &UdsScheme<Self>,
        socket: &RefCell<Self>,
        msg_flags: MsgFlags,
        msg_stream: &[u8],
        ctx: &CallerCtx,
    ) -> Result<usize> {
        if msg_stream.is_empty() {
            eprintln!("msg_stream is empty, returning EINVAL.");
            return Err(Error::new(EINVAL));
        }

        if socket.borrow().write_shutdown || socket.borrow().peer_read_shutdown {
            return Err(Error::new(EPIPE));
        }
        let nonblocking = socket.borrow().flags & O_NONBLOCK == O_NONBLOCK || msg_flags.nonblock();
        // Data sent before accept() is parked with the connection: the
        // listener's readiness does not change, so it is not notified.
        let parked;
        let pushed = {
            let name = socket.borrow().path.clone();
            let (remote_id, remote_rc) = Socket::get_connected_peer(scheme, socket)?;
            let mut remote = remote_rc.borrow_mut();
            // Not accepted yet: park the data with the client until accept()
            // takes it, as write does. sendmsg answered ENOTCONN, which broke
            // multiprocessing's forkserver (it sends the fds right after
            // connect, before the server got round to accept()).
            parked = remote.is_listening();
            let connection = if parked {
                remote = socket.borrow_mut();
                remote.require_connection()?
            } else {
                remote.require_connected_connection(msg_flags)?
            };
            let (pid, uid, gid) = get_uid_gid_from_pid(&scheme.proc_creds_capability, ctx.pid)?;

            let mut packet = DataPacket::from_stream(
                msg_stream,
                name,
                Credential::new(pid as i32, uid as i32, gid as i32),
            )?;

            let payload_len = packet.len();

            // sendmsg(2) on `SOCK_STREAM` with zero-byte payload is a no-op
            // even if ancillary data is present. Note that this does not apply
            // to `SOCK_DGRAM`.
            if payload_len == 0 {
                return Ok(0);
            }

            // Stream sockets have a bounded buffer: wait (or EAGAIN) while
            // the peer has SEND_LIMIT unread bytes, and take only what fits
            // (a short write, as on Linux). Taking a whole large send at once
            // let a 16 MiB sendall to a peer that never reads succeed without
            // blocking, so a signal could not interrupt it.
            if connection.queued >= SEND_LIMIT {
                None
            } else {
                packet.payload.truncate(SEND_LIMIT - connection.queued);
                let taken = packet.len();
                connection.packets.push_back(packet);
                connection.queued += taken;
                Some((taken, remote_id, connection.queued >= SEND_LIMIT))
            }
        };
        let Some((bytes_written, remote_id, now_full)) = pushed else {
            socket.borrow_mut().peer_full = true;
            return Err(Error::new(if nonblocking { EAGAIN } else { EWOULDBLOCK }));
        };
        if now_full {
            socket.borrow_mut().peer_full = true;
        }

        if !parked {
            scheme.post_fevent(remote_id, EVENT_READ)?;
        }
        Ok(bytes_written)
    }

    fn handle_recvmsg(
        scheme: &UdsScheme<Self>,
        socket_rc: &RefCell<Self>,
        msg_flags: MsgFlags,
        msg_stream: &mut [u8],
    ) -> Result<usize> {
        let mut socket = socket_rc.borrow_mut();
        let flags = socket.flags;
        let connection = match &mut socket.state {
            State::Established | State::Accepted => socket.require_connection()?,
            State::Closed => {
                // Remote dropped, send EOF
                return Self::write_eof(msg_stream);
            }
            // Connected but not accepted yet: wait for data, as read does.
            // (The queue holds this end's own parked writes until accept.)
            // It answered ENOTCONN, so a Wayland client's first recvmsg
            // failed whenever the compositor had not accepted yet.
            State::Connecting => {
                return if flags & O_NONBLOCK == O_NONBLOCK || msg_flags.nonblock() {
                    Err(Error::new(EAGAIN))
                } else {
                    Err(Error::new(EWOULDBLOCK))
                };
            }
            // Not connected: ENOTCONN, as POSIX says (it was EOPNOTSUPP).
            _ => return Err(Error::new(ENOTCONN)),
        };

        if connection.packets.is_empty() {
            return if connection.is_peer_shutdown {
                // EOF, no data to read
                return Self::write_eof(msg_stream);
            } else if flags & O_NONBLOCK == O_NONBLOCK || msg_flags.nonblock() {
                Err(Error::new(EAGAIN))
            } else {
                Err(Error::new(EWOULDBLOCK))
            };
        }
        let written = Self::recvmsg_inner(&mut socket, scheme, msg_flags, msg_stream)?;
        drop(socket);
        Self::after_read(scheme, socket_rc);
        Ok(written)
    }

    fn handle_shutdown(
        scheme: &UdsScheme<Self>,
        socket_rc: &RefCell<Self>,
        how: usize,
    ) -> Result<usize> {
        let (shut_rd, shut_wr) = match how as i32 {
            libc::SHUT_RD => (true, false),
            libc::SHUT_WR => (false, true),
            libc::SHUT_RDWR => (true, true),
            _ => return Err(Error::new(EINVAL)),
        };
        let own_id = {
            let mut socket = socket_rc.borrow_mut();
            if !matches!(socket.state, State::Established | State::Accepted) {
                return Err(Error::new(ENOTCONN));
            }
            if shut_rd {
                // Pending data can still be read, then reads return EOF.
                socket.require_connection()?.is_peer_shutdown = true;
            }
            if shut_wr {
                socket.write_shutdown = true;
            }
            socket.primary_id
        };
        if shut_wr {
            // The peer reads what was already sent, then EOF. A peer that
            // has already gone away needs nothing.
            if let Ok((remote_id, remote_rc)) = Self::get_connected_peer(scheme, socket_rc) {
                if let Ok(connection) = remote_rc.borrow_mut().require_connection() {
                    connection.is_peer_shutdown = true;
                }
                scheme.post_fevent(remote_id, EVENT_READ)?;
            }
        }
        if shut_rd {
            // The peer's writes now fail with EPIPE, as on Linux: they
            // went on queueing data this end would never read.
            if let Ok((remote_id, remote_rc)) = Self::get_connected_peer(scheme, socket_rc) {
                remote_rc.borrow_mut().peer_read_shutdown = true;
                scheme.post_fevent(remote_id, EVENT_WRITE)?;
            }
            scheme.post_fevent(own_id, EVENT_READ)?;
        }
        Ok(0)
    }

    fn handle_unbind(&mut self) -> Result<usize> {
        // handle_bind starts listening at once for older programs, so
        // relibc's unbind after a failed bind (the path exists: EADDRINUSE)
        // can find Listening; no client can have found the socket yet, as
        // the path was not made.
        if !matches!(self.state, State::Bound | State::Listening) || !self.awaiting.is_empty() {
            return Err(Error::new(EINVAL));
        }

        self.state = State::Unbound;
        self.path = None;

        Ok(0)
    }

    fn handle_get_peer_name(
        scheme: &UdsScheme<Self>,
        socket: &RefCell<Self>,
        payload: &mut [u8],
    ) -> Result<usize> {
        // The peer's name even when the peer has closed, as on Linux (an
        // unnamed one if it is gone): it was EPIPE, and accept(), which
        // asks for it, failed for a client that had connected, sent and
        // closed before the server accepted (CPython test_socket Unix
        // stream tests, now that connect does not wait for accept).
        let peer_id = socket
            .borrow()
            .connection
            .as_ref()
            .map(|connection| connection.peer)
            .ok_or(Error::new(ENOTCONN))?;
        let path = scheme
            .get_socket(peer_id)
            .ok()
            .and_then(|peer| peer.borrow().path.clone())
            .unwrap_or_default();
        scheme.fpath_inner(&path, payload)
    }

    fn handle_listen(
        scheme: &mut UdsScheme<Self>,
        id: usize,
        ctx: &CallerCtx,
    ) -> Result<OpenResult> {
        loop {
            let socket_rc = scheme.get_socket(id)?.clone();
            let is_listening = socket_rc.borrow().is_listening();

            if is_listening {
                let mut socket = socket_rc.borrow_mut();
                match Self::handle_accept(scheme, id, &mut socket, ctx)? {
                    Some(result) => return Ok(result),
                    None => continue,
                }
            } else {
                // accept() on a socket that is not listening fails, as on
                // Linux (it waited forever). socketpair() queues its client
                // at an unbound socket, then accepts it here.
                if socket_rc.borrow().awaiting.is_empty() {
                    return Err(Error::new(EINVAL));
                }
                Self::handle_start_listening(&socket_rc)?;
                continue;
            }
        }
    }

    fn handle_listen_start(scheme: &mut UdsScheme<Self>, id: usize) -> Result<()> {
        let mut socket = scheme.get_socket(id)?.borrow_mut();
        match socket.state {
            // An unbound Unix socket cannot listen: no one could find it.
            State::Unbound => return Err(Error::new(EDESTADDRREQ)),
            State::Bound => socket.start_listening()?,
            State::Listening => {}
            // Connected, or closed.
            _ => return Err(Error::new(EINVAL)),
        }
        socket.implicit_listen = false;
        Ok(())
    }

    fn handle_connect_socketpair(
        scheme: &mut UdsScheme<Self>,
        id: usize,
        ctx: &CallerCtx,
    ) -> Result<OpenResult> {
        let new_id = scheme.next_id;
        let flags = scheme.get_socket(id)?.borrow().flags;
        let mut new = Socket::new(
            new_id,
            None,
            State::Connecting,
            BTreeSet::new(),
            flags,
            None,
            ctx,
        );
        {
            let socket_rc = scheme.get_socket(id)?;
            let mut socket = socket_rc.borrow_mut();

            if socket.state == State::Closed {
                eprintln!(
                    "socket_connect_socketpair: Base socket {} is already closed.",
                    id
                );
                return Err(Error::new(EPIPE));
            }
            socket.connect_unchecked(&mut new);
        }

        // smoltcp sends writeable whenever a listener gets a
        // client, we'll do the same too (but also readable,
        // why not)
        scheme.post_fevent(id, EVENT_READ | EVENT_WRITE)?;

        scheme.insert_socket(new_id, Rc::new(RefCell::new(new)));

        scheme.next_id += 1;

        Ok(OpenResult::ThisScheme {
            number: new_id,
            flags: NewFdFlags::empty(),
        })
    }

    fn handle_recvfd(&mut self) -> Result<OpenResult> {
        match self.state {
            State::Established | State::Accepted => {
                let connection = self.require_connected_connection(MsgFlags::default())?;
                let fd = connection.fds.pop_front().ok_or(Error::new(EWOULDBLOCK))?;
                Ok(OpenResult::OtherScheme { fd })
            }
            State::Closed => Err(Error::new(EPIPE)),
            State::Listening => Err(Error::new(EOPNOTSUPP)),
            _ => Err(Error::new(ENOTCONN)),
        }
    }

    fn write_inner(
        scheme: &UdsScheme<Self>,
        sender: &RefCell<Self>,
        buf: &[u8],
        ctx: &CallerCtx,
    ) -> Result<usize> {
        if sender.borrow().write_shutdown || sender.borrow().peer_read_shutdown {
            return Err(Error::new(EPIPE));
        }
        let (receiver_id, receiver_rc) = Self::get_connected_peer(scheme, sender)?;
        let parked;
        let written = {
            let mut receiver = receiver_rc.borrow_mut();
            let name = receiver.path.clone();

            parked = receiver.is_listening();
            let connection = if parked {
                // not accepted yet, park the data to client until accept() handle it
                receiver = sender.borrow_mut();
                receiver.require_connection()?
            } else {
                receiver.require_connected_connection(MsgFlags::default())?
            };

            if !buf.is_empty() && connection.queued >= SEND_LIMIT {
                drop(receiver);
                let mut sender = sender.borrow_mut();
                sender.peer_full = true;
                return Err(Error::new(if sender.flags & O_NONBLOCK == O_NONBLOCK {
                    EAGAIN
                } else {
                    EWOULDBLOCK
                }));
            }
            // Take only what fits under SEND_LIMIT (see handle_sendmsg).
            let buf = &buf[..buf.len().min(SEND_LIMIT.saturating_sub(connection.queued))];
            if !buf.is_empty() {
                connection.queued += buf.len();
                // Send readable only if it wasn't readable before
                let ancillary_data = AncillaryData::new(
                    Credential::new(ctx.pid as i32, ctx.uid as i32, ctx.gid as i32),
                    name,
                );
                let packet = DataPacket::new(buf.to_vec(), ancillary_data);
                connection.packets.push_back(packet);
            }
            buf.len()
        };

        // Parked before accept(): a second listener event for the same
        // connection was left queued after accept() took it, and a blocking
        // accept() on that stale event hung (CPython's forkserver, whose
        // clients write right after connect, then stopped reaping workers).
        if !parked {
            scheme.post_fevent(receiver_id, EVENT_READ)?;
        }

        Ok(written)
    }

    fn sendfd_inner(
        scheme: &UdsScheme<Self>,
        socket: &RefCell<Self>,
        new_fds: &[usize],
    ) -> Result<()> {
        let (receiver_id, receiver_rc) = Self::get_connected_peer(scheme, socket)?;

        let parked;
        {
            let mut receiver = receiver_rc.borrow_mut();
            // Not accepted yet: park the fds with the client (see sendmsg).
            parked = receiver.is_listening();
            let connection = if parked {
                receiver = socket.borrow_mut();
                receiver.require_connection()?
            } else {
                receiver.require_connected_connection(MsgFlags::default())?
            };
            for &new_fd in new_fds {
                connection.fds.push_back(new_fd);
            }
        }

        if !parked {
            scheme.post_fevent(receiver_id, EVENT_READ)?;
        }

        Ok(())
    }

    fn recvfd_inner(
        socket_rc: &RefCell<Self>,
        recvfd_request: &RecvFdRequest,
    ) -> Result<Vec<usize>, Result<OpenResult>> {
        let mut socket = socket_rc.borrow_mut();

        match socket.state {
            State::Established | State::Accepted => {
                let connection = socket
                    .require_connected_connection(MsgFlags::default())
                    .map_err(Err)?;

                if connection.fds.len() < recvfd_request.num_fds() && !connection.is_peer_shutdown {
                    return if socket.flags & O_NONBLOCK == O_NONBLOCK {
                        Err(Err(Error::new(EAGAIN)))
                    } else {
                        Err(Ok(OpenResult::WouldBlock))
                    };
                }

                let fds: Vec<usize> = connection
                    .fds
                    .drain(..cmp::min(connection.fds.len(), recvfd_request.num_fds()))
                    .collect();
                Ok(fds)
            }
            State::Closed => Err(Err(Error::new(EPIPE))),
            State::Listening => Err(Err(Error::new(EOPNOTSUPP))),
            _ => Err(Err(Error::new(ENOTCONN))),
        }
    }

    fn after_read(scheme: &UdsScheme<Self>, socket: &RefCell<Self>) {
        let (peer, below_limit) = match socket.borrow().connection.as_ref() {
            Some(connection) => (connection.peer, connection.queued < SEND_LIMIT),
            None => return,
        };
        // A writer that hit SEND_LIMIT can send again (its blocked send is
        // retried with the other waiting requests).
        if below_limit {
            if let Ok(peer_rc) = scheme.get_socket(peer) {
                let was_full = std::mem::replace(&mut peer_rc.borrow_mut().peer_full, false);
                if was_full {
                    let _ = scheme.post_fevent(peer, EVENT_WRITE);
                }
            }
        }
    }

    fn read_inner(&mut self, buf: &mut [u8], flags: u32) -> Result<usize> {
        let connection = match self.state {
            State::Established | State::Accepted | State::Connecting => {
                self.require_connected_connection(MsgFlags::default())?
            }
            State::Closed => return Ok(0),
            // Listening included (see handle_recvmsg).
            _ => return Err(Error::new(ENOTCONN)),
        };

        let mut total_copied_len = 0;
        let mut user_buf_offset = 0;

        while user_buf_offset < buf.len() {
            let Some(packet) = connection.packets.front_mut() else {
                // No more packets to read
                break;
            };

            let packet_rem_payload = &packet.payload[packet.read_offset..];

            let user_buf_rem_len = buf.len() - user_buf_offset;

            let copied_len = cmp::min(packet_rem_payload.len(), user_buf_rem_len);
            if copied_len == 0 {
                // No more data to read from this packet
                break;
            }
            buf[user_buf_offset..user_buf_offset + copied_len]
                .copy_from_slice(&packet_rem_payload[..copied_len]);

            if packet.read_offset == 0 {
                packet.ancillary_taken = true; // Mark ancillary data as taken
            }

            packet.read_offset += copied_len;
            user_buf_offset += copied_len;
            total_copied_len += copied_len;
            if packet.read_offset >= packet.payload.len() {
                // If the packet is fully read, remove it from the queue
                connection.packets.pop_front();
            }
        }
        connection.queued = connection.queued.saturating_sub(total_copied_len);

        if total_copied_len > 0 {
            Ok(total_copied_len)
        } else if connection.is_peer_shutdown {
            Ok(0) // EOF, no data to read
        } else if (flags as usize) & O_NONBLOCK == O_NONBLOCK {
            Err(Error::new(EAGAIN))
        } else {
            Err(Error::new(EWOULDBLOCK))
        }
    }

    fn handle_closure(scheme: &mut UdsScheme<Self>, socket_rc: Rc<RefCell<Self>>) {
        let state = socket_rc.borrow().state;
        match state {
            State::Listening => {
                Self::handle_listening_closure(scheme, socket_rc);
            }
            _ => {
                Self::handle_other_closure(scheme, socket_rc);
            }
        }
    }

    fn path(&self) -> Option<&str> {
        self.path.as_deref()
    }

    fn events(&self) -> EventFlags {
        self.events_inner()
    }

    fn get_flags(&self) -> usize {
        self.flags
    }

    fn set_flags(&mut self, flags: usize) {
        self.flags = flags;
    }
}

impl Socket {
    fn handle_listening_closure(scheme: &mut UdsScheme<Self>, socket_rc: Rc<RefCell<Socket>>) {
        // The bound file still leads here (an entrypoint handle holds the
        // socket), so mark it closed: it stayed Listening, and a later
        // connect() was queued at the dead listener and succeeded, where
        // Linux refuses it (CPython test_logging UnixSocketHandler
        // test_noserver).
        let mut socket = socket_rc.borrow_mut();
        socket.state = State::Closed;
        socket.path = None;
        let awaiting = core::mem::take(&mut socket.awaiting);
        drop(socket);

        // Notify all waiting clients about listener closure
        let mut orphans = Vec::new();
        for client_id in &awaiting {
            if let Ok(client_rc) = scheme.get_socket(*client_id) {
                {
                    let mut client = client_rc.borrow_mut();
                    client.state = State::Closed;
                    if client.closed_before_accept {
                        orphans.push(*client_id);
                        continue;
                    }
                }
                let _ = scheme.post_fevent(*client_id, EVENT_READ);
            }
        }
        for id in orphans {
            scheme.remove_socket(id);
        }
    }

    fn handle_other_closure(scheme: &mut UdsScheme<Self>, socket_rc: Rc<RefCell<Socket>>) {
        // If this is the last reference to the socket, it's safe to remove the socket path.
        let mut socket = socket_rc.borrow_mut();
        if socket.state == State::Connecting && !socket.closed_before_accept {
            // Queued at a listener, not accepted yet: keep it, with what
            // it wrote, for accept(). The server then reads that data and
            // end of stream, as on Linux; the connection disappeared, and
            // accept() waited for one that never came.
            socket.closed_before_accept = true;
            let id = socket.primary_id;
            drop(socket);
            scheme.insert_socket(id, socket_rc);
            return;
        }
        if matches!(socket.state, State::Established | State::Accepted) {
            let Ok(connection) = socket.require_connection() else {
                return;
            };
            let Ok(remote_rc) = scheme.get_socket(connection.peer) else {
                return;
            };
            let remote_id = {
                let mut remote = remote_rc.borrow_mut();
                let Ok(connection) = remote.require_connection() else {
                    return;
                };
                connection.is_peer_shutdown = true;
                // Nothing more can be written either: hang-up (poll).
                remote.write_shutdown = true;
                remote.primary_id
            };
            let _ = scheme.post_fevent(remote_id, EVENT_READ | EVENT_HUP);
        }

        socket.path = None;
        socket.state = State::Closed;
    }
}

use std::cell::RefCell;
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, VecDeque};
use std::io::{Read, Write};
use std::marker::PhantomData;
use std::ops::{Deref, DerefMut};
use std::rc::Rc;
use std::str;

use libredox::flag::CLOCK_MONOTONIC;
use libredox::protocol::SocketCall;
use redox_scheme::scheme::{register_scheme_inner, Op, SchemeSync};
use redox_scheme::{CallerCtx, OpenResult, Socket};
use scheme_utils::HandleMap;
use smoltcp::socket::AnySocket;
use syscall::data::TimeSpec;
use syscall::flag::{EVENT_READ, EVENT_WRITE};

/// EVENT_ERR (POLLERR), which this redox_syscall does not name.
const EVENT_ERR: usize = 8;
use syscall::schemev2::NewFdFlags;
use syscall::{
    Error as SyscallError, EventFlags as SyscallEventFlags, Result as SyscallResult, EINVAL,
    EOPNOTSUPP,
};

use super::{Interface, SocketSet};
use crate::router::route_table::RouteTable;
use crate::scheme::smoltcp::iface::SocketHandle;
use crate::scheme::Router;
use crate::Smolnetd;

const SO_ERROR: usize = 4;
const SO_RCVBUF: usize = 8;
const SO_SNDBUF: usize = 7;

/// Socket-level on/off options that are kept so that getsockopt() reports
/// what setsockopt() set, by their bit in `bool_opts`: SO_REUSEADDR,
/// SO_BROADCAST, SO_KEEPALIVE, SO_OOBINLINE, SO_REUSEPORT. The stack does
/// not act on them (a port can be bound again at once anyway). Getting
/// SO_REUSEADDR failed, and CPython's test support binds every test
/// socket after checking it.
fn bool_opt_bit(name: usize) -> Option<u32> {
    match name {
        2 | 6 | 9 | 10 | 15 => Some(1 << name),
        _ => None,
    }
}

/// SO_REUSEADDR's bit in `bool_opts`.
pub const SO_REUSEADDR_BIT: u32 = 1 << 2;

/// TCP_NODELAY, kept in `bool_opts` with the socket-level options (no SO_
/// option uses this bit) and applied to the TCP socket (Nagle off).
pub const TCP_NODELAY_BIT: u32 = 1 << 31;

/// A UDP socket whose address connect() picked (see the UDP
/// connect_bound): connecting again picks it again, as on Linux.
pub const AUTO_SOURCE_BIT: u32 = 1 << 30;

/// The `bool_opts` bit of the option a sockopt call names: relibc passes the
/// level as a third word for options of other levels than SOL_SOCKET.
fn opt_bit(metadata: &[u64]) -> Result<Option<u32>, SyscallError> {
    const IPPROTO_TCP: u64 = 6;
    const TCP_NODELAY: u64 = 1;
    // The metadata can come padded with zero words: only a TCP level is
    // a level of its own (any other read as SOL_SOCKET made every
    // SO_REUSEADDR fail with ENOPROTOOPT).
    match metadata.get(2) {
        Some(&IPPROTO_TCP) if metadata[1] == TCP_NODELAY => Ok(Some(TCP_NODELAY_BIT)),
        Some(&IPPROTO_TCP) => Err(SyscallError::new(syscall::ENOPROTOOPT)),
        _ => Ok(bool_opt_bit(metadata[1] as usize)),
    }
}

/// Connections a listening socket keeps for accept() at most. Past this,
/// further connections are refused until one is accepted (Linux drops
/// their SYNs and the clients retry; smoltcp answers with a reset). 8 was
/// too few: asyncio test_ssl connects 10 clients at once to a server with
/// backlog 1, and Linux takes them all. Each waiting connection holds
/// about 320 KiB of buffers.
const MAX_BACKLOG: usize = 64;

/// Whether the backlog of the listening socket `listener` holds a
/// connection that accept() can take.
pub fn backlog_ready<SocketT: SchemeSocket + AnySocket<'static>>(
    backlog: &BTreeMap<SocketHandle, VecDeque<SocketHandle>>,
    socket_set: &mut SocketSet,
    listener: SocketHandle,
) -> bool {
    backlog.get(&listener).map_or(false, |queue| {
        queue
            .iter()
            .any(|&h| socket_set.get::<SocketT>(h).accept_ready())
    })
}

pub struct Context {
    pub iface: Interface,
    pub route_table: Rc<RefCell<RouteTable>>,
}

pub struct NullFile {
    pub flags: usize,
    pub uid: u32,
    pub gid: u32,
    pub read_enabled: bool,
    pub write_enabled: bool,
    /// Settings made before the socket is bound or connected (IP_TTL,
    /// SO_RCVTIMEO, SO_SNDTIMEO), applied when it is.
    pub hop_limit: Option<u8>,
    pub read_timeout: Option<TimeSpec>,
    pub write_timeout: Option<TimeSpec>,
    pub bool_opts: u32,
}

pub struct SocketFile<DataT> {
    pub flags: usize,
    pub data: DataT,
    pub bool_opts: u32,

    events: usize,
    socket_handle: SocketHandle,
    read_notified: bool,
    write_notified: bool,
    read_timeout: Option<TimeSpec>,
    write_timeout: Option<TimeSpec>,
    pub read_enabled: bool,
    pub write_enabled: bool,
    /// An error for the next send, receive or SO_ERROR, reported once
    /// (ECONNREFUSED: a datagram went to a closed port of this host).
    pub pending_error: Option<usize>,
}

impl<DataT> SocketFile<DataT> {
    pub fn clone_with_data(&self, data: DataT) -> SocketFile<DataT> {
        SocketFile {
            flags: self.flags,
            events: self.events,
            read_notified: false, // we still want to notify about this new socket
            write_notified: false,
            read_timeout: self.read_timeout,
            write_timeout: self.write_timeout,
            socket_handle: self.socket_handle,
            read_enabled: self.read_enabled,
            write_enabled: self.write_enabled,
            bool_opts: self.bool_opts,
            pending_error: None,
            data,
        }
    }

    pub fn new_with_data(socket_handle: SocketHandle, data: DataT) -> SocketFile<DataT> {
        SocketFile {
            flags: 0,
            events: 0,
            read_notified: false,
            write_notified: false,
            read_timeout: None,
            write_timeout: None,
            read_enabled: true,
            write_enabled: true,
            bool_opts: 0,
            pending_error: None,
            socket_handle,
            data,
        }
    }
}

#[derive(Copy, Clone)]
pub enum Setting<SettingT: Copy> {
    HopLimit,
    ReadTimeout,
    WriteTimeout,
    #[allow(dead_code)]
    Other(SettingT),
}

pub struct SettingFile<SettingT: Copy> {
    fd: usize,
    socket_handle: SocketHandle,
    setting: Setting<SettingT>,
}

pub enum SchemeFile<SocketT>
where
    SocketT: SchemeSocket,
{
    Setting(SettingFile<SocketT::SettingT>),
    Socket(SocketFile<SocketT::DataT>),
}

impl<SocketT> SchemeFile<SocketT>
where
    SocketT: SchemeSocket,
{
    pub fn socket_handle(&self) -> SocketHandle {
        match *self {
            SchemeFile::Socket(SocketFile { socket_handle, .. })
            | SchemeFile::Setting(SettingFile { socket_handle, .. }) => socket_handle,
        }
    }

    /// `backlog_ready`: a connection waits in the backlog of this
    /// (listening) file, so it is readable.
    pub fn events(&mut self, socket_set: &mut SocketSet, backlog_ready: bool) -> usize
    where
        SocketT: AnySocket<'static>,
    {
        let mut revents = 0;
        let mut ready = 0;
        if let &mut SchemeFile::Socket(SocketFile {
            socket_handle,
            events,
            ref mut read_notified,
            ref mut write_notified,
            ref data,
            pending_error,
            read_enabled,
            ..
        }) = self
        {
            // POLLERR while an error is pending, until something takes it
            // (level-triggered, as on Linux).
            if pending_error.is_some() {
                ready |= EVENT_ERR;
                revents |= EVENT_ERR;
            }
            let socket = socket_set.get_mut::<SocketT>(socket_handle);

            if events & syscall::EVENT_READ.bits() == syscall::EVENT_READ.bits()
                // After shutdown(SHUT_RD) a receive ends at once.
                && (backlog_ready || !read_enabled || socket.can_recv(data) || !socket.may_recv())
            {
                ready |= EVENT_READ.bits();
                if !*read_notified {
                    *read_notified = true;
                    revents |= EVENT_READ.bits();
                }
            } else {
                *read_notified = false;
            }

            if events & syscall::EVENT_WRITE.bits() == syscall::EVENT_WRITE.bits()
                && socket.can_send()
            {
                ready |= EVENT_WRITE.bits();
                if !*write_notified {
                    *write_notified = true;
                    revents |= EVENT_WRITE.bits();
                }
            } else {
                *write_notified = false;
            }
        }
        // An event carries everything the socket is ready for, not only
        // what changed (as epoll does on Linux): a socket that became
        // readable while it could already be written reports both.
        if revents != 0 {
            ready
        } else {
            0
        }
    }
}

pub type DupResult<T> = Option<(
    SchemeFile<T>,
    Option<(SocketHandle, <T as SchemeSocket>::DataT)>,
)>;

pub trait SchemeSocket
where
    Self: ::std::marker::Sized,
{
    type SchemeDataT;
    type DataT;
    type SettingT: Copy;

    const BASE_PATH: &'static str;

    /// Whether a send or connect binds an unbound socket to a port of its
    /// own (UDP).
    const AUTOBIND: bool = false;

    fn new_scheme_data() -> Self::SchemeDataT;

    fn can_send(&self) -> bool;
    fn can_recv(&mut self, data: &Self::DataT) -> bool;
    fn may_recv(&self) -> bool;

    fn hop_limit(&self) -> u8;
    fn set_hop_limit(&mut self, hop_limit: u8);

    /// Act on the on/off options of `bool_opts` that this kind of socket
    /// implements.
    fn apply_bool_opts(&mut self, _bool_opts: u32) {}

    fn get_setting(
        file: &SocketFile<Self::DataT>,
        setting: Self::SettingT,
        buf: &mut [u8],
    ) -> SyscallResult<usize>;
    fn set_setting(
        file: &mut SocketFile<Self::DataT>,
        setting: Self::SettingT,
        buf: &[u8],
    ) -> SyscallResult<usize>;

    fn new_socket(
        sockets: &mut SocketSet,
        path: &str,
        uid: u32,
        _bool_opts: u32,
        data: &mut Self::SchemeDataT,
        context: &Context,
    ) -> SyscallResult<(SocketHandle, Self::DataT)>;

    /// connect() to `path` on a socket that bind() opened: make it connect
    /// from its address instead of whatever it does when bound (TCP:
    /// listen). Returns whether it did.
    fn connect_bound(
        &mut self,
        _data: &mut Self::DataT,
        _bool_opts: &mut u32,
        _scheme_data: &mut Self::SchemeDataT,
        _path: &str,
        _context: &Context,
    ) -> SyscallResult<bool> {
        Ok(false)
    }

    /// Whether this host refuses what `file` just sent (a datagram to a
    /// port of this host that no socket has): the next send, receive or
    /// SO_ERROR reports ECONNREFUSED, as when the ICMP port unreachable
    /// comes back on Linux.
    fn refused_by_host(
        _file: &SocketFile<Self::DataT>,
        _scheme_data: &Self::SchemeDataT,
        _context: &Context,
    ) -> bool {
        false
    }

    fn close_file(
        &self,
        file: &SchemeFile<Self>,
        data: &mut Self::SchemeDataT,
    ) -> SyscallResult<()>;

    /// Called when the last file referring to the socket is closed. Return
    /// true to keep the socket in the set until `done_closing` says so (a
    /// TCP connection still has to send what is buffered and its FIN).
    fn linger_on_close(&mut self) -> bool {
        false
    }

    /// Whether a lingering socket has finished and can be removed.
    fn done_closing(&self) -> bool {
        true
    }

    /// For a listening file whose socket has taken a connection: a new
    /// socket to listen in its place, so that the next connection is not
    /// refused while this one waits for accept().
    fn spawn_listener(&self, _data: &Self::DataT) -> Option<Self> {
        None
    }

    /// A connection in a backlog that accept() can take.
    fn accept_ready(&self) -> bool {
        false
    }

    /// A connection in a backlog that went away before accept().
    fn accept_dead(&self) -> bool {
        false
    }

    /// The data of the file for a connection accepted from the backlog of
    /// a listening file with `data`.
    fn accepted_data(_data: &Self::DataT, _scheme_data: &mut Self::SchemeDataT) -> Option<Self::DataT> {
        None
    }

    fn write_buf(&mut self, file: &mut SocketFile<Self::DataT>, buf: &[u8])
        -> SyscallResult<usize>;

    fn read_buf(
        &mut self,
        file: &mut SocketFile<Self::DataT>,
        buf: &mut [u8],
    ) -> SyscallResult<usize>;

    fn fpath(&self, file: &SchemeFile<Self>, buf: &mut [u8]) -> SyscallResult<usize>;

    fn dup(
        sockets: &mut SocketSet,
        file: &mut SchemeFile<Self>,
        path: &str,
        data: &mut Self::SchemeDataT,
    ) -> SyscallResult<DupResult<Self>>;

    fn handle_get_peer_name(
        &self,
        file: &SchemeFile<Self>,
        payload: &mut [u8],
    ) -> SyscallResult<usize>;

    fn handle_shutdown(&mut self, file: &mut SchemeFile<Self>, how: usize) -> SyscallResult<usize>;

    fn handle_recvmsg(
        &mut self,
        file: &mut SchemeFile<Self>,
        payload: &mut [u8],
        flags: usize,
    ) -> SyscallResult<usize>;

    fn get_sock_opt(
        &self,
        _file: &SchemeFile<Self>,
        _name: usize,
        _buf: &mut [u8],
    ) -> SyscallResult<usize> {
        // Return Err for default implementation
        Err(SyscallError::new(syscall::ENOPROTOOPT))
    }

    #[expect(
        unused_variables,
        reason = "Only UDP needs to verify the path before duplicating in case of accept on a null socket"
    )]
    fn validate_dup(path: &str) -> SyscallResult<()> {
        Ok(())
    }
}

pub enum Handle<SocketT>
where
    SocketT: SchemeSocket,
{
    SchemeRoot,
    Null(NullFile),
    /// A setting (hop_limit, read_timeout, write_timeout) of the null
    /// socket `fd`.
    NullSetting {
        fd: usize,
        setting: Setting<SocketT::SettingT>,
    },
    File(SchemeFile<SocketT>),
}

pub struct SocketScheme<SocketT>
where
    SocketT: SchemeSocket + AnySocket<'static>,
{
    pub handles: HandleMap<Handle<SocketT>>,
    ref_counts: BTreeMap<SocketHandle, usize>,
    /// Sockets closed by every file but still finishing (TCP: sending the
    /// rest of the data and the FIN), with when they were closed.
    lingering: Vec<(SocketHandle, std::time::Instant)>,
    /// Connections taken by a listening socket and not accepted yet, by
    /// the socket listening in its place (the one its files refer to).
    pub backlog: BTreeMap<SocketHandle, VecDeque<SocketHandle>>,
    context: Context,
    pub socket_set: Rc<RefCell<SocketSet>>,
    pub scheme_file: Socket,
    scheme_data: SocketT::SchemeDataT,
    _phantom_socket: PhantomData<SocketT>,
}

impl<SocketT> SocketScheme<SocketT>
where
    SocketT: SchemeSocket + AnySocket<'static>,
{
    /// Removes lingering sockets that have finished closing, or that have
    /// lingered for a minute (a peer that stopped answering).
    pub fn reap_lingering(&mut self) {
        if self.lingering.is_empty() {
            return;
        }
        let mut socket_set = self.socket_set.borrow_mut();
        self.lingering.retain(|&(handle, since)| {
            let done = socket_set.get::<SocketT>(handle).done_closing()
                || since.elapsed() > std::time::Duration::from_secs(60);
            if done {
                socket_set.remove(handle);
            }
            !done
        });
    }

    /// Moves each connection a listening socket has taken to its backlog
    /// and has a new socket listen in its place. Without this a listening
    /// file had one socket: from a connection's SYN until accept() nothing
    /// listened, and other clients were refused (multiprocessing managers,
    /// whose clients connect at once).
    pub fn refill_listeners(&mut self) {
        let socket_set = self.socket_set.clone();
        self.refill_listeners_in(&mut socket_set.borrow_mut());
    }

    /// `refill_listeners` with the socket set already borrowed (between
    /// two packets of one poll).
    pub fn refill_listeners_in(&mut self, socket_set: &mut SocketSet) {
        let mut swaps = Vec::new();
        {
            for queue in self.backlog.values_mut() {
                queue.retain(|&h| {
                    let dead = socket_set.get::<SocketT>(h).accept_dead();
                    if dead {
                        socket_set.remove(h);
                    }
                    !dead
                });
            }
            for (_, handle) in self.handles.iter() {
                let Handle::File(SchemeFile::Socket(file)) = handle else {
                    continue;
                };
                let old = file.socket_handle;
                if swaps.iter().any(|&(o, _)| o == old)
                    || self.backlog.get(&old).map_or(0, |q| q.len()) >= MAX_BACKLOG
                {
                    continue;
                }
                if let Some(listener) = socket_set.get::<SocketT>(old).spawn_listener(&file.data) {
                    swaps.push((old, socket_set.add(listener)));
                }
            }
        }
        for (old, new) in swaps {
            self.backlog.entry(old).or_default().push_back(old);
            self.retarget(old, new);
        }
    }

    /// Points the files (and settings) on socket `old` at `new`, with
    /// their references and its backlog.
    fn retarget(&mut self, old: SocketHandle, new: SocketHandle) {
        for (_, handle) in self.handles.iter_mut() {
            match handle {
                Handle::File(SchemeFile::Socket(SocketFile { socket_handle, .. }))
                | Handle::File(SchemeFile::Setting(SettingFile { socket_handle, .. }))
                    if *socket_handle == old =>
                {
                    *socket_handle = new
                }
                _ => {}
            }
        }
        if let Some(count) = self.ref_counts.remove(&old) {
            *self.ref_counts.entry(new).or_insert(0) += count;
        }
        if let Some(queue) = self.backlog.remove(&old) {
            self.backlog.insert(new, queue);
        }
    }

    pub fn new(
        name: &str,
        iface: Interface,
        route_table: Rc<RefCell<RouteTable>>,
        socket_set: Rc<RefCell<SocketSet>>,
        scheme_file: Socket,
    ) -> SyscallResult<SocketScheme<SocketT>> {
        let mut scheme = SocketScheme {
            handles: HandleMap::new(),
            ref_counts: BTreeMap::new(),
            lingering: Vec::new(),
            backlog: BTreeMap::new(),
            socket_set,
            scheme_data: SocketT::new_scheme_data(),
            scheme_file,
            _phantom_socket: PhantomData,
            context: Context { iface, route_table },
        };
        let cap_id = scheme.scheme_root()?;
        register_scheme_inner(&scheme.scheme_file, name, cap_id)?;
        Ok(scheme)
    }

    pub fn handle_block(&mut self, op: &Op) -> SyscallResult<Option<TimeSpec>> {
        let fd = op.file_id().expect("op is not fd based request");
        let (read_timeout, write_timeout) = {
            let handle = self.handles.get(fd)?;

            if let Handle::File(SchemeFile::Socket(ref scheme_file)) = *handle {
                Ok((scheme_file.read_timeout, scheme_file.write_timeout))
            } else {
                Err(SyscallError::new(syscall::EBADF))
            }
        }?;

        let mut timeout = match op {
            Op::Read(_) => read_timeout,
            Op::Write(_) => write_timeout,
            _ => None,
        };

        if let Some(ref mut timeout) = timeout {
            let cur_time = libredox::call::clock_gettime(CLOCK_MONOTONIC)?;
            *timeout = add_time(
                timeout,
                &TimeSpec {
                    tv_sec: cur_time.tv_sec,
                    tv_nsec: cur_time.tv_nsec as i32,
                },
            )
        }

        Ok(timeout)
    }

    fn get_setting(
        &mut self,
        fd: usize,
        setting: Setting<SocketT::SettingT>,
        buf: &mut [u8],
    ) -> SyscallResult<usize> {
        let file = self.handles.get_mut(fd)?;

        let file = match *file {
            Handle::File(SchemeFile::Socket(ref mut file)) => file,
            Handle::Null(ref null) => {
                return match setting {
                    Setting::HopLimit => match buf.get_mut(0) {
                        Some(hop_limit) => {
                            *hop_limit = null.hop_limit.unwrap_or(64);
                            Ok(1)
                        }
                        None => Err(SyscallError::new(syscall::EIO)),
                    },
                    Setting::ReadTimeout | Setting::WriteTimeout => {
                        let timeout = match setting {
                            Setting::ReadTimeout => null.read_timeout,
                            _ => null.write_timeout,
                        };
                        match timeout {
                            Some(timespec) if buf.len() >= size_of::<TimeSpec>() => {
                                timespec.deref().read(buf).map_err(|err| {
                                    SyscallError::new(err.raw_os_error().unwrap_or(syscall::EIO))
                                })
                            }
                            _ => Ok(0),
                        }
                    }
                    Setting::Other(_) => Err(SyscallError::new(syscall::EINVAL)),
                };
            }
            _ => return Err(SyscallError::new(syscall::EBADF)),
        };

        match setting {
            Setting::Other(setting) => SocketT::get_setting(file, setting, buf),
            Setting::HopLimit => {
                if let Some(hop_limit) = buf.get_mut(0) {
                    let socket_set = self.socket_set.borrow();
                    let socket = socket_set.get::<SocketT>(file.socket_handle);
                    *hop_limit = socket.hop_limit();
                    Ok(1)
                } else {
                    Err(SyscallError::new(syscall::EIO))
                }
            }
            Setting::ReadTimeout | Setting::WriteTimeout => {
                let timespec = match (setting, file.read_timeout, file.write_timeout) {
                    (Setting::ReadTimeout, Some(read_timeout), _) => read_timeout,
                    (Setting::WriteTimeout, _, Some(write_timeout)) => write_timeout,
                    _ => {
                        return Ok(0);
                    }
                };

                if buf.len() < size_of::<TimeSpec>() {
                    Ok(0)
                } else {
                    let count = timespec.deref().read(buf).map_err(|err| {
                        SyscallError::new(err.raw_os_error().unwrap_or(syscall::EIO))
                    })?;
                    Ok(count)
                }
            }
        }
    }

    fn update_setting(
        &mut self,
        fd: usize,
        setting: Setting<SocketT::SettingT>,
        buf: &[u8],
    ) -> SyscallResult<usize> {
        let file = self.handles.get_mut(fd)?;
        let file = match *file {
            Handle::File(SchemeFile::Socket(ref mut file)) => file,
            Handle::Null(ref mut null) => {
                return match setting {
                    Setting::HopLimit => match buf.first() {
                        Some(&hop_limit) => {
                            null.hop_limit = Some(hop_limit);
                            Ok(1)
                        }
                        None => Err(SyscallError::new(syscall::EIO)),
                    },
                    Setting::ReadTimeout | Setting::WriteTimeout => {
                        let mut timespec = TimeSpec::default();
                        let (timeout, count) = if buf.len() < size_of::<TimeSpec>() {
                            (None, 0)
                        } else {
                            let count = timespec.deref_mut().write(buf).map_err(|err| {
                                SyscallError::new(err.raw_os_error().unwrap_or(syscall::EIO))
                            })?;
                            if timespec.tv_sec == 0 && timespec.tv_nsec == 0 {
                                (None, 0)
                            } else {
                                (Some(timespec), count)
                            }
                        };
                        match setting {
                            Setting::ReadTimeout => null.read_timeout = timeout,
                            _ => null.write_timeout = timeout,
                        }
                        Ok(count)
                    }
                    Setting::Other(_) => Err(SyscallError::new(syscall::EINVAL)),
                };
            }
            _ => return Err(SyscallError::new(syscall::EBADF)),
        };
        match setting {
            Setting::ReadTimeout | Setting::WriteTimeout => {
                let (timeout, count) = {
                    if buf.len() < size_of::<TimeSpec>() {
                        (None, 0)
                    } else {
                        let mut timespec = TimeSpec::default();
                        let count = timespec.deref_mut().write(buf).map_err(|err| {
                            SyscallError::new(err.raw_os_error().unwrap_or(syscall::EIO))
                        })?;
                        if timespec.tv_nsec == 0 && timespec.tv_sec == 0 {
                            (None, 0) // disable timeout
                        } else {
                            (Some(timespec), count)
                        }
                    }
                };
                match setting {
                    Setting::ReadTimeout => {
                        file.read_timeout = timeout;
                    }
                    Setting::WriteTimeout => {
                        file.write_timeout = timeout;
                    }
                    _ => {}
                };
                Ok(count)
            }
            Setting::HopLimit => {
                if let Some(hop_limit) = buf.first() {
                    let mut socket_set = self.socket_set.borrow_mut();
                    let socket = socket_set.get_mut::<SocketT>(file.socket_handle);
                    socket.set_hop_limit(*hop_limit);
                    Ok(1)
                } else {
                    Err(SyscallError::new(syscall::EIO))
                }
            }
            Setting::Other(setting) => SocketT::set_setting(file, setting, buf),
        }
    }

    fn call_inner(
        &mut self,
        fd: usize,
        payload: &mut [u8],
        metadata: &[u64],
        _ctx: &CallerCtx,
    ) -> SyscallResult<usize> {
        // metadata to Vec<u8>
        let Some(verb) = SocketCall::try_from_raw(metadata[0] as usize) else {
            warn!("Invalid verb in metadata: {:?}", metadata);
            return Err(SyscallError::new(EINVAL));
        };
        match verb {
            // TODO
            // SocketCall::Bind => self.handle_bind(id, &payload),
            // SocketCall::Connect => self.handle_connect(id, &payload),
            SocketCall::SetSockOpt => {
                let Some(bit) = opt_bit(metadata)? else {
                    // Others are accepted and ignored.
                    return Ok(0);
                };
                let value = payload
                    .get(..4)
                    .ok_or(SyscallError::new(EINVAL))?
                    .iter()
                    .any(|&b| b != 0);
                let set = |bool_opts: &mut u32| {
                    if value {
                        *bool_opts |= bit;
                    } else {
                        *bool_opts &= !bit;
                    }
                };
                match self.handles.get_mut(fd)? {
                    Handle::Null(null) => set(&mut null.bool_opts),
                    Handle::File(SchemeFile::Socket(file)) => {
                        set(&mut file.bool_opts);
                        self.socket_set
                            .borrow_mut()
                            .get_mut::<SocketT>(file.socket_handle)
                            .apply_bool_opts(file.bool_opts);
                    }
                    _ => return Err(SyscallError::new(syscall::EBADF)),
                }
                Ok(0)
            }
            SocketCall::GetSockOpt => {
                if metadata.get(1) == Some(&(SO_ERROR as u64)) {
                    let errno = match self.handles.get_mut(fd)? {
                        Handle::File(SchemeFile::Socket(file)) => file.pending_error.take(),
                        _ => None,
                    };
                    let bytes = (errno.unwrap_or(0) as i32).to_ne_bytes();
                    payload
                        .get_mut(..bytes.len())
                        .ok_or(SyscallError::new(EINVAL))?
                        .copy_from_slice(&bytes);
                    return Ok(bytes.len());
                }
                if let Some(bit) = opt_bit(metadata)? {
                    let bool_opts = match self.handles.get(fd)? {
                        Handle::Null(null) => null.bool_opts,
                        Handle::File(SchemeFile::Socket(file)) => file.bool_opts,
                        _ => return Err(SyscallError::new(syscall::EBADF)),
                    };
                    let bytes = i32::from(bool_opts & bit != 0).to_ne_bytes();
                    payload
                        .get_mut(..bytes.len())
                        .ok_or(SyscallError::new(EINVAL))?
                        .copy_from_slice(&bytes);
                    return Ok(bytes.len());
                }
                let handle = self.handles.get_mut(fd)?;

                match *handle {
                    Handle::File(ref mut file) => {
                        let mut socket_set = self.socket_set.borrow_mut();
                        let socket = socket_set.get_mut::<SocketT>(file.socket_handle());
                        SocketT::get_sock_opt(socket, file, metadata[1] as usize, payload)
                    }
                    Handle::Null(_) => {
                        // TODO
                        // The socket exists but hasn't been bound/connected yet.
                        // We return default values for buffer sizes to satisfy apps like iperf3.
                        // Figure out maybe a better way?
                        let name = metadata[1] as usize;
                        if name == SO_RCVBUF || name == SO_SNDBUF {
                            let val: i32 = (Router::MTU * Smolnetd::SOCKET_BUFFER_SIZE) as i32;
                            let bytes = val.to_ne_bytes();

                            if payload.len() < bytes.len() {
                                return Err(SyscallError::new(syscall::EINVAL));
                            }
                            payload[..bytes.len()].copy_from_slice(&bytes);
                            Ok(bytes.len())
                        } else {
                            Err(SyscallError::new(syscall::EINVAL))
                        }
                    }
                    Handle::SchemeRoot | Handle::NullSetting { .. } => {
                        Err(SyscallError::new(syscall::EBADF))
                    }
                }
            }
            // SocketCall::SendMsg => self.handle_sendmsg(id, payload, ctx),
            // SocketCall::Unbind => self.handle_unbind(id),
            // SocketCall::GetToken => self.handle_get_token(id, payload),
            SocketCall::GetPeerName => {
                let file = self.handles.get_mut(fd)?;

                let file = match *file {
                    Handle::File(ref mut f) => f,
                    // Not bound or connected yet. EBADF made ssl's
                    // wrap_socket() of an unconnected socket fail.
                    Handle::Null(_) => return Err(SyscallError::new(syscall::ENOTCONN)),
                    _ => return Err(SyscallError::new(syscall::EBADF)),
                };
                let mut socket_set = self.socket_set.borrow_mut();
                let socket = socket_set.get_mut::<SocketT>(file.socket_handle());

                SocketT::handle_get_peer_name(socket, file, payload)
            }
            SocketCall::RecvMsg => {
                let flags = metadata[1] as usize;
                let handle = self.handles.get_mut(fd)?;

                match *handle {
                    Handle::File(ref mut file) => {
                        if let SchemeFile::Socket(SocketFile { pending_error, .. }) = file {
                            if let Some(errno) = pending_error.take() {
                                return Err(SyscallError::new(errno as i32));
                            }
                        }
                        let mut socket_set = self.socket_set.borrow_mut();
                        let socket = socket_set.get_mut::<SocketT>(file.socket_handle());

                        SocketT::handle_recvmsg(socket, file, payload, flags)
                    }
                    // A datagram socket that is not bound yet has nothing
                    // to receive, as one that is bound has nothing yet.
                    Handle::Null(ref null) if SocketT::AUTOBIND => {
                        if null.flags & syscall::O_NONBLOCK != 0
                            || flags & libredox::flag::MSG_DONTWAIT as usize != 0
                        {
                            Err(SyscallError::new(syscall::EAGAIN))
                        } else {
                            Err(SyscallError::new(syscall::EWOULDBLOCK))
                        }
                    }
                    Handle::Null(_) => Err(SyscallError::new(syscall::ENOTCONN)),
                    Handle::SchemeRoot | Handle::NullSetting { .. } => {
                        Err(SyscallError::new(syscall::EBADF))
                    }
                }
            }

            SocketCall::Shutdown => {
                let how = metadata[1] as usize;

                match self.handles.get_mut(fd)? {
                    Handle::File(file) => {
                        let mut socket_set = self.socket_set.borrow_mut();
                        let socket = socket_set.get_mut::<SocketT>(file.socket_handle());

                        SocketT::handle_shutdown(socket, file, how)
                    }
                    // Shutting down a datagram socket that has no peer.
                    Handle::Null(_) if SocketT::AUTOBIND => {
                        return Err(SyscallError::new(syscall::ENOTCONN));
                    }
                    Handle::Null(null_file) => {
                        match how {
                            0 => null_file.read_enabled = false,
                            1 => null_file.write_enabled = false,
                            2 => {
                                null_file.read_enabled = false;
                                null_file.write_enabled = false;
                            }
                            _ => return Err(SyscallError::new(EINVAL)),
                        }
                        Ok(0)
                    }
                    Handle::SchemeRoot | Handle::NullSetting { .. } => {
                        Err(SyscallError::new(syscall::EBADF))
                    }
                }
            }
            _ => Err(SyscallError::new(EOPNOTSUPP)),
        }
    }

    fn open_inner(
        &mut self,
        path: &str,
        flags: usize,
        uid: u32,
        gid: u32,
        read_enabled: bool,
        write_enabled: bool,
        bool_opts: u32,
    ) -> SyscallResult<OpenResult> {
        if path.is_empty() {
            let null = NullFile {
                flags,
                uid,
                gid,
                read_enabled,
                write_enabled,
                hop_limit: None,
                read_timeout: None,
                write_timeout: None,
                bool_opts: 0,
            };

            let id = self.handles.insert(Handle::Null(null));

            Ok(OpenResult::ThisScheme {
                number: id,
                flags: NewFdFlags::empty(),
            })
        } else {
            let (socket_handle, data) = SocketT::new_socket(
                &mut self.socket_set.borrow_mut(),
                path,
                uid,
                bool_opts,
                &mut self.scheme_data,
                &self.context,
            )?;

            let file = SchemeFile::Socket(SocketFile {
                flags,
                events: 0,
                socket_handle,
                read_notified: false,
                write_notified: false,
                write_timeout: None,
                read_timeout: None,
                read_enabled,
                write_enabled,
                bool_opts: 0,
                pending_error: None,
                data,
            });

            self.ref_counts.insert(socket_handle, 1);
            let id = self.handles.insert(Handle::File(file));

            Ok(OpenResult::ThisScheme {
                number: id,
                flags: NewFdFlags::empty(),
            })
        }
    }
}

impl<SocketT> SchemeSync for SocketScheme<SocketT>
where
    SocketT: SchemeSocket + AnySocket<'static>,
{
    fn scheme_root(&mut self) -> SyscallResult<usize> {
        Ok(self.handles.insert(Handle::SchemeRoot))
    }

    fn openat(
        &mut self,
        fd: usize,
        path: &str,
        flags: usize,
        _fcntl_flags: u32,
        ctx: &CallerCtx,
    ) -> SyscallResult<OpenResult> {
        match self.handles.get(fd)? {
            Handle::SchemeRoot => self.open_inner(path, flags, ctx.uid, ctx.gid, true, true, 0),
            _ => Err(SyscallError::new(syscall::EACCES)),
        }
    }

    fn call(
        &mut self,
        id: usize,
        payload: &mut [u8],
        metadata: &[u64],
        ctx: &CallerCtx,
    ) -> SyscallResult<usize> {
        self.call_inner(id, payload, metadata, ctx)
    }

    fn on_close(&mut self, fd: usize) {
        let Some(handle) = self.handles.remove(fd) else {
            return;
        };

        // incorrect, and kernel can't send close until all references are gone
        /*self.wait_queue.retain(
            |&WaitHandle {
                 packet: SyscallPacket { a, .. },
                 ..
             }| a != fd,
        );*/

        match handle {
            Handle::SchemeRoot => (),
            Handle::Null(_) | Handle::NullSetting { .. } => (),
            Handle::File(scheme_file) => {
                let socket_handle = scheme_file.socket_handle();
                let mut socket_set = self.socket_set.borrow_mut();

                let socket = socket_set.get_mut::<SocketT>(socket_handle);
                let _ = socket.close_file(&scheme_file, &mut self.scheme_data);

                let remove = match self.ref_counts.entry(socket_handle) {
                    Entry::Vacant(_) => {
                        warn!("Closing a socket_handle with no ref");
                        true
                    }
                    Entry::Occupied(mut e) => {
                        if *e.get() == 0 {
                            warn!("Closing a socket_handle with no ref");
                            e.remove();
                            true
                        } else {
                            *e.get_mut() -= 1;
                            if *e.get() == 0 {
                                e.remove();
                                true
                            } else {
                                false
                            }
                        }
                    }
                };

                if remove {
                    // Connections nobody will accept.
                    for h in self.backlog.remove(&socket_handle).unwrap_or_default() {
                        socket_set.remove(h);
                    }
                    if socket_set
                        .get_mut::<SocketT>(socket_handle)
                        .linger_on_close()
                    {
                        self.lingering
                            .push((socket_handle, std::time::Instant::now()));
                    } else {
                        socket_set.remove(socket_handle);
                    }
                }
            }
        }
    }

    fn write(
        &mut self,
        fd: usize,
        buf: &[u8],
        _offset: u64,
        _fcntl_flags: u32,
        _ctx: &CallerCtx,
    ) -> SyscallResult<usize> {
        let (fd, setting) = {
            let file = self.handles.get_mut(fd)?;

            match *file {
                Handle::File(SchemeFile::Setting(ref setting_handle)) => {
                    (setting_handle.fd, setting_handle.setting)
                }
                Handle::NullSetting { fd, setting } => (fd, setting),
                Handle::File(SchemeFile::Socket(ref mut file)) => {
                    if let Some(errno) = file.pending_error.take() {
                        return Err(SyscallError::new(errno as i32));
                    }
                    let mut socket_set = self.socket_set.borrow_mut();
                    let socket = socket_set.get_mut::<SocketT>(file.socket_handle);
                    let ret = SocketT::write_buf(socket, file, buf);
                    if ret.is_ok() && SocketT::refused_by_host(file, &self.scheme_data, &self.context) {
                        file.pending_error = Some(syscall::ECONNREFUSED as usize);
                    }
                    // A writer waits for EVENT_WRITE after EAGAIN or a short
                    // write, when the buffer is full: its drain must be
                    // reported even if no notify saw it full (loopback can
                    // drain it within one poll). A write that left room is
                    // no new edge: every send posted EVENT_WRITE again, so an
                    // edge-triggered epoll got EPOLLOUT alone for a socket
                    // that became readable just after (test_epoll).
                    let would_block = matches!(&ret, Err(e) if e.errno == syscall::EWOULDBLOCK || e.errno == syscall::EAGAIN);
                    if would_block || !socket.can_send() {
                        file.write_notified = false;
                    }
                    return ret;
                }
                // send() on a datagram socket with no peer: no address.
                Handle::Null(_) if SocketT::AUTOBIND => {
                    return Err(SyscallError::new(syscall::EDESTADDRREQ));
                }
                Handle::Null(_) => return Err(SyscallError::new(syscall::ENOTCONN)),
                _ => return Err(SyscallError::new(syscall::EBADF)),
            }
        };
        self.update_setting(fd, setting, buf)
    }

    fn read(
        &mut self,
        fd: usize,
        buf: &mut [u8],
        _offset: u64,
        _fcntl_flags: u32,
        _ctx: &CallerCtx,
    ) -> SyscallResult<usize> {
        let (fd, setting) = {
            let file = self.handles.get_mut(fd)?;
            match *file {
                Handle::File(SchemeFile::Setting(ref setting_handle)) => {
                    (setting_handle.fd, setting_handle.setting)
                }
                Handle::NullSetting { fd, setting } => (fd, setting),
                Handle::File(SchemeFile::Socket(ref mut file)) => {
                    if let Some(errno) = file.pending_error.take() {
                        return Err(SyscallError::new(errno as i32));
                    }
                    let mut socket_set = self.socket_set.borrow_mut();
                    let socket = socket_set.get_mut::<SocketT>(file.socket_handle);

                    let ret = SocketT::read_buf(socket, file, buf);
                    match ret {
                        Err(e) if e.errno == syscall::EWOULDBLOCK || e.errno == syscall::EAGAIN => {
                        }
                        _ => file.read_notified = false,
                    }

                    return ret;
                }
                Handle::Null(ref null) if SocketT::AUTOBIND => {
                    return Err(SyscallError::new(if null.flags & syscall::O_NONBLOCK != 0 {
                        syscall::EAGAIN
                    } else {
                        syscall::EWOULDBLOCK
                    }));
                }
                Handle::Null(_) => return Err(SyscallError::new(syscall::ENOTCONN)),
                _ => return Err(SyscallError::new(syscall::EBADF)),
            }
        };
        self.get_setting(fd, setting, buf)
    }

    fn dup(&mut self, fd: usize, buf: &[u8], _ctx: &CallerCtx) -> SyscallResult<OpenResult> {
        let path = str::from_utf8(buf).map_err(|_| SyscallError::new(syscall::EINVAL))?;

        let new_file = {
            let handle = self.handles.get_mut(fd)?;

            let file = match *handle {
                Handle::SchemeRoot | Handle::NullSetting { .. } => {
                    return Err(SyscallError::new(syscall::EBADF))
                }
                Handle::Null(ref null) => {
                    let (flags, uid, gid, read_enabled, write_enabled) = (
                        null.flags,
                        null.uid,
                        null.gid,
                        null.read_enabled,
                        null.write_enabled,
                    );
                    let (hop_limit, read_timeout, write_timeout, bool_opts) =
                        (null.hop_limit, null.read_timeout, null.write_timeout, null.bool_opts);

                    let path =
                        str::from_utf8(buf).map_err(|_| SyscallError::new(syscall::EINVAL))?;

                    // Settings of the socket to be: kept until it opens.
                    let setting = match path {
                        "hop_limit" => Some(Setting::HopLimit),
                        "read_timeout" => Some(Setting::ReadTimeout),
                        "write_timeout" => Some(Setting::WriteTimeout),
                        _ => None,
                    };
                    if let Some(setting) = setting {
                        let id = self.handles.insert(Handle::NullSetting { fd, setting });
                        return Ok(OpenResult::ThisScheme {
                            number: id,
                            flags: NewFdFlags::empty(),
                        });
                    }

                    SocketT::validate_dup(path)?;

                    // A send to an address (or a connect) on a socket that
                    // is not bound: bind it to a port of its own first, as
                    // other systems do. Opening a new socket for the path
                    // sent each datagram from a new port with nothing
                    // there to receive the replies.
                    let autobind = SocketT::AUTOBIND
                        && !path.is_empty()
                        && !path.starts_with('/')
                        && path != "disconnect";
                    let open_path = if autobind { "/" } else { path };

                    // dup from empty path to a new path
                    let result =
                        self.open_inner(open_path, flags, uid, gid, read_enabled, write_enabled, bool_opts)?;
                    if let OpenResult::ThisScheme { number, .. } = result {
                        if let Ok(Handle::File(SchemeFile::Socket(file))) =
                            self.handles.get_mut(number)
                        {
                            file.read_timeout = read_timeout;
                            file.write_timeout = write_timeout;
                            file.bool_opts = bool_opts;
                            let mut socket_set = self.socket_set.borrow_mut();
                            let socket = socket_set.get_mut::<SocketT>(file.socket_handle);
                            socket.apply_bool_opts(bool_opts);
                            if let Some(hop_limit) = hop_limit {
                                socket.set_hop_limit(hop_limit);
                            }
                        }
                        if autobind {
                            // The bound socket takes the place of the
                            // unbound one, then the dup goes to it.
                            if let Some(bound) = self.handles.remove(number) {
                                self.handles.insert_at(fd, bound);
                            }
                            return self.dup(fd, buf, _ctx);
                        }
                    }
                    return Ok(result);
                }
                Handle::File(ref mut file) => file,
            };

            // A bind (a "/local" path) of a socket that is already bound,
            // which the dup would have taken for a peer address.
            if path.starts_with('/') {
                return Err(SyscallError::new(syscall::EINVAL));
            }

            if let SchemeFile::Socket(ref mut socket_file) = *file {
                let mut socket_set = self.socket_set.borrow_mut();
                socket_set.get_mut::<SocketT>(socket_file.socket_handle).connect_bound(
                    &mut socket_file.data,
                    &mut socket_file.bool_opts,
                    &mut self.scheme_data,
                    path,
                    &self.context,
                )?;
            }

            let socket_handle = file.socket_handle();

            let (new_handle, update_with) = match path {
                "hop_limit" => (
                    SchemeFile::Setting(SettingFile {
                        socket_handle,
                        fd,
                        setting: Setting::HopLimit,
                    }),
                    None,
                ),
                "read_timeout" => (
                    SchemeFile::Setting(SettingFile {
                        socket_handle,
                        fd,
                        setting: Setting::ReadTimeout,
                    }),
                    None,
                ),
                "write_timeout" => (
                    SchemeFile::Setting(SettingFile {
                        socket_handle,
                        fd,
                        setting: Setting::WriteTimeout,
                    }),
                    None,
                ),
                _ => {
                    let accepted = match (path, &*file) {
                        ("listen", SchemeFile::Socket(listener)) => self
                            .backlog
                            .get_mut(&socket_handle)
                            .and_then(|queue| {
                                let socket_set = self.socket_set.borrow_mut();
                                let i = queue
                                    .iter()
                                    .position(|&h| socket_set.get::<SocketT>(h).accept_ready())?;
                                let data = SocketT::accepted_data(&listener.data, &mut self.scheme_data)?;
                                Some((queue.remove(i)?, data))
                            })
                            .map(|(conn, data)| {
                                let mut new_file = listener.clone_with_data(data);
                                new_file.socket_handle = conn;
                                new_file
                            }),
                        _ => None,
                    };
                    match accepted {
                        Some(new_file) => (SchemeFile::Socket(new_file), None),
                        None => match SocketT::dup(
                            &mut self.socket_set.borrow_mut(),
                            file,
                            path,
                            &mut self.scheme_data,
                        )? {
                            Some(some) => some,
                            None => return Err(SyscallError::new(syscall::EWOULDBLOCK)),
                        },
                    }
                }
            };

            let mut retarget = None;
            if let Some((socket_handle, data)) = update_with {
                if let SchemeFile::Socket(ref mut file) = *file {
                    retarget = Some((file.socket_handle, socket_handle));
                    file.data = data;
                }
            }
            // The file, and the others on its socket, now refer to the new
            // socket (for accept, the fresh listening socket), with their
            // references. The old one is counted for new_handle below.
            // Counting new_handle twice left every accepted connection
            // with one reference that no file held: closing it never
            // removed the socket, so no FIN was sent and its buffers leaked.
            if let Some((old, new)) = retarget {
                self.retarget(old, new);
            }
            *self
                .ref_counts
                .entry(new_handle.socket_handle())
                .or_insert(0) += 1;
            new_handle
        };

        let id = self.handles.insert(Handle::File(new_file));

        Ok(OpenResult::ThisScheme {
            number: id,
            flags: NewFdFlags::empty(),
        })
    }

    fn fevent(
        &mut self,
        fd: usize,
        events: SyscallEventFlags,
        _ctx: &CallerCtx,
    ) -> SyscallResult<SyscallEventFlags> {
        let file = self.handles.get_mut(fd)?;

        let file = match *file {
            Handle::File(ref mut f) => f,
            // Not bound or connected yet. Linux reports such a socket
            // writable, and it can be watched: epoll_ctl failed with EBADF
            // (asyncio registers a datagram socket before its first
            // sendto binds it). Binding or connecting replaces the file, so
            // nothing ever changes here.
            Handle::Null(_) => return Ok(events & SyscallEventFlags::EVENT_WRITE),
            _ => return Err(SyscallError::new(syscall::EBADF)),
        };

        match *file {
            SchemeFile::Setting(_) => return Err(SyscallError::new(syscall::EBADF)),
            SchemeFile::Socket(ref mut file) => {
                file.events = events.bits();
                file.read_notified = false; // resend missed events
                file.write_notified = false;
            }
        }
        let mut socket_set = self.socket_set.borrow_mut();
        let ready = backlog_ready::<SocketT>(&self.backlog, &mut socket_set, file.socket_handle());
        let revents = SyscallEventFlags::from_bits_retain(file.events(&mut socket_set, ready));
        Ok(revents)
    }

    fn fsync(&mut self, fd: usize, _ctx: &CallerCtx) -> SyscallResult<()> {
        {
            let _file = self.handles.get_mut(fd)?;
        }
        Ok(())
        // TODO Implement fsyncing
        // self.0.network_fsync()
    }

    fn fpath(&mut self, fd: usize, buf: &mut [u8], _ctx: &CallerCtx) -> SyscallResult<usize> {
        let file = self.handles.get_mut(fd)?;

        match *file {
            Handle::File(ref mut f) => {
                let socket_set = self.socket_set.borrow();
                let socket = socket_set.get::<SocketT>(f.socket_handle());

                socket.fpath(f, buf)
            }
            Handle::Null(_) => {
                let path = SocketT::BASE_PATH.as_bytes();
                buf[0..path.len()].copy_from_slice(path);

                Ok(path.len())
            }
            _ => Err(SyscallError::new(syscall::EBADF)),
        }
    }

    fn fstat(&mut self, fd: usize, stat: &mut syscall::data::Stat, _ctx: &CallerCtx) -> SyscallResult<()> {
        // A socket, connected or not, is S_IFSOCK (Python's set_wakeup_fd and
        // isatty-like checks fstat it). Settings handles are not sockets.
        match self.handles.get(fd)? {
            Handle::Null(_) | Handle::File(SchemeFile::Socket(_)) => {
                *stat = syscall::data::Stat {
                    st_mode: syscall::flag::MODE_SOCK | 0o777,
                    ..Default::default()
                };
                Ok(())
            }
            _ => Err(SyscallError::new(syscall::EBADF)),
        }
    }

    fn fcntl(
        &mut self,
        fd: usize,
        cmd: usize,
        arg: usize,
        _ctx: &CallerCtx,
    ) -> SyscallResult<usize> {
        let handle = self.handles.get_mut(fd)?;

        match *handle {
            Handle::File(SchemeFile::Socket(ref mut socket_file)) => match cmd {
                syscall::F_GETFL => Ok(socket_file.flags),
                syscall::F_SETFL => {
                    socket_file.flags = arg & !syscall::O_ACCMODE;
                    Ok(0)
                }
                _ => Err(SyscallError::new(syscall::EINVAL)),
            },
            Handle::Null(ref mut null) => match cmd {
                syscall::F_GETFL => Ok(null.flags),
                syscall::F_SETFL => {
                    null.flags = arg & !syscall::O_ACCMODE;
                    Ok(0)
                }
                _ => Err(SyscallError::new(syscall::EINVAL)),
            },
            _ => Err(SyscallError::new(syscall::EBADF)),
        }
    }
}

fn add_time(a: &TimeSpec, b: &TimeSpec) -> TimeSpec {
    let mut secs = a.tv_sec + b.tv_sec;
    let mut nsecs = a.tv_nsec + b.tv_nsec;

    secs += i64::from(nsecs) / 1_000_000_000;
    nsecs %= 1_000_000_000;

    TimeSpec {
        tv_sec: secs,
        tv_nsec: nsecs,
    }
}

use std::cell::{RefCell, RefMut};
use std::collections::BTreeMap;
use std::rc::Rc;
use std::str;

use libredox::protocol::TtyCall;
use redox_scheme::scheme::SchemeSync;
use redox_scheme::{CallerCtx, OpenResult, Socket};
use syscall::data::Stat;
use syscall::error::{Error, Result, EACCES, EBADF, EINVAL, EIO, ENOENT, ENOTTY, EPERM, EPIPE};
use syscall::flag::{EventFlags, MODE_CHR};
use syscall::schemev2::NewFdFlags;
use syscall::FobtainFdFlags;

/// Call verb for packet mode (TIOCPKT), after libredox's `TtyCall::Winsize`
/// (7). relibc's ioctl sends the same number.
const TTY_CALL_PACKET: u64 = 8;

/// Call verb for the controlling-terminal state, shared with relibc. A read
/// gives three native-endian u32: the session the terminal controls (0 for
/// none), the foreground process group, and flags (`SESSION_MASTER` for the
/// manager side). A write of two u32, a session id and flags, releases the
/// terminal from that session (TIOCNOTTY); `SESSION_HANGUP` sends SIGHUP and
/// SIGCONT to the foreground process group.
const TTY_CALL_SESSION: u64 = 9;
const SESSION_MASTER: u32 = 1;
const SESSION_HANGUP: u32 = 1;

use crate::controlterm::PtyControlTerm;
use crate::pgrp::PtyPgrp;
use crate::ptflow::PtFlow;
use crate::ptflush::PtFlush;
use crate::ptlock::PtyLock;
use crate::ptname::PtsName;
use crate::ptsendbreak::PtSendbreak;
use crate::pty::{Ctty, Pty};
use crate::resource::Resource;
use crate::subterm::PtySubTerm;
use crate::termios::PtyTermios;
use crate::winsize::PtyWinsize;

pub enum Handle {
    Resource(Box<dyn Resource>),
    SchemeRoot,
    /// Kept by procmgr while a session holds the terminal of the manager
    /// handle `master` as its controlling terminal (made by a "session/<sid>"
    /// dup at TIOCSCTTY).
    Session {
        master: usize,
    },
}

pub struct PtyScheme {
    socket: Rc<Socket>,
    next_id: usize,
    pub handles: BTreeMap<usize, Handle>,
}

impl PtyScheme {
    pub fn new(socket: Rc<Socket>) -> Self {
        PtyScheme {
            socket,
            next_id: 0,
            handles: BTreeMap::new(),
        }
    }

    fn get_resource_mut(&mut self, id: usize) -> Result<&mut Box<dyn Resource>> {
        match self.handles.get_mut(&id).ok_or(Error::new(EBADF))? {
            Handle::Resource(res) => Ok(res),
            Handle::SchemeRoot | Handle::Session { .. } => Err(Error::new(EBADF)),
        }
    }

    fn master_pty(&self, id: usize) -> Option<Rc<RefCell<Pty>>> {
        match self.handles.get(&id)? {
            Handle::Resource(res) if res.is_master() => res.pty().upgrade(),
            _ => None,
        }
    }

    /// The terminal that session `sid` controls.
    fn ctty_of(&self, sid: usize) -> Option<Rc<RefCell<Pty>>> {
        self.handles
            .keys()
            .filter_map(|&id| self.master_pty(id))
            .find(|pty| pty.borrow().ctty.is_some_and(|ctty| ctty.sid == sid))
    }

    /// TIOCSCTTY: makes the terminal of `old_id` the controlling terminal of
    /// session `sid`, returning the handle that keeps it so. relibc has
    /// checked that the caller leads `sid`, and that it may steal the
    /// terminal from another session.
    fn acquire_ctty(&mut self, old_id: usize, sid: usize, steal: bool) -> Result<usize> {
        let pty_lock = match self.handles.get(&old_id).ok_or(Error::new(EBADF))? {
            Handle::Resource(res) => res.pty().upgrade().ok_or(Error::new(EIO))?,
            _ => return Err(Error::new(EBADF)),
        };
        if self
            .ctty_of(sid)
            .is_some_and(|other| !Rc::ptr_eq(&other, &pty_lock))
        {
            // The session already has another controlling terminal.
            return Err(Error::new(EPERM));
        }
        let mut pty = pty_lock.borrow_mut();
        if pty.ctty.is_some_and(|ctty| ctty.sid != sid) && !steal {
            return Err(Error::new(EPERM));
        }

        let id = self.next_id;
        self.next_id += 1;
        pty.ctty = Some(Ctty { sid, handle: id });
        // The session leader's group (its id is the session's) becomes the
        // foreground process group, as on Linux.
        pty.pgrp = sid;
        let master = pty.id;
        drop(pty);
        self.handles.insert(id, Handle::Session { master });
        Ok(id)
    }
}

impl SchemeSync for PtyScheme {
    fn scheme_root(&mut self) -> Result<usize> {
        let id = self.next_id;
        self.next_id += 1;
        self.handles.insert(id, Handle::SchemeRoot);
        Ok(id)
    }

    fn openat(
        &mut self,
        dirfd: usize,
        path: &str,
        flags: usize,
        fcntl_flags: u32,
        _ctx: &CallerCtx,
    ) -> Result<OpenResult> {
        if !matches!(
            self.handles.get(&dirfd).ok_or(Error::new(EBADF))?,
            Handle::SchemeRoot
        ) {
            return Err(Error::new(EACCES));
        }

        let path = path.trim_matches('/');

        // This happens if we are passed "/scheme/pty" and not "/scheme/pty/ptmx".
        if path.is_empty() {
            return Err(Error::new(ENOENT));
        }

        let id = self.next_id;

        if let Some(sid) = path.strip_prefix("ctty/") {
            // /dev/tty: the controlling terminal of session `sid`.
            let sid = sid.parse::<usize>().or(Err(Error::new(ENOENT)))?;
            let pty = self.ctty_of(sid).ok_or(Error::new(ENOENT))?;
            self.handles.insert(
                id,
                Handle::Resource(Box::new(PtySubTerm::new(
                    Rc::downgrade(&pty),
                    flags | fcntl_flags as usize,
                ))),
            );
        } else if path == "ptmx" {
            let pty = Rc::new(RefCell::new(Pty::new(id)));
            self.handles.insert(
                id,
                Handle::Resource(Box::new(PtyControlTerm::new(pty, flags))),
            );
        } else {
            let control_term_id = path.parse::<usize>().or(Err(Error::new(EINVAL)))?;
            let pty = {
                let handle = self
                    .handles
                    .get(&control_term_id)
                    .ok_or(Error::new(ENOENT))?;

                match handle {
                    Handle::Resource(res) => res.pty(),
                    Handle::SchemeRoot | Handle::Session { .. } => {
                        return Err(Error::new(ENOENT));
                    }
                }
            };

            self.handles.insert(
                id,
                Handle::Resource(Box::new(PtySubTerm::new(pty, flags | fcntl_flags as usize))),
            );
        }

        self.next_id += 1;

        Ok(OpenResult::ThisScheme {
            number: id,
            flags: NewFdFlags::empty(),
        })
    }

    fn dup(&mut self, old_id: usize, buf: &[u8], _ctx: &CallerCtx) -> Result<OpenResult> {
        // "session/<sid>" or "session/<sid>/steal" (TIOCSCTTY)
        if let Some(rest) = buf.strip_prefix(b"session/") {
            let rest = str::from_utf8(rest).or(Err(Error::new(EINVAL)))?;
            let (sid, steal) = match rest.strip_suffix("/steal") {
                Some(sid) => (sid, true),
                None => (rest, false),
            };
            let sid = sid.parse::<usize>().or(Err(Error::new(EINVAL)))?;
            if sid == 0 {
                return Err(Error::new(EINVAL));
            }
            let id = self.acquire_ctty(old_id, sid, steal)?;
            return Ok(OpenResult::ThisScheme {
                number: id,
                flags: NewFdFlags::empty(),
            });
        }

        let handle: Box<dyn Resource> = {
            let old_handle = self.handles.get(&old_id).ok_or(Error::new(EBADF))?;

            let old_resource = match old_handle {
                Handle::Resource(res) => res,
                Handle::SchemeRoot | Handle::Session { .. } => return Err(Error::new(EBADF)),
            };

            if buf == b"pgrp" {
                Box::new(PtyPgrp::new(old_resource.pty(), old_resource.flags()))
            } else if buf == b"termios" {
                Box::new(PtyTermios::new(old_resource.pty(), old_resource.flags()))
            } else if buf == b"winsize" {
                Box::new(PtyWinsize::new(old_resource.pty(), old_resource.flags()))
            } else if buf == b"ptlock" {
                Box::new(PtyLock::new(old_resource.pty(), old_resource.flags()))
            } else if buf == b"ptsname" {
                Box::new(PtsName::new(old_resource.pty(), old_resource.flags()))
            } else if buf == b"flush" {
                Box::new(PtFlush::new(old_resource.pty(), old_resource.flags()))
            } else if buf == b"sendbreak" {
                Box::new(PtSendbreak::new(old_resource.pty(), old_resource.flags()))
            } else if buf == b"flow" {
                Box::new(PtFlow::new(old_resource.pty(), old_resource.flags()))
            } else {
                return Err(Error::new(EINVAL));
            }
        };

        let id = self.next_id;
        self.next_id += 1;
        self.handles.insert(id, Handle::Resource(handle));

        Ok(OpenResult::ThisScheme {
            number: id,
            flags: NewFdFlags::empty(),
        })
    }

    fn read(
        &mut self,
        id: usize,
        buf: &mut [u8],
        _offset: u64,
        _fcntl_flags: u32,
        _ctx: &CallerCtx,
    ) -> Result<usize> {
        let handle = self.get_resource_mut(id)?;
        handle.read(buf)
    }

    fn write(
        &mut self,
        id: usize,
        buf: &[u8],
        _offset: u64,
        _fcntl_flags: u32,
        _ctx: &CallerCtx,
    ) -> Result<usize> {
        let handle = self.get_resource_mut(id)?;
        handle.write(buf)
    }

    fn fcntl(&mut self, id: usize, cmd: usize, arg: usize, _ctx: &CallerCtx) -> Result<usize> {
        let handle = self.get_resource_mut(id)?;
        handle.fcntl(cmd, arg)
    }

    fn fevent(&mut self, id: usize, _flags: EventFlags, _ctx: &CallerCtx) -> Result<EventFlags> {
        let handle = self.get_resource_mut(id)?;
        handle.fevent()
    }

    fn fpath(&mut self, id: usize, buf: &mut [u8], _ctx: &CallerCtx) -> Result<usize> {
        let handle = self.get_resource_mut(id)?;
        handle.path(buf)
    }

    fn fstat(&mut self, id: usize, stat: &mut Stat, _ctx: &CallerCtx) -> Result<()> {
        let handle = self.handles.get(&id).ok_or(Error::new(EBADF))?;

        match handle {
            Handle::SchemeRoot | Handle::Session { .. } => return Err(Error::new(EBADF)),
            Handle::Resource(res) => {
                let pty = res.pty().upgrade().ok_or(Error::new(EPIPE))?;
                let pty = pty.borrow();
                *stat = Stat {
                    st_mode: MODE_CHR | pty.mode,
                    st_uid: pty.uid,
                    st_gid: pty.gid,
                    ..Default::default()
                };
            }
        }

        Ok(())
    }

    // As with RedoxFS, permission is checked when the terminal is opened:
    // a handle to it may change its mode and owner.
    fn fchmod(&mut self, id: usize, new_mode: u16, _ctx: &CallerCtx) -> Result<()> {
        let pty = self.get_resource_mut(id)?.pty().upgrade().ok_or(Error::new(EPIPE))?;
        pty.borrow_mut().mode = new_mode & 0o7777;
        Ok(())
    }

    fn fchown(&mut self, id: usize, new_uid: u32, new_gid: u32, _ctx: &CallerCtx) -> Result<()> {
        let pty = self.get_resource_mut(id)?.pty().upgrade().ok_or(Error::new(EPIPE))?;
        let mut pty = pty.borrow_mut();
        // -1 leaves the id as it is (chown(2)).
        if new_uid != u32::MAX {
            pty.uid = new_uid;
        }
        if new_gid != u32::MAX {
            pty.gid = new_gid;
        }
        Ok(())
    }

    fn fsync(&mut self, id: usize, _ctx: &CallerCtx) -> Result<()> {
        let handle = self.get_resource_mut(id)?;
        handle.sync()
    }

    fn on_close(&mut self, id: usize) {
        if let Some(Handle::Session { master }) = self.handles.remove(&id) {
            // procmgr let go of the terminal: the session leader exited, or
            // the session took another terminal.
            if let Some(pty) = self.master_pty(master) {
                let mut pty = pty.borrow_mut();
                if pty.ctty.is_some_and(|ctty| ctty.handle == id) {
                    pty.release_ctty(&[libredox::flag::SIGHUP as u32]);
                }
            }
        }
    }

    fn call(
        &mut self,
        id: usize,
        payload: &mut [u8],
        metadata: &[u64],
        _ctx: &CallerCtx, // Only pid and id are correct here, uid/gid are not used
    ) -> Result<usize> {
        const REQ_READ: u64 = 0;
        const REQ_WRITE: u64 = 1;
        let &[verb_raw, request] = metadata.get(0..2).ok_or(Error::new(EINVAL))? else {
            return Err(Error::new(EINVAL));
        };
        let old_handle = self.handles.get(&id).ok_or(Error::new(EBADF))?;

        let old_resource = match old_handle {
            Handle::Resource(res) => res,
            Handle::SchemeRoot | Handle::Session { .. } => return Err(Error::new(EBADF)),
        };

        if verb_raw == TTY_CALL_SESSION {
            let pty_lock = old_resource.pty().upgrade().ok_or(Error::new(EIO))?;
            let mut pty = pty_lock.borrow_mut();
            return match request {
                REQ_READ => {
                    let out = payload.get_mut(..12).ok_or(Error::new(EINVAL))?;
                    let sid = pty.ctty.map_or(0, |ctty| ctty.sid);
                    let flags = if old_resource.is_master() {
                        SESSION_MASTER
                    } else {
                        0
                    };
                    let words = [sid as u32, pty.pgrp as u32, flags];
                    for (dst, value) in out.chunks_exact_mut(4).zip(words) {
                        dst.copy_from_slice(&value.to_ne_bytes());
                    }
                    Ok(12)
                }
                REQ_WRITE => {
                    let word = |i: usize| -> Result<u32> {
                        payload
                            .get(i * 4..i * 4 + 4)
                            .and_then(|b| <[u8; 4]>::try_from(b).ok())
                            .map(u32::from_ne_bytes)
                            .ok_or(Error::new(EINVAL))
                    };
                    let (sid, flags) = (word(0)? as usize, word(1)?);
                    if !pty.ctty.is_some_and(|ctty| ctty.sid == sid) {
                        return Err(Error::new(ENOTTY));
                    }
                    if flags & SESSION_HANGUP != 0 {
                        pty.release_ctty(&[
                            libredox::flag::SIGHUP as u32,
                            libredox::flag::SIGCONT as u32,
                        ]);
                    } else {
                        pty.release_ctty(&[]);
                    }
                    Ok(8)
                }
                _ => Err(Error::new(EINVAL)),
            };
        }

        // TIOCPKT (not in libredox's TtyCall yet; relibc uses the same number):
        // payload is a native-endian u32, nonzero for packet mode.
        if verb_raw == TTY_CALL_PACKET {
            if !old_resource.is_master() {
                return Err(Error::new(ENOTTY));
            }
            let pty_lock = old_resource.pty().upgrade().ok_or(Error::new(EPIPE))?;
            let mut pty = pty_lock.borrow_mut();
            let value = payload
                .get_mut(..4)
                .and_then(|b| <&mut [u8; 4]>::try_from(b).ok())
                .ok_or(Error::new(EINVAL))?;
            return match request {
                REQ_READ => {
                    *value = u32::from(pty.packet).to_ne_bytes();
                    Ok(4)
                }
                REQ_WRITE => {
                    pty.packet = u32::from_ne_bytes(*value) != 0;
                    Ok(4)
                }
                _ => Err(Error::new(EINVAL)),
            };
        }

        let verb = TtyCall::try_from_raw(verb_raw as usize).ok_or(Error::new(EINVAL))?;

        match verb {
            TtyCall::Termios => {
                let mut termios = PtyTermios::new(old_resource.pty(), old_resource.flags());
                match request {
                    REQ_READ => termios.read(payload),
                    REQ_WRITE => termios.write(payload),
                    _ => Err(Error::new(EINVAL)),
                }
            }
            TtyCall::Flush => {
                let mut flush = PtFlush::new(old_resource.pty(), old_resource.flags());
                match request {
                    REQ_READ => flush.read(payload),
                    REQ_WRITE => flush.write(payload),
                    _ => Err(Error::new(EINVAL)),
                }
            }
            TtyCall::SendBreak => {
                let mut sendbreak = PtSendbreak::new(old_resource.pty(), old_resource.flags());
                match request {
                    REQ_READ => sendbreak.read(payload),
                    REQ_WRITE => sendbreak.write(payload),
                    _ => Err(Error::new(EINVAL)),
                }
            }
            TtyCall::Flow => {
                let mut flow = PtFlow::new(old_resource.pty(), old_resource.flags());
                match request {
                    REQ_READ => flow.read(payload),
                    REQ_WRITE => flow.write(payload),
                    _ => Err(Error::new(EINVAL)),
                }
            }
            TtyCall::PtsName => {
                let mut ptsname = PtsName::new(old_resource.pty(), old_resource.flags());
                match request {
                    REQ_READ => ptsname.read(payload),
                    REQ_WRITE => ptsname.write(payload),
                    _ => Err(Error::new(EINVAL)),
                }
            }
            TtyCall::PtLock => {
                let mut ptlock = PtyLock::new(old_resource.pty(), old_resource.flags());
                match request {
                    REQ_READ => ptlock.read(payload),
                    REQ_WRITE => ptlock.write(payload),
                    _ => Err(Error::new(EINVAL)),
                }
            }
            TtyCall::Pgrp => {
                let mut pgrp = PtyPgrp::new(old_resource.pty(), old_resource.flags());
                match request {
                    REQ_READ => pgrp.read(payload),
                    REQ_WRITE => pgrp.write(payload),
                    _ => Err(Error::new(EINVAL)),
                }
            }
            TtyCall::Winsize => {
                let mut winsize = PtyWinsize::new(old_resource.pty(), old_resource.flags());
                match request {
                    REQ_READ => winsize.read(payload),
                    REQ_WRITE => winsize.write(payload),
                    _ => Err(Error::new(EINVAL)),
                }
            }
        }
    }
    fn on_sendfd(&mut self, sendfd_request: &redox_scheme::SendFdRequest) -> Result<usize> {
        let handle = self
            .handles
            .get(&sendfd_request.id())
            .ok_or(Error::new(EBADF))?;
        match handle {
            Handle::Resource(resource) => {
                let mut new_fds = [usize::MAX];
                sendfd_request.obtain_fd(&self.socket, FobtainFdFlags::empty(), &mut new_fds)?;
                let object_handle = libredox::Fd::new(new_fds[0]);
                let pty_lock = resource.pty().upgrade().ok_or(Error::new(EIO))?;
                let mut pty: RefMut<Pty> = pty_lock.borrow_mut();
                pty.pgrp_handle = Some(object_handle);
                Ok(new_fds.len())
            }
            Handle::SchemeRoot | Handle::Session { .. } => Err(Error::new(EBADF)),
        }
    }
}

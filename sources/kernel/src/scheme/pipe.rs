use alloc::{collections::VecDeque, sync::Arc, vec::Vec};
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use syscall::{data::GlobalSchemes, CallFlags};

use hashbrown::{hash_map::DefaultHashBuilder, HashMap};

use crate::{
    context::{
        context::bulk_insert_fds,
        file::{FileDescription, InternalFlags, KernelSchemeRef, LockedFileDescription},
    },
    event,
    sync::{CleanLockToken, Mutex, RwLock, WaitCondition, L1},
    syscall::{
        data::Stat,
        error::{Error, Result, EAGAIN, EBADF, EINTR, EINVAL, ENOENT, ENXIO, EPIPE},
        flag::{
            EventFlags, EVENT_ERR, EVENT_HUP, EVENT_READ, EVENT_WRITE, MODE_FIFO, O_ACCMODE,
            O_NONBLOCK, O_RDONLY, O_RDWR, O_WRONLY,
        },
        usercopy::{UserSliceRo, UserSliceRw, UserSliceWo},
    },
};

use super::{CallerCtx, KernelScheme, OpenResult, SchemeExt, StrOrBytes};

// TODO: Preallocate a number of scheme IDs, since there can only be *one* root namespace, and
// therefore only *one* pipe scheme.
static PIPE_NEXT_ID: AtomicUsize = AtomicUsize::new(0);

enum Handle {
    Pipe(Arc<Pipe>),
    SchemeRoot,
}

// TODO: SLOB?
static PIPES: RwLock<L1, HashMap<usize, Handle>> =
    RwLock::new(HashMap::with_hasher(DefaultHashBuilder::new()));

const MAX_QUEUE_SIZE: usize = 65536;
/// Writes of at most this many bytes go into a pipe whole (relibc's PIPE_BUF).
const PIPE_BUF: usize = 4096;

// Handle ids are keys (multiples of 4) plus the kind of end in the low
// bits: read end (0), write end (1), or both (2, a FIFO opened O_RDWR).
const WRITE_NOT_READ_BIT: usize = 1;
const READ_WRITE_BIT: usize = 2;
const KIND_MASK: usize = 3;
const ID_STEP: usize = 4;

/// Returns (can read, can write, key).
fn from_raw_id(id: usize) -> (bool, bool, usize) {
    let key = id & !KIND_MASK;
    match id & KIND_MASK {
        0 => (true, false, key),
        WRITE_NOT_READ_BIT => (false, true, key),
        READ_WRITE_BIT => (true, true, key),
        _ => (false, false, key),
    }
}

impl Pipe {
    fn new(fifo: Option<FifoName>) -> Self {
        // An anonymous pipe is born with both ends (the write end is
        // reserved for the "write" dup). A FIFO starts with neither: its
        // ends come from opens of its name.
        let ends = usize::from(fifo.is_none());
        Pipe {
            queue: Mutex::new(VecDeque::new()),
            read_condition: WaitCondition::new(),
            write_condition: WaitCondition::new(),
            readers: AtomicUsize::new(ends),
            writers: AtomicUsize::new(ends),
            had_reader: AtomicBool::new(fifo.is_none()),
            had_writer: AtomicBool::new(fifo.is_none()),
            has_run_dup: AtomicBool::new(fifo.is_some()),
            fd_queue: Mutex::new(VecDeque::new()),
            fifo,
            identity: FifoIdentity::default(),
        }
    }
    /// Every reader has gone: writes fail with EPIPE.
    fn readers_gone(&self) -> bool {
        self.readers.load(Ordering::SeqCst) == 0 && self.had_reader.load(Ordering::SeqCst)
    }
    /// Every writer has gone: reads of an empty pipe return end of file.
    fn writers_gone(&self) -> bool {
        self.writers.load(Ordering::SeqCst) == 0 && self.had_writer.load(Ordering::SeqCst)
    }
    /// Ids of handles that can read, for events: a FIFO also has O_RDWR ones.
    fn read_ids(&self, key: usize) -> impl Iterator<Item = usize> {
        core::iter::once(key).chain(self.fifo.as_ref().map(|_| key | READ_WRITE_BIT))
    }
    fn write_ids(&self, key: usize) -> impl Iterator<Item = usize> {
        core::iter::once(key | WRITE_NOT_READ_BIT)
            .chain(self.fifo.as_ref().map(|_| key | READ_WRITE_BIT))
    }
}

pub fn pipe(token: &mut CleanLockToken) -> Result<(usize, usize)> {
    // The low bits are used for the kind of end
    let id = PIPE_NEXT_ID.fetch_add(ID_STEP, Ordering::Relaxed);

    PIPES
        .write(token.token())
        .insert(id, Handle::Pipe(Arc::new(Pipe::new(None))));

    Ok((id, id | WRITE_NOT_READ_BIT))
}

/// Opens FIFO `name` of scheme root `root` (filesystems keep a root of
/// their own, so their FIFOs are theirs alone). POSIX blocks an open until
/// the other end is opened too; here the open returns at once and the
/// first read waits for a writer and the first write for a reader instead,
/// so a filesystem daemon can open FIFOs for its callers without blocking.
fn open_fifo(
    root: usize,
    name: &[u8],
    flags: usize,
    token: &mut CleanLockToken,
) -> Result<OpenResult> {
    let (name, identity) = match name.iter().position(|&b| b == b'?') {
        Some(at) => (
            &name[..at],
            Some(FifoIdentity::parse(&name[at + 1..]).ok_or(Error::new(EINVAL))?),
        ),
        None => (name, None),
    };
    if name.is_empty() {
        return Err(Error::new(ENOENT));
    }
    let (read, write, kind) = match flags & O_ACCMODE {
        O_RDONLY => (true, false, 0),
        O_WRONLY => (false, true, WRITE_NOT_READ_BIT),
        O_RDWR => (true, true, READ_WRITE_BIT),
        _ => return Err(Error::new(EINVAL)),
    };
    // POSIX: a non-blocking write-only open fails while there is no reader.
    let need_reader = write && !read && flags & O_NONBLOCK != 0;

    let (key, pipe) = {
        let mut pipes = PIPES.write(token.token());
        let found = pipes.iter().find_map(|(key, handle)| match handle {
            Handle::Pipe(pipe)
                if pipe
                    .fifo
                    .as_ref()
                    .is_some_and(|fifo| fifo.root == root && fifo.name == name) =>
            {
                Some((*key, Arc::clone(pipe)))
            }
            _ => None,
        });
        let (key, pipe) = match found {
            Some(found) => found,
            None => {
                if need_reader {
                    return Err(Error::new(ENXIO));
                }
                let key = PIPE_NEXT_ID.fetch_add(ID_STEP, Ordering::Relaxed);
                let pipe = Arc::new(Pipe::new(Some(FifoName {
                    root,
                    name: name.to_vec(),
                })));
                pipes.insert(key, Handle::Pipe(Arc::clone(&pipe)));
                (key, pipe)
            }
        };
        if need_reader && pipe.readers.load(Ordering::SeqCst) == 0 {
            return Err(Error::new(ENXIO));
        }
        if let Some(identity) = identity {
            pipe.identity.store(identity);
        }
        // Counted under the table lock: close removes a FIFO only when it
        // sees no ends under the same lock.
        if read {
            pipe.readers.fetch_add(1, Ordering::SeqCst);
            pipe.had_reader.store(true, Ordering::SeqCst);
        }
        if write {
            pipe.writers.fetch_add(1, Ordering::SeqCst);
            pipe.had_writer.store(true, Ordering::SeqCst);
        }
        (key, pipe)
    };

    // Wake ends waiting for this one (under the queue lock, so a waiter
    // that just checked cannot miss it).
    {
        let queue = pipe.queue.lock(token.token());
        let (_queue, mut token) = queue.into_split();
        if read {
            for id in pipe.write_ids(key) {
                event::trigger_locked(
                    GlobalSchemes::Pipe.scheme_id(),
                    id,
                    EVENT_WRITE,
                    token.token(),
                );
            }
            pipe.write_condition.notify_locked(token.token());
        }
        if write {
            pipe.read_condition.notify_locked(token.token());
        }
    }

    Ok(OpenResult::SchemeLocal(key | kind, InternalFlags::empty()))
}

pub fn get_pipe_stat(token: &mut CleanLockToken) -> usize {
    PIPES.read(token.token()).len()
}

pub struct PipeScheme;

impl PipeScheme {
    fn get_pipe(key: usize, token: &mut CleanLockToken) -> Result<Arc<Pipe>> {
        PIPES
            .read(token.token())
            .get(&key)
            .and_then(|handle| match handle {
                Handle::Pipe(pipe) => Some(Arc::clone(pipe)),
                _ => None,
            })
            .ok_or(Error::new(EBADF))
    }
}

impl KernelScheme for PipeScheme {
    fn scheme_root(&self, token: &mut CleanLockToken) -> Result<usize> {
        let id = PIPE_NEXT_ID.fetch_add(ID_STEP, Ordering::Relaxed);
        PIPES.write(token.token()).insert(id, Handle::SchemeRoot);
        Ok(id)
    }
    fn fevent(
        &self,
        id: usize,
        flags: EventFlags,
        token: &mut CleanLockToken,
    ) -> Result<EventFlags> {
        let (can_read, can_write, key) = from_raw_id(id);
        let pipe = Self::get_pipe(key, token)?;

        let mut ready = EventFlags::empty();

        if can_write {
            let readers_gone = pipe.readers_gone();
            // A FIFO nobody has opened for reading yet takes no data.
            let has_reader = pipe.readers.load(Ordering::SeqCst) > 0;
            if flags.contains(EVENT_WRITE)
                && (readers_gone
                    || (has_reader && pipe.queue.lock(token.token()).len() < MAX_QUEUE_SIZE))
            {
                ready |= EVENT_WRITE;
            }
            if readers_gone {
                ready |= EVENT_ERR;
            }
        }
        if can_read {
            let writers_gone = pipe.writers_gone();
            if flags.contains(EVENT_READ)
                && (!pipe.queue.lock(token.token()).is_empty() || writers_gone)
            {
                ready |= EVENT_READ;
            }
            if writers_gone {
                ready |= EVENT_HUP;
            }
        }

        Ok(ready)
    }

    fn close(&self, id: usize, token: &mut CleanLockToken) -> Result<()> {
        let (can_read, can_write, key) = from_raw_id(id);

        let pipe = match Self::get_pipe(key, token) {
            Ok(pipe) => pipe,
            Err(err) => {
                let mut pipes = PIPES.write(token.token());
                if let Some(Handle::SchemeRoot) = pipes.get(&key) {
                    pipes.remove(&key);
                    return Ok(());
                }
                return Err(err);
            }
        };
        let scheme_id = GlobalSchemes::Pipe.scheme_id();

        if can_write && pipe.writers.fetch_sub(1, Ordering::SeqCst) == 1 {
            for id in pipe.read_ids(key) {
                event::trigger(scheme_id, id, EVENT_READ | EVENT_HUP, token);
            }
            pipe.read_condition.notify(token);
        }
        if can_read && pipe.readers.fetch_sub(1, Ordering::SeqCst) == 1 {
            for id in pipe.write_ids(key) {
                event::trigger(scheme_id, id, EVENT_WRITE | EVENT_ERR, token);
            }
            pipe.write_condition.notify(token);
        }

        let no_ends = |pipe: &Pipe| {
            pipe.readers.load(Ordering::SeqCst) == 0 && pipe.writers.load(Ordering::SeqCst) == 0
        };

        if no_ends(&pipe) {
            // Checked again under the table lock: a FIFO open may have
            // found this pipe and added an end meanwhile.
            let handle = {
                let mut pipes = PIPES.write(token.token());
                if no_ends(&pipe) {
                    pipes.remove(&key)
                } else {
                    None
                }
            };
            if let Some(Handle::Pipe(pipe)) = handle
                && let Some(pipe) = Arc::into_inner(pipe)
            {
                {
                    pipe.read_condition.into_drop(token);
                }
                {
                    pipe.write_condition.into_drop(token);
                }
            }
        }

        if let Some(pipe) = Arc::into_inner(pipe) {
            {
                pipe.read_condition.into_drop(token);
            }
            {
                pipe.write_condition.into_drop(token);
            }
        }

        Ok(())
    }

    fn kdup(
        &self,
        old_id: usize,
        user_buf: UserSliceRo,
        _ctx: CallerCtx,
        token: &mut CleanLockToken,
    ) -> Result<OpenResult> {
        let (can_read, can_write, key) = from_raw_id(old_id);

        if !can_read || can_write {
            return Err(Error::new(EBADF));
        }

        let mut buf = [0_u8; 5];

        if user_buf.copy_common_bytes_to_slice(&mut buf)? < 5 || buf != *b"write" {
            return Err(Error::new(EINVAL));
        }

        let pipe = Self::get_pipe(key, token)?;

        if pipe.has_run_dup.swap(true, Ordering::SeqCst) {
            return Err(Error::new(EBADF));
        }

        // A plain SchemeLocal result would give the write end a copy of the
        // read end's description flags, so F_GETFL would report O_RDONLY for
        // it forever (F_SETFL cannot change the access mode). libuv trusts
        // F_GETFL and refuses to write to such a pipe (EPIPE). The caller
        // (relibc's pipe2) sets O_NONBLOCK etc. with F_SETFL afterwards.
        Ok(OpenResult::External(Arc::new(RwLock::new(
            FileDescription {
                pos_lock: Default::default(),
                offset: 0,
                scheme_ref: KernelSchemeRef::Global(GlobalSchemes::Pipe),
                number: key | WRITE_NOT_READ_BIT,
                flags: O_WRONLY as u32,
                internal_flags: InternalFlags::empty(),
            },
        ))))
    }
    fn kopenat(
        &self,
        id: usize,
        user_buf: StrOrBytes,
        flags: usize,
        _fcntl_flags: u32,
        _ctx: CallerCtx,
        token: &mut CleanLockToken,
    ) -> Result<OpenResult> {
        let (_, _, key) = from_raw_id(id);

        {
            let guard = PIPES.read(token.token());
            if let Some(Handle::SchemeRoot) = guard.get(&key) {
            } else if let Some(Handle::Pipe(pipe_arc)) = guard.get(&key) {
                let pipe = Arc::clone(pipe_arc);
                drop(guard);

                if user_buf.as_bytes() != b"write" {
                    return Err(Error::new(EINVAL));
                }

                if pipe.has_run_dup.swap(true, Ordering::SeqCst) {
                    return Err(Error::new(EBADF));
                }

                return Ok(OpenResult::SchemeLocal(
                    key | WRITE_NOT_READ_BIT,
                    InternalFlags::empty(),
                ));
            } else {
                return Err(Error::new(EBADF));
            }
        }

        let path = user_buf.as_str().or(Err(Error::new(EINVAL)))?;
        match path.trim_start_matches('/') {
            "" => (),
            fifo if fifo.starts_with("fifo/") && fifo.len() > 5 => {
                return open_fifo(key, &fifo.as_bytes()[5..], flags, token);
            }
            "scheme-root" => {
                let id = PIPE_NEXT_ID.fetch_add(ID_STEP, Ordering::Relaxed);
                PIPES.write(token.token()).insert(id, Handle::SchemeRoot);
                return Ok(OpenResult::SchemeLocal(id, InternalFlags::empty()));
            }
            _ => return Err(Error::new(ENOENT)),
        };

        let (read_id, _) = pipe(token)?;

        Ok(OpenResult::SchemeLocal(read_id, InternalFlags::empty()))
    }

    fn kread(
        &self,
        id: usize,
        user_buf: UserSliceWo,
        fcntl_flags: u32,
        _stored_flags: u32,
        token: &mut CleanLockToken,
    ) -> Result<usize> {
        let (can_read, _, key) = from_raw_id(id);

        if !can_read {
            return Err(Error::new(EBADF));
        }
        let pipe = Self::get_pipe(key, token)?;

        loop {
            let vec = pipe.queue.lock(token.token());
            let (mut vec, mut token) = vec.into_split();

            let (s1, s2) = vec.as_slices();
            let s1_count = core::cmp::min(user_buf.len(), s1.len());

            let (s1_dst, s2_buf) = user_buf
                .split_at(s1_count)
                .expect("s1_count <= user_buf.len()");
            s1_dst.copy_from_slice(&s1[..s1_count])?;

            let s2_count = core::cmp::min(s2_buf.len(), s2.len());
            s2_buf
                .limit(s2_count)
                .expect("s2_count <= s2_buf.len()")
                .copy_from_slice(&s2[..s2_count])?;

            let bytes_read = s1_count + s2_count;
            let _ = vec.drain(..bytes_read);

            if bytes_read > 0 {
                for id in pipe.write_ids(key) {
                    event::trigger_locked(
                        GlobalSchemes::Pipe.scheme_id(),
                        id,
                        EVENT_WRITE,
                        token.token(),
                    );
                }
                pipe.write_condition.notify_locked(token.token());

                return Ok(bytes_read);
            } else if user_buf.is_empty() {
                return Ok(0);
            }

            let nonblock = fcntl_flags & O_NONBLOCK as u32 != 0;
            // A FIFO no writer has opened yet: a blocking read waits for
            // one (as a blocking open would), a non-blocking one sees end
            // of file (as Linux).
            if pipe.writers_gone() || (nonblock && pipe.writers.load(Ordering::SeqCst) == 0) {
                return Ok(0);
            } else if nonblock {
                return Err(Error::new(EAGAIN));
            } else if !pipe.read_condition.wait(vec, "PipeRead::read", &mut token) {
                return Err(Error::new(EINTR));
            }
        }
    }
    fn kwrite(
        &self,
        id: usize,
        user_buf: UserSliceRo,
        fcntl_flags: u32,
        _stored_flags: u32,
        token: &mut CleanLockToken,
    ) -> Result<usize> {
        let (_, can_write, key) = from_raw_id(id);

        if !can_write {
            return Err(Error::new(EBADF));
        }
        let pipe = Self::get_pipe(key, token)?;
        let nonblock = fcntl_flags & O_NONBLOCK as u32 != 0;
        // A blocking write waits until all of it is in the pipe (POSIX). It
        // returned once the first part fit, so a 4 MiB write to a pipe
        // nobody read returned 64 KiB at once, and a signal never got to
        // interrupt it (CPython test_io test_interrupted_write_*). After a
        // signal or once the readers are gone, what was written so far is
        // returned. A write of at most PIPE_BUF bytes goes in whole.
        let mut user_buf = user_buf;
        let mut total = 0;
        let partial = |total: usize, error: i32| {
            if total > 0 {
                Ok(total)
            } else {
                Err(Error::new(error))
            }
        };

        loop {
            let vec = pipe.queue.lock(token.token());
            let (mut vec, mut token) = vec.into_split();

            if pipe.readers_gone() {
                return partial(total, EPIPE);
            }
            if pipe.readers.load(Ordering::SeqCst) == 0 && !user_buf.is_empty() {
                // A FIFO no reader has opened yet: wait for one.
                if nonblock {
                    return partial(total, EAGAIN);
                } else if !pipe
                    .write_condition
                    .wait(vec, "PipeWrite::reader", &mut token)
                {
                    return partial(total, EINTR);
                }
                continue;
            }

            let bytes_left = MAX_QUEUE_SIZE.saturating_sub(vec.len());
            let bytes_to_write = if user_buf.len() <= PIPE_BUF && bytes_left < user_buf.len() {
                0
            } else {
                core::cmp::min(bytes_left, user_buf.len())
            };
            let src_buf = user_buf
                .limit(bytes_to_write)
                .expect("bytes_to_write <= user_buf.len()");

            const TMPBUF_SIZE: usize = 512;
            let mut tmp_buf = [0_u8; TMPBUF_SIZE];

            let mut bytes_written = 0;
            let mut fault = false;

            // TODO: Modify VecDeque so that the unwritten portions can be accessed directly?
            for (idx, chunk) in src_buf.in_variable_chunks(TMPBUF_SIZE).enumerate() {
                let chunk_byte_count = match chunk.copy_common_bytes_to_slice(&mut tmp_buf) {
                    Ok(c) => c,
                    Err(error) if idx == 0 && total == 0 => return Err(error),
                    Err(_) => {
                        fault = true;
                        break;
                    }
                };
                vec.extend(&tmp_buf[..chunk_byte_count]);
                bytes_written += chunk_byte_count;
            }

            if bytes_written > 0 {
                for id in pipe.read_ids(key) {
                    event::trigger_locked(
                        GlobalSchemes::Pipe.scheme_id(),
                        id,
                        EVENT_READ,
                        token.token(),
                    );
                }
                pipe.read_condition.notify_locked(token.token());

                total += bytes_written;
                user_buf = user_buf
                    .advance(bytes_written)
                    .expect("bytes_written <= user_buf.len()");
            }
            if user_buf.is_empty() || fault || (nonblock && total > 0) {
                return Ok(total);
            }
            if bytes_written > 0 {
                // Wait for room for the rest.
                continue;
            }

            if nonblock {
                return Err(Error::new(EAGAIN));
            } else if !pipe
                .write_condition
                .wait(vec, "PipeWrite::write", &mut token)
            {
                return partial(total, EINTR);
            }
        }
    }
    fn kfpath(&self, id: usize, buf: UserSliceWo, token: &mut CleanLockToken) -> Result<usize> {
        let (_, _, key) = from_raw_id(id);
        match PIPES.read(token.token()).get(&key) {
            Some(Handle::SchemeRoot) => buf.copy_common_bytes_from_slice("/scheme/pipe/".as_bytes()),
            // A pipe or FIFO end has no path that opens it again. It used to
            // report the scheme root, so realpath("/dev/fd/0") of a pipe
            // "succeeded" with "/scheme/pipe/", and opening that creates a
            // new, empty pipe: uutils tail (which reopens stdin by its
            // canonical path) then waited forever on `seq 3 | tail -1`.
            // Linux fails realpath() of a pipe's /dev/fd link with ENOENT.
            Some(Handle::Pipe(_)) => Err(Error::new(ENOENT)),
            None => Err(Error::new(EBADF)),
        }
    }
    fn kfstat(&self, id: usize, buf: UserSliceWo, token: &mut CleanLockToken) -> Result<()> {
        // Each pipe its own inode number, the same for both ends (as Linux):
        // with one for all, any two pipes looked like the same file, and
        // `diff <(a) <(b)` reported them identical without reading them.
        let (_, _, key) = from_raw_id(id);
        if let Ok(pipe) = Self::get_pipe(key, token)
            && pipe.fifo.is_some()
            && pipe.identity.ino.load(Ordering::Relaxed) != 0
        {
            let ident = &pipe.identity;
            return buf.copy_exactly(&Stat {
                st_dev: ident.dev.load(Ordering::Relaxed),
                st_ino: ident.ino.load(Ordering::Relaxed),
                st_mode: MODE_FIFO | (ident.mode.load(Ordering::Relaxed) as u16 & 0o7777),
                st_nlink: 1,
                st_uid: ident.uid.load(Ordering::Relaxed),
                st_gid: ident.gid.load(Ordering::Relaxed),
                ..Default::default()
            });
        }
        buf.copy_exactly(&Stat {
            st_mode: MODE_FIFO | 0o666,
            // Keys step by ID_STEP from 0; inode 0 is often taken as "none".
            st_ino: (key / ID_STEP + 1) as u64,
            ..Default::default()
        })?;

        Ok(())
    }
    fn kfdwrite(
        &self,
        id: usize,
        mut descs: Vec<Arc<LockedFileDescription>>,
        _flags: CallFlags,
        _metadata: &[u64],
        token: &mut CleanLockToken,
    ) -> Result<usize> {
        let (_, can_write, key) = from_raw_id(id);

        if !can_write {
            return Err(Error::new(EBADF));
        }
        let pipe = match Self::get_pipe(key, token) {
            Ok(p) => p,
            Err(e) => {
                return Err(e);
            }
        };

        loop {
            let vec = pipe.fd_queue.lock(token.token());
            let (mut vec, mut token) = vec.into_split();

            if pipe.readers.load(Ordering::SeqCst) == 0 {
                return Err(Error::new(EPIPE));
            }
            if descs.is_empty() {
                return Ok(0);
            }

            let before_len = vec.len();

            for desc in descs.drain(..) {
                if vec.len() < crate::context::CONTEXT_MAX_FILES {
                    vec.push_back(desc);
                } else {
                    break;
                }
            }

            let fds_written = vec.len() - before_len;

            if fds_written > 0 {
                event::trigger_locked(
                    GlobalSchemes::Pipe.scheme_id(),
                    key,
                    EVENT_READ,
                    token.token(),
                );
                pipe.read_condition.notify_locked(token.token());

                return Ok(fds_written);
            }

            if !pipe
                .write_condition
                .wait(vec, "PipeWrite::write", &mut token)
            {
                return Err(Error::new(EINTR));
            }
        }
    }
    fn kfdread(
        &self,
        id: usize,
        payload: UserSliceRw,
        flags: CallFlags,
        _metadata: &[u64],
        token: &mut CleanLockToken,
    ) -> Result<usize> {
        let (can_read, _, key) = from_raw_id(id);

        if !can_read {
            return Err(Error::new(EBADF));
        }
        let pipe = match Self::get_pipe(key, token) {
            Ok(p) => p,
            Err(e) => {
                return Err(e);
            }
        };

        if payload.is_empty() {
            return Ok(0);
        }

        loop {
            let vec = pipe.fd_queue.lock(token.token());
            let (mut vec, mut token) = vec.into_split();

            let fds_available = vec.len();
            let max_fds_read = payload.len() / size_of::<usize>();
            let fds_to_read = core::cmp::min(fds_available, max_fds_read);
            if fds_to_read > 0 {
                let fds_to_transfer: Vec<_> = vec.drain(..fds_to_read).collect();
                drop(vec);

                event::trigger_locked(
                    GlobalSchemes::Pipe.scheme_id(),
                    key | WRITE_NOT_READ_BIT,
                    EVENT_WRITE,
                    token.token(),
                );
                pipe.write_condition.notify_locked(token.token());

                if flags.contains(CallFlags::FD_UPPER) {
                    bulk_insert_fds(fds_to_transfer, payload, &mut token)?;
                }

                return Ok(fds_to_read);
            }

            if pipe.writers.load(Ordering::SeqCst) == 0 {
                return Ok(0);
            } else if !pipe.read_condition.wait(vec, "PipeRead::read", &mut token) {
                return Err(Error::new(EINTR));
            }
        }
    }
}

pub struct Pipe {
    read_condition: WaitCondition, // signals whether there are available bytes to read
    write_condition: WaitCondition, // signals whether there is room for additional bytes
    queue: Mutex<L1, VecDeque<u8>>,
    readers: AtomicUsize, // open read ends (O_RDWR FIFO handles count on both sides)
    writers: AtomicUsize, // open write ends
    had_reader: AtomicBool, // a read end was ever opened (always, for anonymous pipes)
    had_writer: AtomicBool,
    has_run_dup: AtomicBool,
    fd_queue: Mutex<L1, VecDeque<Arc<LockedFileDescription>>>,
    fifo: Option<FifoName>,
    identity: FifoIdentity,
}

/// The file a FIFO belongs to, as its file system describes it when it
/// opens the FIFO (`fifo/NAME?DEV:INO:MODE:UID:GID`): fstat of an open
/// FIFO reports that file, as on Linux, rather than a pipe. Without it
/// fstat and lstat disagreed, and code that checks an opened path is the
/// one it looked at (CPython shutil.rmtree, os.fwalk) refused FIFOs.
#[derive(Default)]
struct FifoIdentity {
    dev: AtomicU64,
    ino: AtomicU64,
    mode: AtomicU32,
    uid: AtomicU32,
    gid: AtomicU32,
}

impl FifoIdentity {
    fn parse(text: &[u8]) -> Option<[u64; 5]> {
        let text = core::str::from_utf8(text).ok()?;
        let mut fields = text.split(':').map(|f| f.parse::<u64>().ok());
        let ids = [
            fields.next()??,
            fields.next()??,
            fields.next()??,
            fields.next()??,
            fields.next()??,
        ];
        fields.next().is_none().then_some(ids)
    }
    fn store(&self, [dev, ino, mode, uid, gid]: [u64; 5]) {
        self.dev.store(dev, Ordering::Relaxed);
        self.ino.store(ino, Ordering::Relaxed);
        self.mode.store(mode as u32, Ordering::Relaxed);
        self.uid.store(uid as u32, Ordering::Relaxed);
        self.gid.store(gid as u32, Ordering::Relaxed);
    }
}

/// A named pipe: a name under the scheme root it was opened from.
struct FifoName {
    root: usize,
    name: Vec<u8>,
}

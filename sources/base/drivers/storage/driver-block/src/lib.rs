mod ring;

use std::cmp;
use std::collections::{BTreeMap, BTreeSet};
use std::convert::TryFrom;
use std::fmt::Write;
use std::future::{Future, IntoFuture};
use std::io::{self, Read, Seek, SeekFrom};
use std::pin::Pin;
use std::task::Poll;

use libredox::Fd;
use partitionlib::{LogicalBlockSize, PartitionTable};
use redox_scheme::scheme::{register_scheme_inner, SchemeAsync, SchemeState};
use redox_scheme::{CallerCtx, OpenResult, RequestKind, Response, SignalBehavior, Socket};
use scheme_utils::{FpathWriter, HandleMap};
use syscall::dirent::DirentBuf;
use syscall::schemev2::NewFdFlags;
use syscall::{
    Error, Result, Stat, EACCES, EAGAIN, EBADF, EINTR, EINVAL, EISDIR, ENODEV, ENOENT, ENOLCK, ENOSPC, EOPNOTSUPP,
    EWOULDBLOCK, MODE_DIR, MODE_FILE, O_DIRECTORY, O_STAT,
};

pub use crate::ring::*;

/// Split the read operation into a series of block reads.
/// `read_fn` will be called with a block number to be read, and a buffer to be filled.
/// `read_fn` must return a full block of data.
/// Result will be the number of bytes read.
fn block_read(
    offset: u64,
    blksize: u32,
    buf: &mut [u8],
    mut read_fn: impl FnMut(u64, &mut [u8]) -> io::Result<()>,
) -> io::Result<usize> {
    // TODO: Yield sometimes, perhaps after a few blocks or something.

    if buf.is_empty() {
        return Ok(0);
    }
    let to_copy = usize::try_from(
        offset.saturating_add(u64::try_from(buf.len()).expect("buf.len() larger than u64"))
            - offset,
    )
    .expect("bytes to copy larger than usize");
    let mut curr_buf = &mut buf[..to_copy];
    let mut curr_offset = offset;
    let blk_size = usize::try_from(blksize).expect("blksize larger than usize");
    let mut total_read = 0;

    let mut block_bytes = [0u8; 4096];
    let block_bytes = &mut block_bytes[..blk_size];

    while !curr_buf.is_empty() {
        // TODO: Async/await? I mean, shouldn't AHCI be async?

        let blk_offset =
            usize::try_from(curr_offset % u64::from(blksize)).expect("usize smaller than blksize");
        let to_copy = cmp::min(curr_buf.len(), blk_size - blk_offset);
        assert!(blk_offset + to_copy <= blk_size);

        read_fn(curr_offset / u64::from(blksize), block_bytes)?;

        let src_buf = &block_bytes[blk_offset..];

        curr_buf[..to_copy].copy_from_slice(&src_buf[..to_copy]);
        curr_buf = &mut curr_buf[to_copy..];
        curr_offset += u64::try_from(to_copy).expect("bytes to copy larger than u64");
        total_read += to_copy;
    }
    Ok(total_read)
}

#[derive(Copy, Clone, PartialEq, Eq)]
#[repr(transparent)]
pub struct PhysAddr(usize);

impl PhysAddr {
    pub fn as_usize(&self) -> usize {
        self.0
    }
}

pub trait Disk {
    fn block_size(&self) -> u32;
    fn size(&self) -> u64;

    // These operate on a whole multiple of the block size
    // FIXME maybe only operate on a single block worth of data?
    async fn read(&mut self, block: u64, buffer: &mut [u8]) -> syscall::Result<usize>;
    async fn write(&mut self, block: u64, buffer: &[u8]) -> syscall::Result<usize>;

    #[expect(unused_variables, reason = "not yet implemented")]
    async unsafe fn read_dma(
        &mut self,
        start_lba: u64,
        addr: PhysAddr,
        num_sectors: u32,
    ) -> syscall::Result<()> {
        Err(Error::new(EOPNOTSUPP))
    }

    #[expect(unused_variables, reason = "not yet implemented")]
    async unsafe fn write_dma(
        &mut self,
        start_lba: u64,
        addr: PhysAddr,
        num_sectors: u32,
    ) -> syscall::Result<()> {
        Err(Error::new(EOPNOTSUPP))
    }
}

impl<T: Disk + ?Sized> Disk for Box<T> {
    fn block_size(&self) -> u32 {
        (**self).block_size()
    }

    fn size(&self) -> u64 {
        (**self).size()
    }

    async fn read(&mut self, block: u64, buffer: &mut [u8]) -> syscall::Result<usize> {
        (**self).read(block, buffer).await
    }

    async fn write(&mut self, block: u64, buffer: &[u8]) -> syscall::Result<usize> {
        (**self).write(block, buffer).await
    }
}

#[derive(Clone)]
pub struct DiskWrapper<T> {
    pub disk: T,
    pub pt: Option<PartitionTable>,
}

impl<T: Disk> DiskWrapper<T> {
    pub fn pt(disk: &mut T, executor: &impl ExecutorTrait) -> Option<PartitionTable> {
        let bs = match disk.block_size() {
            512 => LogicalBlockSize::Lb512,
            4096 => LogicalBlockSize::Lb4096,
            _ => return None,
        };
        struct Device<'a, D: Disk, E: ExecutorTrait> {
            disk: &'a mut D,
            executor: &'a E,
            offset: u64,
        }

        impl<'a, D: Disk, E: ExecutorTrait> Seek for Device<'a, D, E> {
            fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
                let size = self.disk.size();
                self.offset = match from {
                    SeekFrom::Start(pos) => pos,
                    SeekFrom::Current(delta) => self.offset.saturating_add_signed(delta),
                    SeekFrom::End(delta) => size.saturating_add_signed(delta),
                }
                .min(size);

                Ok(self.offset)
            }
        }
        // TODO: Perhaps this impl should be used in the rest of the scheme.
        impl<'a, D: Disk, E: ExecutorTrait> Read for Device<'a, D, E> {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                let blksize = self.disk.block_size();
                let size_in_blocks = self.disk.size() / u64::from(blksize);

                let disk = &mut self.disk;

                let read_block = |block: u64, block_bytes: &mut [u8]| {
                    if block >= size_in_blocks {
                        return Err(io::Error::from_raw_os_error(syscall::EOVERFLOW));
                    }

                    let bytes = self.executor.block_on(disk.read(block, block_bytes))?;
                    if bytes != block_bytes.len() {
                        return Err(io::ErrorKind::UnexpectedEof.into());
                    }
                    Ok(())
                };
                let bytes_read = block_read(self.offset, blksize, buf, read_block)?;

                self.offset += bytes_read as u64;
                Ok(bytes_read)
            }
        }

        partitionlib::get_partitions(
            &mut Device {
                disk,
                offset: 0,
                executor,
            },
            bs,
        )
        .ok()
        .flatten()
    }

    pub fn new(mut disk: T, executor: &impl ExecutorTrait) -> Self {
        Self {
            pt: Self::pt(&mut disk, executor),
            disk,
        }
    }

    pub fn disk(&self) -> &T {
        &self.disk
    }

    pub fn disk_mut(&mut self) -> &mut T {
        &mut self.disk
    }

    pub fn block_size(&self) -> u32 {
        self.disk.block_size()
    }

    pub fn size(&self) -> u64 {
        self.disk.size()
    }

    /// The first block and size in blocks of a partition, or of the disk.
    fn extent(&self, part_num: Option<usize>) -> syscall::Result<(u64, u64)> {
        match part_num {
            Some(part_num) => {
                let part = self
                    .pt
                    .as_ref()
                    .ok_or(syscall::Error::new(EBADF))?
                    .partitions
                    .get(part_num)
                    .ok_or(syscall::Error::new(EBADF))?;
                Ok((part.start_lba, part.size))
            }
            None => Ok((0, self.disk.size() / u64::from(self.disk.block_size()))),
        }
    }

    /// Reads whole blocks starting at `block` of a partition (or the disk).
    /// The transfer is clipped to the end of the partition so that it never
    /// reaches into the next one; at or past the end it reads nothing. A
    /// buffer that is not a multiple of the block size gets a short read of
    /// the whole blocks that fit, or of the start of one block if it is
    /// smaller than that.
    pub async fn read(
        &mut self,
        part_num: Option<usize>,
        block: u64,
        buf: &mut [u8],
    ) -> syscall::Result<usize> {
        let bs = self.disk.block_size() as usize;
        let (start, size) = self.extent(part_num)?;
        if block >= size || buf.is_empty() {
            return Ok(0);
        }
        if buf.len() < bs {
            let mut bounce = vec![0u8; bs];
            let read = self.disk.read(start + block, &mut bounce).await?;
            let n = read.min(buf.len());
            buf[..n].copy_from_slice(&bounce[..n]);
            return Ok(n);
        }
        let blocks = ((buf.len() / bs) as u64).min(size - block) as usize;
        self.disk.read(start + block, &mut buf[..blocks * bs]).await
    }

    /// Reads at any byte offset: an offset inside a block reads the rest of
    /// that block at most.
    pub async fn read_at(
        &mut self,
        part_num: Option<usize>,
        offset: u64,
        buf: &mut [u8],
    ) -> syscall::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let bs = u64::from(self.disk.block_size());
        let (block, skip) = (offset / bs, (offset % bs) as usize);
        if skip == 0 {
            return self.read(part_num, block, buf).await;
        }
        let mut bounce = vec![0u8; bs as usize];
        let read = self.read(part_num, block, &mut bounce).await?;
        let n = buf.len().min(read.min(bounce.len()).saturating_sub(skip));
        buf[..n].copy_from_slice(&bounce[skip..skip + n]);
        Ok(n)
    }

    /// Writes whole blocks starting at `block`, clipped to the end of the
    /// partition (or the disk) like `read`; at or past the end nothing can be
    /// written (ENOSPC).
    pub async fn write(
        &mut self,
        part_num: Option<usize>,
        block: u64,
        buf: &[u8],
    ) -> syscall::Result<usize> {
        let bs = self.disk.block_size() as usize;
        if buf.is_empty() || !buf.len().is_multiple_of(bs) {
            return Err(Error::new(EINVAL));
        }
        let (start, size) = self.extent(part_num)?;
        if block >= size {
            return Err(Error::new(ENOSPC));
        }
        let blocks = ((buf.len() / bs) as u64).min(size - block) as usize;
        self.disk.write(start + block, &buf[..blocks * bs]).await
    }
}

/// The block an I/O at byte `offset` starts at: it must be block-aligned.
fn block_of(offset: u64, block_size: u32) -> Result<u64> {
    if !offset.is_multiple_of(u64::from(block_size)) {
        return Err(Error::new(EINVAL));
    }
    Ok(offset / u64::from(block_size))
}

pub struct DiskScheme<T> {
    inner: DiskSchemeInner<T>,
    state: SchemeState,
    socket: Socket,
}

impl<T: Disk> DiskScheme<T> {
    pub fn new(
        daemon: Option<daemon::Daemon>,
        scheme_name: String,
        disks: BTreeMap<u32, T>,
        executor: &impl ExecutorTrait,
    ) -> Self {
        assert!(scheme_name.starts_with("disk"));
        let socket = Socket::nonblock().expect("failed to create disk scheme");

        let mut inner = DiskSchemeInner {
            written: BTreeSet::new(),
            rescan: BTreeSet::new(),
            scheme_name,
            disks: disks
                .into_iter()
                .map(|(k, disk)| (k, DiskWrapper::new(disk, executor)))
                .collect(),
            handles: HandleMap::new(),
        };

        let cap_id = inner.scheme_root().expect("failed to get this scheme root");
        register_scheme_inner(&socket, &inner.scheme_name, cap_id)
            .expect("failed to register disk scheme root");

        if let Some(daemon) = daemon {
            daemon.ready();
        }

        Self {
            inner,
            state: SchemeState::new(),
            socket,
        }
    }

    pub fn event_handle(&self) -> &Fd {
        self.socket.inner()
    }

    /// Add a disk (a newly inserted removable medium) as `id`, reading its
    /// partition table. Replaces nothing: `id` must not be in use.
    pub fn insert_disk(&mut self, id: u32, disk: T, executor: &impl ExecutorTrait) {
        assert!(!self.inner.disks.contains_key(&id), "disk {id} already present");
        self.inner
            .disks
            .insert(id, DiskWrapper::new(disk, executor));
    }

    /// Remove disk `id` (its medium went away) and hand it back. Handles
    /// still open on it or its partitions become stale and fail with
    /// ENODEV from now on, even if another medium is later inserted under
    /// the same id.
    pub fn remove_disk(&mut self, id: u32) -> Option<T> {
        let disk = self.inner.disks.remove(&id)?;
        self.inner.written.remove(&id);
        self.inner.rescan.remove(&id);
        for (_, handle) in self.inner.handles.iter_mut() {
            match *handle {
                Handle::Disk(i) | Handle::Partition(i, _) | Handle::Stat(i, _) if i == id => {
                    *handle = Handle::Stale
                }
                _ => {}
            }
        }
        Some(disk.disk)
    }

    /// Inspect controller state without taking the disk away from
    /// open handles. A hotplug driver can check for a media change
    /// discovered during I/O, even if the detect line stayed high.
    pub fn disk(&self, id: u32) -> Option<&T> {
        self.inner.disks.get(&id).map(DiskWrapper::disk)
    }

    pub fn has_disk(&self, id: u32) -> bool {
        self.inner.disks.contains_key(&id)
    }

    /// Reads the partition table again of every disk that was written
    /// through its whole-disk handle, once that handle is closed (for
    /// example after an image was copied onto a card). Partitions whose
    /// layout changed become stale. Call this after `tick`, outside of it.
    pub fn rescan_partitions(&mut self, executor: &impl ExecutorTrait) {
        for id in std::mem::take(&mut self.inner.rescan) {
            let Some(disk) = self.inner.disks.get_mut(&id) else {
                continue;
            };
            let pt = DiskWrapper::pt(&mut disk.disk, executor);
            if pt == disk.pt {
                continue;
            }
            log::info!(
                "{}: disk {id}: partition table changed ({} partitions)",
                self.inner.scheme_name,
                pt.as_ref().map_or(0, |pt| pt.partitions.len())
            );
            disk.pt = pt;
            for (_, handle) in self.inner.handles.iter_mut() {
                match *handle {
                    Handle::Partition(i, _) | Handle::Stat(i, Some(_)) if i == id => {
                        *handle = Handle::Stale
                    }
                    _ => {}
                }
            }
        }
    }

    /// Process pending and new requests.
    ///
    /// This needs to be called each time there is a new event on the scheme.
    pub async fn tick(&mut self) -> io::Result<()> {
        // Handle new scheme requests
        loop {
            let request = match self.socket.next_request(SignalBehavior::Interrupt) {
                Ok(Some(request)) => request,
                Ok(None) => {
                    // Scheme likely got unmounted
                    // TODO: return this to caller instead
                    std::process::exit(0);
                }
                Err(error) if error.errno == EWOULDBLOCK || error.errno == EAGAIN => break,
                Err(err) if err.errno == EINTR => continue,
                Err(err) => return Err(err.into()),
            };

            let response = match request.kind() {
                RequestKind::Call(call_request) => {
                    // TODO: Spawn a separate task for each scheme call. This would however require the
                    // use of a smarter buffer pool (or direct IO, or a buffer per fd) in order to do
                    // parallel IO. It might also require async-aware locks so that a close() is
                    // correctly ordered wrt IO on the same fd.
                    call_request
                        .handle_async(&mut self.inner, &mut self.state)
                        .await
                }
                RequestKind::SendFd(request) => Response::err(EOPNOTSUPP, request),
                RequestKind::RecvFd(request) => Response::err(EOPNOTSUPP, request),
                RequestKind::Cancellation(_cancellation_request) => {
                    // FIXME implement cancellation
                    continue;
                }
                RequestKind::MsyncMsg | RequestKind::MunmapMsg | RequestKind::MmapMsg => {
                    unreachable!()
                }
                RequestKind::OnClose { id } => {
                    self.inner.on_close(id);
                    continue;
                }
                RequestKind::OnDetach { .. } => continue,
            };
            self.socket
                .write_response(response, SignalBehavior::Restart)?;
        }

        Ok(())
    }
}

#[derive(Clone, Debug)]
enum Handle {
    List(Vec<u8>),       // entries
    Disk(u32),           // disk num
    Partition(u32, u32), // disk num, part num
    /// Opened with O_STAT: metadata only, so it takes no lock and can be
    /// held next to the one handle that does I/O (to notice removal).
    Stat(u32, Option<u32>),
    /// A disk or partition whose medium was removed.
    Stale,
    SchemeRoot,
}

struct DiskSchemeInner<T> {
    /// Disks written through a whole-disk handle since it was opened.
    written: BTreeSet<u32>,
    /// Disks whose partition table should be read again.
    rescan: BTreeSet<u32>,
    scheme_name: String,
    disks: BTreeMap<u32, DiskWrapper<T>>,
    handles: HandleMap<Handle>,
}

pub trait EventSource {
    async fn next(self: Pin<&mut Self>);
}

impl<Hw: executor::Hardware + 'static> EventSource for executor::ExternalEventHandle<Hw> {
    async fn next(self: Pin<&mut Self>) {
        let _ = self.next().await;
    }
}

pub trait ExecutorTrait {
    fn block_on<'a, O: 'a>(&self, fut: impl IntoFuture<Output = O> + 'a) -> O;
}

impl<Hw: executor::Hardware + 'static> ExecutorTrait for std::rc::Rc<executor::LocalExecutor<Hw>> {
    fn block_on<'a, O: 'a>(&self, fut: impl IntoFuture<Output = O> + 'a) -> O {
        executor::LocalExecutor::block_on(self, fut.into_future())
    }
}

pub struct FuturesExecutor;

impl ExecutorTrait for FuturesExecutor {
    fn block_on<'a, O: 'a>(&self, fut: impl IntoFuture<Output = O> + 'a) -> O {
        futures::executor::block_on(fut.into_future())
    }
}

pub struct TrivialExecutor;
impl ExecutorTrait for TrivialExecutor {
    fn block_on<'a, O: 'a>(&self, fut: impl IntoFuture<Output = O> + 'a) -> O {
        let mut fut = std::pin::pin!(fut.into_future());
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        loop {
            match fut.as_mut().poll(&mut cx) {
                Poll::Ready(v) => return v,
                Poll::Pending => {
                    log::warn!("TrivialExecutor: future wasn't trivial");
                    continue;
                }
            }
        }
    }
}

impl<T: Disk> DiskSchemeInner<T> {
    // Checks if any conflicting handles already exist
    fn check_locks(&self, disk_i: u32, part_i_opt: Option<u32>) -> Result<()> {
        for (_, handle) in self.handles.iter() {
            match handle {
                Handle::Disk(i) => {
                    if disk_i == *i {
                        return Err(Error::new(ENOLCK));
                    }
                }
                Handle::Partition(i, p) if disk_i == *i => match part_i_opt {
                    Some(part_i) => {
                        if part_i == *p {
                            return Err(Error::new(ENOLCK));
                        }
                    }
                    None => {
                        return Err(Error::new(ENOLCK));
                    }
                },
                _ => (),
            }
        }
        Ok(())
    }
}

impl<T: Disk> SchemeAsync for DiskSchemeInner<T> {
    fn scheme_root(&mut self) -> Result<usize> {
        Ok(self.handles.insert(Handle::SchemeRoot))
    }
    async fn openat(
        &mut self,
        dirfd: usize,
        path_str: &str,
        flags: usize,
        _fcntl_flags: u32,
        ctx: &CallerCtx,
    ) -> Result<OpenResult> {
        if !matches!(self.handles.get(dirfd)?, Handle::SchemeRoot) {
            return Err(Error::new(EACCES));
        }

        if ctx.uid != 0 {
            return Err(Error::new(EACCES));
        }
        let path_str = path_str.trim_matches('/');

        let handle = if path_str.is_empty() {
            if flags & O_DIRECTORY == O_DIRECTORY || flags & O_STAT == O_STAT {
                let mut list = String::new();

                for (nsid, disk) in self.disks.iter() {
                    writeln!(list, "{nsid}").unwrap();

                    if disk.pt.is_none() {
                        continue;
                    }
                    for part_num in 0..disk.pt.as_ref().unwrap().partitions.len() {
                        writeln!(list, "{nsid}p{part_num}").unwrap();
                    }
                }

                Handle::List(list.into_bytes())
            } else {
                return Err(Error::new(EISDIR));
            }
        } else if let Some(p_pos) = path_str.chars().position(|c| c == 'p') {
            let nsid_str = &path_str[..p_pos];

            if p_pos + 1 >= path_str.len() {
                return Err(Error::new(ENOENT));
            }
            let part_num_str = &path_str[p_pos + 1..];

            let nsid = nsid_str.parse::<u32>().or(Err(Error::new(ENOENT)))?;
            let part_num = part_num_str.parse::<u32>().or(Err(Error::new(ENOENT)))?;

            if let Some(disk) = self.disks.get(&nsid) {
                if disk
                    .pt
                    .as_ref()
                    .ok_or(Error::new(ENOENT))?
                    .partitions
                    .get(part_num as usize)
                    .is_some()
                {
                    if flags & O_STAT == O_STAT {
                        Handle::Stat(nsid, Some(part_num))
                    } else {
                        self.check_locks(nsid, Some(part_num))?;
                        Handle::Partition(nsid, part_num)
                    }
                } else {
                    return Err(Error::new(ENOENT));
                }
            } else {
                return Err(Error::new(ENOENT));
            }
        } else {
            let nsid = path_str.parse::<u32>().or(Err(Error::new(ENOENT)))?;

            if self.disks.contains_key(&nsid) {
                if flags & O_STAT == O_STAT {
                    Handle::Stat(nsid, None)
                } else {
                    self.check_locks(nsid, None)?;
                    Handle::Disk(nsid)
                }
            } else {
                return Err(Error::new(ENOENT));
            }
        };
        let id = self.handles.insert(handle);
        Ok(OpenResult::ThisScheme {
            number: id,
            flags: NewFdFlags::POSITIONED,
        })
    }
    async fn getdents<'buf>(
        &mut self,
        _id: usize,
        _buf: DirentBuf<&'buf mut [u8]>,
        _opaque_offset: u64,
    ) -> Result<DirentBuf<&'buf mut [u8]>> {
        // TODO
        Err(Error::new(EOPNOTSUPP))
    }

    async fn fstat(&mut self, id: usize, stat: &mut Stat, _ctx: &CallerCtx) -> Result<()> {
        let handle = match *self.handles.get(id)? {
            Handle::Stat(disk_num, None) => Handle::Disk(disk_num),
            Handle::Stat(disk_num, Some(part_num)) => Handle::Partition(disk_num, part_num),
            ref other => other.clone(),
        };
        match handle {
            Handle::List(ref data) => {
                stat.st_mode = MODE_DIR;
                stat.st_size = data.len() as u64;
                Ok(())
            }
            Handle::Disk(number) => {
                let disk = self.disks.get_mut(&number).ok_or(Error::new(EBADF))?;
                stat.st_mode = MODE_FILE;
                stat.st_blocks = disk.disk().size() / u64::from(disk.block_size());
                stat.st_blksize = disk.block_size();
                stat.st_size = disk.size();
                Ok(())
            }
            Handle::Partition(disk_num, part_num) => {
                let disk = self.disks.get_mut(&disk_num).ok_or(Error::new(EBADF))?;
                let part = disk
                    .pt
                    .as_ref()
                    .ok_or(Error::new(EBADF))?
                    .partitions
                    .get(part_num as usize)
                    .ok_or(Error::new(EBADF))?;
                stat.st_mode = MODE_FILE;
                stat.st_size = part.size * u64::from(disk.block_size());
                stat.st_blocks = part.size;
                stat.st_blksize = disk.block_size();
                Ok(())
            }
            Handle::Stale => Err(Error::new(ENODEV)),
            Handle::Stat(..) | Handle::SchemeRoot => Err(Error::new(EBADF)),
        }
    }

    async fn fpath(&mut self, id: usize, buf: &mut [u8], _ctx: &CallerCtx) -> Result<usize> {
        FpathWriter::with(buf, &self.scheme_name, |w| {
            match *self.handles.get(id)? {
                Handle::List(_) => (),
                Handle::Disk(number) => {
                    write!(w, "{number}").unwrap();
                }
                Handle::Partition(disk_num, part_num) | Handle::Stat(disk_num, Some(part_num)) => {
                    write!(w, "{disk_num}p{part_num}").unwrap();
                }
                Handle::Stat(number, None) => {
                    write!(w, "{number}").unwrap();
                }
                Handle::Stale => return Err(Error::new(ENODEV)),
                Handle::SchemeRoot => return Err(Error::new(EBADF)),
            }
            Ok(())
        })
    }

    async fn read(
        &mut self,
        id: usize,
        buf: &mut [u8],
        offset: u64,
        _fcntl_flags: u32,
        _ctx: &CallerCtx,
    ) -> Result<usize> {
        match *self.handles.get_mut(id)? {
            Handle::List(ref handle) => {
                let src = usize::try_from(offset)
                    .ok()
                    .and_then(|o| handle.get(o..))
                    .unwrap_or(&[]);
                let count = core::cmp::min(src.len(), buf.len());
                buf[..count].copy_from_slice(&src[..count]);
                Ok(count)
            }
            Handle::Disk(number) => {
                let disk = self.disks.get_mut(&number).ok_or(Error::new(EBADF))?;
                disk.read_at(None, offset, buf).await
            }
            Handle::Partition(disk_num, part_num) => {
                let disk = self.disks.get_mut(&disk_num).ok_or(Error::new(EBADF))?;
                disk.read_at(Some(part_num as usize), offset, buf).await
            }
            Handle::Stale => Err(Error::new(ENODEV)),
            Handle::Stat(..) | Handle::SchemeRoot => Err(Error::new(EBADF)),
        }
    }

    async fn write(
        &mut self,
        id: usize,
        buf: &[u8],
        offset: u64,
        _fcntl_flags: u32,
        _ctx: &CallerCtx,
    ) -> Result<usize> {
        match *self.handles.get_mut(id)? {
            Handle::List(_) => Err(Error::new(EBADF)),
            Handle::Disk(number) => {
                let disk = self.disks.get_mut(&number).ok_or(Error::new(EBADF))?;
                let block = block_of(offset, disk.block_size())?;
                self.written.insert(number);
                disk.write(None, block, buf).await
            }
            Handle::Partition(disk_num, part_num) => {
                let disk = self.disks.get_mut(&disk_num).ok_or(Error::new(EBADF))?;
                let block = block_of(offset, disk.block_size())?;
                disk.write(Some(part_num as usize), block, buf).await
            }
            Handle::Stale => Err(Error::new(ENODEV)),
            Handle::Stat(..) | Handle::SchemeRoot => Err(Error::new(EBADF)),
        }
    }

    async fn fsize(&mut self, id: usize, _ctx: &CallerCtx) -> Result<u64> {
        let handle = match *self.handles.get(id)? {
            Handle::Stat(disk_num, None) => Handle::Disk(disk_num),
            Handle::Stat(disk_num, Some(part_num)) => Handle::Partition(disk_num, part_num),
            ref other => other.clone(),
        };
        Ok(match handle {
            Handle::List(ref handle) => handle.len() as u64,
            Handle::Disk(number) => {
                let disk = self.disks.get_mut(&number).ok_or(Error::new(EBADF))?;
                disk.size()
            }
            Handle::Partition(disk_num, part_num) => {
                let disk = self.disks.get_mut(&disk_num).ok_or(Error::new(EBADF))?;
                let part = disk
                    .pt
                    .as_ref()
                    .ok_or(Error::new(EBADF))?
                    .partitions
                    .get(part_num as usize)
                    .ok_or(Error::new(EBADF))?;

                part.size * u64::from(disk.block_size())
            }
            Handle::Stale => return Err(Error::new(ENODEV)),
            Handle::Stat(..) | Handle::SchemeRoot => return Err(Error::new(EBADF)),
        })
    }
}

impl<D: Disk> DiskSchemeInner<D> {
    pub fn on_close(&mut self, id: usize) {
        let _handle = self.handles.remove(id);
        if let Some(Handle::Disk(number)) = _handle {
            if self.written.remove(&number) {
                self.rescan.insert(number);
            }
        }
        log::trace!("removing handle: id: {}, {:?}", id, _handle);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MemDisk(Vec<u8>, usize);

    impl Disk for MemDisk {
        fn block_size(&self) -> u32 {
            512
        }
        fn size(&self) -> u64 {
            self.0.len() as u64
        }
        async fn read(&mut self, block: u64, buffer: &mut [u8]) -> syscall::Result<usize> {
            let start = block as usize * 512;
            let n = buffer.len().min(self.1);
            let buffer = &mut buffer[..n];
            let src = self.0.get(start..start + buffer.len()).ok_or(Error::new(EINVAL))?;
            buffer.copy_from_slice(src);
            Ok(buffer.len())
        }
        async fn write(&mut self, block: u64, buffer: &[u8]) -> syscall::Result<usize> {
            let start = block as usize * 512;
            let dst = self.0.get_mut(start..start + buffer.len()).ok_or(Error::new(EINVAL))?;
            dst.copy_from_slice(buffer);
            Ok(buffer.len())
        }
    }

    /// A 2 MiB disk with two adjacent 100-block MBR partitions at 2048, 2148.
    fn disk() -> DiskWrapper<MemDisk> {
        let mut data = vec![0u8; 4096 * 512];
        for (i, start) in [2048u32, 2148].into_iter().enumerate() {
            let e = 446 + i * 16;
            data[e + 4] = 0x0c;
            data[e + 8..e + 12].copy_from_slice(&start.to_le_bytes());
            data[e + 12..e + 16].copy_from_slice(&100u32.to_le_bytes());
        }
        data[510] = 0x55;
        data[511] = 0xAA;
        DiskWrapper::new(MemDisk(data, usize::MAX), &TrivialExecutor)
    }

    fn run<O>(fut: impl IntoFuture<Output = O>) -> O {
        TrivialExecutor.block_on(fut)
    }

    #[test]
    fn io_is_clipped_to_the_partition() {
        let mut d = disk();
        assert_eq!(d.pt.as_ref().unwrap().partitions.len(), 2);
        let mut buf = vec![0u8; 4 * 512];
        // Only the partition's last block is read, not the next partition.
        assert_eq!(run(d.read(Some(0), 99, &mut buf)), Ok(512));
        assert_eq!(run(d.read(Some(0), 100, &mut buf)), Ok(0));
        assert_eq!(run(d.read(Some(0), 5000, &mut buf)), Ok(0));
        // A write running past the end stops there.
        let ones = vec![1u8; 4 * 512];
        assert_eq!(run(d.write(Some(0), 98, &ones)), Ok(2 * 512));
        assert_eq!(run(d.write(Some(0), 100, &ones)), Err(Error::new(ENOSPC)));
        assert!(d.disk().0[2148 * 512..2149 * 512].iter().all(|&b| b == 0));
        assert!(d.disk().0[2146 * 512..2148 * 512].iter().all(|&b| b == 1));
        // Partial blocks: short reads, refused writes.
        let mut odd = vec![0u8; 512 + 1];
        assert_eq!(run(d.read(Some(1), 0, &mut odd)), Ok(512));
        assert_eq!(run(d.read(Some(0), 98, &mut odd[..100])), Ok(100));
        assert_eq!(odd[..100], [1u8; 100]);
        // As Python asks for the last byte of its buffer at the end.
        assert_eq!(run(d.read(Some(0), 100, &mut odd[..1])), Ok(0));
        assert_eq!(run(d.write(Some(1), 0, &ones[..513])), Err(Error::new(EINVAL)));
        // The whole disk ends at its size.
        assert_eq!(run(d.read(None, 4095, &mut buf)), Ok(512));
        assert_eq!(run(d.read(None, 4096, &mut buf)), Ok(0));
        assert_eq!(run(d.write(None, 4096, &ones)), Err(Error::new(ENOSPC)));
    }

    #[test]
    fn dma_requests_must_fit_the_partition_and_disk() {
        let mut d = disk();
        let mut part = d.pt.as_ref().unwrap().partitions[0].clone();
        let overflow = Err(Error::new(syscall::EOVERFLOW));
        for (volume, last) in [(None, 4095), (Some(&part), 99)] {
            // The memory disk has no DMA implementation. EOPNOTSUPP
            // means the complete request reached the disk.
            assert_eq!(run(d.read_dma(volume, last, PhysAddr(0), 1)), Err(Error::new(EOPNOTSUPP)));
            assert_eq!(run(d.write_dma(volume, last, PhysAddr(0), 1)), Err(Error::new(EOPNOTSUPP)));
            assert_eq!(run(d.read_dma(volume, last + 1, PhysAddr(0), 0)), Ok(()));
            for block in [last, last + 1, u64::MAX] {
                assert_eq!(run(d.read_dma(volume, block, PhysAddr(0), 2)), overflow);
                assert_eq!(run(d.write_dma(volume, block, PhysAddr(0), 2)), overflow);
            }
        }
        for start in [4095, u64::MAX] {
            part.start_lba = start;
            assert_eq!(run(d.write_dma(Some(&part), 1, PhysAddr(0), 1)), overflow);
        }
    }

    #[test]
    fn unaligned_reads() {
        let mut d = disk();
        let ones = vec![1u8; 2 * 512];
        run(d.write(Some(0), 98, &ones)).unwrap();
        let mut buf = vec![0u8; 4096];
        let at = |b: u64| b * 512;
        assert_eq!(run(d.read_at(Some(0), at(98) + 10, &mut buf)), Ok(502));
        assert_eq!(run(d.read_at(Some(0), at(99) + 500, &mut buf[..5])), Ok(5));
        assert_eq!(buf[..5], [1u8; 5]);
        assert_eq!(run(d.read_at(Some(0), at(100) + 3, &mut buf)), Ok(0));
    }

    #[test]
    fn short_transfers_never_fabricate_bytes() {
        let mut d = disk();
        let mut buf = [0x55; 2];
        let last = 100 * 512 - 1;
        assert_eq!(run(d.read_at(Some(0), last, &mut buf)), Ok(1));
        assert_eq!(buf, [0, 0x55]);
        assert_eq!(run(d.read_at(Some(0), last + 1, &mut buf)), Ok(0));
        assert_eq!(buf, [0, 0x55]);

        // A device may return less than a full block even before EOF.
        d.disk.1 = 1;
        buf.fill(0x55);
        assert_eq!(run(d.read_at(None, 0, &mut buf)), Ok(1));
        assert_eq!(buf, [0, 0x55]);
        assert_eq!(run(d.read_at(None, 1, &mut buf)), Ok(0));
        assert!(DiskWrapper::pt(&mut d.disk, &TrivialExecutor).is_none());
    }

    #[test]
    fn offsets_must_be_aligned() {
        assert_eq!(block_of(1024, 512), Ok(2));
        assert_eq!(block_of(1000, 512), Err(Error::new(EINVAL)));
    }
}

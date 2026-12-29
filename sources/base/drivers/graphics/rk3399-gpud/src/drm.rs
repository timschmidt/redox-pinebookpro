//! `/scheme/mali/render`: a Panfrost-compatible DRM render node.
//!
//! Mesa's Panfrost driver talks to the kernel through `drmIoctl`. relibc
//! turns DRM ioctls on a scheme file into `call`s whose metadata is the
//! ioctl's function number. `VERSION` and `GET_CAP` use redox-ioctl's wire
//! format (plain fields, then the arrays pointed to); the driver ioctls
//! (Panfrost, GEM_CLOSE, syncobjs) are forwarded as the raw C struct, so
//! the offsets below are those of Linux include/uapi/drm/panfrost_drm.h and
//! drm.h, pointer fields included (unused here: jobs run synchronously).
//!
//! Each open file is one client with its own GPU address space (a Mali LPAE
//! page table), buffer objects and sync objects. Jobs run synchronously:
//! `SUBMIT` returns when the chain has finished, so every wait succeeds at
//! once. Buffer objects are uncached pages (the GPU is not I/O coherent);
//! `mmap` on the file shares them with the client.

use std::collections::BTreeMap;
use std::time::Duration;

use common::resume::{DeviceAccess, DevicePower};
use log::{info, warn};
use redox_scheme::scheme::SchemeSync;
use redox_scheme::{CallerCtx, OpenResult};
use scheme_utils::HandleMap;
use syscall::data::Stat;
use syscall::error::{Error, Result, EACCES, EBADF, EINVAL, EIO, ENOENT, ENOMEM};
use syscall::flag::{MapFlags, MODE_CHR, MODE_DIR};
use syscall::schemev2::NewFdFlags;

use crate::mali;
use crate::render::RenderGpu;
use crate::mem::{PageMem, PageTable};

// Generic DRM ioctl function numbers (drm.h).
const DRM_VERSION: u64 = 0x00;
const DRM_GEM_CLOSE: u64 = 0x09;
const DRM_GET_CAP: u64 = 0x0c;
const DRM_SET_CLIENT_CAP: u64 = 0x0d;
const DRM_SYNCOBJ_CREATE: u64 = 0xbf;
const DRM_SYNCOBJ_DESTROY: u64 = 0xc0;
const DRM_SYNCOBJ_WAIT: u64 = 0xc3;
const DRM_SYNCOBJ_RESET: u64 = 0xc4;
const DRM_SYNCOBJ_SIGNAL: u64 = 0xc5;
// Panfrost: DRM_COMMAND_BASE (0x40) + DRM_PANFROST_*.
const PANFROST_SUBMIT: u64 = 0x40;
const PANFROST_WAIT_BO: u64 = 0x41;
const PANFROST_CREATE_BO: u64 = 0x42;
const PANFROST_MMAP_BO: u64 = 0x43;
const PANFROST_GET_PARAM: u64 = 0x44;
const PANFROST_GET_BO_OFFSET: u64 = 0x45;
const PANFROST_MADVISE: u64 = 0x48;

const PANFROST_BO_NOEXEC: u32 = 1;
const PANFROST_BO_HEAP: u32 = 2;
const PANFROST_JD_REQ_FS: u32 = 1;
const DRM_CAP_SYNCOBJ: u64 = 0x13;

/// GPU virtual addresses handed out, as Linux panfrost: [32 MiB, 4 GiB).
const VA_START: u64 = 32 << 20;
const VA_END: u64 = 4 << 30;
/// Growable heaps (the tiler heap) are backed up to this much; Linux maps
/// them on GPU page faults instead.
const HEAP_BACKING_MAX: usize = 32 << 20;
/// `mmap` offsets: handle << 32.
const MMAP_SHIFT: u32 = 32;

fn rd32(p: &[u8], off: usize) -> Result<u32> {
    p.get(off..off + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap())).ok_or(Error::new(EINVAL))
}

fn rd64(p: &[u8], off: usize) -> Result<u64> {
    p.get(off..off + 8).map(|b| u64::from_le_bytes(b.try_into().unwrap())).ok_or(Error::new(EINVAL))
}

fn wr32(p: &mut [u8], off: usize, v: u32) -> Result<()> {
    p.get_mut(off..off + 4).ok_or(Error::new(EINVAL))?.copy_from_slice(&v.to_le_bytes());
    Ok(())
}

fn wr64(p: &mut [u8], off: usize, v: u64) -> Result<()> {
    p.get_mut(off..off + 8).ok_or(Error::new(EINVAL))?.copy_from_slice(&v.to_le_bytes());
    Ok(())
}

struct Bo {
    mem: PageMem,
    va: u64,
    /// GPU-visible size (heaps: may exceed the backing).
    size: u64,
}

struct Client {
    vm: PageTable,
    bos: BTreeMap<u32, Bo>,
    next_handle: u32,
    next_va: u64,
    syncobjs: BTreeMap<u32, ()>,
    next_sync: u32,
}

impl Client {
    fn new() -> Result<Self> {
        Ok(Self {
            vm: PageTable::new().map_err(|_| Error::new(ENOMEM))?,
            bos: BTreeMap::new(),
            next_handle: 1,
            next_va: VA_START,
            syncobjs: BTreeMap::new(),
            next_sync: 1,
        })
    }
}

enum Handle {
    Root,
    Render(Box<Client>),
}

pub struct RenderScheme {
    /// Print every request with a timestamp (`--serve-fg`).
    pub trace: bool,
    power: DevicePower,
    render: Option<RenderGpu>,
    open_clients: usize,
    handles: HandleMap<Handle>,
    root_id: Option<usize>,
}

impl RenderScheme {
    pub fn new(power: DevicePower) -> Self {
        Self { trace: false, power, render: None, open_clients: 0, handles: HandleMap::new(), root_id: None }
    }

    fn client(&mut self, id: usize) -> Result<&mut Client> {
        match self.handles.get_mut(id)? {
            Handle::Render(c) => Ok(c),
            Handle::Root => Err(Error::new(EBADF)),
        }
    }

    fn get_param(&mut self, param: u32) -> Result<u64> {
        let _access = self.begin()?;
        let gpu = &self.render.as_ref().ok_or(Error::new(EIO))?.gpu;
        let f = &gpu.features;
        let reg = |off: usize| u64::from(gpu.r32(off));
        Ok(match param {
            0 => u64::from(f.id >> 16),            // GPU_PROD_ID
            1 => u64::from(f.id & 0xffff),         // GPU_REVISION
            2 => f.shader_present,
            3 => f.tiler_present,
            4 => f.l2_present,
            5 => reg(0xe00) | (reg(0xe04) << 32),  // STACK_PRESENT
            6 => u64::from(f.as_present),
            7 => u64::from(f.js_present),
            8 => u64::from(f.l2),
            9 => u64::from(f.core),
            10 => u64::from(f.tiler),
            11 => u64::from(f.mem),
            12 => u64::from(f.mmu),
            13 => reg(0xac),                       // THREAD_FEATURES
            14 => reg(0xa0),                       // MAX_THREADS
            15 => reg(0xa4),                       // THREAD_MAX_WORKGROUP_SZ
            16 => reg(0xa8),                       // THREAD_MAX_BARRIER_SZ
            17 => reg(0x300),                      // COHERENCY_FEATURES
            18..=21 => reg(0xb0 + 4 * (param as usize - 18)), // TEXTURE_FEATURES0-3
            22..=37 => reg(0xc0 + 4 * (param as usize - 22)), // JS_FEATURES0-15
            38 => u64::from(f.l2_present.count_ones()),        // NR_CORE_GROUPS
            // Read like Linux does, although they are documented for Bifrost
            // (both read 0 on the T860 r2p0).
            39 => reg(0x310),                                  // THREAD_TLS_ALLOC
            40 => reg(0x4c),                                   // AFBC_FEATURES
            _ => return Err(Error::new(EINVAL)),
        })
    }

    fn create_bo(&mut self, id: usize, size: u32, flags: u32) -> Result<(u32, u64)> {
        let size = u64::from(size).next_multiple_of(4096);
        if size == 0 {
            return Err(Error::new(EINVAL));
        }
        let heap = flags & PANFROST_BO_HEAP != 0;
        let backing = if heap { (size as usize).min(HEAP_BACKING_MAX) } else { size as usize };
        let mem = PageMem::new(backing).map_err(|err| {
            warn!("BO of {backing} bytes: {err}");
            Error::new(ENOMEM)
        })?;
        let c = self.client(id)?;
        let align = if size >= 2 << 20 { 2 << 20 } else { 64 << 10 };
        let va = c.next_va.next_multiple_of(align);
        if va + size > VA_END {
            return Err(Error::new(ENOMEM));
        }
        let exec = flags & PANFROST_BO_NOEXEC == 0;
        for (i, &pa) in mem.phys.iter().enumerate() {
            c.vm.map(va + 4096 * i as u64, pa, exec).map_err(|_| Error::new(ENOMEM))?;
        }
        c.next_va = va + size;
        let handle = c.next_handle;
        c.next_handle += 1;
        c.bos.insert(handle, Bo { mem, va, size });
        Ok((handle, va))
    }

    fn close_bo(&mut self, id: usize, handle: u32) -> Result<()> {
        let _access = self.begin()?;
        let c = self.client(id)?;
        let bo = c.bos.remove(&handle).ok_or(Error::new(ENOENT))?;
        for i in 0..bo.mem.phys.len() {
            c.vm.unmap(bo.va + 4096 * i as u64);
        }
        let _ = bo.size;
        // The GPU may cache the old translations.
        let render = self.render.as_ref().ok_or(Error::new(EIO))?;
        if render.current_vm == Some(id) {
            render.gpu.flush_address_space(0);
        }
        Ok(())
    }

    fn submit(&mut self, id: usize, jc: u64, requirements: u32, out_sync: u32) -> Result<()> {
        let transtab = self.client(id)?.vm.transtab();
        let _access = self.begin()?;
        let render = self.render.as_mut().ok_or(Error::new(EIO))?;
        let gpu = &mut render.gpu;
        // Always reload: the page table may have changed since the last job.
        gpu.set_address_space(0, transtab, mali::MALI_LPAE_MEMATTR).map_err(|err| {
            warn!("address space: {err}");
            Error::new(EIO)
        })?;
        gpu.flush_address_space(0);
        render.current_vm = Some(id);
        let js = if requirements & PANFROST_JD_REQ_FS != 0 { 0 } else { 1 };
        if let Err(err) = gpu.run_chain(js, 0, jc, Duration::from_secs(5)) {
            // Like Linux, the submission itself succeeds; the work is lost.
            warn!("job chain {jc:#x} on slot {js}: {err}");
            if let Err(err) = gpu.reset().and_then(|()| gpu.power_on()) {
                warn!("GPU reset after a fault: {err}");
            }
            render.current_vm = None;
        }
        if out_sync != 0 {
            self.client(id)?.syncobjs.insert(out_sync, ());
        }
        Ok(())
    }

    fn ioctl(&mut self, id: usize, func: u64, p: &mut [u8]) -> Result<usize> {
        match func {
            DRM_VERSION => {
                // version_major/minor/patchlevel (3 × i32, padded), then
                // name_len, date_len, desc_len (3 × u64), then the strings.
                let strings: [&[u8]; 3] = [b"panfrost", b"20180908", b"panfrost DRM (Redox rk3399-gpud)"];
                let lens: Vec<usize> = (0..3).map(|i| rd64(p, 16 + 8 * i).map(|v| v as usize)).collect::<Result<_>>()?;
                wr32(p, 0, 1)?;
                wr32(p, 4, 2)?;
                wr32(p, 8, 0)?;
                let mut off = 40;
                for (i, s) in strings.iter().enumerate() {
                    let n = lens[i].min(s.len());
                    p.get_mut(off..off + n).ok_or(Error::new(EINVAL))?.copy_from_slice(&s[..n]);
                    off += lens[i];
                    wr64(p, 16 + 8 * i, s.len() as u64)?;
                }
                Ok(0)
            }
            DRM_GET_CAP => {
                let cap = rd64(p, 0)?;
                wr64(p, 8, u64::from(cap == DRM_CAP_SYNCOBJ))?;
                Ok(0)
            }
            DRM_SET_CLIENT_CAP => Ok(0),
            DRM_GEM_CLOSE => {
                let handle = rd32(p, 0)?;
                self.close_bo(id, handle)?;
                Ok(0)
            }
            DRM_SYNCOBJ_CREATE => {
                let c = self.client(id)?;
                let handle = c.next_sync;
                c.next_sync += 1;
                c.syncobjs.insert(handle, ());
                wr32(p, 0, handle)?;
                Ok(0)
            }
            DRM_SYNCOBJ_DESTROY => {
                let handle = rd32(p, 0)?;
                self.client(id)?.syncobjs.remove(&handle);
                Ok(0)
            }
            DRM_SYNCOBJ_WAIT => {
                // handles, timeout_nsec, count_handles, flags,
                // first_signaled, pad, deadline_nsec. Everything submitted
                // has finished: the first handle is signalled.
                wr32(p, 24, 0)?;
                Ok(0)
            }
            DRM_SYNCOBJ_RESET | DRM_SYNCOBJ_SIGNAL => Ok(0),
            PANFROST_SUBMIT => {
                // jc, in_syncs, in_sync_count, out_sync, bo_handles,
                // bo_handle_count, requirements.
                let jc = rd64(p, 0)?;
                let out_sync = rd32(p, 20)?;
                let requirements = rd32(p, 36)?;
                self.submit(id, jc, requirements, out_sync)?;
                Ok(0)
            }
            PANFROST_WAIT_BO => Ok(0),
            PANFROST_CREATE_BO => {
                let size = rd32(p, 0)?;
                let flags = rd32(p, 4)?;
                let (handle, va) = self.create_bo(id, size, flags)?;
                wr32(p, 8, handle)?;
                wr64(p, 16, va)?;
                Ok(0)
            }
            PANFROST_MMAP_BO => {
                let handle = rd32(p, 0)?;
                if !self.client(id)?.bos.contains_key(&handle) {
                    return Err(Error::new(ENOENT));
                }
                wr64(p, 8, u64::from(handle) << MMAP_SHIFT)?;
                Ok(0)
            }
            PANFROST_GET_PARAM => {
                let param = rd32(p, 0)?;
                let value = self.get_param(param)?;
                wr64(p, 8, value)?;
                Ok(0)
            }
            PANFROST_GET_BO_OFFSET => {
                let handle = rd32(p, 0)?;
                let va = self.client(id)?.bos.get(&handle).ok_or(Error::new(ENOENT))?.va;
                wr64(p, 8, va)?;
                Ok(0)
            }
            PANFROST_MADVISE => {
                wr32(p, 8, 1)?; // retained
                Ok(0)
            }
            _ => {
                warn!("unsupported DRM ioctl {func:#x} ({} bytes)", p.len());
                Err(Error::new(EINVAL))
            }
        }
    }

    fn begin(&mut self) -> Result<DeviceAccess> {
        let access = self.power.acquire().map_err(|err| {
            warn!("cannot acquire GPU: {err}");
            Error::new(EIO)
        })?;
        self.power_up(access.generation()).map_err(|err| {
            warn!("GPU power-up: {err}");
            Error::new(EIO)
        })?;
        Ok(access)
    }

    fn power_up(&mut self, generation: u64) -> std::result::Result<(), String> {
        if let Some(render) = &mut self.render {
            if render.restore(generation, crate::open_gpu)? {
                info!("GPU restored for resume {generation}");
            }
        } else {
            self.render = Some(RenderGpu::start(crate::open_gpu()?, generation)?);
            info!("GPU powered up for the first client");
        }
        Ok(())
    }

    fn park(&mut self) -> std::result::Result<(), String> {
        let Some(render) = self.render.take() else { return Ok(()) };
        let access = self.power.acquire().map_err(|err| err.to_string())?;
        if access.generation() != render.generation {
            // The last client exited without using the GPU after wake.
            // The old mapping is unusable until the domain comes back.
            return crate::park();
        }
        render.gpu.power_off();
        drop(render);
        crate::set_gpu_domain(false)
    }
}

impl SchemeSync for RenderScheme {
    fn scheme_root(&mut self) -> Result<usize> {
        if let Some(id) = self.root_id {
            return Ok(id);
        }
        let id = self.handles.insert(Handle::Root);
        self.root_id = Some(id);
        Ok(id)
    }

    fn openat(&mut self, dirfd: usize, path: &str, _flags: usize, _fcntl_flags: u32, _ctx: &CallerCtx) -> Result<OpenResult> {
        if !matches!(self.handles.get(dirfd)?, Handle::Root) {
            return Err(Error::new(EACCES));
        }
        match path.trim_matches('/') {
            "render" => {
                if self.trace {
                    crate::step("open render");
                }
                let client = Client::new()?;
                let _access = self.begin()?;
                self.open_clients += 1;
                let id = self.handles.insert(Handle::Render(Box::new(client)));
                Ok(OpenResult::ThisScheme { number: id, flags: NewFdFlags::empty() })
            }
            "" => {
                let id = self.handles.insert(Handle::Root);
                Ok(OpenResult::ThisScheme { number: id, flags: NewFdFlags::empty() })
            }
            _ => Err(Error::new(ENOENT)),
        }
    }

    fn fstat(&mut self, id: usize, stat: &mut Stat, _ctx: &CallerCtx) -> Result<()> {
        match self.handles.get(id)? {
            Handle::Root => stat.st_mode = MODE_DIR | 0o755,
            Handle::Render(_) => {
                stat.st_mode = MODE_CHR | 0o666;
                // DRM major 226, render minors start at 128.
                stat.st_dev = (226 << 8) | 128;
            }
        }
        Ok(())
    }

    fn call(&mut self, id: usize, payload: &mut [u8], metadata: &[u64], _ctx: &CallerCtx) -> Result<usize> {
        let func = *metadata.first().ok_or(Error::new(EINVAL))?;
        if self.trace {
            crate::step(&format!("ioctl {func:#x} ({} bytes) from fd {id}", payload.len()));
        }
        self.client(id)?;
        let res = self.ioctl(id, func, payload);
        if self.trace {
            crate::step(&format!("ioctl {func:#x} -> {res:?}"));
        }
        res
    }

    fn mmap_prep(&mut self, id: usize, offset: u64, size: usize, _flags: MapFlags, _ctx: &CallerCtx) -> Result<usize> {
        if self.trace {
            crate::step(&format!("mmap offset {offset:#x} size {size:#x} from fd {id}"));
        }
        let c = self.client(id)?;
        let handle = (offset >> MMAP_SHIFT) as u32;
        let within = (offset & ((1 << MMAP_SHIFT) - 1)) as usize;
        let bo = c.bos.get(&handle).ok_or(Error::new(EINVAL))?;
        if within + size > bo.mem.len {
            return Err(Error::new(EINVAL));
        }
        Ok(bo.mem.virt as usize + within)
    }

    fn on_close(&mut self, id: usize) {
        if let Some(Handle::Render(_)) = self.handles.remove(id) {
            if let Some(render) = &mut self.render {
                if render.current_vm == Some(id) {
                    render.current_vm = None;
                }
            }
            self.open_clients -= 1;
            if self.open_clients == 0 {
                match self.park() {
                    Ok(()) => info!("last client gone, GPU powered down"),
                    Err(err) => warn!("GPU power-down: {err}"),
                }
            }
        }
    }
}

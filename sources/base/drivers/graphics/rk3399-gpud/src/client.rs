//! `rk3399-gpud --client-test`: exercises `/scheme/mali/render` the way
//! relibc forwards Mesa's DRM ioctls (scheme calls with the ioctl function
//! number as metadata, raw C structs), without relibc or Mesa.

use libredox::call::MmapArgs;
use libredox::flag::{MAP_SHARED, O_RDWR, PROT_READ, PROT_WRITE};
use libredox::Fd;
use syscall::CallFlags;

use crate::mali;

struct Render {
    fd: Fd,
}

struct ClientBo {
    handle: u32,
    va: u64,
    ptr: *mut u32,
    len: usize,
}

impl ClientBo {
    fn words(&self) -> &mut [u32] {
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.len / 4) }
    }

    fn read(&self, word: usize) -> u32 {
        unsafe { std::ptr::read_volatile(self.ptr.add(word)) }
    }

    fn gpu(&self, word: usize) -> u64 {
        self.va + 4 * word as u64
    }
}

fn put32(b: &mut [u8], off: usize, v: u32) {
    b[off..off + 4].copy_from_slice(&v.to_le_bytes());
}

fn put64(b: &mut [u8], off: usize, v: u64) {
    b[off..off + 8].copy_from_slice(&v.to_le_bytes());
}

fn get32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(b[off..off + 4].try_into().unwrap())
}

fn get64(b: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(b[off..off + 8].try_into().unwrap())
}

impl Render {
    fn open() -> Result<Self, String> {
        let fd = Fd::open("/scheme/mali/render", O_RDWR, 0).map_err(|e| format!("open /scheme/mali/render: {e}"))?;
        Ok(Self { fd })
    }

    fn ioctl(&self, func: u64, buf: &mut [u8]) -> Result<(), String> {
        self.fd.call_rw(buf, CallFlags::empty(), &[func]).map(|_| ()).map_err(|e| format!("ioctl {func:#x}: {e}"))
    }

    fn version(&self) -> Result<String, String> {
        // redox-ioctl wire format: 3 × int, pad, 3 × size_t, then strings.
        let mut b = vec![0u8; 40];
        self.ioctl(0x00, &mut b)?;
        let lens: Vec<usize> = (0..3).map(|i| get64(&b, 16 + 8 * i) as usize).collect();
        let mut b2 = vec![0u8; 40 + lens.iter().sum::<usize>()];
        for (i, l) in lens.iter().enumerate() {
            put64(&mut b2, 16 + 8 * i, *l as u64);
        }
        self.ioctl(0x00, &mut b2)?;
        let name = String::from_utf8_lossy(&b2[40..40 + lens[0]]).into_owned();
        Ok(format!("{name} {}.{}.{}", get32(&b2, 0), get32(&b2, 4), get32(&b2, 8)))
    }

    fn param(&self, param: u32) -> Result<u64, String> {
        let mut b = [0u8; 16];
        put32(&mut b, 0, param);
        self.ioctl(0x44, &mut b)?;
        Ok(get64(&b, 8))
    }

    fn create_bo(&self, size: u32, flags: u32) -> Result<ClientBo, String> {
        let mut b = [0u8; 24];
        put32(&mut b, 0, size);
        put32(&mut b, 4, flags);
        self.ioctl(0x42, &mut b)?;
        let handle = get32(&b, 8);
        let va = get64(&b, 16);
        let mut m = [0u8; 16];
        put32(&mut m, 0, handle);
        self.ioctl(0x43, &mut m)?;
        let offset = get64(&m, 8);
        let len = size as usize;
        let ptr = unsafe {
            libredox::call::mmap(MmapArgs {
                fd: self.fd.raw(),
                offset,
                length: len,
                flags: MAP_SHARED,
                prot: PROT_READ | PROT_WRITE,
                addr: core::ptr::null_mut(),
            })
        }
        .map_err(|e| format!("mmap BO {handle}: {e}"))?;
        Ok(ClientBo { handle, va, ptr: ptr.cast(), len })
    }

    fn close_bo(&self, bo: ClientBo) -> Result<(), String> {
        unsafe {
            let _ = libredox::call::munmap(bo.ptr.cast(), bo.len);
        }
        let mut b = [0u8; 8];
        put32(&mut b, 0, bo.handle);
        self.ioctl(0x09, &mut b)
    }

    fn submit(&self, jc: u64, fragment: bool, out_sync: u32) -> Result<(), String> {
        // struct drm_panfrost_submit: jc, in_syncs, in_sync_count, out_sync,
        // bo_handles, bo_handle_count, requirements.
        let mut b = [0u8; 40];
        put64(&mut b, 0, jc);
        put32(&mut b, 20, out_sync);
        put32(&mut b, 36, u32::from(fragment));
        self.ioctl(0x40, &mut b)
    }

    fn syncobj_create(&self) -> Result<u32, String> {
        let mut b = [0u8; 8];
        self.ioctl(0xbf, &mut b)?;
        Ok(get32(&b, 0))
    }

    fn syncobj_wait(&self, handle: u32) -> Result<(), String> {
        let handles = [handle];
        let mut b = [0u8; 40];
        put64(&mut b, 0, handles.as_ptr() as u64);
        put64(&mut b, 8, i64::MAX as u64);
        put32(&mut b, 16, 1);
        self.ioctl(0xc3, &mut b)
    }
}

fn fence() {
    std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
}

/// Let an operator test the ordinary power scheme while the same render
/// file, mappings and completed sync object stay open. Never request sleep.
fn wait_resume() -> Result<(), String> {
    use std::time::{Duration, Instant};

    let mut watch = common::resume::ResumeWatch::open().map_err(|err| err.to_string())?;
    let start = Instant::now();
    println!("READY: waiting for a system resume (120 seconds of awake time)");
    loop {
        if watch.try_resumed().map_err(|err| err.to_string())? != 0 {
            return Ok(());
        }
        if start.elapsed() >= Duration::from_secs(120) {
            return Err("no system resume observed".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

pub fn client_test(across_resume: bool) -> Result<(), String> {
    crate::step("client: open");
    let r = Render::open()?;
    crate::step("client: version");
    println!("driver: {}", r.version()?);
    let id = r.param(0)?;
    println!("GPU_PROD_ID {id:#x}, revision {:#x}, shader cores {:#x}, JS0 features {:#x}", r.param(1)?, r.param(2)?, r.param(22)?);
    if id != 0x860 {
        return Err(format!("unexpected product id {id:#x}"));
    }

    // Write Value jobs in one BO writing into a large multi-chunk BO
    // (6 MiB: at least two physically contiguous chunks).
    crate::step("client: create BOs");
    let jobs = r.create_bo(4096, 0)?;
    crate::step("client: jobs BO mapped");
    let big = r.create_bo(6 << 20, 1)?;
    crate::step("client: big BO mapped");
    println!("BOs: jobs at GPU {:#x}, 6 MiB target at {:#x}", jobs.va, big.va);
    let last = big.len / 4 - 16;
    big.words()[0..2].fill(0xdead_beef);
    big.words()[last..last + 2].fill(0xdead_beef);
    let w = jobs.words();
    mali::write_value_job(&mut w[0..16], 1, jobs.gpu(16), big.gpu(0), mali::WRITE_VALUE_ZERO);
    mali::write_value_job(&mut w[16..32], 2, 0, big.gpu(last), mali::WRITE_VALUE_CYCLE_COUNTER);
    fence();
    let sync = r.syncobj_create()?;
    crate::step("client: submit write value");
    r.submit(jobs.va, false, sync)?;
    crate::step("client: submitted");
    r.syncobj_wait(sync)?;
    if jobs.read(0) != mali::EXCEPTION_DONE || jobs.read(16) != mali::EXCEPTION_DONE {
        return Err(format!("write value: job statuses {:#x} {:#x}", jobs.read(0), jobs.read(16)));
    }
    let zero = u64::from(big.read(0)) | (u64::from(big.read(1)) << 32);
    let cycles = u64::from(big.read(last)) | (u64::from(big.read(last + 1)) << 32);
    if zero != 0 || cycles == 0xdead_beef_dead_beef {
        return Err(format!("write value: targets {zero:#x} {cycles:#x}"));
    }
    println!("PASS: Write Value jobs through the render node (first and last page of a 6 MiB BO; cycles {cycles})");
    r.close_bo(big)?;

    // A fragment job clearing a 64×64 render target in its own BO.
    const W: u32 = 64;
    const H: u32 = 64;
    let fb = r.create_bo(4 * W * H, 1)?;
    let desc = r.create_bo(8192, 1)?;
    fb.words().fill(0x1111_1111);
    let color = 0xff99_33ccu32;
    let d = desc.words();
    mali::clear_framebuffer(&mut d[64..], W, H, desc.gpu(1024), fb.va, 4 * W, color);
    mali::fragment_job(&mut jobs.words()[32..48], 1, 0, desc.gpu(64), W, H);
    fence();
    if across_resume {
        wait_resume()?;
        r.syncobj_wait(sync)?;
        if fb.read(0) != 0x1111_1111 || jobs.read(0) != mali::EXCEPTION_DONE {
            return Err("lost render buffer contents after resume".into());
        }
    }
    crate::step("client: submit fragment");
    r.submit(jobs.gpu(32), true, 0)?;
    crate::step("client: submitted");
    if jobs.read(32) != mali::EXCEPTION_DONE {
        return Err(format!("clear: job status {:#x}", jobs.read(32)));
    }
    let wrong = (0..(W * H) as usize).filter(|&i| fb.read(i) != color).count();
    if wrong != 0 {
        return Err(format!("clear: {wrong} of {} pixels wrong (first {:#010x})", W * H, fb.read(0)));
    }
    println!("PASS: fragment job cleared {W}x{H} pixels in a client BO");
    if across_resume {
        if r.param(0)? != id {
            return Err("product id changed after resume".into());
        }
        println!("PASS: render file and mappings survived system suspend");
    }
    r.close_bo(fb)?;
    r.close_bo(desc)?;
    r.close_bo(jobs)?;
    Ok(())
}

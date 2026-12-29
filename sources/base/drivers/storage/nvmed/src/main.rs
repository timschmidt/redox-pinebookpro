use std::cell::RefCell;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::rc::Rc;
use std::sync::Arc;

use common::MemoryType;
use driver_block::{Disk, PhysAddr, RingDiskScheme};
use pcid_interface::{irq_helpers, PciBar, PciFunctionHandle};

use self::nvme::Nvme;
use crate::nvme::NvmeNamespace;

mod nvme;

#[derive(Clone)]
struct NvmeDisk {
    nvme: Arc<Nvme>,
    ns: NvmeNamespace,
}

impl Disk for NvmeDisk {
    fn block_size(&self) -> u32 {
        self.ns.block_size.try_into().unwrap()
    }

    fn size(&self) -> u64 {
        self.ns.blocks * self.ns.block_size
    }

    async fn read(&mut self, block: u64, buffer: &mut [u8]) -> syscall::Result<usize> {
        let _access = self.nvme.begin().await?;
        self.nvme.namespace_read(&self.ns, block, buffer).await
    }

    async fn write(&mut self, block: u64, buffer: &[u8]) -> syscall::Result<usize> {
        let _access = self.nvme.begin().await?;
        self.nvme.namespace_write(&self.ns, block, buffer).await
    }

    async unsafe fn write_dma(
        &mut self,
        start_lba: u64,
        addr: PhysAddr,
        num_sectors: u32,
    ) -> syscall::Result<()> {
        let _access = self.nvme.begin().await?;
        self.nvme
            .namespace_write_zerocopy(
                &self.ns,
                start_lba,
                addr.as_usize() as u64,
                u64::from(num_sectors),
            )
            .await
    }

    async unsafe fn read_dma(
        &mut self,
        start_lba: u64,
        addr: PhysAddr,
        num_sectors: u32,
    ) -> syscall::Result<()> {
        let _access = self.nvme.begin().await?;
        self.nvme
            .namespace_read_zerocopy(
                &self.ns,
                start_lba,
                addr.as_usize() as u64,
                u64::from(num_sectors),
            )
            .await
    }
}

fn time_arm(time_handle: &mut File, secs: i64) -> io::Result<()> {
    let mut time_buf = syscall::TimeSpec::default();
    if time_handle.read(&mut time_buf)? < time_buf.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "time read too small",
        ));
    }
    time_buf.tv_sec += secs;
    time_handle.write(&time_buf)?;
    Ok(())
}

fn main() {
    pcid_interface::pci_daemon(daemon);
}

fn failed(daemon: daemon::Daemon, name: &str, marker: Option<&str>, why: &str) {
    if let Some(path) = marker {
        if let Err(err) = write_marker(path, "failed") {
            log::warn!("nvmed: cannot update {path}: {err}");
        }
    }
    log::error!("nvmed: {name} offline: {why}");
    daemon.ready();
}

// Do not probe partitions or free queues and buffers that a late DMA
// completion can still target. Let the spawner continue with other
// devices and keep the executor available to acknowledge interrupts.
async fn offline(
    setup: &mut Option<common::resume::DeviceAccess>,
    daemon: daemon::Daemon, name: &str, marker: Option<&str>, why: &str,
) -> ! {
    drop(setup.take());
    failed(daemon, name, marker, why);
    loop {
        futures::future::pending::<()>().await;
    }
}

fn write_marker(path: &str, state: &str) -> io::Result<()> {
    let mut file = File::create(path)?;
    file.write_all(state.as_bytes())?;
    file.sync_all()
}

fn daemon(daemon: daemon::Daemon, mut pcid_handle: PciFunctionHandle) -> ! {
    let pci_config = pcid_handle.config();

    let scheme_name = format!("disk.{}-nvme", pci_config.func.name());

    common::setup_logging(
        "disk",
        "pci",
        &scheme_name,
        common::output_level(),
        common::file_level(),
    );

    unsafe {
        if libc::setpriority(libc::PRIO_PROCESS, 0, -10) == -1 {
            log::error!("nvmed: Failed to set nice value");
        } else {
            log::debug!("nvmed: set nice value to -10");
        }
    }

    log::debug!("NVME PCI CONFIG: {:?}", pci_config);

    // On a host bridge that never times out a request (RK3399), a
    // controller that stops answering stalls this process's CPU for good.
    // A marker left by a probe that never finished makes this boot skip the
    // device once. Where it cannot be written (the initfs), no guard.
    let guard = format!("/var/lib/pcid/{scheme_name}-probe");
    if fs::read(&guard).is_ok_and(|s| s == b"probing") {
        let _ = write_marker(&guard, "skipped");
        log::warn!(
            "nvmed: the last boot's probe of this controller never finished; \
             leaving it alone this boot, the next boot tries again"
        );
        daemon.ready();
        std::process::exit(0);
    }
    let marker = fs::create_dir_all("/var/lib/pcid")
        .and_then(|()| write_marker(&guard, "probing"))
        .ok()
        .map(|_| guard.as_str());
    if marker.is_some() {
        // A panic is a clean failure, not a stall: the next boot may try.
        let path = guard.clone();
        let default_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let _ = write_marker(&path, "failed");
            default_hook(info);
        }));
    }

    // A missing BAR can result from incomplete enumeration. No DMA
    // allocations have been exposed until init() programs the admin queues.
    let valid = match pci_config.func.bars[0] {
        PciBar::Memory32 { addr, size } => addr != 0 && size >= 0x1010,
        PciBar::Memory64 { addr, size } => addr != 0 && size >= 0x1010,
        _ => false,
    };
    if !valid {
        failed(daemon, &scheme_name, marker, "invalid register BAR");
        std::process::exit(0);
    }
    let (power, access) = match nvme::power::Power::open(&mut pcid_handle) {
        Ok(pair) => pair,
        Err(err) => {
            failed(daemon, &scheme_name, marker, &format!("device access failed: {err}"));
            std::process::exit(0);
        }
    };
    let mut setup = Some(access);
    let bar = unsafe { pcid_handle.map_bar(0, MemoryType::Uncacheable) };
    let (address, size) = (bar.ptr.as_ptr() as usize, bar.bar_size);

    let interrupt_vector = irq_helpers::pci_allocate_interrupt_vector(&mut pcid_handle, "nvmed");
    let iv = interrupt_vector.vector();
    let intx = interrupt_vector.is_intx();
    let irq_handle = interrupt_vector.irq_handle().try_clone().unwrap();

    let nvme = match Nvme::new(address, size, interrupt_vector, pcid_handle, power) {
        Ok(nvme) => nvme,
        Err(err) => {
            failed(daemon, &scheme_name, marker, &format!("controller setup failed: {err}"));
            std::process::exit(0);
        }
    };

    let initialized = unsafe { nvme.init() };
    let nvme = Arc::new(nvme);
    let executor = nvme::executor::init(Arc::clone(&nvme), iv, intx, irq_handle);
    if initialized.is_err() {
        executor.block_on(offline(&mut setup, daemon, &scheme_name, marker, "initialization failed"));
    }
    log::debug!("Finished base initialization");

    let mut time_handle = File::open(&format!("/scheme/time/{}", libredox::flag::CLOCK_MONOTONIC))
        .expect("failed to open time handle");

    let mut time_events = Box::pin(
        executor.register_external_event(time_handle.as_raw_fd() as usize, event::EventFlags::READ),
    );

    // Try to init namespaces for 5 seconds
    time_arm(&mut time_handle, 5).expect("failed to arm timer");
    let (daemon, mut namespaces) = executor.block_on(async {
        let namespaces_future = nvme.init_with_queues();
        let time_future = time_events.as_mut().next();
        futures::pin_mut!(namespaces_future);
        futures::pin_mut!(time_future);
        match futures::future::select(namespaces_future, time_future).await {
            futures::future::Either::Left((Ok(namespaces), _)) => (daemon, namespaces),
            futures::future::Either::Left((Err(_), _)) => {
                offline(&mut setup, daemon, &scheme_name, marker, "namespace initialization failed").await
            }
            futures::future::Either::Right(_) => {
                offline(&mut setup, daemon, &scheme_name, marker, "namespace initialization timed out").await
            }
        }
    });
    log::debug!("Initialized!");

    // The disk layer scans partitions without a timeout. Check every
    // namespace first. An I/O error is local to the namespace, whereas
    // a timeout can leave a command using the controller's bounce buffer.
    let daemon = executor.block_on(async {
        let mut failed = Vec::new();
        for (&id, ns) in &namespaces {
            time_arm(&mut time_handle, 3).expect("failed to arm timer");
            let len = ns.block_size as usize;
            let mut probe = vec![0u8; len];
            let read = nvme.namespace_read(ns, 0, &mut probe);
            let timeout = time_events.as_mut().next();
            futures::pin_mut!(read);
            futures::pin_mut!(timeout);
            match futures::future::select(read, timeout).await {
                futures::future::Either::Left((Ok(n), _)) if n == len => {
                    log::info!("nvmed: first read OK on {scheme_name}/{id}");
                }
                futures::future::Either::Left((result, _)) => {
                    log::error!("nvmed: {scheme_name}/{id} first read failed: {result:?}");
                    failed.push(id);
                }
                futures::future::Either::Right(_) => {
                    nvme.log_stuck_state();
                    offline(&mut setup, daemon, &scheme_name, marker, "first read timed out").await
                }
            }
        }
        for id in failed {
            namespaces.remove(&id);
        }
        if namespaces.is_empty() {
            offline(&mut setup, daemon, &scheme_name, marker, "no readable namespaces").await
        }
        daemon
    });
    if let Some(path) = marker {
        let _ = write_marker(path, "ok");
    }

    let scheme = Rc::new(RefCell::new(RingDiskScheme::new(
        Some(daemon),
        scheme_name,
        namespaces
            .into_iter()
            .map(|(k, ns)| {
                (
                    k,
                    NvmeDisk {
                        nvme: nvme.clone(),
                        ns,
                    },
                )
            })
            .collect(),
        executor.clone(),
    )));

    drop(setup);
    let mut scheme_events = Box::pin(executor.register_external_event(
        scheme.borrow().event_handle().raw(),
        event::EventFlags::READ,
    ));

    // TODO: Drivers-block will open time fd.
    // libredox::call::setrens(0, 0).expect("nvmed: failed to enter null namespace");

    log::debug!("Starting to listen for scheme events");

    executor.block_on(async {
        loop {
            log::trace!("new event iteration");
            if let Err(err) = scheme.borrow_mut().tick().await {
                log::error!("scheme error: {err}");
            }
            let _ = scheme_events.as_mut().next().await;
        }
    });

    //TODO: destroy NVMe stuff

    std::process::exit(0);
}

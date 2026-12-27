use std::cell::RefCell;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::rc::Rc;
use std::sync::Arc;

use common::MemoryType;
use driver_block::{Disk, PhysAddr, RingDiskScheme};
use pcid_interface::{irq_helpers, PciFunctionHandle};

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
        self.nvme.namespace_read(&self.ns, block, buffer).await
    }

    async fn write(&mut self, block: u64, buffer: &[u8]) -> syscall::Result<usize> {
        self.nvme.namespace_write(&self.ns, block, buffer).await
    }

    async unsafe fn write_dma(
        &mut self,
        start_lba: u64,
        addr: PhysAddr,
        num_sectors: u32,
    ) -> syscall::Result<()> {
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
            log::error!("nvmed: Successfully set process priority to 10");
        }
    }

    log::debug!("NVME PCI CONFIG: {:?}", pci_config);

    // On a host bridge that never times out a request (RK3399), a
    // controller that stops answering stalls this process's CPU for good.
    // A marker left by a probe that never finished makes this boot skip the
    // device once. Where it cannot be written (the initfs), no guard.
    let guard = format!("/var/lib/pcid/{scheme_name}-probe");
    let write_synced = |state: &str| {
        File::create(&guard)
            .and_then(|mut f| f.write_all(state.as_bytes()).and_then(|()| f.sync_all()))
    };
    if fs::read(&guard).is_ok_and(|s| s == b"probing") {
        let _ = write_synced("skipped");
        log::warn!(
            "nvmed: the last boot's probe of this controller never finished; \
             leaving it alone this boot, the next boot tries again"
        );
        std::process::exit(0);
    }
    let guarded = fs::create_dir_all("/var/lib/pcid").and_then(|()| write_synced("probing")).is_ok();
    if guarded {
        // A panic is a clean failure, not a stall: the next boot may try.
        let path = guard.clone();
        let default_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let _ = File::create(&path).and_then(|mut f| f.write_all(b"failed").and_then(|()| f.sync_all()));
            default_hook(info);
        }));
    }

    let address = unsafe { pcid_handle.map_bar(0, MemoryType::Uncacheable).ptr };

    let interrupt_vector = irq_helpers::pci_allocate_interrupt_vector(&mut pcid_handle, "nvmed");
    let iv = interrupt_vector.vector();
    let intx = interrupt_vector.is_intx();
    let irq_handle = interrupt_vector.irq_handle().try_clone().unwrap();

    let mut nvme = Nvme::new(address.as_ptr() as usize, interrupt_vector, pcid_handle)
        .expect("nvmed: failed to allocate driver data");

    unsafe { nvme.init().expect("nvmed: failed to init") }
    log::debug!("Finished base initialization");
    let nvme = Arc::new(nvme);

    let executor = nvme::executor::init(Arc::clone(&nvme), iv, intx, irq_handle);

    let mut time_handle = File::open(&format!("/scheme/time/{}", libredox::flag::CLOCK_MONOTONIC))
        .expect("failed to open time handle");

    let mut time_events = Box::pin(
        executor.register_external_event(time_handle.as_raw_fd() as usize, event::EventFlags::READ),
    );

    // Try to init namespaces for 5 seconds
    time_arm(&mut time_handle, 5).expect("failed to arm timer");
    let namespaces = executor.block_on(async {
        let namespaces_future = nvme.init_with_queues();
        let time_future = time_events.as_mut().next();
        futures::pin_mut!(namespaces_future);
        futures::pin_mut!(time_future);
        match futures::future::select(namespaces_future, time_future).await {
            futures::future::Either::Left((namespaces, _)) => namespaces,
            futures::future::Either::Right(_) => panic!("timeout on init"),
        }
    });
    log::debug!("Initialized!");

    // One read with a timeout before the disk layer reads partition tables
    // without one: a host bridge whose DMA does not work shows up here.
    if let Some(ns) = namespaces.values().next() {
        time_arm(&mut time_handle, 3).expect("failed to arm timer");
        let mut probe = vec![0u8; ns.block_size as usize];
        let done = executor.block_on(async {
            let read = nvme.namespace_read(ns, 0, &mut probe);
            let timeout = time_events.as_mut().next();
            futures::pin_mut!(read);
            futures::pin_mut!(timeout);
            matches!(
                futures::future::select(read, timeout).await,
                futures::future::Either::Left((Ok(_), _))
            )
        });
        if done {
            log::info!("nvmed: first read OK");
        } else {
            log::error!("nvmed: first read did not complete");
            nvme.log_stuck_state();
        }
    }
    if guarded {
        let _ = write_synced("ok");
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

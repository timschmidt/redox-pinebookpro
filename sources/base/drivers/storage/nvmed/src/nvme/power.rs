//! Own the device from the first PCI request through the final DMA
//! completion. One task resets the controller after each system suspend.
use std::fs::File;
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use common::io::Io;
use common::resume::{DeviceAccess, DevicePower};
use futures::channel::oneshot;
use futures::future::{select, Either};
use futures::lock::Mutex;
use pcid_interface::PciFunctionHandle;
use syscall::error::{Error, Result, EIO, ENODEV, ETIMEDOUT};

use super::{Nvme, NvmeExecutor};

pub struct Power {
    device: DevicePower,
    // Only the executor uses the new generation before Identify completes.
    queue_generation: AtomicU64,
    online: Mutex<bool>,
}

fn verify_pci(handle: &mut PciFunctionHandle) -> Result<()> {
    let id = handle.config().func.full_device_id;
    let expected = u32::from(id.vendor_id) | (u32::from(id.device_id) << 16);
    // The first config read asks pcid to restore the bridge before BAR
    // access. Both dwords are standard type 0 PCI header registers.
    let read = |handle: &mut PciFunctionHandle, offset| {
        unsafe { handle.try_read_config(offset) }.map_err(|_| Error::new(ENODEV))
    };
    let found = read(handle, 0)?;
    let command = read(handle, 4)?;
    if found != expected || command == u32::MAX || command & 6 != 6 {
        log::error!("nvmed: PCI identity or memory/bus master enable changed");
        return Err(Error::new(ENODEV));
    }
    Ok(())
}

impl Power {
    pub fn open(handle: &mut PciFunctionHandle) -> Result<(Self, DeviceAccess)> {
        let device = DevicePower::open().map_err(|_| Error::new(EIO))?;
        let access = device.acquire().map_err(|_| Error::new(EIO))?;
        // The channel may have been opened before the most recent sleep.
        if access.generation() != 0 {
            verify_pci(handle)?;
        }
        Ok((
            Self {
                device,
                queue_generation: AtomicU64::new(access.generation()),
                online: Mutex::new(true),
            },
            access,
        ))
    }

    /// Also guard late completions and interrupt acknowledgements. The
    /// executor can be woken before the first disk request on resume.
    pub(super) fn queues(&self) -> Option<DeviceAccess> {
        let access = self.device.acquire().ok()?;
        (access.generation() == self.queue_generation.load(Ordering::Acquire)).then_some(access)
    }
}

impl Nvme {
    pub async fn begin(self: &Arc<Self>) -> Result<DeviceAccess> {
        let access = self.power.device.acquire().map_err(|_| Error::new(EIO))?;
        let generation = access.generation();
        let mut online = self.power.online.lock().await;
        if !*online {
            return Err(Error::new(ENODEV));
        }
        if self.power.queue_generation.load(Ordering::Acquire) != generation {
            // Leave existing handles offline if any stage fails. A client
            // must never submit to an earlier incarnation of a namespace.
            *online = false;
            if let Err(err) = self.restore(generation).await {
                log::error!("nvmed: offline after resume {generation}: {err}");
                return Err(err);
            }
            *online = true;
            log::info!("nvmed: restored controller and namespaces for resume {generation}");
        }
        Ok(access)
    }

    async fn restore(self: &Arc<Self>, generation: u64) -> Result<()> {
        // Only legacy INTx has a stable post-reset route on the supported
        // AArch64 platforms. MSI/MSI-X would require fresh programming.
        if !self.interrupt_vector.lock().is_intx() {
            return Err(Error::new(ENODEV));
        }
        verify_pci(&mut self.pcid_interface.lock())?;
        {
            let regs = self.regs.read();
            let low = regs.cap_low.read();
            let high = regs.cap_high.read();
            if !self.caps.matches(low, high) {
                log::error!("nvmed: controller capabilities changed on resume");
                return Err(Error::new(ENODEV));
            }
        }

        // SAFETY: the generation only advances when all holds have been
        // released. The online lock excludes other clients. This runs
        // synchronously on the single executor and PCI was verified above.
        unsafe { self.init()? };
        self.power
            .queue_generation
            .store(generation, Ordering::Release);

        let mut timer = File::open(format!("/scheme/time/{}", libredox::flag::CLOCK_MONOTONIC))
            .map_err(|_| Error::new(EIO))?;
        let executor = NvmeExecutor::current();
        let events = Box::pin(
            executor.register_external_event(timer.as_raw_fd() as usize, event::EventFlags::READ),
        );
        crate::time_arm(&mut timer, 5).map_err(|_| Error::new(EIO))?;

        // An outstanding Identify owns DMA storage. Never drop its future
        // on timeout. The executor retains this separate task through the
        // completion, even when the original client has gone away.
        let worker = self.power.device.acquire().map_err(|_| Error::new(EIO))?;
        let (notify, result) = oneshot::channel();
        let nvme = Arc::clone(self);
        executor.spawn(async move {
            // Keep the fd open until the event subscription is gone.
            let _timer = timer;
            let mut events = events;
            let identify = nvme.init_with_queues();
            let timeout = events.as_mut().next();
            futures::pin_mut!(identify);
            futures::pin_mut!(timeout);
            match select(identify, timeout).await {
                Either::Left((reply, _)) => {
                    let _ = notify.send(reply.map(|_| ()));
                }
                Either::Right(_) => {
                    let _ = notify.send(Err(Error::new(ETIMEDOUT)));
                    drop(worker);
                    futures::future::pending::<()>().await;
                    return;
                }
            }
            drop(worker);
        });
        result.await.map_err(|_| Error::new(EIO))?
    }
}

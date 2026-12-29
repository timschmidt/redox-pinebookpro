//! The controller outlives a system suspend. Only the IRQ reactor may
//! reset it. Keep the scheme registered and replace its DMA queues only
//! after all users of the previous generation have left.

use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::thread;
use std::time::Duration;

use common::resume::{DeviceAccess, DevicePower};
use log::{error, info, warn};
use pcid_interface::irq_helpers::InterruptVector;
use syscall::{Error, Result, ENODEV};

use super::transfer::guarded::{guarded, Access};
use super::{start_device_enumerator, DeviceEnumerationRequest, IrqReactor, PortId, Xhci};
use crate::platform;

const RETRY: Duration = Duration::from_millis(250);

pub(crate) struct Power {
    device: DevicePower,
    online: AtomicU64,
    pub(crate) controller: Option<platform::Controller>,
}

impl Power {
    pub(crate) fn open(controller: Option<platform::Controller>) -> (Arc<Self>, DeviceAccess) {
        let device = DevicePower::open().expect("xhcid: open device power");
        let access = device.acquire().expect("xhcid: acquire startup inhibitor");
        let power = Self {
            device,
            online: AtomicU64::new(access.generation()),
            controller,
        };
        (Arc::new(power), access)
    }

    pub(super) fn is_online(&self, access: &DeviceAccess) -> bool {
        self.online.load(Ordering::Acquire) == access.generation()
    }

    pub(crate) fn access(&self) -> Result<DeviceAccess> {
        self.device
            .acquire()
            .ok()
            .filter(|guard| self.is_online(guard))
            .ok_or(Error::new(ENODEV))
    }

    /// An unavailable counter is never evidence of a working device.
    pub(super) fn wait(&self) -> DeviceAccess {
        loop {
            match self.device.acquire() {
                Ok(access) => return access,
                Err(err) => {
                    warn!("xhcid: cannot verify resume count: {err}");
                    thread::sleep(RETRY);
                }
            }
        }
    }
}

impl<const N: usize> Xhci<N> {
    pub(super) fn block_on<T>(&self, request: impl Future<Output = Result<T>>) -> Result<T> {
        futures::executor::block_on(guarded(request, || {
            if self.halted.load(Ordering::Acquire) {
                Access::Halted
            } else {
                match self.power.access() {
                    Ok(access) => Access::Powered(access),
                    Err(_) => Access::Unavailable,
                }
            }
        }))
        .ok_or(Error::new(ENODEV))?
    }

    /// Retain all mappings, queues and transfer buffers on failure.
    /// A subsequent wake may restore access to an offline controller.
    pub(super) fn quiesce(&self, mut access: DeviceAccess) -> DeviceAccess {
        let mut attempts = 0u64;
        loop {
            match self.reset_after_wake() {
                Ok(()) => {
                    self.halted.store(true, Ordering::Release);
                    return access;
                }
                Err(err) => {
                    attempts += 1;
                    if attempts.is_power_of_two() {
                        error!(
                            "{}: controller offline after resume {}: {err} (attempt {attempts})",
                            self.scheme_name,
                            access.generation()
                        );
                    }
                    drop(access);
                    thread::sleep(RETRY);
                    access = self.power.wait();
                }
            }
        }
    }

    fn stop_enumerator(&self) {
        // Wake recv_timeout even when every port was empty before sleep.
        // The generation check runs before any request is interpreted.
        let _ = self
            .device_enumerator_sender
            .send(DeviceEnumerationRequest {
                port_id: PortId {
                    root_hub_port_num: 1,
                    route_string: 0,
                },
                connect_change: false,
            });
        if let Some(thread) = self.device_enumerator.lock().unwrap().take() {
            thread.join().expect("xhcid: join device enumerator");
        }
        while self.device_enumerator_receiver.try_recv().is_ok() {}
    }
}

/// A reader holds this lock for one scheme request. Readers may sleep
/// waiting for device input. The reactor cancels their completions before
/// obtaining exclusive access. It never takes this lock to report events.
pub struct Host<const N: usize>(pub(super) RwLock<Arc<Xhci<N>>>);

impl<const N: usize> Host<N> {
    pub fn new(controller: Xhci<N>) -> Self {
        Self(RwLock::new(Arc::new(controller)))
    }

    pub fn start(self: &Arc<Self>, irq: Option<InterruptVector>, initial: DeviceAccess) {
        let host = self.clone();
        thread::spawn(move || host.serve(irq, initial));
    }

    fn serve(&self, mut irq: Option<InterruptVector>, mut access: DeviceAccess) -> ! {
        loop {
            let hci = self.0.read().unwrap().clone();
            start_device_enumerator(&hci);
            hci.poll();
            drop(access);

            // Returns only with a changed generation and stopped hardware.
            (access, irq) = IrqReactor::new(hci.clone(), irq).run();
            hci.stop_enumerator();
            drop(hci);

            // Drain in-flight scheme calls before invalidating device
            // handles. Keep the namespace root and monotonically increasing
            // descriptor numbers. Old clients cannot address new devices.
            let children = {
                let owner = self.0.write().unwrap();
                owner
                    .handles
                    .retain(|_, handle| matches!(handle, super::scheme::Handle::SchemeRoot));
                owner.drivers.clear()
            };
            // Process exit can close scheme files. Never wait under the lock.
            for (port, drivers) in children {
                for mut child in drivers {
                    if matches!(child.try_wait(), Ok(Some(_))) {
                        continue;
                    }
                    if let Err(err) = child.kill() {
                        if !matches!(child.try_wait(), Ok(Some(_))) {
                            warn!("xhcid: cannot stop driver on port {port}: {err}");
                        }
                    } else if let Err(err) = child.wait() {
                        warn!("xhcid: cannot reap driver on port {port}: {err}");
                    }
                }
            }
            loop {
                let mut owner = self.0.write().unwrap();
                let x = Arc::get_mut(&mut owner).expect("xhcid: controller still shared");
                match x.restart() {
                    Ok(()) => {
                        x.halted.store(false, Ordering::Release);
                        x.power.online.store(access.generation(), Ordering::Release);
                        info!(
                            "{}: host controller restored for resume {}",
                            x.scheme_name,
                            access.generation()
                        );
                        break;
                    }
                    Err(err) => {
                        error!(
                            "{}: controller offline after resume {}: {err}",
                            x.scheme_name,
                            access.generation()
                        );
                        drop(owner);
                        drop(access);
                        thread::sleep(RETRY);
                        let hci = self.0.read().unwrap();
                        access = hci.quiesce(hci.power.wait());
                    }
                }
            }
        }
    }
}

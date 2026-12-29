use std::sync::{Arc, Mutex};

use common::MemoryType;
use pcid_interface::irq_helpers::{InterruptVector, Msix};
use pcid_interface::{PciBar, PciFunctionHandle};
use plain::Plain;

use crate::intx::{self, Intx, Notification};
use crate::spec::*;
use crate::transport::{Error, Queue, StandardTransport, Transport};

pub struct Device {
    pub transport: Arc<dyn Transport>,
    pub device_space: *const u8,
    interrupts: Interrupts,
}

enum Interrupts {
    Msix(Mutex<Msix>),
    Intx(Intx),
}

// FIXME(andypython): `device_space` should not be `Send` nor `Sync`. Take
// it out of `Device`.
unsafe impl Send for Device {}
unsafe impl Sync for Device {}

impl Device {
    /// Set up a queue whose completions are harvested by the IRQ worker.
    pub fn setup_queue(&self) -> Result<Arc<Queue>, Error> {
        match &self.interrupts {
            Interrupts::Msix(msix) => {
                let irq = msix.lock().unwrap().alloc();
                let queue = self.transport.setup_queue(&irq)?;
                self.transport.setup_default_irq_handler(irq, queue.clone());
                Ok(queue)
            }
            Interrupts::Intx(line) => {
                let queue = self.transport.setup_queue(&line.irq)?;
                line.register(queue.clone());
                Ok(queue)
            }
        }
    }

    /// Give the caller responsibility for harvesting completions.
    pub fn setup_queue_with_notify(&self) -> Result<(Arc<Queue>, Notification), Error> {
        match &self.interrupts {
            Interrupts::Msix(msix) => {
                let irq = msix.lock().unwrap().alloc();
                Ok((self.transport.setup_queue(&irq)?, Notification::Msix(irq)))
            }
            Interrupts::Intx(line) => {
                let notify = line.subscribe(intx::QUEUE)?;
                Ok((self.transport.setup_queue(&line.irq)?, notify))
            }
        }
    }

    pub fn setup_config_notify(&self) -> Result<Notification, Error> {
        match &self.interrupts {
            Interrupts::Msix(msix) => {
                let irq = msix.lock().unwrap().alloc();
                self.transport.setup_config_notify(&irq);
                Ok(Notification::Msix(irq))
            }
            Interrupts::Intx(line) => line.subscribe(intx::CONFIG),
        }
    }
}

/// VirtIO Device Probe
///
/// ## Device State
/// After this function, the device will have been successfully reseted and is ready for use.
///
/// The caller is required to do the following:
/// * Negotiate the device and driver supported features (finialize via [`StandardTransport::finalize_features`])
/// * Create the device specific virtio queues (via [`Device::setup_queue`]). This is *required* to be done
///   before starting the device.
/// * Finally start the device (via [`StandardTransport::run_device`]). At this point, the device
///   is alive.
///
/// ## Panics
/// This function panics if the device is not a virtio device.
pub fn probe_device(pcid_handle: &mut PciFunctionHandle) -> Result<Device, Error> {
    let pci_config = pcid_handle.config();
    let full_device_id = pci_config.func.full_device_id;

    assert_eq!(full_device_id.vendor_id, 0x1af4, "not a virtio device");

    let mut common_addr = None;
    let mut notify_addr = None;
    let mut device_addr = None;
    let mut isr_addr = None;
    let use_msix = cfg!(any(target_arch = "x86", target_arch = "x86_64"))
        && pcid_handle.fetch_all_features().iter().any(|f| f.is_msix());

    for raw_capability in pcid_handle.get_vendor_capabilities() {
        let cap = VirtioPciCap::from_bytes(&raw_capability.data).expect(
            "PCI vendor-specific capability layout should match that of `struct virtio_pci_cap`",
        );

        let Some(cfg_type) = CfgType::try_from_raw(cap.cfg_type) else {
            log::warn!("unknown capability with cfg_type={}", cap.cfg_type);
            continue;
        };

        match cfg_type {
            CfgType::Common | CfgType::Notify | CfgType::Device => {}
            CfgType::Isr if !use_msix && isr_addr.is_none() => {}
            _ => continue,
        }
        if !matches!(
            pci_config.func.bars.get(cap.bar as usize),
            Some(PciBar::Memory32 { .. } | PciBar::Memory64 { .. })
        ) {
            // A device can expose a separate I/O-port capability.
            continue;
        }
        let mapped_bar = unsafe { pcid_handle.map_bar(cap.bar, MemoryType::Uncacheable) };
        if cap.offset as usize >= mapped_bar.bar_size {
            return Err(Error::InCapable(cfg_type));
        }
        let address = mapped_bar.ptr.expose_provenance().get() + cap.offset as usize;

        match cfg_type {
            CfgType::Common => {
                debug_assert!(common_addr.is_none());
                common_addr = Some(address);
            }

            CfgType::Isr => {
                if cap.length == 0 {
                    return Err(Error::InCapable(CfgType::Isr));
                }
                isr_addr.get_or_insert(address);
            }

            CfgType::Notify => {
                debug_assert!(notify_addr.is_none());

                let notify_cap = VirtioPciNotifyCap::from_bytes(&raw_capability.data)
                    .expect("PCI vendor-specific capability layout should match that of `struct virtio_pci_notify_cap`");
                notify_addr = Some((address, notify_cap.notify_off_multiplier()));
            }

            CfgType::Device => {
                debug_assert!(device_addr.is_none());
                device_addr = Some(address);
            }

            _ => unreachable!(),
        }
    }

    let common_addr = common_addr.expect("virtio common capability missing");
    let device_addr = device_addr.expect("virtio device capability missing");
    let (notify_addr, notify_multiplier) = notify_addr.expect("virtio notify capability missing");

    if notify_multiplier == 0 {
        log::info!("virtio device uses the same queue notify address for all queues");
    }

    let common = unsafe { &mut *(common_addr as *mut CommonCfg) };
    let device_space = unsafe { &mut *(device_addr as *mut u8) };

    let transport = StandardTransport::new(
        common,
        notify_addr as *const u8,
        notify_multiplier,
        device_space,
    );

    let interrupts = if use_msix {
        Interrupts::Msix(Mutex::new(Msix::enable(pcid_handle, "virtio")))
    } else {
        let isr = isr_addr.ok_or(Error::InCapable(CfgType::Isr))?;
        let line = pci_config
            .func
            .legacy_interrupt_line
            .ok_or(Error::MissingIrq)?;
        let irq = InterruptVector::from_line(line.irq_handle("virtio"));
        // Like common and notify, this BAR stays mapped while the driver runs.
        let intx = unsafe { Intx::new(irq, isr)? };
        // Firmware may leave INTx disabled. Touch the command register
        // only after subscribing. Write zero to the W1C status bits.
        const INTX_DISABLE: u32 = 1 << 10;
        unsafe {
            let command = pcid_handle.read_config(4) & 0xffff;
            if command & INTX_DISABLE != 0 {
                pcid_handle.write_config(4, command & !INTX_DISABLE);
            }
        }
        log::info!("virtio: PCI {} using INTx", pci_config.func.addr);
        Interrupts::Intx(intx)
    };

    log::debug!("virtio: using standard PCI transport");

    let device = Device {
        transport,
        device_space,
        interrupts,
    };

    device.transport.reset();
    reinit(&device)?;

    Ok(device)
}

pub fn reinit(device: &Device) -> Result<(), Error> {
    // XXX: According to the virtio specification v1.2, setting the ACKNOWLEDGE and DRIVER bits
    //      in `device_status` is required to be done in two steps.
    device
        .transport
        .insert_status(DeviceStatusFlags::ACKNOWLEDGE);

    device.transport.insert_status(DeviceStatusFlags::DRIVER);
    Ok(())
}

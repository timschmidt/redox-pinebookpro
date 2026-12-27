use std::collections::BTreeMap;
use std::env;

use driver_block::{Disk, DiskScheme, ExecutorTrait};
use syscall::{Error, EIO};
use xhcid_interface::{ConfigureEndpointsReq, PortId, XhciClientHandle};

pub mod protocol;
pub mod scsi;

use crate::protocol::Protocol;
use crate::scsi::Scsi;

// Started by the USB host controller drivers (xhcid, ohcid) for each mass
// storage interface, not by init, so there is no readiness pipe to notify
// (like usbhidd and usbhubd).
fn main() {
    let mut args = env::args().skip(1);

    const USAGE: &str = "usbscsid <scheme> <port> <protocol>";

    let scheme = args.next().expect(USAGE);
    let port = args
        .next()
        .expect(USAGE)
        .parse::<PortId>()
        .expect("Expected port ID");
    let protocol = args
        .next()
        .expect(USAGE)
        .parse::<u8>()
        .expect("protocol has to be a number 0-255");

    println!(
        "USB SCSI driver spawned with scheme `{}`, port {}, protocol {}",
        scheme, port, protocol
    );

    let disk_scheme_name = format!("disk.usb-{scheme}+{port}-scsi");

    // TODO: Use eventfds.
    let handle =
        XhciClientHandle::new(scheme.to_owned(), port).expect("Failed to open XhciClientHandle");

    let desc = handle
        .get_standard_descs()
        .expect("Failed to get standard descriptors");

    // TODO: Perhaps the drivers should just be given the config, interface, and alternate setting
    // from xhcid.
    let (conf_desc, configuration_value, (if_desc, interface_num, alternate_setting)) = desc
        .config_descs
        .iter()
        .find_map(|config_desc| {
            let interface_desc = config_desc.interface_descs.iter().find_map(|if_desc| {
                if if_desc.class == 8 && if_desc.sub_class == 6 && if_desc.protocol == 0x50 {
                    Some((if_desc.clone(), if_desc.number, if_desc.alternate_setting))
                } else {
                    None
                }
            })?;
            Some((
                config_desc.clone(),
                config_desc.configuration_value,
                interface_desc,
            ))
        })
        .expect("Failed to find suitable configuration");

    handle
        .configure_endpoints(&ConfigureEndpointsReq {
            config_desc: configuration_value,
            interface_desc: Some(interface_num),
            alternate_setting: Some(alternate_setting),
            hub_ports: None,
        })
        .expect("Failed to configure endpoints");

    let mut protocol = protocol::setup(&handle, protocol, &desc, &conf_desc, &if_desc)
        .expect("Failed to setup protocol");

    // TODO: Let all of the USB drivers fork or be managed externally, and xhcid won't have to keep
    // track of all the drivers.
    let mut scsi = Scsi::new(&mut *protocol).expect("usbscsid: failed to setup SCSI");
    println!("SCSI initialized");
    // The first command after a reset often fails with a Unit Attention;
    // reading the sense data clears it.
    let mut buffer = [0u8; 512];
    for attempt in 0..5 {
        match scsi.read(&mut *protocol, 0, &mut buffer) {
            Ok(_) => break,
            Err(err) => {
                eprintln!("usbscsid: reading block 0 (attempt {}): {err}", attempt + 1);
                let _ = scsi.get_ff_sense(&mut *protocol, 18);
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }
    }

    let event_queue = event::EventQueue::new().unwrap();

    event::user_data! {
        enum Event {
            Scheme,
        }
    };

    let mut scheme = DiskScheme::new(
        None,
        disk_scheme_name,
        BTreeMap::from([(
            0,
            UsbDisk {
                scsi: &mut scsi,
                protocol: &mut *protocol,
                max_transfer: if desc.usb >= 0x300 {
                    MAX_TRANSFER_BYTES_SS
                } else {
                    MAX_TRANSFER_BYTES
                },
            },
        )]),
        &driver_block::FuturesExecutor,
    );

    //libredox::call::setrens(0, 0).expect("usbscsid: failed to enter null namespace");

    event_queue
        .subscribe(
            scheme.event_handle().raw(),
            Event::Scheme,
            event::EventFlags::READ,
        )
        .unwrap();

    for event in event_queue {
        match event.unwrap().user_data {
            Event::Scheme => {
                driver_block::FuturesExecutor
                    .block_on(scheme.tick())
                    .unwrap();
                scheme.rescan_partitions(&driver_block::FuturesExecutor);
            }
        }
    }

    std::process::exit(0);
}

struct UsbDisk<'a> {
    scsi: &'a mut Scsi,
    protocol: &'a mut dyn Protocol,
    max_transfer: usize,
}

/// Largest transfer per SCSI command, as Linux usb-storage's default
/// max_sectors (240 x 512 bytes): many USB flash drives stall on larger
/// READ/WRITE commands.
const MAX_TRANSFER_BYTES: usize = 240 * 512;
/// For devices connected at SuperSpeed (bcdUSB >= 3.0), Linux uses 2048
/// sectors.
const MAX_TRANSFER_BYTES_SS: usize = 2048 * 512;

impl UsbDisk<'_> {
    /// Run a command, retrying a few times after reading the sense data
    /// (which clears conditions such as Unit Attention).
    fn retry<T>(
        &mut self,
        mut f: impl FnMut(&mut Scsi, &mut dyn Protocol) -> scsi::Result<T>,
    ) -> scsi::Result<T> {
        let mut attempt = 0;
        loop {
            match f(self.scsi, self.protocol) {
                Ok(v) => return Ok(v),
                Err(err) if attempt < 3 => {
                    eprintln!("usbscsid: {err}; retrying");
                    let _ = self.scsi.get_ff_sense(self.protocol, 18);
                    attempt += 1;
                }
                Err(err) => return Err(err),
            }
        }
    }

    /// Whole blocks per command, at least one.
    fn max_transfer_bytes(&self) -> usize {
        let block_size = (self.scsi.block_size as usize).max(1);
        (self.max_transfer / block_size).max(1) * block_size
    }
}

impl Disk for UsbDisk<'_> {
    fn block_size(&self) -> u32 {
        self.scsi.block_size
    }

    fn size(&self) -> u64 {
        self.scsi.get_disk_size()
    }

    async fn read(&mut self, block: u64, buffer: &mut [u8]) -> syscall::Result<usize> {
        let chunk = self.max_transfer_bytes();
        let block_size = u64::from(self.scsi.block_size);
        let mut done = 0;
        for part in buffer.chunks_mut(chunk) {
            let lba = block + (done / block_size as usize) as u64;
            match self.retry(|scsi, protocol| scsi.read(protocol, lba, part)) {
                Ok(bytes_read) => {
                    done += bytes_read as usize;
                    if (bytes_read as usize) < part.len() {
                        break;
                    }
                }
                Err(err) => {
                    eprintln!("usbscsid: READ IO ERROR: {err}");
                    return Err(Error::new(EIO));
                }
            }
        }
        Ok(done)
    }

    async fn write(&mut self, block: u64, buffer: &[u8]) -> syscall::Result<usize> {
        let chunk = self.max_transfer_bytes();
        let block_size = u64::from(self.scsi.block_size);
        let mut done = 0;
        for part in buffer.chunks(chunk) {
            let lba = block + (done / block_size as usize) as u64;
            match self.retry(|scsi, protocol| scsi.write(protocol, lba, part)) {
                Ok(bytes_written) => {
                    done += bytes_written as usize;
                    if (bytes_written as usize) < part.len() {
                        break;
                    }
                }
                Err(err) => {
                    eprintln!("usbscsid: WRITE IO ERROR: {err}");
                    return Err(Error::new(EIO));
                }
            }
        }
        Ok(done)
    }
}

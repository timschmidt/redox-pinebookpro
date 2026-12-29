use common::dma::Dma;
use syscall::error::{Error, Result, EIO};

use super::geometry::IdentifyNamespaceData;

use super::{Nvme, NvmeCmd, NvmeNamespace};

/// See NVME spec section 5.15.2.2.
#[derive(Clone, Copy)]
#[repr(C, packed)]
pub struct IdentifyControllerData {
    /// PCI vendor ID, always the same as in the PCI function header.
    pub vid: u16,
    /// PCI subsystem vendor ID.
    pub ssvid: u16,
    /// ASCII
    pub serial_no: [u8; 20],
    /// ASCII (bytes 24..64; this was 48 bytes long, which shifted the
    /// firmware revision onto RAB/IEEE/CMIC/MDTS and made the struct 4104
    /// bytes)
    pub model_no: [u8; 40],
    /// ASCII
    pub firmware_rev: [u8; 8],
    pub _4k_pad: [u8; 4096 - 72],
}

const _: () = assert!(core::mem::size_of::<IdentifyControllerData>() == 4096);

#[derive(Clone, Eq, PartialEq)]
pub(super) struct ControllerId {
    vendor: u16,
    subsystem: u16,
    serial: [u8; 20],
    model: [u8; 40],
    firmware: [u8; 8],
}

impl Nvme {
    pub(super) async fn identify_controller(&self) -> Result<ControllerId> {
        let data: Dma<IdentifyControllerData> = unsafe { Dma::zeroed()?.assume_init() };

        let comp = self
            .submit_and_complete_admin_command(|cid| {
                NvmeCmd::identify_controller(cid, data.physical())
            })
            .await;
        comp.check_admin("identify controller")?;

        // MDTS is byte 77 of the structure (after rab at 72, ieee at 73..76
        // and cmic at 76).
        self.set_max_transfer(data._4k_pad[77 - 72]);

        let model_cow = String::from_utf8_lossy(&data.model_no);
        let serial_cow = String::from_utf8_lossy(&data.serial_no);
        let fw_cow = String::from_utf8_lossy(&data.firmware_rev);

        let model = model_cow.trim();
        let serial = serial_cow.trim();
        let firmware = fw_cow.trim();

        log::info!(
            "  - Model: {} Serial: {} Firmware: {}",
            model,
            serial,
            firmware,
        );
        Ok(ControllerId {
            vendor: data.vid,
            subsystem: data.ssvid,
            serial: data.serial_no,
            model: data.model_no,
            firmware: data.firmware_rev,
        })
    }

    pub async fn identify_namespace_list(&self, base: u32) -> Result<Vec<u32>> {
        let data: Dma<[u32; 1024]> = unsafe { Dma::zeroed()?.assume_init() };

        let comp = self
            .submit_and_complete_admin_command(|cid| {
                NvmeCmd::identify_namespace_list(cid, data.physical(), base)
            })
            .await;

        comp.check_admin("identify namespace list")?;

        let mut ids = Vec::new();
        let mut previous = base;
        for nsid in data.iter().copied().take_while(|&id| id != 0) {
            if nsid <= previous || nsid == u32::MAX {
                log::error!("nvmed: invalid namespace ID {nsid} after {previous}");
                return Err(Error::new(EIO));
            }
            ids.push(nsid);
            previous = nsid;
        }
        Ok(ids)
    }

    pub async fn identify_namespace(&self, nsid: u32) -> Result<NvmeNamespace> {
        let data: Dma<IdentifyNamespaceData> = unsafe { Dma::zeroed()?.assume_init() };

        log::debug!("Attempting to identify namespace {nsid}");
        let comp = self
            .submit_and_complete_admin_command(|cid| {
                NvmeCmd::identify_namespace(cid, data.physical(), nsid)
            })
            .await;

        comp.check_admin("identify namespace")?;

        let size = data.size_in_blocks();
        let capacity = data.capacity_in_blocks();
        log::info!("NSID: {} Size: {} Capacity: {}", nsid, size, capacity);

        let max = self.max_transfer.load(std::sync::atomic::Ordering::Relaxed);
        let block_size = data.block_size(max).map_err(|why| {
            log::error!("nvmed: namespace {nsid}: {why}");
            Error::new(EIO)
        })?;
        log::debug!("NVME block size: {}", block_size);
        Ok(NvmeNamespace {
            id: nsid,
            blocks: size,
            block_size,
            capacity,
            nguid: data.nguid,
            eui64: data.eui64,
            format: data.flbas,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::Identity;
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::OnceLock;

    #[test]
    fn only_an_unchanged_controller_and_namespace_set_may_reuse_handles() {
        let original = OnceLock::new();
        let id = ControllerId {
            vendor: 1,
            subsystem: 2,
            serial: [0x20; 20],
            model: [b'A'; 40],
            firmware: [b'1'; 8],
        };
        let ns = NvmeNamespace {
            id: 1,
            blocks: 2048,
            block_size: 512,
            capacity: 2048,
            nguid: [1; 16],
            eui64: 8,
            format: 1,
        };
        let found = BTreeMap::from([(1, ns)]);
        Identity::verify(&original, id.clone(), &found).unwrap();
        for field in 0..11 {
            let mut ids = found.clone();
            let mut ctrl = id.clone();
            let n = ids.get_mut(&1).unwrap();
            match field {
                0 => ctrl.serial[0] ^= 1,
                1 => ctrl.firmware[0] ^= 1,
                2 => ctrl.model[0] ^= 1,
                3 => n.blocks /= 2,
                4 => n.block_size *= 2,
                5 => n.capacity /= 2,
                6 => n.nguid[0] ^= 1,
                7 => n.eui64 ^= 1,
                8 => n.format ^= 1,
                9 => ids.clear(),
                _ => { ids.insert(2, NvmeNamespace { id: 2, ..ns }); }
            }
            assert_eq!(Identity::verify(&original, ctrl, &ids), Err(Error::new(syscall::ENODEV)));
        }
        Identity::verify(&original, id, &found).unwrap();
    }
}

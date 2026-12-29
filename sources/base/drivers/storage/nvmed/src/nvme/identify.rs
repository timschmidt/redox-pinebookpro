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

impl Nvme {
    pub async fn identify_controller(&self) -> Result<()> {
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
        Ok(())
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
        })
    }
}

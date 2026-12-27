//! OHCI register layout and data structure bit definitions.
//!
//! References are to the "OpenHCI Open Host Controller Interface Specification for USB",
//! Release 1.0a (OHCI), chapter 4 (data structures) and chapter 7 (operational registers).

#![allow(dead_code, reason = "complete register map for documentation and debugging")]

use std::ptr;

// Operational registers (OHCI 7.1 - 7.4), offsets from the controller base.
pub const HC_REVISION: usize = 0x00;
pub const HC_CONTROL: usize = 0x04;
pub const HC_COMMAND_STATUS: usize = 0x08;
pub const HC_INTERRUPT_STATUS: usize = 0x0C;
pub const HC_INTERRUPT_ENABLE: usize = 0x10;
pub const HC_INTERRUPT_DISABLE: usize = 0x14;
pub const HC_HCCA: usize = 0x18;
pub const HC_PERIOD_CURRENT_ED: usize = 0x1C;
pub const HC_CONTROL_HEAD_ED: usize = 0x20;
pub const HC_CONTROL_CURRENT_ED: usize = 0x24;
pub const HC_BULK_HEAD_ED: usize = 0x28;
pub const HC_BULK_CURRENT_ED: usize = 0x2C;
pub const HC_DONE_HEAD: usize = 0x30;
pub const HC_FM_INTERVAL: usize = 0x34;
pub const HC_FM_NUMBER: usize = 0x3C;
pub const HC_PERIODIC_START: usize = 0x40;
pub const HC_LS_THRESHOLD: usize = 0x44;
pub const HC_RH_DESCRIPTOR_A: usize = 0x48;
pub const HC_RH_DESCRIPTOR_B: usize = 0x4C;
pub const HC_RH_STATUS: usize = 0x50;
/// HcRhPortStatus[1]; port n is at `HC_RH_PORT_STATUS + 4 * (n - 1)`.
pub const HC_RH_PORT_STATUS: usize = 0x54;

// HcControl (7.1.2)
pub const CTRL_CBSR_MASK: u32 = 0x3;
pub const CTRL_PLE: u32 = 1 << 2;
pub const CTRL_IE: u32 = 1 << 3;
pub const CTRL_CLE: u32 = 1 << 4;
pub const CTRL_BLE: u32 = 1 << 5;
pub const CTRL_HCFS_MASK: u32 = 0x3 << 6;
pub const CTRL_HCFS_RESET: u32 = 0x0 << 6;
pub const CTRL_HCFS_RESUME: u32 = 0x1 << 6;
pub const CTRL_HCFS_OPERATIONAL: u32 = 0x2 << 6;
pub const CTRL_HCFS_SUSPEND: u32 = 0x3 << 6;
pub const CTRL_IR: u32 = 1 << 8;
pub const CTRL_RWC: u32 = 1 << 9;

// HcCommandStatus (7.1.3)
pub const CMD_HCR: u32 = 1 << 0;
pub const CMD_CLF: u32 = 1 << 1;
pub const CMD_BLF: u32 = 1 << 2;
pub const CMD_OCR: u32 = 1 << 3;

// HcInterruptStatus / Enable / Disable (7.1.4 - 7.1.6)
pub const INT_SO: u32 = 1 << 0;
pub const INT_WDH: u32 = 1 << 1;
pub const INT_SF: u32 = 1 << 2;
pub const INT_RD: u32 = 1 << 3;
pub const INT_UE: u32 = 1 << 4;
pub const INT_FNO: u32 = 1 << 5;
pub const INT_RHSC: u32 = 1 << 6;
pub const INT_OC: u32 = 1 << 30;
pub const INT_MIE: u32 = 1 << 31;
pub const INT_ALL: u32 = INT_SO | INT_WDH | INT_SF | INT_RD | INT_UE | INT_FNO | INT_RHSC | INT_OC;

// HcFmInterval (7.3.1)
pub const FM_INTERVAL_FI_MASK: u32 = 0x3FFF;
pub const FM_INTERVAL_FIT: u32 = 1 << 31;
/// Default frame interval: 12000 bit times - 1.
pub const FI_DEFAULT: u32 = 0x2EDF;

// HcRhDescriptorA (7.4.1)
pub const RH_A_NDP_MASK: u32 = 0xFF;
pub const RH_A_PSM: u32 = 1 << 8;
pub const RH_A_NPS: u32 = 1 << 9;
pub const RH_A_NOCP: u32 = 1 << 12;
pub const RH_A_POTPGT_SHIFT: u32 = 24;

// HcRhDescriptorB (7.4.2)
pub const RH_B_PPCM_MASK: u32 = 0xFFFF_0000;

// HcRhStatus (7.4.3)
pub const RH_HS_LPS: u32 = 1 << 0; // write: ClearGlobalPower
pub const RH_HS_OCI: u32 = 1 << 1;
pub const RH_HS_LPSC: u32 = 1 << 16; // write: SetGlobalPower
pub const RH_HS_OCIC: u32 = 1 << 17;

// HcRhPortStatus (7.4.4). Many bits have a different meaning on write.
pub const RH_PS_CCS: u32 = 1 << 0; // write: ClearPortEnable
pub const RH_PS_PES: u32 = 1 << 1; // write: SetPortEnable
pub const RH_PS_PSS: u32 = 1 << 2; // write: SetPortSuspend
pub const RH_PS_POCI: u32 = 1 << 3; // write: ClearSuspendStatus
pub const RH_PS_PRS: u32 = 1 << 4; // write: SetPortReset
pub const RH_PS_PPS: u32 = 1 << 8; // write: SetPortPower
pub const RH_PS_LSDA: u32 = 1 << 9; // write: ClearPortPower
pub const RH_PS_CSC: u32 = 1 << 16;
pub const RH_PS_PESC: u32 = 1 << 17;
pub const RH_PS_PSSC: u32 = 1 << 18;
pub const RH_PS_OCIC: u32 = 1 << 19;
pub const RH_PS_PRSC: u32 = 1 << 20;
pub const RH_PS_CHANGE_MASK: u32 = RH_PS_CSC | RH_PS_PESC | RH_PS_PSSC | RH_PS_OCIC | RH_PS_PRSC;

// Endpoint Descriptor dword 0 (4.2.1)
pub const ED_FA_MASK: u32 = 0x7F;
pub const ED_EN_SHIFT: u32 = 7;
pub const ED_DIR_SHIFT: u32 = 11;
pub const ED_DIR_TD: u32 = 0b00;
pub const ED_DIR_OUT: u32 = 0b01;
pub const ED_DIR_IN: u32 = 0b10;
pub const ED_S: u32 = 1 << 13;
pub const ED_K: u32 = 1 << 14;
pub const ED_MPS_SHIFT: u32 = 16;
pub const ED_MPS_MASK: u32 = 0x7FF << ED_MPS_SHIFT;
// Endpoint Descriptor dword 2 (HeadP) flags
pub const ED_HEAD_H: u32 = 1 << 0;
pub const ED_HEAD_C: u32 = 1 << 1;
pub const ED_PTR_MASK: u32 = !0xF;

// General Transfer Descriptor dword 0 (4.3.1)
pub const TD_R: u32 = 1 << 18;
pub const TD_DP_SETUP: u32 = 0b00 << 19;
pub const TD_DP_OUT: u32 = 0b01 << 19;
pub const TD_DP_IN: u32 = 0b10 << 19;
pub const TD_DI_NONE: u32 = 0b111 << 21;
pub const TD_DI_0: u32 = 0b000 << 21;
/// Toggle taken from the ED's toggle carry.
pub const TD_T_CARRY: u32 = 0b00 << 24;
pub const TD_T_DATA0: u32 = 0b10 << 24;
pub const TD_T_DATA1: u32 = 0b11 << 24;
pub const TD_CC_SHIFT: u32 = 28;
pub const TD_CC_NOT_ACCESSED: u32 = 0xF << TD_CC_SHIFT;

/// TD condition codes (OHCI table 4-7).
pub use crate::hcd::cc;

/// HCCA layout (4.4): 32 interrupt table entries, frame number, done head.
pub const HCCA_INT_TABLE_ENTRIES: usize = 32;
pub const HCCA_FRAME_NUMBER_WORD: usize = 32;
pub const HCCA_DONE_HEAD_WORD: usize = 33;
pub const HCCA_WORDS: usize = 64;

/// Memory mapped OHCI operational registers.
pub struct Regs {
    base: *mut u8,
}

impl Regs {
    /// # Safety
    /// `base` must point to a device-memory mapping of the OHCI registers of at least 4 KiB.
    pub unsafe fn new(base: *mut u8) -> Self {
        Self { base }
    }

    pub fn read(&self, offset: usize) -> u32 {
        unsafe { ptr::read_volatile(self.base.add(offset) as *const u32) }
    }

    pub fn write(&self, offset: usize, value: u32) {
        // Make sure all prior writes to DMA memory are visible to the controller before it is
        // told about them.
        dma_barrier();
        unsafe { ptr::write_volatile(self.base.add(offset) as *mut u32, value) }
    }

    pub fn port_offset(port: u8) -> usize {
        HC_RH_PORT_STATUS + 4 * (usize::from(port) - 1)
    }
}

/// Full system barrier, used to order accesses to uncached DMA memory against each other and
/// against device register accesses. The controller is a non-coherent bus master, so the
/// inner-shareable barriers emitted by `atomic::fence` are not sufficient.
#[inline(always)]
pub fn dma_barrier() {
    #[cfg(target_arch = "aarch64")]
    unsafe {
        core::arch::asm!("dsb sy", options(nostack, preserves_flags));
    }
    #[cfg(not(target_arch = "aarch64"))]
    std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
}

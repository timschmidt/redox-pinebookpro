//! Memory for GPU clients: buffer objects and per-client GPU page tables.
//!
//! Both are uncached on aarch64 (the common crate's DMA memory type), like
//! the GPU's view of them (attribute index 0 = non-cacheable), so neither
//! side needs cache maintenance. Client mappings of a buffer object inherit
//! the uncached attribute from this daemon's mapping (kernel `borrow`).

use std::collections::BTreeMap;
use std::sync::atomic::{fence, Ordering};

use common::dma::Dma;
use common::sgl::Sgl;

use crate::mali::{AS_TRANSTAB_LPAE_ADRMODE_TABLE, AS_TRANSTAB_LPAE_READ_INNER};

const PAGE: usize = 4096;

/// Backing of one buffer object: page-aligned, zeroed, made of physically
/// contiguous chunks of up to 4 MiB.
pub struct PageMem {
    _sgl: Sgl,
    pub virt: *mut u8,
    pub len: usize,
    /// Physical address of every 4 KiB page.
    pub phys: Vec<u64>,
}

impl PageMem {
    pub fn new(len: usize) -> Result<Self, String> {
        let len = len.next_multiple_of(PAGE);
        let sgl = Sgl::new(len).map_err(|e| format!("allocation: {e}"))?;
        let mut phys = Vec::with_capacity(len / PAGE);
        for chunk in sgl.chunks() {
            for off in (0..chunk.length.next_multiple_of(PAGE)).step_by(PAGE) {
                phys.push((chunk.phys + off) as u64);
            }
        }
        if phys.len() != len / PAGE {
            return Err(format!("{} pages described for {len} bytes", phys.len()));
        }
        let virt = sgl.as_ptr();
        // Sgl memory comes from the zeroed allocator, but be explicit: BOs
        // must not leak another client's data.
        unsafe { std::ptr::write_bytes(virt, 0, len) };
        Ok(Self { _sgl: sgl, virt, len, phys })
    }
}

/// Mali LPAE descriptor bits (Linux io-pgtable-arm, ARM_MALI_LPAE), as in
/// `mali::SmallPageTable`.
const PTE_TABLE: u64 = 3;
const PTE_BLOCK: u64 = 1;
const PTE_HAP_READ: u64 = 1 << 6;
const PTE_HAP_WRITE: u64 = 2 << 6;
const PTE_SH_OS: u64 = 2 << 8;
const PTE_XN: u64 = 1 << 54;
const PTE_ADDR_MASK: u64 = 0x0000_ffff_ffff_f000;

type Table = Dma<[u64; 512]>;

/// A 4-level GPU page table (always starting at level 0) whose
/// intermediate tables are allocated as needed.
pub struct PageTable {
    root: Table,
    /// Every intermediate table, by physical address.
    tables: BTreeMap<u64, Table>,
}

fn new_table() -> Result<Table, String> {
    unsafe { Ok(Dma::<[u64; 512]>::zeroed().map_err(|e| format!("page table: {e}"))?.assume_init()) }
}

fn index(va: u64, level: u32) -> usize {
    ((va >> (39 - 9 * level)) & 0x1ff) as usize
}

impl PageTable {
    pub fn new() -> Result<Self, String> {
        Ok(Self { root: new_table()?, tables: BTreeMap::new() })
    }

    /// Value for `AS_TRANSTAB`.
    pub fn transtab(&self) -> u64 {
        self.root.physical() as u64 | AS_TRANSTAB_LPAE_READ_INNER | AS_TRANSTAB_LPAE_ADRMODE_TABLE
    }

    /// The level-3 table covering `va`, created if `create`.
    fn leaf_table(&mut self, va: u64, create: bool) -> Result<Option<*mut [u64; 512]>, String> {
        let mut table: *mut [u64; 512] = self.root.virt();
        for level in 0..3 {
            let entry = unsafe { &mut (*table)[index(va, level)] };
            if *entry & 3 != PTE_TABLE {
                if !create {
                    return Ok(None);
                }
                let t = new_table()?;
                let phys = t.physical() as u64;
                self.tables.insert(phys, t);
                fence(Ordering::SeqCst);
                unsafe { std::ptr::write_volatile(entry, phys | PTE_TABLE) };
            }
            let phys = *entry & PTE_ADDR_MASK;
            table = self.tables.get(&phys).ok_or_else(|| format!("unknown table {phys:#x}"))?.virt();
        }
        Ok(Some(table))
    }

    /// Maps the 4 KiB page at GPU address `va` to physical `pa`, read/write,
    /// executable if `exec`.
    pub fn map(&mut self, va: u64, pa: u64, exec: bool) -> Result<(), String> {
        let table = self.leaf_table(va, true)?.expect("created");
        let mut pte = (pa & PTE_ADDR_MASK) | PTE_BLOCK | PTE_HAP_READ | PTE_HAP_WRITE | PTE_SH_OS;
        if !exec {
            pte |= PTE_XN;
        }
        unsafe { std::ptr::write_volatile(&mut (*table)[index(va, 3)], pte) };
        fence(Ordering::SeqCst);
        Ok(())
    }

    pub fn unmap(&mut self, va: u64) {
        if let Ok(Some(table)) = self.leaf_table(va, false) {
            unsafe { std::ptr::write_volatile(&mut (*table)[index(va, 3)], 0) };
            fence(Ordering::SeqCst);
        }
    }
}

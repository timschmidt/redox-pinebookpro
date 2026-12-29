//! State which can be lost while Mesa still has a render node open.
//! Client page tables, buffers and fences live outside this structure.

use crate::mali::Mali;

pub struct RenderGpu {
    pub gpu: Mali,
    pub generation: u64,
    /// Client whose page table is in address space 0, if any.
    pub current_vm: Option<usize>,
}

impl RenderGpu {
    /// The caller holds the device awake from before opening until the
    /// end of the hardware request. The opener restores the domain and
    /// clock before the first register access and resets the GPU.
    pub fn start(gpu: Mali, generation: u64) -> Result<Self, String> {
        let f = &gpu.features;
        if f.id >> 16 != 0x0860
            || f.as_present & 1 == 0
            || f.js_present & 3 != 3
            || f.shader_present == 0
            || f.tiler_present == 0
            || f.l2_present == 0
        {
            return Err(format!("unexpected Mali-T860 configuration: {}", f.name()));
        }
        gpu.power_on()?;
        gpu.start_cycle_counter();
        Ok(Self {
            gpu,
            generation,
            current_vm: None,
        })
    }

    /// Publish the new generation only after a full restore. Never read
    /// stale MMIO, even if a previous attempt to restart the GPU failed.
    pub fn restore(
        &mut self,
        generation: u64,
        open: impl FnOnce() -> Result<Mali, String>,
    ) -> Result<bool, String> {
        if self.generation == generation {
            return Ok(false);
        }
        let gpu = open()?;
        if self.gpu.features != gpu.features {
            return Err("Mali feature registers changed during suspend".into());
        }
        *self = Self::start(gpu, generation)?;
        Ok(true)
    }
}

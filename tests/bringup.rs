// Exercise the actual kernel modules on the build host without linking the
// kernel scheduler, allocator or privileged architecture entry points.
#[path = "../sources/kernel/src/dtb/irqcell.rs"]
mod irqcell;
#[path = "../sources/kernel/src/devices/uart_dw_apb.rs"]
mod uart_dw_apb;
#[path = "../sources/kernel/src/arch/aarch64/device/irqchip/gicv3_regs.rs"]
mod gicv3_regs;
#[path = "../sources/kernel/src/arch/aarch64/device/irqchip/gicv3_sgi.rs"]
mod gicv3_sgi;

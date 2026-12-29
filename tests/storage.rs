//! Host checks for hardware-independent PCIe and NVMe decisions.
#[path = "../sources/base/drivers/storage/nvmed/src/nvme/controller.rs"]
mod controller;
#[path = "../sources/base/drivers/storage/nvmed/src/nvme/geometry.rs"]
#[allow(dead_code)]
mod geometry;
#[path = "../sources/base/drivers/pcid/src/cfg_access/rockchip/endpoint.rs"]
mod endpoint;

//! Host checks for hardware-independent PCIe, NVMe and SD decisions.
#[path = "../sources/base/drivers/storage/driver-block/src/ring/locks.rs"]
mod locks;
#[path = "../sources/base/drivers/storage/rk3399-mmcd/src/phase.rs"]
mod phase;
#[path = "../sources/base/drivers/common/src/resume.rs"]
#[allow(dead_code)]
mod resume;
#[path = "../sources/base/drivers/storage/nvmed/src/nvme/controller.rs"]
mod controller;
#[path = "../sources/base/drivers/storage/nvmed/src/nvme/geometry.rs"]
#[allow(dead_code)]
mod geometry;
#[path = "../sources/base/drivers/pcid/src/cfg_access/rockchip/endpoint.rs"]
mod endpoint;

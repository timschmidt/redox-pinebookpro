use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, RawFd};
use std::path::Path;
use std::ptr::{self, NonNull};
use std::{env, fmt, io, process};

use common::MemoryType;
use daemon::Daemon;
use libredox::call::MmapArgs;
use libredox::flag::{MAP_SHARED, PROT_READ, PROT_WRITE};
pub use pci_types::PciAddress;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

pub use self::bar::PciBar;
pub use self::cap::VendorSpecificCapability;
pub use self::id::FullDeviceId;

mod bar;
pub mod cap;
pub mod config;
mod id;
pub mod irq_helpers;
pub mod msi;

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct LegacyInterruptLine {
    #[doc(hidden)]
    pub irq: u8,
    pub phandled: Option<(u32, [u32; 3], usize)>,
}

impl LegacyInterruptLine {
    /// Get an IRQ handle for this interrupt line.
    pub fn irq_handle(self, driver: &str) -> File {
        self.try_irq_handle(driver)
            .unwrap_or_else(|err| panic!("{driver}: failed to open IRQ file: {err}"))
    }

    /// For drivers which support polling when the interrupt is unavailable.
    pub fn try_irq_handle(self, driver: &str) -> io::Result<File> {
        let file = if let Some((phandle, addr, cells)) = self.phandled {
            let path = match cells {
                1 => format!("/scheme/irq/phandle-{}/{}", phandle, addr[0]),
                2 => format!("/scheme/irq/phandle-{}/{},{}", phandle, addr[0], addr[1]),
                3 => format!(
                    "/scheme/irq/phandle-{}/{},{},{}",
                    phandle, addr[0], addr[1], addr[2]
                ),
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("invalid IRQ cell count for phandle {phandle}: {cells}"),
                    ));
                }
            };
            // Several PCI functions can route their level-triggered INTx
            // pins to the same line. Older kernels only accept the plain
            // (exclusive) phandle path.
            let open = |path: &str| File::options().read(true).write(true).create(true).open(path);
            match open(&format!("{path}/shared")) {
                Err(err) if err.kind() == io::ErrorKind::NotFound => open(&path)?,
                result => result?,
            }
        } else {
            File::open(format!("/scheme/irq/{}", self.irq))?
        };
        log::info!("{driver}: using PCI interrupt {self}");
        Ok(file)
    }
}

impl fmt::Display for LegacyInterruptLine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some((phandle, addr, cells)) = self.phandled {
            match cells {
                1 => write!(f, "(phandle {}, {:?})", phandle, addr[0]),
                2 => write!(f, "(phandle {}, {:?},{:?})", phandle, addr[0], addr[1]),
                3 => write!(f, "(phandle {}, {:?})", phandle, addr),
                _ => panic!(
                    "unexpected number of IRQ description cells for phandle {phandle}: {cells}"
                ),
            }
        } else {
            write!(f, "{}", self.irq)
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "PciAddress")]
struct PciAddressDef {
    #[serde(getter = "PciAddress::segment")]
    segment: u16,
    #[serde(getter = "PciAddress::bus")]
    bus: u8,
    #[serde(getter = "PciAddress::device")]
    device: u8,
    #[serde(getter = "PciAddress::function")]
    function: u8,
}

impl From<PciAddressDef> for PciAddress {
    fn from(value: PciAddressDef) -> Self {
        PciAddress::new(value.segment, value.bus, value.device, value.function)
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct PciRom {
    pub addr: u32,
    pub size: u32,
    pub enabled: bool,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct PciFunction {
    /// Address of the PCI function.
    #[serde(with = "PciAddressDef")]
    pub addr: PciAddress,

    /// PCI Base Address Registers
    pub bars: [PciBar; 6],

    /// PCI Option ROM
    pub rom: Option<PciRom>,

    /// Legacy IRQ line: It's the responsibility of pcid to make sure that it be mapped in either
    /// the I/O APIC or the 8259 PIC, so that the subdriver can map the interrupt vector directly.
    /// The vector to map is always this field, plus 32.
    /// If INTx# interrupts aren't supported at all this is `None`.
    pub legacy_interrupt_line: Option<LegacyInterruptLine>,

    /// All identifying information of the PCI function.
    pub full_device_id: FullDeviceId,
}
impl PciFunction {
    pub fn name(&self) -> String {
        // FIXME stop replacing : with - once it is a valid character in scheme names
        format!("pci-{}", self.addr).replace(':', "-")
    }

    pub fn display(&self) -> String {
        let mut string = self.name();
        let mut first = true;
        for (i, bar) in self.bars.iter().enumerate() {
            if !bar.is_none() {
                if first {
                    first = false;
                    string.push_str(" on:");
                }
                string.push_str(&format!(" {i}={}", bar.display()));
            }
        }
        if let Some(irq) = self.legacy_interrupt_line {
            string.push_str(&format!(" IRQ: {irq}"));
        }
        string
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SubdriverArguments {
    pub func: PciFunction,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub enum FeatureStatus {
    Enabled,
    Disabled,
}

impl FeatureStatus {
    pub fn enabled(enabled: bool) -> Self {
        if enabled {
            Self::Enabled
        } else {
            Self::Disabled
        }
    }
    pub fn is_enabled(&self) -> bool {
        matches!(self, &Self::Enabled)
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub enum PciFeature {
    Msi,
    MsiX,
}
impl PciFeature {
    pub fn is_msi(self) -> bool {
        matches!(self, Self::Msi)
    }
    pub fn is_msix(self) -> bool {
        matches!(self, Self::MsiX)
    }
}
#[derive(Debug, Serialize, Deserialize)]
pub enum PciFeatureInfo {
    Msi(msi::MsiInfo),
    MsiX(msi::MsixInfo),
}

// TODO: Remove these "features" and just go strait to the actual thing.

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct MsiSetFeatureInfo {
    /// The Multi Message Enable field of the Message Control in the MSI Capability Structure,
    /// is the log2 of the interrupt vectors, minus one. Can only be 0b000..=0b101.
    pub multi_message_enable: Option<u8>,

    /// The system-specific message address and data.
    ///
    /// The message address contains things like the CPU that will be targeted, at least on
    /// x86_64. The message data contains the actual interrupt vector (lower 8 bits) and
    /// the kind of interrupt, at least on x86_64.
    pub message_address_and_data: Option<msi::MsiAddrAndData>,

    /// A bitmap of the vectors that are masked. This field is not guaranteed (and not likely,
    /// at least according to the feature flags I got from QEMU), to exist.
    pub mask_bits: Option<u32>,
}

/// Some flags that might be set simultaneously, but separately.
#[derive(Debug, Serialize, Deserialize)]
#[non_exhaustive]
pub enum SetFeatureInfo {
    Msi(MsiSetFeatureInfo),

    MsiX {
        /// Masks the entire function, and all of its vectors.
        function_mask: Option<bool>,
    },
}

#[derive(Debug, Serialize, Deserialize)]
#[non_exhaustive]
pub enum PcidClientRequest {
    EnableDevice,
    RequestConfig,
    RequestFeatures,
    RequestVendorCapabilities,
    EnableFeature(PciFeature),
    FeatureInfo(PciFeature),
    SetFeatureInfo(SetFeatureInfo),
    ReadConfig(u16),
    WriteConfig(u16, u32),
}

#[derive(Debug, Serialize, Deserialize)]
#[non_exhaustive]
pub enum PcidServerResponseError {
    NonexistentFeature(PciFeature),
    InvalidBitPattern,
}

#[derive(Debug, Serialize, Deserialize)]
#[non_exhaustive]
pub enum PcidClientResponse {
    EnabledDevice,
    Config(SubdriverArguments),
    AllFeatures(Vec<PciFeature>),
    VendorCapabilities(Vec<VendorSpecificCapability>),
    FeatureEnabled(PciFeature),
    FeatureStatus(PciFeature, FeatureStatus),
    Error(PcidServerResponseError),
    FeatureInfo(PciFeature, PciFeatureInfo),
    SetFeatureInfo(PciFeature),
    ReadConfig(u32),
    WriteConfig,
}

pub struct MappedBar {
    pub ptr: NonNull<u8>,
    pub bar_size: usize,
    pub memory_type: MemoryType,
}

/// A handle from a `pcid` client (e.g. `ahcid`) to `pcid`.
pub struct PciFunctionHandle {
    channel: File,
    config: SubdriverArguments,
    mapped_bars: [Option<MappedBar>; 6],
}

fn try_send<T: Serialize, W: Write>(w: &mut W, message: &T) -> io::Result<()> {
    let data = postcard::to_stdvec(message)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid pcid request"))?;
    // The scheme treats each write as a complete request.
    if w.write(&data)? != data.len() {
        return Err(io::Error::new(io::ErrorKind::WriteZero, "short pcid request"));
    }
    Ok(())
}

fn send<T: Serialize, W: Write>(w: &mut W, message: &T) {
    if let Err(err) = try_send(w, message) {
        log::error!("writing pcid request failed: {err}");
        process::exit(1);
    }
}

fn try_recv<T: DeserializeOwned, R: Read>(r: &mut R) -> io::Result<T> {
    let mut length_bytes = [0u8; 8];
    r.read_exact(&mut length_bytes)?;
    let length = u64::from_le_bytes(length_bytes);
    if length > 0x100_000 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "oversized pcid response"));
    }
    let mut data = vec![0u8; length as usize];
    r.read_exact(&mut data)?;
    postcard::from_bytes(&data)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid pcid response"))
}

fn recv<T: DeserializeOwned, R: Read>(r: &mut R) -> T {
    try_recv(r).unwrap_or_else(|err| {
        log::error!("reading pcid response failed: {err}");
        process::exit(1);
    })
}

/// Check a memory BAR without probing its size. Writing an all-ones
/// address is only safe during enumeration, before the device is live.
fn verify_dma_bar(
    id: FullDeviceId,
    bar: PciBar,
    index: u8,
    mut read: impl FnMut(u16) -> io::Result<u32>,
) -> io::Result<()> {
    let invalid = || {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "PCI device or DMA window changed",
        )
    };
    let expected_id = u32::from(id.vendor_id) | (u32::from(id.device_id) << 16);
    let class = u32::from_le_bytes([id.revision, id.interface, id.subclass, id.class]);
    if expected_id == u32::MAX || read(0)? != expected_id || read(8)? != class {
        return Err(invalid());
    }
    let command = read(4)?;
    if command == u32::MAX || command & 6 != 6 {
        return Err(invalid());
    }
    let reg = 0x10 + 4 * u16::from(index);
    let valid = match bar {
        PciBar::Memory32 { addr, size } if index < 6 && addr != 0 && size != 0 => {
            let low = read(reg)?;
            low & 7 == 0 && low & !0xf == addr
        }
        PciBar::Memory64 { addr, size } if index < 5 && addr != 0 && size != 0 => {
            let low = read(reg)?;
            low & 7 == 4 && (u64::from(read(reg + 4)?) << 32) | u64::from(low & !0xf) == addr
        }
        _ => false,
    };
    if valid {
        Ok(())
    } else {
        Err(invalid())
    }
}

fn read_config_dword(channel: &mut (impl Read + Write), offset: u16) -> io::Result<u32> {
    if offset & 3 != 0 || offset >= 4096 {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    try_send(channel, &PcidClientRequest::ReadConfig(offset))?;
    match try_recv(channel)? {
        PcidClientResponse::ReadConfig(value) => Ok(value),
        _ => Err(io::Error::new(io::ErrorKind::InvalidData, "unexpected pcid response")),
    }
}

impl PciFunctionHandle {
    fn connect_default() -> Self {
        let channel_fd = match env::var("PCID_CLIENT_CHANNEL") {
            Ok(channel_fd) => channel_fd,
            Err(err) => {
                log::error!("PCID_CLIENT_CHANNEL invalid: {err}");
                process::exit(1);
            }
        };
        let channel_fd = match channel_fd.parse::<RawFd>() {
            Ok(channel_fd) => channel_fd,
            Err(err) => {
                log::error!("PCID_CLIENT_CHANNEL invalid: {err}");
                process::exit(1);
            }
        };
        Self::connect_common(channel_fd)
    }

    pub fn connect_by_path(device_path: &Path) -> io::Result<Self> {
        let channel_fd = libredox::call::open(
            device_path.join("channel").to_str().unwrap(),
            libredox::flag::O_RDWR,
            0,
        )?;
        Ok(Self::connect_common(channel_fd as RawFd))
    }

    fn connect_common(channel_fd: i32) -> PciFunctionHandle {
        let mut channel = unsafe { File::from_raw_fd(channel_fd) };

        send(&mut channel, &PcidClientRequest::RequestConfig);
        let config = match recv(&mut channel) {
            PcidClientResponse::Config(a) => a,
            other => {
                log::error!("received wrong pcid response: {other:?}");
                process::exit(1);
            }
        };

        let mut handle = Self {
            channel,
            config,
            mapped_bars: [const { None }; 6],
        };
        if cfg!(target_arch = "aarch64") {
            handle.resolve_acpi_irq();
        }
        handle
    }

    // Ask from the client, outside the pcid event loop. Evaluating AML
    // can call into pcid to read PCI configuration operation regions.
    fn resolve_acpi_irq(&mut self) {
        use common::pci_irq::{PciIrq, PATH};
        use libredox::flag::{O_CLOEXEC, O_RDWR};

        let func = self.config.func;
        let Some(mut line) = func.legacy_interrupt_line else {
            return;
        };
        if line.phandled.is_some() {
            return; // already resolved by the DT interrupt map
        }
        let Ok(fd) = libredox::Fd::open(PATH, O_RDWR | O_CLOEXEC, 0) else {
            return;
        };
        // SAFETY: the aligned dword is in the PCI type 0 header. Byte
        // 0x3d is the read-only Interrupt Pin.
        let pin = (unsafe { self.read_config(0x3c) } >> 8) as u8;
        let addr = func.addr;
        let mut payload = PciIrq {
            segment: addr.segment(),
            bus: addr.bus(),
            device: addr.device(),
            function: addr.function(),
            pin,
        }
        .encode();
        if fd.call_rw(&mut payload, syscall::CallFlags::empty(), &[]) != Ok(4) {
            log::warn!("ACPI: no interrupt route for {addr} pin {pin}");
            return;
        }
        let gsi = u32::from_le_bytes(payload[..4].try_into().unwrap());
        if !(32..1020).contains(&gsi) {
            log::warn!("ACPI: {addr} pin {pin} GSI {gsi} is not a GIC SPI");
            return;
        }
        // On AArch64 the kernel represents the MADT GIC as phandle 0.
        // GSI is an absolute INTID. The GIC SPI binding counts from 32.
        line.phandled = Some((0, [0, gsi - 32, 4], 3));
        self.config.func.legacy_interrupt_line = Some(line);
        log::info!("ACPI: PCI {addr} pin {pin} uses GSI {gsi}");
    }

    pub fn into_inner_fd(self) -> RawFd {
        self.channel.into_raw_fd()
    }

    fn send(&mut self, req: &PcidClientRequest) {
        send(&mut self.channel, req)
    }
    fn recv(&mut self) -> PcidClientResponse {
        recv(&mut self.channel)
    }

    pub fn config(&self) -> SubdriverArguments {
        self.config.clone()
    }

    pub fn enable_device(&mut self) {
        self.send(&PcidClientRequest::EnableDevice);
        match self.recv() {
            PcidClientResponse::EnabledDevice => {}
            other => {
                log::error!("received wrong pcid response: {other:?}");
                process::exit(1);
            }
        }
    }

    pub fn get_vendor_capabilities(&mut self) -> Vec<VendorSpecificCapability> {
        self.send(&PcidClientRequest::RequestVendorCapabilities);
        match self.recv() {
            PcidClientResponse::VendorCapabilities(a) => a,
            other => {
                log::error!("received wrong pcid response: {other:?}");
                process::exit(1);
            }
        }
    }

    // FIXME turn into struct with bool fields
    pub fn fetch_all_features(&mut self) -> Vec<PciFeature> {
        self.send(&PcidClientRequest::RequestFeatures);
        match self.recv() {
            PcidClientResponse::AllFeatures(a) => a,
            other => {
                log::error!("received wrong pcid response: {other:?}");
                process::exit(1);
            }
        }
    }
    pub fn enable_feature(&mut self, feature: PciFeature) {
        self.send(&PcidClientRequest::EnableFeature(feature));
        match self.recv() {
            PcidClientResponse::FeatureEnabled(feat) if feat == feature => {}
            other => {
                log::error!("received wrong pcid response: {other:?}");
                process::exit(1);
            }
        }
    }
    pub fn feature_info(&mut self, feature: PciFeature) -> PciFeatureInfo {
        self.send(&PcidClientRequest::FeatureInfo(feature));
        match self.recv() {
            PcidClientResponse::FeatureInfo(feat, info) if feat == feature => info,
            other => {
                log::error!("received wrong pcid response: {other:?}");
                process::exit(1);
            }
        }
    }
    pub fn set_feature_info(&mut self, info: SetFeatureInfo) {
        self.send(&PcidClientRequest::SetFeatureInfo(info));
        match self.recv() {
            PcidClientResponse::SetFeatureInfo(_) => {}
            other => {
                log::error!("received wrong pcid response: {other:?}");
                process::exit(1);
            }
        }
    }
    /// Ask pcid to restore the bridge, then validate the identity,
    /// command bits and current BAR address before using an existing
    /// DMA mapping. Only reads standard PCI configuration registers.
    pub fn verify_dma_bar(&mut self, index: u8) -> io::Result<()> {
        let func = self.config.func;
        let bar = func
            .bars
            .get(usize::from(index))
            .copied()
            .ok_or(io::ErrorKind::InvalidInput)?;
        verify_dma_bar(func.full_device_id, bar, index, |reg| {
            // SAFETY: verify_dma_bar reads only standard header fields
            // and the BAR(s) identified by pcid at enumeration.
            unsafe { self.try_read_config(reg) }
        })
    }

    /// Read a configuration dword without terminating the driver on
    /// transport failure. The channel may no longer be usable on error.
    ///
    /// # Safety
    /// The offset must identify a register safe to read on this device.
    pub unsafe fn try_read_config(&mut self, offset: u16) -> io::Result<u32> {
        read_config_dword(&mut self.channel, offset)
    }

    pub unsafe fn read_config(&mut self, offset: u16) -> u32 {
        unsafe { self.try_read_config(offset) }.unwrap_or_else(|err| {
            log::error!("reading PCI configuration failed: {err}");
            process::exit(1);
        })
    }
    pub unsafe fn write_config(&mut self, offset: u16, value: u32) {
        self.send(&PcidClientRequest::WriteConfig(offset, value));
        match self.recv() {
            PcidClientResponse::WriteConfig => {}
            other => {
                log::error!("received wrong pcid response: {other:?}");
                process::exit(1);
            }
        }
    }
    pub unsafe fn map_bar(&mut self, bir: u8, memory_type: MemoryType) -> &MappedBar {
        let mapped_bar = &mut self.mapped_bars[bir as usize];
        if let Some(mapped_bar) = mapped_bar {
            assert_eq!(mapped_bar.memory_type, memory_type);
            mapped_bar
        } else {
            let (bar, bar_size) = self.config.func.bars[bir as usize].expect_mem();

            let ptr = match unsafe {
                libredox::call::mmap(MmapArgs {
                    addr: ptr::null_mut(),
                    length: bar_size,
                    prot: PROT_READ | PROT_WRITE,
                    flags: MAP_SHARED,
                    fd: self.channel.as_raw_fd() as usize,
                    offset: u64::from(bir) << (64 - 3) | (memory_type as u64) << (64 - 3 - 2) | 0,
                })
            } {
                Ok(ptr) => ptr,
                Err(err) => {
                    log::error!("failed to map BAR at {bar:016X}: {err}");
                    process::exit(1);
                }
            };

            mapped_bar.insert(MappedBar {
                ptr: NonNull::new(ptr.cast::<u8>()).expect("Mapping a BAR resulted in a nullptr"),
                bar_size,
                memory_type,
            })
        }
    }
}

pub fn pci_daemon<F: FnOnce(Daemon, PciFunctionHandle) -> !>(f: F) -> ! {
    Daemon::new(|daemon| {
        common::init();
        let pcid_handle = PciFunctionHandle::connect_default();
        f(daemon, pcid_handle)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity() -> FullDeviceId {
        FullDeviceId {
            vendor_id: 0x1234,
            device_id: 0x5678,
            class: 0x0c,
            subclass: 3,
            interface: 0x20,
            revision: 1,
        }
    }

    #[test]
    fn validate_32_bit_dma_mapping_after_wake() {
        let bar = PciBar::Memory32 {
            addr: 0xf100_0000,
            size: 0x1000,
        };
        let regs = [0x5678_1234, 0x40_0006, 0x0c03_2001, 0, 0xf100_0008];
        let check = |regs: [u32; 5]| {
            verify_dma_bar(identity(), bar, 0, |reg| Ok(regs[usize::from(reg / 4)]))
        };
        check(regs).unwrap();
        for (index, bit) in [
            (0, 0),
            (0, 16),
            (1, 1),
            (1, 2),
            (2, 0),
            (2, 8),
            (4, 0),
            (4, 2),
            (4, 16),
        ] {
            let mut invalid = regs;
            invalid[index] ^= 1 << bit;
            assert!(check(invalid).is_err());
        }
        assert!(check([u32::MAX; 5]).is_err());
    }

    #[test]
    fn validate_both_halves_and_propagate_channel_failure() {
        let bar = PciBar::Memory64 {
            addr: 0x1_3000_0000,
            size: 4096,
        };
        let check = |high: Option<u32>| {
            verify_dma_bar(identity(), bar, 2, |off| match off {
                0 => Ok(0x5678_1234),
                4 => Ok(6),
                8 => Ok(0x0c03_2001),
                0x18 => Ok(0x3000_0004),
                0x1c => high.ok_or_else(|| io::ErrorKind::BrokenPipe.into()),
                _ => panic!("unexpected read at {off:#x}"),
            })
        };
        check(Some(1)).unwrap();
        assert!(check(Some(0)).is_err());
        assert_eq!(check(None).unwrap_err().kind(), io::ErrorKind::BrokenPipe);
    }

    #[test]
    fn invalid_irq_cell_count_is_fallible() {
        for cells in [0, 4, usize::MAX] {
            let line = LegacyInterruptLine {
                irq: 0,
                phandled: Some((8, [0, 4, 4], cells)),
            };
            assert_eq!(
                line.try_irq_handle("test").unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
        }
    }

    #[test]
    fn send_buf_too_small() {
        let mut buf = std::io::Cursor::new([0u8; 0]);
        let err = try_send(&mut buf, &PcidClientRequest::RequestConfig).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::WriteZero);
    }

    fn channel(response: PcidClientResponse) -> io::Cursor<Vec<u8>> {
        let mut frame = postcard::to_stdvec(&PcidClientRequest::ReadConfig(0)).unwrap();
        let body = postcard::to_stdvec(&response).unwrap();
        frame.extend((body.len() as u64).to_le_bytes());
        frame.extend(body);
        io::Cursor::new(frame)
    }

    #[test]
    fn config_read_is_fallible_across_device_loss() {
        let mut good = channel(PcidClientResponse::ReadConfig(0x2522_8086));
        assert_eq!(read_config_dword(&mut good, 0).unwrap(), 0x2522_8086);
        let mut wrong = channel(PcidClientResponse::EnabledDevice);
        assert_eq!(read_config_dword(&mut wrong, 0).unwrap_err().kind(), io::ErrorKind::InvalidData);
        let mut short = channel(PcidClientResponse::ReadConfig(123));
        short.get_mut().pop();
        assert_eq!(read_config_dword(&mut short, 0).unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
        for offset in [1, 4096] {
            let mut channel = channel(PcidClientResponse::ReadConfig(0));
            assert_eq!(read_config_dword(&mut channel, offset).unwrap_err().kind(), io::ErrorKind::InvalidInput);
            assert_eq!(channel.position(), 0);
        }
    }

    #[test]
    fn send_test() {
        let mut buf = Vec::new();
        send(&mut buf, &PcidClientRequest::RequestConfig);

        assert!(!buf.is_empty());
        assert_eq!(Some(&1), buf.first());
    }

    #[test]
    fn recv_test() {
        let mut buf = std::io::Cursor::new([4, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        let r = recv::<PcidClientResponse, _>(&mut buf);

        assert!(matches!(r, PcidClientResponse::EnabledDevice));
    }
}

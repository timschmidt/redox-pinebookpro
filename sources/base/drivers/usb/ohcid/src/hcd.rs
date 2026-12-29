//! The interface between the USB device layer (`ohci.rs`, enumeration and the xhcid scheme
//! protocol) and a host controller backend: OHCI (`hc.rs`) or EHCI (`ehci.rs`).

use std::fmt::Debug;
use std::time::Duration;

use common::dma::Dma;
use syscall::error::Result;

/// USB spec: a control transfer has to complete within 5 seconds.
pub const CONTROL_TIMEOUT: Duration = Duration::from_secs(5);

/// Transfer completion codes. These are the OHCI condition codes (OHCI 4.3.3); other
/// backends translate their status into them.
pub mod cc {
    pub const NO_ERROR: u32 = 0;
    pub const CRC: u32 = 1;
    pub const BIT_STUFFING: u32 = 2;
    pub const DATA_TOGGLE_MISMATCH: u32 = 3;
    pub const STALL: u32 = 4;
    pub const DEVICE_NOT_RESPONDING: u32 = 5;
    pub const PID_CHECK_FAILURE: u32 = 6;
    pub const UNEXPECTED_PID: u32 = 7;
    pub const DATA_OVERRUN: u32 = 8;
    pub const DATA_UNDERRUN: u32 = 9;
    pub const BUFFER_OVERRUN: u32 = 12;
    pub const BUFFER_UNDERRUN: u32 = 13;
    pub const NOT_ACCESSED_E: u32 = 14;
    pub const NOT_ACCESSED_F: u32 = 15;

    pub fn name(cc: u32) -> &'static str {
        match cc {
            NO_ERROR => "NoError",
            CRC => "CRC",
            BIT_STUFFING => "BitStuffing",
            DATA_TOGGLE_MISMATCH => "DataToggleMismatch",
            STALL => "Stall",
            DEVICE_NOT_RESPONDING => "DeviceNotResponding",
            PID_CHECK_FAILURE => "PIDCheckFailure",
            UNEXPECTED_PID => "UnexpectedPID",
            DATA_OVERRUN => "DataOverrun",
            DATA_UNDERRUN => "DataUnderrun",
            BUFFER_OVERRUN => "BufferOverrun",
            BUFFER_UNDERRUN => "BufferUnderrun",
            NOT_ACCESSED_E | NOT_ACCESSED_F => "NotAccessed",
            _ => "Reserved",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EpKind {
    Control,
    Bulk,
    Interrupt,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dir {
    In,
    Out,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Speed {
    Low,
    Full,
    High,
}

impl Speed {
    pub fn name(self) -> &'static str {
        match self {
            Speed::Low => "low-speed",
            Speed::Full => "full-speed",
            Speed::High => "high-speed",
        }
    }
}

/// The transaction translator a full/low speed device behind a high speed hub is reached
/// through: the USB address of that hub and the hub port number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tt {
    pub hub_address: u8,
    pub hub_port: u8,
}

#[derive(Clone, Copy, Debug)]
pub struct XferResult {
    /// Completion code (`cc`) of the transfer.
    pub cc: u32,
    /// Number of data bytes transferred.
    pub bytes: usize,
}

pub enum CtrlData<'a> {
    None,
    In(&'a mut [u8]),
    Out(&'a [u8]),
}

/// Root hub port state, in backend independent terms.
#[derive(Clone, Copy, Debug)]
pub struct PortStatus {
    pub connected: bool,
    pub enabled: bool,
    pub connect_change: bool,
    pub enable_change: bool,
    pub overcurrent_change: bool,
    /// Speed of the attached device, valid if `enabled`.
    pub speed: Speed,
    /// The raw register value, for logging.
    pub raw: u32,
}

impl PortStatus {
    pub fn any_change(&self) -> bool {
        self.connect_change || self.enable_change || self.overcurrent_change
    }
}

/// Flags of an isochronous packet record (see `HostController::iso_poll`).
pub mod iso_flags {
    /// The controller reported a transaction error (CRC, babble, buffer error).
    pub const ERROR: u16 = 1 << 0;
    /// Packets were lost before this one (the stream was not serviced in time).
    pub const GAP: u16 = 1 << 1;
}

/// A host controller backend.
///
/// Endpoints are created per device endpoint and linked into the controller's schedule; at
/// most one transfer is pending on an endpoint at a time.
pub trait HostController {
    /// A hardware endpoint linked into the schedule.
    type Endpoint: Debug;
    /// A queued transfer.
    type Pending: Debug;
    /// A running isochronous IN stream.
    type IsoStream: Debug;

    /// Upper bound for one bulk/interrupt transfer request.
    const MAX_TRANSFER_BYTES: usize;
    /// Upper bound for a control transfer data stage.
    const MAX_CONTROL_BYTES: usize;

    /// Number of root hub ports.
    fn ports(&self) -> u8;
    fn port_status(&self, port: u8) -> PortStatus;
    fn port_status_str(&self, status: &PortStatus) -> String;
    /// Acknowledges the change bits reported in `status`.
    fn port_clear_change(&self, port: u8, status: &PortStatus);
    /// Resets a root port and returns the speed of the attached device.
    ///
    /// Fails with `EXDEV` if the device was handed over to a companion controller.
    fn reset_port(&mut self, port: u8) -> Result<Speed>;

    fn enable_completion_interrupt(&mut self);
    /// A shared line may have been raised by another device. Report
    /// whether this controller actually signalled a completed transfer.
    fn clear_completion_interrupt(&mut self) -> bool;
    /// Logs (and acknowledges) controller error conditions. Returns false if the controller
    /// stopped working.
    fn check_health(&mut self) -> bool;
    /// Stop DMA before releasing any endpoint storage on system wake.
    /// A failed stop must keep the schedules and pending buffers alive.
    fn quiesce(&mut self) -> Result<()>;
    /// Resets and restarts the controller after its registers were lost (system suspend).
    /// All endpoints must have been destroyed first.
    fn restart(&mut self) -> Result<()>;

    /// Creates an endpoint and links it into the schedule. `interval` is the raw
    /// `bInterval` of the endpoint descriptor.
    #[allow(clippy::too_many_arguments)]
    fn create_endpoint(
        &mut self,
        kind: EpKind,
        address: u8,
        endpoint_number: u8,
        dir: Option<Dir>,
        speed: Speed,
        tt: Option<Tt>,
        max_packet_size: u16,
        interval: u8,
    ) -> Result<Self::Endpoint>;
    /// Updates the address and max packet size of an idle endpoint (after SET_ADDRESS).
    fn set_address(&mut self, ep: &Self::Endpoint, address: u8, max_packet_size: u16);
    /// Unlinks an endpoint and frees it together with the pending transfer, if any.
    fn destroy_endpoint(&mut self, ep: Self::Endpoint, pending: Option<Self::Pending>);
    fn endpoint_kind(&self, ep: &Self::Endpoint) -> EpKind;

    /// Queues a bulk or interrupt transfer of `len` bytes from/to `buf`.
    fn submit(
        &mut self,
        ep: &mut Self::Endpoint,
        dir: Dir,
        buf: &Dma<[u8]>,
        len: usize,
    ) -> Result<Self::Pending>;
    fn pending_len(pending: &Self::Pending) -> usize;
    fn pending_dir(pending: &Self::Pending) -> Dir;
    fn is_done(&self, ep: &Self::Endpoint, pending: &Self::Pending) -> bool;
    fn is_halted(&self, ep: &Self::Endpoint) -> bool;
    /// Evaluates a finished transfer and frees its descriptors.
    ///
    /// If the endpoint halted, the halt is cleared unless `keep_stall_halt` is set and the
    /// error was a STALL (so clients can observe the halted endpoint and reset it).
    fn collect(
        &mut self,
        ep: &mut Self::Endpoint,
        pending: Self::Pending,
        keep_stall_halt: bool,
    ) -> XferResult;
    /// Aborts a queued transfer.
    fn cancel(&mut self, ep: &mut Self::Endpoint, pending: Self::Pending);
    /// Clears the halt and resets the data toggle to DATA0. The endpoint must be idle.
    fn reset_endpoint(&mut self, ep: &Self::Endpoint);
    /// Starts receiving from an isochronous IN endpoint. `max_packet_size` is the raw
    /// `wMaxPacketSize` (including the high bandwidth multiplier bits), `interval` the raw
    /// `bInterval`. The stream runs until `iso_stop`.
    fn iso_start(
        &mut self,
        address: u8,
        endpoint_number: u8,
        speed: Speed,
        max_packet_size: u16,
        interval: u8,
    ) -> Result<Self::IsoStream>;
    /// Collects the packets received since the last call, in order, and passes each to
    /// `out` with its `iso_flags`. Has to be called often enough that the stream's buffer
    /// (tens of milliseconds) does not run over; lost packets are reported with `GAP`.
    fn iso_poll(&mut self, stream: &mut Self::IsoStream, out: &mut dyn FnMut(&[u8], u16));
    /// Stops a stream and frees it.
    fn iso_stop(&mut self, stream: Self::IsoStream);
    /// Performs a complete control transfer, polling for completion.
    fn control(
        &mut self,
        ep: &mut Self::Endpoint,
        setup: [u8; 8],
        data: CtrlData<'_>,
        timeout: Duration,
    ) -> Result<XferResult>;
}

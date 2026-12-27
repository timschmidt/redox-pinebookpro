//! USB Video Class 1.x: descriptors, stream negotiation and payload decoding.
//!
//! References are to the "USB Device Class Definition for Video Devices", revision 1.1.

use std::fmt;

use xhcid_interface::{
    ConfDesc, DevDesc, DeviceReqData, IfDesc, PortReqRecipient, PortReqTy, XhciClientHandle,
    XhciClientHandleError,
};

const CS_INTERFACE: u8 = 0x24;
const CC_VIDEO: u8 = 0x0E;
const SC_VIDEOCONTROL: u8 = 0x01;
const SC_VIDEOSTREAMING: u8 = 0x02;

// Class-specific VC/VS interface descriptor subtypes (A.5, A.6).
const VC_HEADER: u8 = 0x01;
const VS_FORMAT_UNCOMPRESSED: u8 = 0x04;
const VS_FRAME_UNCOMPRESSED: u8 = 0x05;
const VS_FORMAT_MJPEG: u8 = 0x06;
const VS_FRAME_MJPEG: u8 = 0x07;

// Requests (A.8) and VideoStreaming controls (A.9.7).
const SET_CUR: u8 = 0x01;
const GET_CUR: u8 = 0x81;
const VS_PROBE_CONTROL: u16 = 0x01;
const VS_COMMIT_CONTROL: u16 = 0x02;

/// GUID of the YUY2 (YUYV 4:2:2) uncompressed format (2.4.2.2).
const GUID_YUY2: [u8; 16] = [
    0x59, 0x55, 0x59, 0x32, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PixelFormat {
    Yuyv,
    Mjpeg,
}

impl PixelFormat {
    pub fn name(self) -> &'static str {
        match self {
            PixelFormat::Yuyv => "YUYV",
            PixelFormat::Mjpeg => "MJPEG",
        }
    }
}

#[derive(Clone, Debug)]
pub struct FrameDesc {
    pub index: u8,
    pub width: u16,
    pub height: u16,
    /// Supported frame intervals in 100 ns units (the minimum and maximum for continuous
    /// intervals).
    pub intervals: Vec<u32>,
}

#[derive(Clone, Debug)]
pub struct FormatDesc {
    pub index: u8,
    pub pixel: PixelFormat,
    pub frames: Vec<FrameDesc>,
}

#[derive(Clone, Copy, Debug)]
pub struct AltSetting {
    pub alt: u8,
    /// Endpoint number in the host controller driver's numbering.
    pub endpoint: u8,
    /// Bytes per (micro)frame: max packet size times the high bandwidth multiplier.
    pub bandwidth: u32,
}

#[derive(Clone, Debug)]
pub struct Camera {
    pub name: String,
    pub uvc_version: u16,
    pub config_value: u8,
    pub control_if: u8,
    pub streaming_if: u8,
    pub formats: Vec<FormatDesc>,
    pub alts: Vec<AltSetting>,
}

/// A selected stream: format, frame size and interval.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mode {
    pub format: u8,
    pub frame: u8,
    pub pixel: PixelFormat,
    pub width: u16,
    pub height: u16,
    pub interval: u32,
}

impl Mode {
    pub fn fps(&self) -> f32 {
        1e7 / self.interval as f32
    }

    /// Size of a complete frame, if every frame has the same size.
    pub fn frame_size(&self) -> Option<usize> {
        match self.pixel {
            PixelFormat::Yuyv => Some(usize::from(self.width) * usize::from(self.height) * 2),
            PixelFormat::Mjpeg => None,
        }
    }
}

impl fmt::Display for Mode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}x{}@{} {}",
            self.width,
            self.height,
            (self.fps() * 10.0).round() / 10.0,
            self.pixel.name()
        )
    }
}

fn le16(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}

fn le32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

fn parse_frame(b: &[u8]) -> Option<FrameDesc> {
    if b.len() < 26 {
        return None;
    }
    let kind = b[25];
    let intervals = if kind == 0 {
        // Continuous: min, max, step.
        if b.len() < 38 {
            return None;
        }
        vec![le32(b, 26), le32(b, 30)]
    } else {
        (0..usize::from(kind))
            .filter(|i| 26 + 4 * i + 4 <= b.len())
            .map(|i| le32(b, 26 + 4 * i))
            .collect()
    };
    Some(FrameDesc {
        index: b[3],
        width: le16(b, 5),
        height: le16(b, 7),
        intervals,
    })
}

/// Parses the class-specific descriptors following a VideoStreaming interface.
fn parse_formats(iface: &IfDesc) -> Vec<FormatDesc> {
    let mut formats: Vec<FormatDesc> = Vec::new();
    // Frames belong to the format before them; unsupported formats keep `None` here.
    let mut current: Option<usize> = None;
    for desc in iface.unknown_descs.iter() {
        let b = &desc.all_bytes;
        if b.len() < 4 || b[1] != CS_INTERFACE {
            continue;
        }
        match b[2] {
            VS_FORMAT_UNCOMPRESSED if b.len() >= 21 => {
                if b[5..21] == GUID_YUY2 {
                    formats.push(FormatDesc {
                        index: b[3],
                        pixel: PixelFormat::Yuyv,
                        frames: Vec::new(),
                    });
                    current = Some(formats.len() - 1);
                } else {
                    log::info!("uvcd: skipping uncompressed format {} (GUID {:02x?})", b[3], &b[5..9]);
                    current = None;
                }
            }
            VS_FORMAT_MJPEG => {
                formats.push(FormatDesc {
                    index: b[3],
                    pixel: PixelFormat::Mjpeg,
                    frames: Vec::new(),
                });
                current = Some(formats.len() - 1);
            }
            VS_FRAME_UNCOMPRESSED | VS_FRAME_MJPEG => {
                if let (Some(i), Some(frame)) = (current, parse_frame(b)) {
                    formats[i].frames.push(frame);
                }
            }
            _ => {}
        }
    }
    formats
}

impl Camera {
    /// Finds the video function whose VideoControl interface is `control_if`.
    pub fn from_descriptors(desc: &DevDesc, control_if: u8) -> Option<Camera> {
        for conf in desc.config_descs.iter() {
            if let Some(camera) = Self::from_config(desc, conf, control_if) {
                return Some(camera);
            }
        }
        None
    }

    fn from_config(desc: &DevDesc, conf: &ConfDesc, control_if: u8) -> Option<Camera> {
        let control = conf.interface_descs.iter().find(|i| {
            i.number == control_if && i.class == CC_VIDEO && i.sub_class == SC_VIDEOCONTROL
        })?;
        // The VC header lists the streaming interfaces of this function (3.7.2).
        let header = control
            .unknown_descs
            .iter()
            .map(|d| &d.all_bytes)
            .find(|b| b.len() >= 12 && b[1] == CS_INTERFACE && b[2] == VC_HEADER)?;
        let uvc_version = le16(header, 3);
        let streaming_ifs: Vec<u8> = header[12..].iter().take(usize::from(header[11])).copied().collect();
        let streaming_if = *streaming_ifs.first()?;

        let alt0 = conf.interface_descs.iter().find(|i| {
            i.number == streaming_if
                && i.alternate_setting == 0
                && i.class == CC_VIDEO
                && i.sub_class == SC_VIDEOSTREAMING
        })?;
        let formats = parse_formats(alt0);

        // Endpoint numbering of the host controller driver: all endpoints of all interface
        // descriptors of the configuration, from 1 in descriptor order.
        let mut alts = Vec::new();
        let mut num = 0u8;
        for iface in conf.interface_descs.iter() {
            for ep in iface.endpoints.iter() {
                num += 1;
                if iface.number == streaming_if && ep.is_isoch() && ep.address & 0x80 != 0 {
                    let mps = u32::from(ep.max_packet_size & 0x7FF);
                    let mult = u32::from((ep.max_packet_size >> 11) & 3) + 1;
                    alts.push(AltSetting {
                        alt: iface.alternate_setting,
                        endpoint: num,
                        bandwidth: mps * mult,
                    });
                }
            }
        }
        alts.sort_by_key(|a| a.bandwidth);

        let name = desc
            .product_str
            .clone()
            .unwrap_or_else(|| format!("{:04x}:{:04x}", desc.vendor, desc.product));
        Some(Camera {
            name,
            uvc_version,
            config_value: conf.configuration_value,
            control_if,
            streaming_if,
            formats,
            alts,
        })
    }

    /// All modes, the fastest interval of each frame size first.
    pub fn modes(&self) -> Vec<Mode> {
        let mut modes = Vec::new();
        for format in &self.formats {
            for frame in &format.frames {
                let mut intervals = frame.intervals.clone();
                intervals.sort();
                intervals.dedup();
                for interval in intervals {
                    modes.push(Mode {
                        format: format.index,
                        frame: frame.index,
                        pixel: format.pixel,
                        width: frame.width,
                        height: frame.height,
                        interval,
                    });
                }
            }
        }
        modes
    }

    /// The mode used unless another is selected: YUYV (which needs no decoder) near 640x480,
    /// at the highest frame rate.
    pub fn default_mode(&self) -> Option<Mode> {
        let modes = self.modes();
        let score = |m: &Mode| {
            let pixels = i64::from(m.width) * i64::from(m.height);
            (
                m.pixel != PixelFormat::Yuyv,
                (pixels - 640 * 480).abs(),
                m.interval,
            )
        };
        modes.into_iter().min_by_key(score)
    }

    /// Parses a mode written by a client: `WIDTHxHEIGHT[@FPS] [FORMAT]`.
    pub fn parse_mode(&self, text: &str) -> Option<Mode> {
        let mut words = text.split_whitespace();
        let size = words.next()?;
        let pixel = match words.next() {
            Some(name) => Some(match name.to_ascii_uppercase().as_str() {
                "YUYV" | "YUY2" => PixelFormat::Yuyv,
                "MJPEG" | "MJPG" => PixelFormat::Mjpeg,
                _ => return None,
            }),
            None => None,
        };
        let (size, fps) = match size.split_once('@') {
            Some((size, fps)) => (size, Some(fps.parse::<f32>().ok()?)),
            None => (size, None),
        };
        let (w, h) = size.split_once('x')?;
        let (w, h): (u16, u16) = (w.parse().ok()?, h.parse().ok()?);
        let candidates = self
            .modes()
            .into_iter()
            .filter(|m| m.width == w && m.height == h)
            .filter(|m| pixel.is_none_or(|p| m.pixel == p));
        match fps {
            Some(fps) => candidates.min_by(|a, b| {
                (a.fps() - fps).abs().total_cmp(&(b.fps() - fps).abs())
            }),
            None => candidates.min_by_key(|m| (m.pixel != PixelFormat::Yuyv, m.interval)),
        }
    }
}

/// Video probe and commit control block (4.3.1.1): 26 bytes for UVC 1.0, 34 for 1.1, 48
/// for 1.5.
fn probe_len(uvc_version: u16) -> usize {
    match uvc_version {
        0..=0x0100 => 26,
        0x0101..=0x0149 => 34,
        _ => 48,
    }
}

fn vs_request(
    handle: &XhciClientHandle,
    camera: &Camera,
    request: u8,
    control: u16,
    data: DeviceReqData<'_>,
) -> Result<(), XhciClientHandleError> {
    handle.device_request(
        PortReqTy::Class,
        PortReqRecipient::Interface,
        request,
        control << 8,
        u16::from(camera.streaming_if),
        data,
    )
}

/// The result of stream negotiation.
#[derive(Clone, Copy, Debug)]
pub struct Negotiated {
    pub max_frame_size: u32,
    pub max_payload: u32,
}

/// Negotiates `mode` with the device (probe, then commit; 4.3.1.1.1).
pub fn negotiate(
    handle: &XhciClientHandle,
    camera: &Camera,
    mode: &Mode,
) -> Result<Negotiated, XhciClientHandleError> {
    let len = probe_len(camera.uvc_version);
    let mut probe = vec![0u8; len];
    // bmHint: keep dwFrameInterval.
    probe[0..2].copy_from_slice(&1u16.to_le_bytes());
    probe[2] = mode.format;
    probe[3] = mode.frame;
    probe[4..8].copy_from_slice(&mode.interval.to_le_bytes());
    vs_request(handle, camera, SET_CUR, VS_PROBE_CONTROL, DeviceReqData::Out(&probe))?;
    let mut cur = vec![0u8; len];
    vs_request(handle, camera, GET_CUR, VS_PROBE_CONTROL, DeviceReqData::In(&mut cur))?;
    if cur[2] != mode.format || cur[3] != mode.frame {
        log::warn!(
            "uvcd: device changed format/frame {}/{} to {}/{}",
            mode.format,
            mode.frame,
            cur[2],
            cur[3]
        );
    }
    vs_request(handle, camera, SET_CUR, VS_COMMIT_CONTROL, DeviceReqData::Out(&cur))?;
    Ok(Negotiated {
        max_frame_size: le32(&cur, 18),
        max_payload: le32(&cur, 22),
    })
}

/// Payload header bits (2.4.3.3).
const HDR_FID: u8 = 1 << 0;
const HDR_EOF: u8 = 1 << 1;
const HDR_ERR: u8 = 1 << 6;

/// Reassembles frames from the payloads of isochronous packets.
pub struct Assembler {
    buf: Vec<u8>,
    fid: Option<u8>,
    damaged: bool,
    expected: Option<usize>,
    pub frames: u64,
    pub dropped: u64,
}

impl Assembler {
    pub fn new(expected: Option<usize>, capacity: usize) -> Self {
        Self {
            buf: Vec::with_capacity(capacity),
            fid: None,
            damaged: true,
            expected,
            frames: 0,
            dropped: 0,
        }
    }

    /// Marks the frame being received as damaged (packets were lost).
    pub fn lost(&mut self) {
        self.damaged = true;
    }

    fn finish(&mut self, out: &mut dyn FnMut(&[u8])) {
        let complete = !self.buf.is_empty()
            && !self.damaged
            && self.expected.is_none_or(|n| n == self.buf.len());
        if complete {
            self.frames += 1;
            out(&self.buf);
        } else if !self.buf.is_empty() {
            self.dropped += 1;
            log::trace!(
                "uvcd: dropping frame of {} bytes (damaged {})",
                self.buf.len(),
                self.damaged
            );
        }
        self.buf.clear();
        self.damaged = false;
    }

    /// Adds one packet (payload header and data); calls `out` with each complete frame.
    pub fn packet(&mut self, packet: &[u8], out: &mut dyn FnMut(&[u8])) {
        if packet.len() < 2 {
            return;
        }
        let hlen = usize::from(packet[0]);
        if hlen < 2 || hlen > packet.len() {
            self.damaged = true;
            return;
        }
        let info = packet[1];
        let fid = info & HDR_FID;
        if self.fid.is_some_and(|f| f != fid) {
            // A new frame started without an end of frame marker on the last one.
            self.finish(out);
        }
        self.fid = Some(fid);
        if info & HDR_ERR != 0 {
            self.damaged = true;
        }
        let data = &packet[hlen..];
        if self.expected.is_some_and(|n| self.buf.len() + data.len() > n) {
            self.damaged = true;
        } else {
            self.buf.extend_from_slice(data);
        }
        if info & HDR_EOF != 0 {
            self.finish(out);
            // The next packet with the same FID would belong to no frame; FID toggles.
            self.fid = None;
        }
    }
}

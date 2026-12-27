//! AVRCP target: media keys on Bluetooth headphones and speakers.
//!
//! The peer (the controller) opens AVCTP (PSM 0x17) and sends AV/C
//! PASS THROUGH commands for its buttons; we accept them and turn them into
//! Orbital key events, so volume keys change `/scheme/audio/volume` through
//! Orbital as the keyboard's do, and play/pause, stop, next and previous
//! reach the focused application. UNIT INFO and SUBUNIT INFO are answered;
//! other commands (AVRCP 1.3+ vendor-dependent PDUs among them) get NOT
//! IMPLEMENTED, as our SDP record advertises AVRCP 1.0.
//!
//! References: AVCTP 1.4 (packet header), AVRCP 1.6 (PASS THROUGH, UNIT
//! INFO, SUBUNIT INFO), AV/C Panel Subunit 1.23 (operation IDs).

use log::{debug, info, warn};

use crate::hci::fmt_addr;
use crate::Controller;

pub const PSM_AVCTP: u16 = 0x0017;
/// AVCTP profile identifier of AVRCP: the A/V Remote Control UUID.
const PID_AVRCP: u16 = 0x110e;

const CTYPE_CONTROL: u8 = 0x0;
const CTYPE_STATUS: u8 = 0x1;
const RSP_NOT_IMPLEMENTED: u8 = 0x8;
const RSP_ACCEPTED: u8 = 0x9;
const RSP_REJECTED: u8 = 0xa;
const RSP_STABLE: u8 = 0xc;

const OP_UNIT_INFO: u8 = 0x30;
const OP_SUBUNIT_INFO: u8 = 0x31;
const OP_PASS_THROUGH: u8 = 0x7c;

/// Subunit type 9 (panel), ID 0.
const SUBUNIT_PANEL: u8 = 0x09 << 3;

/// The AVRCP session with one device.
pub struct Avrcp {
    pub handle: u16,
    pub addr: [u8; 6],
    cid: u16,
    input: Option<inputd::ProducerHandle>,
    /// PASS THROUGH commands accepted.
    pub commands: u64,
    /// The last button pressed.
    pub last: Option<&'static str>,
}

/// Panel operation IDs we act on: name and Orbital scancode.
fn operation(id: u8) -> Option<(&'static str, u8)> {
    Some(match id {
        0x41 => ("volume up", orbclient::K_VOLUME_UP),
        0x42 => ("volume down", orbclient::K_VOLUME_DOWN),
        0x43 => ("mute", orbclient::K_VOLUME_TOGGLE),
        // Orbital has one play/pause key.
        0x44 => ("play", orbclient::K_MEDIA_PLAY_PAUSE),
        0x46 => ("pause", orbclient::K_MEDIA_PLAY_PAUSE),
        0x45 => ("stop", orbclient::K_MEDIA_STOP),
        0x48 => ("rewind", orbclient::K_MEDIA_REWIND),
        0x49 => ("fast forward", orbclient::K_MEDIA_FAST_FORWARD),
        0x4b => ("forward", orbclient::K_MEDIA_FAST_FORWARD),
        0x4c => ("backward", orbclient::K_MEDIA_REWIND),
        _ => return None,
    })
}

/// The AV/C response to one command frame (without the AVCTP header), and
/// the button it pressed or released (name, scancode, pressed).
fn respond(frame: &[u8]) -> (Vec<u8>, Option<(&'static str, u8, bool)>) {
    let (ctype, subunit, opcode) = (frame[0] & 0x0f, frame[1], frame[2]);
    let operands = &frame[3..];
    let mut rsp = frame.to_vec();
    let mut key = None;
    rsp[0] = match (ctype, opcode) {
        (CTYPE_STATUS, OP_UNIT_INFO) => {
            // Unit type panel, any company ID.
            rsp.truncate(3);
            rsp[1] = 0xff;
            rsp.extend_from_slice(&[0x07, SUBUNIT_PANEL, 0xff, 0xff, 0xff]);
            RSP_STABLE
        }
        (CTYPE_STATUS, OP_SUBUNIT_INFO) => {
            // Page 0: one panel subunit.
            rsp.truncate(3);
            rsp[1] = 0xff;
            rsp.extend_from_slice(&[0x07, SUBUNIT_PANEL, 0xff, 0xff, 0xff]);
            RSP_STABLE
        }
        (CTYPE_CONTROL, OP_PASS_THROUGH) if subunit == SUBUNIT_PANEL && operands.len() >= 2 => {
            let (released, id) = (operands[0] & 0x80 != 0, operands[0] & 0x7f);
            match operation(id) {
                Some((name, scancode)) => {
                    key = Some((name, scancode, !released));
                    RSP_ACCEPTED
                }
                None => RSP_NOT_IMPLEMENTED,
            }
        }
        (CTYPE_CONTROL, OP_PASS_THROUGH) => RSP_REJECTED,
        _ => RSP_NOT_IMPLEMENTED,
    };
    (rsp, key)
}

impl Controller {
    fn avrcp_for(&mut self, handle: u16) -> Option<&mut Avrcp> {
        self.avrcp.as_mut().filter(|a| a.handle == handle)
    }

    /// The peer opened an AVCTP channel to us.
    pub fn avrcp_incoming_channel(&mut self, handle: u16, local: u16) {
        let Some(addr) = self.conn(handle).map(|c| c.addr) else { return };
        if self.avrcp.as_ref().is_some_and(|a| a.handle != handle) {
            warn!("AVRCP already in use; ignoring {}", fmt_addr(&addr));
            return;
        }
        info!("AVRCP control channel from {}", fmt_addr(&addr));
        self.avrcp = Some(Avrcp { handle, addr, cid: local, input: None, commands: 0, last: None });
    }

    pub fn avrcp_chan_closed(&mut self, handle: u16, local: u16) {
        if self.avrcp_for(handle).is_some_and(|a| a.cid == local) {
            self.avrcp_disconnected(handle);
        }
    }

    pub fn avrcp_disconnected(&mut self, handle: u16) {
        if let Some(a) = self.avrcp.take_if(|a| a.handle == handle) {
            info!("AVRCP with {} closed after {} commands", fmt_addr(&a.addr), a.commands);
        }
    }

    /// An L2CAP frame on a classic link: true if it was AVRCP's.
    pub fn avrcp_frame(&mut self, handle: u16, cid: u16, p: &[u8]) -> bool {
        let Some(a) = self.avrcp_for(handle).filter(|a| a.cid == cid) else { return false };
        // AVCTP header: label, packet type, C/R, IPID; then the PID.
        if p.len() < 3 {
            return true;
        }
        let (label, packet_type, response) = (p[0] >> 4, (p[0] >> 2) & 3, p[0] & 0x02 != 0);
        if packet_type != 0 || response {
            debug!("ignoring AVCTP packet {:#04x}", p[0]);
            return true;
        }
        let pid = u16::from_be_bytes([p[1], p[2]]);
        let mut out = vec![(label << 4) | 0x02, p[1], p[2]];
        if pid != PID_AVRCP {
            out[0] |= 0x01; // invalid profile identifier
        } else if p.len() >= 6 {
            let (rsp, key) = respond(&p[3..]);
            out.extend_from_slice(&rsp);
            if let Some((name, scancode, pressed)) = key {
                if pressed {
                    a.commands += 1;
                    a.last = Some(name);
                    info!("{}: {name}", fmt_addr(&a.addr));
                }
                if a.input.is_none() {
                    a.input = inputd::ProducerHandle::new()
                        .inspect_err(|err| warn!("AVRCP: no input socket: {err}"))
                        .ok();
                }
                if let Some(input) = a.input.as_mut() {
                    let event = orbclient::KeyEvent { character: '\0', scancode, pressed }.to_event();
                    if let Err(err) = input.write_event(event) {
                        warn!("AVRCP: cannot send the key event: {err}");
                    }
                }
            }
        } else {
            return true;
        }
        let _ = self.send_l2cap(handle, cid, &out);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pass_through_play_is_accepted() {
        let (rsp, key) = respond(&[CTYPE_CONTROL, SUBUNIT_PANEL, OP_PASS_THROUGH, 0x44, 0x00]);
        assert_eq!(rsp, [RSP_ACCEPTED, SUBUNIT_PANEL, OP_PASS_THROUGH, 0x44, 0x00]);
        assert_eq!(key, Some(("play", orbclient::K_MEDIA_PLAY_PAUSE, true)));
        let (_, key) = respond(&[CTYPE_CONTROL, SUBUNIT_PANEL, OP_PASS_THROUGH, 0xc1, 0x00]);
        assert_eq!(key, Some(("volume up", orbclient::K_VOLUME_UP, false)));
    }

    #[test]
    fn unknown_and_vendor_commands() {
        let (rsp, key) = respond(&[CTYPE_CONTROL, SUBUNIT_PANEL, OP_PASS_THROUGH, 0x7e, 0x00]);
        assert_eq!(rsp[0], RSP_NOT_IMPLEMENTED);
        assert!(key.is_none());
        let (rsp, _) = respond(&[CTYPE_STATUS, SUBUNIT_PANEL, 0x00, 0x00, 0x19, 0x58, 0x10, 0x00, 0x00, 0x01, 0x03]);
        assert_eq!(rsp[0], RSP_NOT_IMPLEMENTED);
    }

    #[test]
    fn unit_info() {
        let (rsp, _) = respond(&[CTYPE_STATUS, 0xff, OP_UNIT_INFO, 0xff, 0xff, 0xff, 0xff, 0xff]);
        assert_eq!(rsp, [RSP_STABLE, 0xff, OP_UNIT_INFO, 0x07, SUBUNIT_PANEL, 0xff, 0xff, 0xff]);
    }
}

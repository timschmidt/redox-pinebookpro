//! Structured VDM 1.0 discovery for a PD 2.0 DFP. The power contract,
//! GoodCRC and MessageID counters belong to the parent PD session.
use std::fmt::Write;

const PD: u32 = 0xff00_8000;
const DP: u32 = 0xff01_8000;
const MODAL: u32 = 1 << 26;
const UFP_D: u32 = 1;
const DP_SIGNAL: u32 = 1 << 2;
const RECEPTACLE: u32 = 1 << 6;
const C: u8 = 1 << 2;
const D: u8 = 1 << 3;
const E: u8 = 1 << 4;
const REPLY_MS: u64 = 30;
const BUSY_MS: u64 = 100;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Command {
    Identity,
    Svids,
    Modes,
}

impl Command {
    fn header(self) -> u32 {
        match self {
            Self::Identity => PD | 1,
            Self::Svids => PD | 2,
            Self::Modes => DP | 3,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum State {
    Idle,
    Queued(u64),
    Sent,
    Waiting(u64),
    Finished(&'static str),
}

#[derive(Clone, Copy, Debug)]
struct Mode {
    position: u8,
    pins: u8,
}

impl Mode {
    fn sink(index: usize, vdo: u32) -> Option<Self> {
        if vdo & (UFP_D | DP_SIGNAL) != UFP_D | DP_SIGNAL {
            return None;
        }
        // A captive plug describes assignments from the receptacle's
        // perspective. It uses the opposite pin field to a receptacle.
        let field = if vdo & RECEPTACLE != 0 { 16 } else { 8 };
        let pins = (vdo >> field) as u8 & (C | D | E);
        (pins != 0).then_some(Self {
            position: index as u8 + 1,
            pins,
        })
    }
}

pub(super) struct DisplayPort {
    state: State,
    command: Command,
    retries: u8,
    pages: u8,
    partner: Option<(u16, u16)>,
    mode: Option<Mode>,
}

impl Default for DisplayPort {
    fn default() -> Self {
        Self {
            state: State::Idle,
            command: Command::Identity,
            retries: 0,
            pages: 0,
            partner: None,
            mode: None,
        }
    }
}

impl DisplayPort {
    pub(super) fn discover(&mut self) -> bool {
        if !matches!(self.state, State::Idle | State::Finished(_)) {
            return false;
        }
        *self = Self::default();
        self.queue(Command::Identity);
        true
    }

    fn queue(&mut self, command: Command) {
        self.command = command;
        self.retries = 0;
        self.state = State::Queued(0);
    }

    pub(super) fn poll(&mut self, now: u64) -> Option<u32> {
        match self.state {
            State::Queued(at) if now >= at => {
                self.state = State::Sent;
                return Some(self.command.header());
            }
            State::Waiting(deadline) if now >= deadline => {
                self.state = State::Finished("no_response");
            }
            _ => {}
        }
        None
    }

    pub(super) fn good_crc(&mut self, now: u64) {
        if self.state == State::Sent {
            self.state = State::Waiting(now + REPLY_MS);
        }
    }

    pub(super) fn receive(&mut self, now: u64, data: &[u32]) {
        let Some((&header, body)) = data.split_first() else {
            return;
        };
        // Match SVID, structured version, object position and command.
        // Never treat an unsolicited request or Attention as the reply.
        if !matches!(self.state, State::Waiting(_)) || header & !(3 << 6) != self.command.header() {
            return;
        }
        match (header >> 6) & 3 {
            0 => return,
            1 => self.accept(body),
            2 => self.state = State::Finished("nak"),
            _ if body.is_empty() && self.retries < 2 => {
                self.retries += 1;
                self.state = State::Queued(now + BUSY_MS);
            }
            _ => self.state = State::Finished("busy"),
        }
    }

    fn accept(&mut self, body: &[u32]) {
        match self.command {
            Command::Identity => {
                let [id, _, product, ..] = body else {
                    self.state = State::Finished("invalid_identity");
                    return;
                };
                self.partner = Some((*id as u16, (*product >> 16) as u16));
                if id & MODAL == 0 {
                    self.state = State::Finished("no_alt_modes");
                } else {
                    self.queue(Command::Svids);
                }
            }
            Command::Svids => {
                // SVIDs are listed high half first. Zero terminates the
                // list. Only a full page can be continued, and never loop
                // indefinitely on a device returning the same page.
                self.pages += 1;
                for pair in body {
                    for svid in [pair >> 16, pair & 0xffff] {
                        if svid == 0 {
                            self.state = State::Finished("no_displayport");
                            return;
                        }
                        if svid == DP >> 16 {
                            self.queue(Command::Modes);
                            return;
                        }
                    }
                }
                if body.len() != 6 {
                    self.state = State::Finished("no_displayport");
                } else if self.pages >= 4 {
                    self.state = State::Finished("svid_limit");
                } else {
                    self.queue(Command::Svids);
                }
            }
            Command::Modes => {
                // Prefer two-lane assignment D so that USB 3 remains
                // available. Expose C/E capabilities for four-lane sinks.
                for (index, &vdo) in body.iter().enumerate() {
                    if let Some(mode) = Mode::sink(index, vdo) {
                        if self.mode.is_none() || mode.pins & D != 0 {
                            self.mode = Some(mode);
                        }
                        if mode.pins & D != 0 {
                            break;
                        }
                    }
                }
                self.state = State::Finished(if self.mode.is_some() {
                    "available"
                } else {
                    "no_compatible_mode"
                });
            }
        }
    }

    pub(super) fn report(&self, text: &mut String) {
        let status = match self.state {
            State::Idle => return,
            State::Finished(status) => status,
            _ => match self.command {
                Command::Identity => "discover_identity",
                Command::Svids => "discover_svids",
                Command::Modes => "discover_modes",
            },
        };
        let _ = writeln!(text, "dp_state={status}");
        if let Some((vid, pid)) = self.partner {
            let _ = writeln!(text, "partner_vid={vid:04x}\npartner_pid={pid:04x}");
        }
        if let Some(mode) = self.mode {
            let _ = writeln!(text, "dp_mode={}", mode.position);
            text.push_str("dp_sink_pins=");
            for (pin, name) in [(C, 'C'), (D, 'D'), (E, 'E')] {
                if mode.pins & pin != 0 {
                    text.push(name);
                }
            }
            text.push('\n');
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn waiting(command: Command) -> DisplayPort {
        let mut d = DisplayPort::default();
        d.queue(command);
        assert_eq!(d.poll(0), Some(command.header()));
        d.good_crc(2);
        d
    }

    #[test]
    fn ignore_wrong_vendor_position_version_direction_and_early_reply() {
        let mut d = DisplayPort::default();
        assert!(d.discover());
        let ack = [PD | 0x41, MODAL | 1, 0, 0];
        d.receive(0, &ack);
        assert_eq!(d.poll(1), Some(PD | 1));
        d.receive(2, &ack);
        assert_eq!(d.state, State::Sent);
        d.good_crc(3);
        for wrong in [
            DP | 0x41,
            PD | 0x141,
            PD | 0x2041,
            PD | 1,
            PD | 0x42,
            0xff000041,
        ] {
            d.receive(4, &[wrong, MODAL | 1, 0, 0]);
            assert_eq!(d.state, State::Waiting(33));
        }
        d.receive(5, &ack);
        assert_eq!(d.poll(5), Some(PD | 2));
    }

    #[test]
    fn bound_busy_retries_and_full_svid_pages() {
        let mut d = waiting(Command::Identity);
        for now in [5, 110] {
            d.receive(now, &[PD | 0xc1]);
            assert_eq!(d.poll(now + 99), None);
            assert_eq!(d.poll(now + 100), Some(PD | 1));
            d.good_crc(now + 102);
        }
        d.receive(215, &[PD | 0xc1]);
        assert_eq!(d.state, State::Finished("busy"));
        let mut page = [0x12345678; 7];
        page[0] = PD | 0x42;
        let mut d = waiting(Command::Svids);
        for now in 3..6 {
            d.receive(now, &page);
            assert_eq!(d.poll(now), Some(PD | 2));
            d.good_crc(now);
        }
        d.receive(6, &page);
        assert_eq!(d.state, State::Finished("svid_limit"));
    }

    #[test]
    fn reject_malformed_identity_nonmodal_and_terminated_svids() {
        let mut d = waiting(Command::Identity);
        d.receive(3, &[PD | 0x41, MODAL]);
        assert_eq!(d.state, State::Finished("invalid_identity"));
        let mut d = waiting(Command::Identity);
        d.receive(3, &[PD | 0x41, 0x40001234, 0, 0x12345678]);
        assert_eq!(d.state, State::Finished("no_alt_modes"));
        let mut d = waiting(Command::Svids);
        d.receive(3, &[PD | 0x42, 0x0000ff01]);
        assert_eq!(d.state, State::Finished("no_displayport"));
        let mut d = waiting(Command::Modes);
        d.receive(3, &[DP | 0x83]);
        assert_eq!(d.state, State::Finished("nak"));
    }

    #[test]
    fn require_dp_signalling_sink_role_and_correct_pin_field() {
        for vdo in [0x000c0041, 0x000c0046, 0x00230045, 0x00000c45, 0x000c0005] {
            assert!(Mode::sink(0, vdo).is_none());
        }
        let mut d = waiting(Command::Modes);
        d.receive(3, &[DP | 0x43, 0x00140045, 0x00000805, 0x001c0045]);
        let mode = d.mode.unwrap();
        assert_eq!(mode.position, 2);
        assert_eq!(mode.pins, D);
        assert!(d.discover());
        assert!(d.mode.is_none());
    }
}

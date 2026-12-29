//! Structured VDM 1.0 discovery and two-lane DisplayPort for a PD 2.0 DFP. The power contract,
//! GoodCRC and MessageID counters belong to the parent PD session.
use std::fmt::Write;
use std::sync::atomic::{AtomicU64, Ordering};

// A new PD session (or another Enter on the same contract) can reuse
// the same partner ID, pin assignment and orientation between polls.
static NEXT_SESSION: AtomicU64 = AtomicU64::new(1);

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
const MODE_REPLY_MS: u64 = 100;
const CONNECTED_AS_SINK: u32 = 1 << 1;
const POWER_LOW: u32 = 1 << 2;
const USB_REQUEST: u32 = 1 << 5;
const EXIT_REQUEST: u32 = 1 << 6;
const HPD: u32 = 1 << 7;
const IRQ: u32 = 1 << 8;
// Configure the partner as UFP_D using DP signalling and assignment D.
const TWO_LANES: u32 = ((D as u32) << 8) | DP_SIGNAL | 2;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Command {
    Identity,
    Svids,
    Modes,
    Enter(u8),
    Status(u8),
    Configure(u8),
    Usb(u8),
    Exit(u8),
}

impl Command {
    fn header(self) -> u32 {
        match self {
            Self::Identity => PD | 1,
            Self::Svids => PD | 2,
            Self::Modes => DP | 3,
            Self::Enter(pos) => addressed(pos, 4),
            Self::Status(pos) => addressed(pos, 16),
            Self::Configure(pos) | Self::Usb(pos) => addressed(pos, 17),
            Self::Exit(pos) => addressed(pos, 5),
        }
    }

    fn payload(self) -> Option<u32> {
        match self {
            Self::Status(_) => Some(1), // connected as the DP source
            Self::Configure(_) => Some(TWO_LANES),
            Self::Usb(_) => Some(0),
            _ => None,
        }
    }
}

fn addressed(position: u8, command: u32) -> u32 {
    DP | (u32::from(position) << 8) | command
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum State {
    Idle,
    Queued(u64),
    Sent,
    Waiting(u64),
    WaitingForSink,
    Configured,
    ResetNeeded,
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
    status: u32,
    irqs: u32,
    session: u64,
    exit_result: &'static str,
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
            status: 0,
            irqs: 0,
            session: 0,
            exit_result: "exited",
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

    pub(super) fn active(&self) -> bool {
        !matches!(self.state, State::Idle | State::Finished(_))
            && !matches!(
                self.command,
                Command::Identity | Command::Svids | Command::Modes
            )
    }

    pub(super) fn connected_session(&self) -> Option<u64> {
        (self.state == State::Configured && self.status & HPD != 0).then_some(self.session)
    }

    pub(super) fn exit_failed(&self) -> bool {
        self.state == State::ResetNeeded
    }

    pub(super) fn enter(&mut self) -> bool {
        let Some(mode) = self.mode else { return false };
        if !matches!(self.state, State::Finished("available" | "exited")) || mode.pins & D == 0 {
            return false;
        }
        self.status = 0;
        self.irqs = 0;
        self.exit_result = "exited";
        self.queue(Command::Enter(mode.position));
        true
    }

    pub(super) fn exit(&mut self) -> bool {
        let Some(mode) = self.mode else { return false };
        match self.state {
            State::Configured => self.queue(Command::Usb(mode.position)),
            State::WaitingForSink => self.queue(Command::Exit(mode.position)),
            _ => return false,
        }
        true
    }

    // Once an Enter has possibly succeeded, never report the port as
    // back in USB mode without an Exit acknowledgement or a fresh attach.
    fn abort(&mut self, reason: &'static str) {
        match self.command {
            Command::Exit(_) => self.state = State::ResetNeeded,
            Command::Enter(pos) if reason == "no_response" || reason == "invalid_reply" => {
                self.exit_result = reason;
                self.queue(Command::Exit(pos));
            }
            Command::Status(pos) | Command::Configure(pos) | Command::Usb(pos) => {
                self.exit_result = reason;
                self.queue(Command::Exit(pos));
            }
            _ => self.state = State::Finished(reason),
        }
    }

    fn queue(&mut self, command: Command) {
        self.command = command;
        self.retries = 0;
        self.state = State::Queued(0);
    }

    pub(super) fn poll(&mut self, now: u64) -> Option<(u32, Option<u32>)> {
        match self.state {
            State::Queued(at) if now >= at => {
                self.state = State::Sent;
                return Some((self.command.header(), self.command.payload()));
            }
            State::Waiting(deadline) if now >= deadline => {
                self.abort("no_response");
            }
            _ => {}
        }
        None
    }

    pub(super) fn good_crc(&mut self, now: u64) {
        if self.state == State::Sent {
            let wait = match self.command {
                Command::Enter(_) | Command::Exit(_) => MODE_REPLY_MS,
                _ => REPLY_MS,
            };
            self.state = State::Waiting(now + wait);
        }
    }

    pub(super) fn receive(&mut self, now: u64, data: &[u32]) {
        let Some((&header, body)) = data.split_first() else {
            return;
        };
        if let (Some(mode), [status]) = (self.mode, body) {
            if header == addressed(mode.position, 6) {
                self.attention(mode.position, *status);
                return;
            }
        }
        // Match SVID, structured version, object position and command.
        // Never treat an unsolicited request or Attention as the reply.
        if !matches!(self.state, State::Waiting(_)) || header & !(3 << 6) != self.command.header() {
            return;
        }
        match (header >> 6) & 3 {
            0 => return,
            1 => self.accept(body),
            2 => self.abort("nak"),
            _ if body.is_empty() && self.retries < 2 => {
                self.retries += 1;
                self.state = State::Queued(now + BUSY_MS);
            }
            _ => self.abort("busy"),
        }
    }

    fn attention(&mut self, position: u8, status: u32) {
        // Attention has no VDM reply. A status change can overtake the
        // Configure response. Save it, but wait for the response before
        // advertising the new lane assignment or sending another command.
        if !matches!(self.state, State::Configured | State::WaitingForSink)
            && !(matches!(self.command, Command::Configure(_)) && self.active())
        {
            return;
        }
        self.update_status(status);
        if matches!(self.state, State::Configured | State::WaitingForSink) {
            self.apply_status(position);
        }
    }

    fn update_status(&mut self, status: u32) {
        self.status = status;
        if status & (IRQ | HPD) == IRQ | HPD {
            self.irqs = self.irqs.wrapping_add(1);
        }
    }

    fn apply_status(&mut self, position: u8) {
        let configured = self.state == State::Configured;
        if self.status & (EXIT_REQUEST | USB_REQUEST | POWER_LOW) != 0 {
            self.exit();
        } else if self.status & CONNECTED_AS_SINK != 0 {
            if !configured {
                self.queue(Command::Configure(position));
            }
        } else if configured || self.status & 3 != 0 {
            self.exit();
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
            Command::Enter(pos) if body.is_empty() => self.queue(Command::Status(pos)),
            Command::Status(pos) if body.len() == 1 => {
                self.update_status(body[0]);
                self.state = State::WaitingForSink;
                self.apply_status(pos);
            }
            Command::Configure(pos) if body.is_empty() => {
                self.session = NEXT_SESSION.fetch_add(1, Ordering::Relaxed);
                self.state = State::Configured;
                self.apply_status(pos);
            }
            Command::Usb(pos) if body.is_empty() => self.queue(Command::Exit(pos)),
            Command::Exit(_) if body.is_empty() => self.state = State::Finished(self.exit_result),
            _ => self.abort("invalid_reply"),
        }
    }

    pub(super) fn report(&self, text: &mut String) {
        let status = match self.state {
            State::Idle => return,
            State::Finished(status) => status,
            State::WaitingForSink => "waiting_for_sink",
            State::ResetNeeded => "exit_failed",
            State::Configured => "configured",
            _ => match self.command {
                Command::Identity => "discover_identity",
                Command::Svids => "discover_svids",
                Command::Modes => "discover_modes",
                Command::Enter(_) => "entering",
                Command::Status(_) => "reading_status",
                Command::Configure(_) => "configuring",
                Command::Usb(_) => "returning_to_usb",
                Command::Exit(_) => "exiting",
            },
        };
        let _ = writeln!(text, "dp_state={status}");
        if self.state == State::Configured {
            let _ = writeln!(
                text,
                "dp_pin=D\ndp_hpd={}\ndp_irq_count={}",
                u8::from(self.status & HPD != 0),
                self.irqs
            );
            let _ = writeln!(text, "dp_session={}", self.session);
        }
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
        assert_eq!(d.poll(0), Some((command.header(), command.payload())));
        d.good_crc(2);
        d
    }

    #[test]
    fn ignore_wrong_vendor_position_version_direction_and_early_reply() {
        let mut d = DisplayPort::default();
        assert!(d.discover());
        let ack = [PD | 0x41, MODAL | 1, 0, 0];
        d.receive(0, &ack);
        assert_eq!(d.poll(1), Some((PD | 1, None)));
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
        assert_eq!(d.poll(5), Some((PD | 2, None)));
    }

    #[test]
    fn bound_busy_retries_and_full_svid_pages() {
        let mut d = waiting(Command::Identity);
        for now in [5, 110] {
            d.receive(now, &[PD | 0xc1]);
            assert_eq!(d.poll(now + 99), None);
            assert_eq!(d.poll(now + 100), Some((PD | 1, None)));
            d.good_crc(now + 102);
        }
        d.receive(215, &[PD | 0xc1]);
        assert_eq!(d.state, State::Finished("busy"));
        let mut page = [0x12345678; 7];
        page[0] = PD | 0x42;
        let mut d = waiting(Command::Svids);
        for now in 3..6 {
            d.receive(now, &page);
            assert_eq!(d.poll(now), Some((PD | 2, None)));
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

    fn discovered(pins: u8) -> DisplayPort {
        let mut d = waiting(Command::Modes);
        d.receive(3, &[DP | 0x43, 0x45 | (u32::from(pins) << 16)]);
        d
    }

    fn entering() -> DisplayPort {
        let mut d = discovered(D);
        assert!(d.enter());
        assert_eq!(d.poll(10), Some((0xff018104, None)));
        d.good_crc(11);
        d.receive(12, &[0xff018144]);
        assert_eq!(d.poll(13), Some((0xff018110, Some(1))));
        d.good_crc(14);
        d
    }

    #[test]
    fn require_discovery_and_two_spare_lanes() {
        assert!(!DisplayPort::default().enter());
        assert!(!discovered(C | E).enter());
        let mut d = discovered(D);
        assert!(!d.exit());
        assert!(d.enter());
        assert!(!d.enter());
        assert!(!d.discover());
        d.poll(10);
        d.good_crc(11);
        d.receive(12, &[0xff018184]);
        assert_eq!(d.state, State::Finished("nak"));
        assert!(!d.active());
        assert!(d.discover());
    }

    #[test]
    fn attention_is_bound_to_the_entered_mode_and_may_precede_configure_ack() {
        let mut d = entering();
        d.receive(15, &[0xff018150, 0]);
        assert_eq!(d.state, State::WaitingForSink);
        d.receive(16, &[0xff018206, 0x82]);
        assert_eq!(d.poll(17), None);
        d.receive(18, &[0xff018106, 0x82]);
        assert_eq!(d.poll(19), Some((0xff018111, Some(0x806))));
        d.good_crc(20);
        d.receive(21, &[0xff018106, 0x182]);
        let mut text = String::new();
        d.report(&mut text);
        assert!(!text.contains("dp_hpd="));
        d.receive(22, &[0xff018151]);
        assert_eq!(d.state, State::Configured);
        assert_eq!(d.irqs, 1);
        d.receive(23, &[0xff018106, 0x102]);
        assert_eq!(d.irqs, 1);
        d.receive(24, &[0xff018106, 0x22]);
        assert_eq!(d.poll(24), Some((0xff018111, Some(0))));
        d.good_crc(25);
        d.receive(26, &[0xff018151]);
        assert_eq!(d.poll(26), Some((0xff018105, None)));
    }

    #[test]
    fn each_acknowledged_configuration_has_a_distinct_session() {
        let configure = || {
            let mut d = entering();
            d.receive(15, &[0xff018150, 0x82]);
            assert_eq!(d.poll(16), Some((0xff018111, Some(0x806))));
            d.good_crc(17);
            let mut text = String::new();
            d.report(&mut text);
            assert!(!text.contains("dp_session="));
            d.receive(18, &[0xff018151]);
            text.clear();
            d.report(&mut text);
            assert_ne!(d.session, 0);
            assert!(text.contains(&format!("dp_session={}\n", d.session)));
            d.session
        };
        assert_ne!(configure(), configure());
    }

    #[test]
    fn never_configure_on_wrong_role_power_low_or_bad_status() {
        for reply in [
            vec![0xff018150],
            vec![0xff018150, 1],
            vec![0xff018150, 0x86],
            vec![0xff018150, 0x42],
            vec![0xff018190],
        ] {
            let mut d = entering();
            d.receive(15, &reply);
            assert_eq!(d.poll(16), Some((0xff018105, None)));
        }
    }
}

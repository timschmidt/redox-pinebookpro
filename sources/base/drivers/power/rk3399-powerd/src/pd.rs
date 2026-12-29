//! Pinebook Pro fixed-voltage USB Power Delivery policies.

#[path = "dp_vdm.rs"]
mod dp_vdm;

const FIXED_5V: u32 = (5000 / 50) << 10;
const CURRENT: u32 = 0x3ff;
const USB_COMM: u32 = 1 << 26;
const BOARD_MAX_MA: u32 = 2500;
const SOURCE_MAX_MA: u32 = 1400;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Source(u32);

impl Source {
    pub(super) fn new(pdo: u32) -> Option<Self> {
        // Fixed 5 V, USB communications, no dual-role, peak current
        // or other supply flags. The switch has no voltage selector.
        let source = Self(pdo);
        (pdo & !CURRENT == (FIXED_5V | USB_COMM) && (10..=SOURCE_MAX_MA).contains(&source.max_ma()))
            .then_some(source)
    }

    pub(super) fn max_ma(self) -> u32 {
        (self.0 & CURRENT) * 10
    }

    fn requested_ma(self, rdo: u32) -> Option<u32> {
        let op = (rdo >> 10) & CURRENT;
        let max = rdo & CURRENT;
        let available = self.0 & CURRENT;
        // Object 1, no GiveBack or reserved/PD 3 fields. With Capability
        // Mismatch, max can describe an unmet need, never a larger grant.
        if rdo & 0xf8f0_0000 != 1 << 28
            || op == 0
            || op > max
            || op > available
            || (max > available && rdo & (1 << 26) == 0)
        {
            return None;
        }
        Some(op * 10)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Sink {
    pdo: u32,
    pub(super) operating_uw: u32,
}

impl Sink {
    /// The board describes one fixed 5 V PDO with no other supply modes.
    /// Reject unexpected limits rather than treating them as authorization
    /// to negotiate any voltage or current outside that envelope.
    pub(super) fn new(pdo: u32, operating_uw: u32) -> Option<Self> {
        let sink = Self { pdo, operating_uw };
        if pdo & !(CURRENT | USB_COMM) != FIXED_5V
            || sink.max_ma() > BOARD_MAX_MA
            || operating_uw == 0
            || operating_uw > 5000 * sink.max_ma()
        {
            return None;
        }
        Some(sink)
    }

    pub(super) fn max_ma(self) -> u32 {
        (self.pdo & CURRENT) * 10
    }
}

// USB PD 2.0 standard SOP messages. Only a fixed supply at PDO position 1
// is eligible. All units in the policy are mA, mV, microwatts and ms.
const GOOD_CRC: u16 = 1;
const ACCEPT: u16 = 3;
const REJECT: u16 = 4;
const PS_RDY: u16 = 6;
const GET_SOURCE_CAP: u16 = 7;
const GET_SINK_CAP: u16 = 8;
const DR_SWAP: u16 = 9;
const PR_SWAP: u16 = 10;
const VCONN_SWAP: u16 = 11;
const WAIT: u16 = 12;
const SOFT_RESET: u16 = 13;

const SOURCE_CAP: u16 = 1;
const REQUEST: u16 = 2;
const SINK_CAP: u16 = 4;
const VENDOR_DEFINED: u16 = 15;
const REV20: u16 = 1 << 6;
const SOURCE_DFP: u16 = (1 << 8) | (1 << 5);
const ACK_MS: u64 = 30;
const RESPONSE_MS: u64 = 30;
const TRANSITION_MS: u64 = 500;
const WAIT_MS: u64 = 100;
const FIRST_CAP_MS: u64 = 100;
const SRC_TRANSITION_MS: u64 = 35;

impl Sink {
    fn request(self, source: u32) -> Option<(u32, u32)> {
        // A variable supply, battery or APDO can have the same voltage bits.
        if source >> 30 != 0 || source & (0x3ff << 10) != FIXED_5V {
            return None;
        }
        let units = (source & CURRENT).min(self.pdo & CURRENT);
        if units == 0 {
            return None;
        }
        let ma = units * 10;
        let mut rdo = (1 << 28) | (1 << 24) | (units << 10) | units;
        if self.pdo & USB_COMM != 0 {
            rdo |= 1 << 25;
        }
        if ma * 5000 < self.operating_uw {
            rdo |= 1 << 26;
        }
        Some((rdo, ma))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Tx {
    pub(super) header: u16,
    words: [u32; 2],
}

impl Tx {
    pub(super) fn objects(&self) -> &[u32] {
        &self.words[..usize::from(self.header >> 12)]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Listening,
    Request,
    Transition,
    Ready,
    Retry,
    Rejected,
    SourceStart,
    Offer,
    Accepting,
    Preparing,
    PowerReady,
    Failed(&'static str),
}

#[derive(Clone, Copy)]
enum Role {
    Sink(Sink),
    Source(Source),
}

/// A session belongs to exactly one attachment. The controller handles
/// GoodCRC and retransmission. Advance the transmit ID only on a matching
/// acknowledgement and suppress duplicate deliveries of received packets.
pub(super) struct Session {
    role: Role,
    phase: Phase,
    tx_id: u16,
    ack_deadline: Option<u64>,
    last_rx: Option<u16>,
    deadline: u64,
    retries: u8,
    rdo: u32,
    requested_ma: u32,
    display: dp_vdm::DisplayPort,
}

impl Session {
    pub(super) fn new(sink: Sink) -> Self {
        Self::start(Role::Sink(sink))
    }

    pub(super) fn as_source(source: Source) -> Self {
        Self::start(Role::Source(source))
    }

    fn start(role: Role) -> Self {
        let (phase, deadline) = match role {
            Role::Sink(_) => (Phase::Listening, 0),
            Role::Source(_) => (Phase::SourceStart, FIRST_CAP_MS),
        };
        Self {
            role,
            phase,
            tx_id: 0,
            ack_deadline: None,
            last_rx: None,
            deadline,
            retries: 0,
            rdo: 0,
            requested_ma: 0,
            display: dp_vdm::DisplayPort::default(),
        }
    }

    pub(super) fn state(&self) -> &'static str {
        match self.phase {
            Phase::Listening => "waiting_for_capabilities",
            Phase::Request => "request",
            Phase::Transition => "waiting_for_power",
            Phase::Ready => "contract",
            Phase::Retry => "retry",
            Phase::Rejected => "rejected",
            Phase::SourceStart => "source_start",
            Phase::Offer => "waiting_for_request",
            Phase::Accepting => "accepting",
            Phase::Preparing => "preparing_supply",
            Phase::PowerReady => "power_ready",
            Phase::Failed(reason) => reason,
        }
    }

    pub(super) fn contract_ma(&self) -> Option<u32> {
        (self.phase == Phase::Ready).then_some(self.requested_ma)
    }

    pub(super) fn display_request(&mut self, request: super::DisplayRequest) -> bool {
        if !matches!(self.role, Role::Source(_))
            || self.phase != Phase::Ready
            || self.ack_deadline.is_some()
        {
            return false;
        }
        match request {
            super::DisplayRequest::Discover => self.display.discover(),
            super::DisplayRequest::Enter => self.display.enter(),
            super::DisplayRequest::Exit => self.display.exit(),
        }
    }

    pub(super) fn connected_session(&self) -> Option<u64> {
        if self.phase != Phase::Ready {
            return None;
        }
        self.display.connected_session()
    }

    pub(super) fn display_active(&self) -> bool {
        self.display.active()
    }

    pub(super) fn report_display(&self, text: &mut String) {
        if self.phase == Phase::Ready {
            self.display.report(text);
        }
    }

    pub(super) fn failed(&self) -> bool {
        matches!(self.phase, Phase::Failed(_))
    }

    pub(super) fn fail(&mut self, reason: &'static str) {
        self.phase = Phase::Failed(reason);
        self.ack_deadline = None;
    }

    fn send(&mut self, now: u64, kind: u16, object: Option<u32>) -> Option<Tx> {
        self.send_objects(now, kind, object.as_slice())
    }

    fn send_objects(&mut self, now: u64, kind: u16, objects: &[u32]) -> Option<Tx> {
        debug_assert!(self.ack_deadline.is_none());
        self.ack_deadline = Some(now + ACK_MS);
        let count = objects.len() as u16;
        let mut words = [0; 2];
        words[..objects.len()].copy_from_slice(objects);
        Some(Tx {
            header: kind | REV20 | self.roles() | (self.tx_id << 9) | (count << 12),
            words,
        })
    }

    fn roles(&self) -> u16 {
        match self.role {
            Role::Sink(_) => 0,
            Role::Source(_) => SOURCE_DFP,
        }
    }

    fn request(&mut self, now: u64) -> Option<Tx> {
        self.phase = Phase::Request;
        self.send(now, REQUEST, Some(self.rdo))
    }

    pub(super) fn receive(&mut self, now: u64, header: u16, data: &[u32]) -> Option<Tx> {
        if self.failed()
            || header & 0x8000 != 0
            || (header >> 12) as usize != data.len()
            || header & SOURCE_DFP != (SOURCE_DFP ^ self.roles())
            || !matches!((header >> 6) & 3, 1 | 2)
        {
            return None;
        }
        let id = (header >> 9) & 7;
        let kind = header & 31;
        if data.is_empty() && kind == GOOD_CRC {
            if self.ack_deadline.is_some() && id == self.tx_id {
                self.tx_id = (self.tx_id + 1) & 7;
                self.ack_deadline = None;
                match self.phase {
                    Phase::Request | Phase::Offer => self.deadline = now + RESPONSE_MS,
                    Phase::Accepting => {
                        self.phase = Phase::Preparing;
                        self.deadline = now + SRC_TRANSITION_MS;
                    }
                    Phase::PowerReady => self.phase = Phase::Ready,
                    Phase::Ready => self.display.good_crc(now),
                    _ => {}
                }
            }
            return None;
        }
        if data.is_empty() && kind == SOFT_RESET {
            // A soft reset need not return the partner's mux to USB.
            // Disarm this one-shot source if the mode is ambiguous.
            if self.display.active() {
                self.fail("dp_reset");
                return None;
            }
            *self = Self::start(self.role);
            self.deadline = now;
            return self.send(now, ACCEPT, None);
        }
        if self.last_rx == Some(id) || self.ack_deadline.is_some() {
            return None;
        }
        self.last_rx = Some(id);
        let sink = match self.role {
            Role::Source(source) => return self.source_receive(source, now, kind, data),
            Role::Sink(sink) => sink,
        };
        if !data.is_empty() {
            if kind != SOURCE_CAP {
                return None;
            }
            let Some((rdo, ma)) = sink.request(data[0]) else {
                self.fail("unsupported_capabilities");
                return None;
            };
            self.rdo = rdo;
            self.requested_ma = ma;
            self.retries = 0;
            return self.request(now);
        }
        match kind {
            ACCEPT if self.phase == Phase::Request => {
                self.phase = Phase::Transition;
                self.deadline = now + TRANSITION_MS;
            }
            PS_RDY if self.phase == Phase::Transition => self.phase = Phase::Ready,
            WAIT if self.phase == Phase::Request && self.retries < 2 => {
                self.phase = Phase::Retry;
                self.deadline = now + WAIT_MS;
            }
            REJECT | WAIT if self.phase == Phase::Request => self.phase = Phase::Rejected,
            GET_SINK_CAP => return self.send(now, SINK_CAP, Some(sink.pdo)),
            DR_SWAP | PR_SWAP | VCONN_SWAP | GET_SOURCE_CAP => {
                return self.send(now, REJECT, None);
            }
            _ => {}
        }
        None
    }

    fn source_receive(&mut self, source: Source, now: u64, kind: u16, data: &[u32]) -> Option<Tx> {
        if !matches!(self.phase, Phase::Offer | Phase::Rejected | Phase::Ready) {
            return None;
        }
        match (kind, data) {
            (REQUEST, [rdo, ..]) => {
                if self.display.active() {
                    return self.send(now, REJECT, None);
                }
                if let (1, Some(ma)) = (data.len(), source.requested_ma(*rdo)) {
                    self.display = dp_vdm::DisplayPort::default();
                    self.requested_ma = ma;
                    self.phase = Phase::Accepting;
                    return self.send(now, ACCEPT, None);
                }
                if self.phase != Phase::Ready {
                    self.phase = Phase::Rejected;
                }
                self.send(now, REJECT, None)
            }
            (VENDOR_DEFINED, [_, ..]) if self.phase == Phase::Ready => {
                self.display.receive(now, data);
                None
            }
            (GET_SOURCE_CAP, []) => self.send(now, SOURCE_CAP, Some(source.0)),
            (GET_SINK_CAP | DR_SWAP | PR_SWAP | VCONN_SWAP, []) => self.send(now, REJECT, None),
            _ => None,
        }
    }

    /// Service queued packets before checking timeouts, including a
    /// GoodCRC and Accept already waiting in the same receive FIFO.
    pub(super) fn poll(&mut self, now: u64) -> Option<Tx> {
        if let Some(deadline) = self.ack_deadline {
            if now >= deadline {
                self.fail("no_goodcrc");
            }
        } else if now >= self.deadline {
            match self.phase {
                Phase::Retry => {
                    self.retries += 1;
                    return self.request(now);
                }
                Phase::Request => self.fail("no_response"),
                Phase::Transition => self.fail("no_ps_rdy"),
                Phase::SourceStart => {
                    if let Role::Source(source) = self.role {
                        self.phase = Phase::Offer;
                        return self.send(now, SOURCE_CAP, Some(source.0));
                    }
                }
                Phase::Offer => self.fail("no_request"),
                Phase::Preparing => {
                    self.phase = Phase::PowerReady;
                    return self.send(now, PS_RDY, None);
                }
                _ => {}
            }
        }
        if self.phase == Phase::Ready && self.ack_deadline.is_none() {
            if let Some((header, payload)) = self.display.poll(now) {
                return match payload {
                    Some(vdo) => self.send_objects(now, VENDOR_DEFINED, &[header, vdo]),
                    None => self.send(now, VENDOR_DEFINED, Some(header)),
                };
            }
            if self.display.exit_failed() {
                self.fail("dp_exit_failed");
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OUT: u32 = FIXED_5V | USB_COMM | 140;
    const RDO: u32 = (1 << 28) | (3 << 24) | (100 << 10) | 140;

    fn source_session() -> Session {
        let mut pd = Session::as_source(Source::new(OUT).unwrap());
        assert_eq!(pd.poll(99), None);
        assert_eq!(
            pd.poll(100),
            Some(Tx {
                header: 0x1161,
                words: [OUT, 0]
            })
        );
        // No Request before the offer has been acknowledged.
        assert_eq!(pd.receive(101, 0x1042, &[RDO]), None);
        pd.receive(102, 0x41, &[]);
        pd
    }

    #[test]
    fn source_never_increases_voltage_or_grants_an_excessive_current() {
        for pdo in [
            OUT + 1,
            OUT - 140,
            OUT | (1 << 30),
            OUT | (1 << 29),
            OUT ^ USB_COMM,
            OUT + (80 << 10),
        ] {
            assert_eq!(Source::new(pdo), None);
        }
        let source = Source::new(OUT).unwrap();
        assert_eq!(source.max_ma(), 1400);
        assert_eq!(source.requested_ma(RDO), Some(1000));
        assert_eq!(source.requested_ma((RDO + 1) | (1 << 26)), Some(1000));
        for rdo in [
            RDO + 1,
            RDO - 41,
            RDO - (100 << 10),
            RDO | (1 << 27),
            RDO | (1 << 20),
            RDO ^ (1 << 28),
            RDO + (1 << 28),
            RDO | (1 << 31),
            (RDO + (41 << 10) + 1) | (1 << 26),
        ] {
            let mut pd = source_session();
            assert_eq!(pd.receive(103, 0x1042, &[rdo]).unwrap().header, 0x364);
            assert_eq!(pd.contract_ma(), None);
            assert_eq!(pd.state(), "rejected");
        }
        let mut pd = source_session();
        assert_eq!(pd.receive(103, 0x2042, &[RDO, RDO]).unwrap().header, 0x364);
    }

    #[test]
    fn source_waits_for_each_ack_and_the_supply_transition() {
        let mut pd = source_session();
        for bad in [0x1162, 0x9042, 0x1002, 0x1e43] {
            assert_eq!(pd.receive(103, bad, &[RDO]), None);
        }
        assert_eq!(pd.receive(103, 0x1042, &[RDO]).unwrap().header, 0x363);
        pd.receive(104, 0x41, &[]); // stale
        assert_eq!(pd.state(), "accepting");
        pd.receive(105, 0x241, &[]);
        assert_eq!(pd.receive(106, 0x1042, &[RDO]), None);
        assert_eq!(pd.poll(139), None);
        assert_eq!(pd.poll(140).unwrap().header, 0x566);
        assert_eq!(pd.contract_ma(), None);
        pd.receive(141, 0x441, &[]);
        assert_eq!(pd.contract_ma(), Some(1000));
        assert_eq!(pd.receive(142, 0x1042, &[RDO]), None);
        assert_eq!(pd.receive(143, 0x1242, &[RDO + 1]).unwrap().header, 0x764);
        pd.receive(144, 0x641, &[]);
        assert_eq!(pd.contract_ma(), Some(1000));
        assert_eq!(pd.receive(145, 0x447, &[]).unwrap().objects(), &[OUT]);
        pd.receive(146, 0x841, &[]);
        for (n, kind) in [GET_SINK_CAP, DR_SWAP, PR_SWAP, VCONN_SWAP]
            .into_iter()
            .enumerate()
        {
            let request = REV20 | ((3 + n as u16) << 9) | kind;
            let id = ((5 + n as u16) & 7) << 9;
            assert_eq!(pd.receive(147, request, &[]).unwrap().header, 0x164 | id);
            pd.receive(148, id | 0x41, &[]);
            assert_eq!(pd.contract_ma(), Some(1000));
        }
        assert_eq!(pd.receive(149, 0x4d, &[]).unwrap().header, 0x163);
        assert_eq!(pd.contract_ma(), None);
        pd.receive(150, 0x41, &[]);
        assert_eq!(pd.poll(150).unwrap().header, 0x1361);
    }

    #[test]
    fn source_times_out_missing_requests_and_acks() {
        let mut pd = source_session();
        assert_eq!(pd.poll(132), None);
        assert_eq!(pd.state(), "no_request");
        assert_eq!(pd.receive(133, 0x1042, &[RDO]), None);
        for ack_accept in [false, true] {
            let mut pd = source_session();
            pd.receive(103, 0x1042, &[RDO]);
            if ack_accept {
                pd.receive(104, 0x241, &[]);
                assert_eq!(pd.poll(140).unwrap().header, 0x566);
            }
            assert_eq!(pd.poll(170), None);
            assert_eq!(pd.state(), "no_goodcrc");
            assert_eq!(pd.contract_ma(), None);
        }
    }

    const BOARD: u32 = FIXED_5V | USB_COMM | 250;
    fn session() -> Session {
        Session::new(Sink::new(BOARD, 1_000_000).unwrap())
    }

    fn control(id: u16, kind: u16) -> u16 {
        SOURCE_DFP | REV20 | id << 9 | kind
    }

    fn offer(id: u16) -> u16 {
        control(id, SOURCE_CAP) | 1 << 12
    }

    #[test]
    fn only_the_first_fixed_5v_supply_can_be_requested() {
        for (units, ma, flags) in [(300, 2500, 0x13), (50, 500, 0x13), (10, 100, 0x17)] {
            let mut pd = session();
            let hdr = (offer(0) & !REV20) | (2 << 6) | (3 << 12); // PD 3.0
            let tx = pd
                .receive(0, hdr, &[FIXED_5V | units, (180 << 10) | 300, 0xc0000000])
                .unwrap();
            assert_eq!(tx.header, 0x1042); // one RDO, PD 2.0, sink, UFP, ID 0
            assert_eq!(tx.objects(), &[flags << 24 | (ma / 10) << 10 | (ma / 10)]);
            assert_eq!(pd.contract_ma(), None);
            pd.receive(1, control(0, GOOD_CRC), &[]);
            pd.receive(2, control(1, ACCEPT), &[]);
            assert_eq!(pd.contract_ma(), None);
            pd.receive(9, control(2, PS_RDY), &[]);
            assert_eq!(pd.contract_ma(), Some(ma));
            pd.fail("detached");
            assert_eq!(pd.contract_ma(), None);
        }
        for bad in [
            (180 << 10) | 250,
            FIXED_5V,
            BOARD | (1 << 30),
            BOARD | (2 << 30),
            BOARD | (3 << 30),
        ] {
            let mut pd = session();
            assert_eq!(pd.receive(0, offer(0) + (1 << 12), &[bad, BOARD]), None);
            assert_eq!(pd.state(), "unsupported_capabilities");
            assert_eq!(pd.receive(1, offer(1), &[BOARD]), None);
        }
    }

    #[test]
    fn require_source_role_exact_length_and_ordered_replies() {
        let mut pd = session();
        for bad in [
            offer(0) | 0x8000,
            offer(0) | 0x2000,
            offer(0) & !SOURCE_DFP,
            offer(0) & !REV20,
            offer(0) | (3 << 6),
        ] {
            assert_eq!(pd.receive(0, bad, &[BOARD]), None);
        }
        assert_eq!(pd.state(), "waiting_for_capabilities");
        assert!(pd.receive(0, offer(0), &[BOARD]).is_some());
        pd.receive(1, control(1, GOOD_CRC), &[]); // unrelated acknowledgement
        pd.receive(1, control(1, ACCEPT), &[]);
        assert_eq!(pd.state(), "request");
        pd.receive(2, control(0, GOOD_CRC), &[]);
        assert_eq!(pd.receive(2, offer(0), &[BOARD]), None);
        pd.receive(3, control(1, PS_RDY), &[]);
        assert_eq!(pd.contract_ma(), None);
        pd.receive(4, control(2, ACCEPT), &[]);
        pd.receive(5, control(2, PS_RDY), &[]); // duplicate message ID
        assert_eq!(pd.contract_ma(), None);
        pd.receive(6, control(3, PS_RDY), &[]);
        assert_eq!(pd.contract_ma(), Some(2500));
        pd.receive(7, control(4, SOFT_RESET), &[]);
        assert_eq!(pd.contract_ma(), None);
    }

    #[test]
    fn missing_replies_do_not_create_a_contract() {
        for (step, reason, deadline) in [
            (0, "no_goodcrc", ACK_MS),
            (1, "no_response", 1 + RESPONSE_MS),
            (2, "no_ps_rdy", 2 + TRANSITION_MS),
        ] {
            let mut pd = session();
            pd.receive(0, offer(0), &[BOARD]);
            if step > 0 {
                pd.receive(1, control(0, GOOD_CRC), &[]);
            }
            if step > 1 {
                pd.receive(2, control(1, ACCEPT), &[]);
            }
            pd.poll(deadline - 1);
            assert!(!pd.failed());
            assert_eq!(pd.poll(deadline), None);
            assert_eq!(pd.state(), reason);
            pd.receive(deadline + 1, control(2, PS_RDY), &[]);
            assert_eq!(pd.contract_ma(), None);
        }
    }

    #[test]
    fn wait_retries_are_delayed_and_bounded() {
        let mut pd = session();
        let first = pd.receive(0, offer(0), &[BOARD]).unwrap();
        let mut now = 0;
        for id in 0..3 {
            pd.receive(now, control(id, GOOD_CRC), &[]);
            pd.receive(now, control(id + 1, WAIT), &[]);
            now += WAIT_MS;
            assert_eq!(pd.poll(now - 1), None);
            if id == 2 {
                assert_eq!(pd.poll(now), None);
                assert_eq!(pd.state(), "rejected");
                break;
            }
            let retry = pd.poll(now).unwrap();
            assert_eq!(retry.header, first.header + ((id + 1) << 9));
            assert_eq!(retry.objects(), first.objects());
        }
        assert_eq!(pd.receive(now, offer(4), &[BOARD]).unwrap().header, 0x1642);
        pd.receive(now, control(3, GOOD_CRC), &[]);
        pd.receive(now, control(5, REJECT), &[]);
        assert_eq!(pd.poll(now + 1000), None);
        assert_eq!(pd.state(), "rejected");
    }

    #[test]
    fn reply_ids_wrap_and_reset_without_ever_offering_source_power() {
        let mut pd = session();
        for n in 0..10 {
            let id = n & 7;
            let kind = [GET_SINK_CAP, PR_SWAP, DR_SWAP, VCONN_SWAP, GET_SOURCE_CAP][n as usize % 5];
            let reply = pd.receive(0, control(id, kind), &[]).unwrap();
            let (hdr, obj) = if kind == GET_SINK_CAP {
                (0x1044, Some(BOARD))
            } else {
                (0x0044, None)
            };
            assert_eq!(reply.header, hdr | id << 9);
            assert_eq!(reply.objects(), obj.as_slice());
            pd.receive(1, control(id, GOOD_CRC), &[]);
        }
        let reset = pd.receive(2, control(0, SOFT_RESET), &[]).unwrap();
        assert_eq!(
            reset,
            Tx {
                header: 0x43,
                words: [0; 2]
            }
        );
        pd.receive(3, control(0, GOOD_CRC), &[]);
        let next = pd.receive(4, offer(0), &[BOARD]).unwrap();
        assert_eq!(next.header, 0x1242);
    }

    #[test]
    fn pinebook_sink_limits() {
        let pdo = FIXED_5V | USB_COMM | 250;
        let sink = Sink::new(pdo, 1_000_000).unwrap();
        assert_eq!(sink.max_ma(), 2500);
        assert_eq!(Sink::new(FIXED_5V | 50, 2_500_000).unwrap().max_ma(), 500);
        for bad in [pdo | (1 << 30), FIXED_5V, FIXED_5V | 251, (180 << 10) | 200] {
            assert_eq!(Sink::new(bad, 1_000_000), None);
        }
        assert_eq!(Sink::new(pdo, 0), None);
        assert_eq!(Sink::new(pdo, 12_500_001), None);
    }
}

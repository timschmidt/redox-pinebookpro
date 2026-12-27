use std::future::Future;
use std::io::prelude::*;
use std::os::unix::io::AsRawFd;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task;

use common::io::Io as _;
use crossbeam_channel::{Receiver, Sender};
use event::RawEventQueue;
use log::{debug, error, info, trace, warn};
use pcid_interface::irq_helpers::InterruptVector;

use super::event::EventRing;
use super::ring::Ring;
use super::trb::{Trb, TrbCompletionCode, TrbType};
use crate::xhci::device::enumerator::DeviceEnumerationRequest;
use crate::xhci::doorbell::Doorbell;
use crate::xhci::{EndpNum, PortId, Xhci};

/// Short-term states (as in, they are removed when the waker is consumed, but probably pushed back
/// by the future unless it completed).
#[derive(Debug)]
pub struct State {
    waker: task::Waker,
    kind: StateKind,
    message: Arc<Mutex<Option<NextEventTrb>>>,
    is_isoch_or_vf: bool,
}

impl State {
    fn finish(self, message: Option<NextEventTrb>) {
        *self.message.lock().unwrap() = message;
        trace!("Waking up future with waker: {:?}", self.waker);
        self.waker.wake();
    }
}

#[derive(Debug)]
pub struct NextEventTrb {
    pub event_trb: Trb,
    pub src_trb: Option<Trb>,
}

// TODO: Perhaps all of the transfer rings used by the xHC should be stored linearly, and then
// indexed using this struct instead.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct RingId {
    pub port: PortId,
    pub endpoint_num: EndpNum,
    pub stream_id: u16,
}
impl RingId {
    pub const fn default_control_pipe(port: PortId) -> Self {
        Self {
            port,
            endpoint_num: EndpNum::new(0),
            stream_id: 0,
        }
    }
}

/// The state specific to a TRB-type. Since some of the event TDs may asynchronously appear, for
/// example the Command Completion Event and the Transfer Event TDs, they have to be
/// distinguishable. Luckily, the xHC also gives us the actual (physical) pointer to the source
/// TRB, from the command ring, unless the event TD has one the completion codes Ring Underrun,
/// Ring Overrun, or VF Event Ring Full Error. When these errors are encountered, it simply
/// indicates that the commands causing the errors continue to be pending, and thus no information
/// is lost.
#[derive(Clone, Copy, Debug)]
pub enum StateKind {
    CommandCompletion {
        phys_ptr: u64,
    },
    Transfer {
        first_phys_ptr: u64,
        last_phys_ptr: u64,
        ring_id: RingId,
    },
    Other(TrbType),
}

impl StateKind {
    pub fn trb_type(&self) -> TrbType {
        match self {
            &Self::CommandCompletion { .. } => TrbType::CommandCompletion,
            &Self::Transfer { .. } => TrbType::Transfer,
            &Self::Other(ty) => ty,
        }
    }
}

pub struct IrqReactor<const N: usize> {
    hci: Arc<Xhci<N>>,
    irq_file: Option<InterruptVector>,
    irq_receiver: Receiver<NewPendingTrb>,
    device_enumerator_sender: Sender<DeviceEnumerationRequest>,
    states: Vec<State>,
    // TODO: Since the IRQ reactor is the only part of this driver that gets event TRBs, perhaps
    // the event ring should be owned here?
}

pub type NewPendingTrb = State;

const IRQ_EVENT: usize = 0;
const KICK_EVENT: usize = 1;
/// How often (ms) the event ring is checked without an interrupt while
/// transfers are outstanding.
const SAFETY_NET_MS: usize = 50;

/// Set while the reactor waits with nothing outstanding, and so without its
/// safety net: a request registered then must wake it (see `kick_reactor`).
static REACTOR_IDLE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static KICK: std::sync::OnceLock<std::io::PipeWriter> = std::sync::OnceLock::new();

/// Wakes the reactor if it waits without a timeout. Otherwise a transfer
/// submitted then would depend on its interrupt alone, and one missed
/// interrupt stalled the controller for good (a USB Ethernet adapter under
/// TCP traffic: every transfer waited, the reactor slept).
fn kick_reactor() {
    if REACTOR_IDLE.swap(false, std::sync::atomic::Ordering::SeqCst) {
        if let Some(kick) = KICK.get() {
            let _ = (&*kick).write(&[0]);
        }
    }
}

/// An event queue whose wait can time out. (`RawEventQueue` cannot: the
/// kernel takes the timeout as an event written to the queue.)
struct EventQueue(std::fs::File);

impl EventQueue {
    fn new() -> std::io::Result<Self> {
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .open("/scheme/event")
            .map(Self)
    }
    fn write(&self, event: &syscall::Event) -> std::io::Result<()> {
        (&self.0).write_all(event)
    }
    fn subscribe(&self, fd: usize, data: usize) -> std::io::Result<()> {
        self.write(&syscall::Event { id: fd, flags: syscall::EVENT_READ, data })
    }
    /// The next event, or `None` after `timeout_ms`.
    fn next(&self, timeout_ms: Option<usize>) -> std::io::Result<Option<syscall::Event>> {
        if let Some(ms) = timeout_ms {
            self.write(&syscall::Event {
                id: syscall::EVENT_TIMEOUT_ID,
                flags: syscall::EVENT_READ,
                data: ms,
            })?;
        }
        let mut event = syscall::Event::default();
        (&self.0).read_exact(&mut event)?;
        Ok((event.id != syscall::EVENT_TIMEOUT_ID).then_some(event))
    }
}

enum EventProcessResult {
    NoEvent,
    EventRingFull,
    RegularEvent,
}

impl<const N: usize> IrqReactor<N> {
    pub fn new(hci: Arc<Xhci<N>>, irq_file: Option<InterruptVector>) -> Self {
        let device_enumerator_sender = hci.device_enumerator_sender.clone();
        let irq_receiver = hci.irq_reactor_receiver.clone();

        Self {
            hci,
            irq_file,
            irq_receiver,
            device_enumerator_sender,
            states: Vec::new(),
        }
    }
    /// Wait before polling the event ring again (IRQ-less polling).
    ///
    /// A sleep lasts at least one scheduler tick, which adds tens of
    /// milliseconds to every transfer. While transfers are outstanding, or
    /// shortly after the last event, only yield the CPU instead.
    fn pause(&self, last_activity: std::time::Instant) {
        const BUSY_WINDOW: std::time::Duration = std::time::Duration::from_millis(100);
        if !self.states.is_empty()
            || !self.irq_receiver.is_empty()
            || last_activity.elapsed() < BUSY_WINDOW
        {
            std::thread::yield_now();
        } else {
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }
    fn run_polling(mut self) -> ! {
        debug!("Running IRQ reactor in polling mode.");
        let hci_clone = Arc::clone(&self.hci);

        let mut event_trb_index = {
            hci_clone
                .primary_event_ring
                .lock()
                .unwrap()
                .ring
                .next_index()
        };

        let mut last_activity = std::time::Instant::now();

        'trb_loop: loop {
            self.pause(last_activity);

            let mut event_ring = hci_clone.primary_event_ring.lock().unwrap();

            loop {
                match self.process_one_event(&mut event_ring, &mut event_trb_index) {
                    EventProcessResult::NoEvent | EventProcessResult::EventRingFull => {
                        continue 'trb_loop
                    }
                    EventProcessResult::RegularEvent => {
                        last_activity = std::time::Instant::now();
                    }
                }
            }
        }
    }

    /// Sets IMAN.IE. IMAN.IP is write-1-to-clear, so it is written as 0: a
    /// read-modify-write would clear an interrupt that became pending.
    fn set_interrupt_enable(&mut self, enabled: bool) {
        const IMAN_IP: u32 = 1 << 0;
        const IMAN_IE: u32 = 1 << 1;
        let mut run = self.hci.run.lock().unwrap();
        let iman = run.ints[0].iman.read() & !IMAN_IP;
        if (iman & IMAN_IE != 0) == enabled {
            warn!("interrupter 0 already {}", if enabled { "enabled" } else { "disabled" });
        }
        let iman = if enabled { iman | IMAN_IE } else { iman & !IMAN_IE };
        run.ints[0].iman.write(iman);
    }

    fn mask_interrupts(&mut self) {
        trace!("Masking interrupts!");
        self.set_interrupt_enable(false);
    }

    fn unmask_interrupts(&mut self) {
        trace!("unmasking interrupts!");
        self.set_interrupt_enable(true);
    }

    fn run_with_irq_file(mut self) -> ! {
        debug!("Running IRQ reactor with IRQ file and event queue");

        let hci_clone = Arc::clone(&self.hci);
        let event_queue =
            EventQueue::new().expect("xhcid irq_reactor: failed to create IRQ event queue");
        let irq_fd = self.irq_file.as_ref().unwrap().irq_handle().as_raw_fd();
        event_queue
            .subscribe(irq_fd as usize, IRQ_EVENT)
            .expect("xhcid irq_reactor: failed to subscribe to the IRQ");

        // A missed interrupt would stall every transfer, so while transfers
        // are outstanding the wait for one times out and the event ring is
        // checked anyway. Requests registered while the reactor waits without
        // a timeout wake it through this pipe.
        let (mut kick_rx, kick_tx) =
            std::io::pipe().expect("xhcid irq_reactor: failed to create a pipe");
        let _ = syscall::fcntl(kick_rx.as_raw_fd() as usize, syscall::F_SETFL, syscall::O_NONBLOCK);
        let _ = KICK.set(kick_tx);
        event_queue
            .subscribe(kick_rx.as_raw_fd() as usize, KICK_EVENT)
            .expect("xhcid irq_reactor: failed to subscribe to the wake pipe");
        let mut missed = 0usize;

        trace!("IRQ Reactor has created its event queue.");
        let mut event_trb_index = {
            hci_clone
                .primary_event_ring
                .lock()
                .unwrap()
                .ring
                .next_index()
        };

        trace!("IRQ reactor has grabbed the next index in the event ring.");
        'trb_loop: loop {
            let mut waiting = !self.states.is_empty() || !self.irq_receiver.is_empty();
            if !waiting {
                REACTOR_IDLE.store(true, std::sync::atomic::Ordering::SeqCst);
                // A request sent before the flag was set did not kick.
                if !self.irq_receiver.is_empty() {
                    REACTOR_IDLE.store(false, std::sync::atomic::Ordering::SeqCst);
                    waiting = true;
                }
            }
            let event = event_queue
                .next(waiting.then_some(SAFETY_NET_MS))
                .expect("xhcid irq_reactor: failed to read the event queue");
            REACTOR_IDLE.store(false, std::sync::atomic::Ordering::SeqCst);
            if event.as_ref().is_some_and(|event| event.data == KICK_EVENT) {
                let mut drain = [0u8; 64];
                let _ = kick_rx.read(&mut drain);
                continue 'trb_loop;
            }
            trace!("IRQ event queue notified");

            if event.is_none() {
                // An interrupt may be pending that the reactor has not taken
                // yet: take it as the interrupt path does (clear IMAN.IP,
                // acknowledge the line) before handling its events here.
                let mut irq_token = [0u8; 8];
                let irq_pending = self
                    .irq_file
                    .as_mut()
                    .unwrap()
                    .irq_handle()
                    .read(&mut irq_token)
                    .unwrap_or(0)
                    == irq_token.len();
                // Clears IMAN.IP, so the controller can interrupt again.
                let ip_was_set = self.hci.received_irq();
                if irq_pending {
                    let _ = self.irq_file.as_mut().unwrap().irq_handle().write(&irq_token);
                }
                let mut event_ring = hci_clone.primary_event_ring.lock().unwrap();
                let mut found = 0;
                loop {
                    match self.process_one_event(&mut event_ring, &mut event_trb_index) {
                        EventProcessResult::NoEvent => break,
                        EventProcessResult::EventRingFull => {}
                        EventProcessResult::RegularEvent => found += 1,
                    }
                }
                if found > 0 {
                    self.hci.event_handler_finished();
                }
                drop(event_ring);
                if found > 0 {
                    missed += 1;
                    if missed.is_power_of_two() {
                        debug!(
                            "missed interrupt #{missed}: found {found} event(s) on the timer, IMAN.IP {}, unacknowledged IRQ {}",
                            u8::from(ip_was_set),
                            if irq_pending { "yes" } else { "no" },
                        );
                    }
                }
                continue 'trb_loop;
            }
            let mut buffer = [0u8; 8];

            let n = self
                .irq_file
                .as_mut()
                .unwrap()
                .irq_handle()
                .read(&mut buffer)
                .expect("Failed to read from irq scheme");

            if !self.hci.received_irq() {
                // continue only when an IRQ to this device was received
                trace!("no interrupt pending");
                if n == buffer.len() {
                    // Unmask the (shared) line again.
                    let _ = self.irq_file.as_mut().unwrap().irq_handle().write(&buffer);
                }
                continue 'trb_loop;
            }

            self.mask_interrupts();

            trace!("IRQ reactor received an IRQ");

            let _ = self.irq_file.as_mut().unwrap().irq_handle().write(&buffer);

            // TODO: More event rings, probably even with different IRQs.

            let mut event_ring = hci_clone.primary_event_ring.lock().unwrap();

            let mut count = 0;

            loop {
                trace!("count: {}", count);

                match self.process_one_event(&mut event_ring, &mut event_trb_index) {
                    EventProcessResult::NoEvent => {
                        if count == 0 {
                            // Events that arrive while interrupts are masked
                            // are handled before unmasking, but still raise
                            // an interrupt afterwards.
                            trace!("xhci: Received interrupt, but no event was found in the event ring. Ignoring interrupt.")
                        }
                        self.unmask_interrupts();

                        // Process any events received between the NoEvent and unmasking interrupts
                        loop {
                            match self.process_one_event(&mut event_ring, &mut event_trb_index) {
                                EventProcessResult::NoEvent => break,
                                EventProcessResult::EventRingFull
                                | EventProcessResult::RegularEvent => {}
                            }
                        }
                        self.hci.event_handler_finished();

                        continue 'trb_loop;
                    }
                    EventProcessResult::EventRingFull => {
                        // FIXME can this use the RegularEvent path?
                        if self.hci.interrupt_is_pending(0) {
                            warn!("After incrementing the dequeue pointer, the interrupt bit is still pending.")
                        } else {
                            debug!("The interrupt bit is no longer pending.");
                        }
                        self.unmask_interrupts();
                        continue 'trb_loop;
                    }
                    EventProcessResult::RegularEvent => {
                        count += 1;
                    }
                }
            }
        }
    }

    fn process_one_event(
        &mut self,
        event_ring: &mut EventRing,
        event_trb_index: &mut usize,
    ) -> EventProcessResult {
        let event_trb = &mut event_ring.ring.trbs[*event_trb_index];

        if event_trb.completion_code() == TrbCompletionCode::Invalid as u8 {
            //hci_clone.event_handler_finished();
            return EventProcessResult::NoEvent;
        }

        trace!(
            "Found event TRB at index {} with type {} and cycle bit {}: {:?}",
            event_trb_index,
            event_trb.trb_type(),
            u8::from(event_trb.cycle()),
            event_trb
        );

        if self.check_event_ring_full(event_trb.clone()) {
            info!("Had to resize event TRB, retrying...");
            //hci_clone.event_handler_finished();
            return EventProcessResult::EventRingFull;
        }

        trace!("Handling requests");
        self.handle_requests();
        trace!("Requests handled");

        match event_trb.trb_type() {
            _ if event_trb.trb_type() == TrbType::PortStatusChange as u8 => {
                trace!("Received a port status change!");
                self.handle_port_status_change(event_trb.clone())
            } //TODO Handle the other unprompted events
            _ => {
                trace!("Received a non-status trb");
                self.acknowledge(event_trb.clone());
            }
        }

        event_trb.reserved(false);

        self.update_erdp(&*event_ring);

        *event_trb_index = event_ring.ring.next_index();

        EventProcessResult::RegularEvent
    }

    /// Handles device attach/detach events as indicated by a PortStatusChange
    fn handle_port_status_change(&mut self, trb: Trb) {
        if let Some(root_hub_port_num) = trb.port_status_change_port_id() {
            let port_id = PortId {
                root_hub_port_num,
                route_string: 0,
            };
            trace!("Received Port Status Change Request on port {}", port_id);
            let connect_change = self
                .hci
                .ports
                .lock()
                .unwrap()
                .get(port_id.root_hub_port_index())
                .is_some_and(|port| port.flags().contains(crate::xhci::port::PortFlags::CSC));
            self.device_enumerator_sender
                .send(DeviceEnumerationRequest { port_id, connect_change })
                .unwrap_or_else(|_| {
                    panic!(
                        "Failed to transmit device numeration request on port {}",
                        port_id
                    )
                });
            {
                let mut ports = self.hci.ports.lock().unwrap();
                let root_port_index = port_id.root_hub_port_index();
                if root_port_index >= ports.len() {
                    warn!(
                        "Received out of bounds transmit device numeration request on root index {} at port {} [port len was: {}]",
                        root_port_index, port_id, ports.len()
                    );
                    return;
                }

                // Acknowledge every event change bit: the controller only
                // reports a port again when one of them goes from 0 to 1.
                let port = &mut ports[root_port_index];
                port.clear_changes(crate::xhci::port::Port::EVENT_CHANGES);
            }
        } else {
            warn!(
                "Received a TRB of type {}, which was unexpected",
                trb.trb_type()
            )
        }
    }

    fn update_erdp(&self, event_ring: &EventRing) {
        let dequeue_pointer_and_dcs = event_ring.erdp();
        let dequeue_pointer = dequeue_pointer_and_dcs & 0xFFFF_FFFF_FFFF_FFFE;
        assert_eq!(
            dequeue_pointer & 0xFFFF_FFFF_FFFF_FFF0,
            dequeue_pointer,
            "unaligned ERDP received from primary event ring"
        );

        trace!("Updated ERDP to {:#0x}", dequeue_pointer);

        // Event Handler Busy (bit 3) is cleared once the batch is done
        // (`event_handler_finished`), as Linux does. Clearing it with every
        // event, while the controller kept adding events, made it skip most
        // interrupts under steady traffic: a USB Ethernet adapter ran on the
        // 50 ms safety net at 5 Mbit/s, and at 18 Mbit/s with this order.
        let mut run = self.hci.run.lock().unwrap();
        run.ints[0].erdp_high.write((dequeue_pointer >> 32) as u32);
        run.ints[0].erdp_low.write(dequeue_pointer as u32);
    }
    fn handle_requests(&mut self) {
        self.states.extend(
            self.irq_receiver
                .try_iter()
                .inspect(|req| trace!("Received request: {:X?}", req)),
        );
    }
    fn acknowledge(&mut self, trb: Trb) {
        //TODO: handle TRBs without an attached state

        trace!("ACK TRB {:X?}", trb);

        let mut index = 0;
        while index < self.states.len() {
            trace!("ACK STATE {}: {:X?}", index, self.states[index].kind);

            match self.states[index].kind {
                StateKind::CommandCompletion { phys_ptr }
                    if trb.trb_type() == TrbType::CommandCompletion as u8 =>
                {
                    if trb.completion_trb_pointer() == Some(phys_ptr) {
                        trace!("Found matching command completion future");
                        let state = self.states.remove(index);

                        // Before waking, it's crucial that the command TRB that generated this event
                        // is fetched before removing this event TRB from the queue.
                        let command_trb = match self
                            .hci
                            .cmd
                            .lock()
                            .unwrap()
                            .phys_addr_to_entry_mut(self.hci.cap.ac64(), phys_ptr)
                        {
                            Some(command_trb) => {
                                let t = command_trb.clone();
                                command_trb.reserved(false);
                                t
                            }
                            None => {
                                warn!("The xHC supplied a pointer to a command TRB that was outside the known command ring bounds. Ignoring event TRB {:?}.", trb);
                                continue;
                            }
                        };

                        // TODO: Validate the command TRB.
                        state.finish(Some(NextEventTrb {
                            src_trb: Some(command_trb.clone()),
                            event_trb: trb.clone(),
                        }));

                        return;
                    } else if trb.completion_trb_pointer().is_none() {
                        warn!("Command TRB somehow resulted in an error that only can be caused by transfer TRBs. Ignoring event TRB: {:?}.", trb);
                    }
                }

                StateKind::Transfer {
                    first_phys_ptr,
                    last_phys_ptr,
                    ring_id,
                } => {
                    // Check if the TRB matches the transfer
                    if trb.trb_type() == TrbType::Transfer as u8 {
                        match trb.transfer_event_trb_pointer() {
                            Some(phys_ptr) => {
                                let matches = if first_phys_ptr <= last_phys_ptr {
                                    phys_ptr >= first_phys_ptr && phys_ptr <= last_phys_ptr
                                } else {
                                    // Handle ring buffer wrap
                                    phys_ptr >= first_phys_ptr || phys_ptr <= last_phys_ptr
                                };
                                if matches {
                                    let src_trb = self.hci.get_transfer_trb(phys_ptr, ring_id);
                                    // Give the source transfer TRB together with the event TRB, to the future.
                                    let state = self.states.remove(index);
                                    state.finish(Some(NextEventTrb {
                                        src_trb: src_trb,
                                        event_trb: trb.clone(),
                                    }));
                                    return;
                                }
                            }
                            None => {
                                // Ring Overrun, Ring Underrun, or Virtual Function Event Ring Full.
                                //
                                // These errors are caused when either an isoch transfer that shall write data, doesn't
                                // have any data since the ring is empty, or if an isoch receive is impossible due to a
                                // full ring. The Virtual Function Event Ring Full is only for Virtual Machine
                                // Managers, and since this isn't implemented yet, they are irrelevant.
                                //
                                // The best solution here is to differentiate between isoch transfers (and
                                // virtual function event rings when virtualization gets implemented), with
                                // regular commands and transfers, and send the error TRB to all of them, or
                                // possibly an error code wrapped in a Result.
                                self.acknowledge_failed_transfer_trbs(trb);
                                return;
                            }
                        }
                    }

                    // Also check if the transfer is on a dead ring
                    if self.hci.with_ring(ring_id, |_ring| ()).is_none() {
                        log::debug!("State {} is a dead transfer", index);
                        let state = self.states.remove(index);
                        state.finish(Some(NextEventTrb {
                            src_trb: None,
                            //TODO: don't send this TRB as it may not be related
                            event_trb: trb.clone(),
                        }));
                        continue;
                    }
                }

                StateKind::Other(trb_type) if trb_type as u8 == trb.trb_type() => {
                    let state = self.states.remove(index);
                    state.finish(None);
                    return;
                }

                _ => (),
            }

            index += 1;
        }
        warn!(
            "Lost event TRB type {}, completion code: {}: {:X?}",
            trb.trb_type(),
            trb.completion_code(),
            trb
        );
    }
    fn acknowledge_failed_transfer_trbs(&mut self, trb: Trb) {
        let mut index = 0;

        loop {
            if !self.states[index].is_isoch_or_vf {
                index += 1;
                if index >= self.states.len() {
                    break;
                }
                continue;
            }
            let state = self.states.remove(index);
            state.finish(Some(NextEventTrb {
                event_trb: trb.clone(),
                src_trb: None,
            }));
        }
    }
    /// Checks if an event TRB is a Host Controller Event, with the completion code Event Ring
    /// Full. If so, it grows the event ring. The return value is whether the event ring was full,
    /// and then grown.
    fn check_event_ring_full(&mut self, event_trb: Trb) -> bool {
        let had_event_ring_full_error = event_trb.trb_type() == TrbType::HostController as u8
            && event_trb.completion_code() == TrbCompletionCode::EventRingFull as u8;

        if had_event_ring_full_error {
            self.grow_event_ring();
        }
        had_event_ring_full_error
    }
    /// Grows the event ring
    fn grow_event_ring(&mut self) {
        // TODO
        error!("TODO: grow event ring");
    }

    pub fn run(self) -> ! {
        if self.irq_file.is_some() {
            self.run_with_irq_file();
        } else {
            self.run_polling();
        }
    }
}

struct FutureState {
    message: Arc<Mutex<Option<NextEventTrb>>>,
    is_isoch_or_vf: bool,
    state_kind: StateKind,
}

pub struct EventDoorbell {
    dbs: Arc<Mutex<&'static mut [Doorbell]>>,
    index: usize,
    data: u32,
}

impl EventDoorbell {
    pub fn new<const N: usize>(hci: &Xhci<N>, index: usize, data: u32) -> Self {
        Self {
            //TODO: simplify this logic, maybe just use a raw pointer?
            dbs: hci.dbs.clone(),
            index,
            data,
        }
    }

    pub fn ring(self) {
        trace!("Ring doorbell {} with data {}", self.index, self.data);
        self.dbs.lock().unwrap()[self.index].write(self.data);
        trace!("Doorbell was rung.");
    }
}

enum EventTrbFuture {
    Pending {
        state: FutureState,
        sender: Sender<State>,
        doorbell_opt: Option<EventDoorbell>,
    },
    Finished,
}

impl Future for EventTrbFuture {
    type Output = NextEventTrb;

    fn poll(self: Pin<&mut Self>, context: &mut task::Context) -> task::Poll<Self::Output> {
        let this = self.get_mut();
        trace!("Start poll!");
        let message = match this {
            &mut Self::Pending {
                ref state,
                ref sender,
                ref mut doorbell_opt,
            } => match state.message.lock().unwrap().take() {
                Some(message) => message,

                None => {
                    // Register state with IRQ reactor
                    trace!("Send state {:X?}", state.state_kind);
                    sender
                        .send(State {
                            message: Arc::clone(&state.message),
                            is_isoch_or_vf: state.is_isoch_or_vf,
                            kind: state.state_kind,
                            waker: context.waker().clone(),
                        })
                        .expect("IRQ reactor thread unexpectedly stopped");
                    kick_reactor();

                    // Doorbell must be rung after sending state
                    if let Some(doorbell) = doorbell_opt.take() {
                        doorbell.ring();
                    }
                    return task::Poll::Pending;
                }
            },
            &mut Self::Finished => panic!("Polling finished EventTrbFuture again."),
        };
        trace!("finished!");
        *this = Self::Finished;
        task::Poll::Ready(message)
    }
}

impl<const N: usize> Xhci<N> {
    pub fn get_transfer_trb(&self, paddr: u64, id: RingId) -> Option<Trb> {
        self.with_ring(id, |ring| ring.phys_addr_to_entry(self.cap.ac64(), paddr))
            .flatten()
    }
    pub fn with_ring<T, F: FnOnce(&Ring) -> T>(&self, id: RingId, function: F) -> Option<T> {
        use crate::xhci::RingOrStreams;

        let slot_state = self.port_states.get(&id.port)?;
        let endpoint_state = slot_state.endpoint_states.get(&id.endpoint_num)?;

        let ring_ref = match endpoint_state.transfer {
            RingOrStreams::Ring(ref ring) => ring,
            RingOrStreams::Streams(ref ctx_arr) => ctx_arr.rings.get(&id.stream_id)?,
        };

        Some(function(ring_ref))
    }
    pub fn with_ring_mut<T, F: FnOnce(&mut Ring) -> T>(
        &self,
        id: RingId,
        function: F,
    ) -> Option<T> {
        use crate::xhci::RingOrStreams;

        let mut slot_state = self.port_states.get_mut(&id.port)?;
        let mut endpoint_state = slot_state.endpoint_states.get_mut(&id.endpoint_num)?;

        let ring_ref = match endpoint_state.transfer {
            RingOrStreams::Ring(ref mut ring) => ring,
            RingOrStreams::Streams(ref mut ctx_arr) => ctx_arr.rings.get_mut(&id.stream_id)?,
        };

        Some(function(ring_ref))
    }
    pub fn next_transfer_event_trb(
        &self,
        ring_id: RingId,
        ring: &Ring,
        first_trb: &Trb,
        last_trb: &Trb,
        doorbell: EventDoorbell,
    ) -> impl Future<Output = NextEventTrb> + Send + Sync + 'static {
        if !last_trb.is_transfer_trb() {
            panic!("Invalid TRB type given to next_transfer_event_trb(): {} (TRB {:?}. Expected transfer TRB.", last_trb.trb_type(), last_trb)
        }

        let is_isoch_or_vf = last_trb.trb_type() == TrbType::Isoch as u8;
        let first_phys_ptr = ring.trb_phys_ptr(self.cap.ac64(), first_trb);
        let last_phys_ptr = ring.trb_phys_ptr(self.cap.ac64(), last_trb);
        EventTrbFuture::Pending {
            state: FutureState {
                is_isoch_or_vf,
                state_kind: StateKind::Transfer {
                    ring_id,
                    first_phys_ptr,
                    last_phys_ptr,
                },
                message: Arc::new(Mutex::new(None)),
            },
            sender: self.irq_reactor_sender.clone(),
            doorbell_opt: Some(doorbell),
        }
    }
    pub fn next_command_completion_event_trb(
        &self,
        command_ring: &Ring,
        trb: &Trb,
        doorbell: EventDoorbell,
    ) -> impl Future<Output = NextEventTrb> + Send + Sync + 'static {
        trace!(
            "Sending command at phys_ptr {:X}",
            command_ring.trb_phys_ptr(self.cap.ac64(), trb)
        );
        if !trb.is_command_trb() {
            panic!("Invalid TRB type given to next_command_completion_event_trb(): {} (TRB {:?}. Expected command TRB.", trb.trb_type(), trb)
        }
        EventTrbFuture::Pending {
            state: FutureState {
                // This is only possible for transfers if they are isochronous, or for Force Event TRBs (virtualization).
                is_isoch_or_vf: false,
                state_kind: StateKind::CommandCompletion {
                    phys_ptr: command_ring.trb_phys_ptr(self.cap.ac64(), trb),
                },
                message: Arc::new(Mutex::new(None)),
            },
            sender: self.irq_reactor_sender.clone(),
            doorbell_opt: Some(doorbell),
        }
    }
    pub fn next_misc_event_trb(
        &self,
        trb_type: TrbType,
    ) -> impl Future<Output = NextEventTrb> + Send + Sync + 'static {
        let valid_trb_types = [
            TrbType::PortStatusChange as u8,
            TrbType::BandwidthRequest as u8,
            TrbType::Doorbell as u8,
            TrbType::HostController as u8,
            TrbType::DeviceNotification as u8,
            TrbType::MfindexWrap as u8,
        ];
        if !valid_trb_types.contains(&(trb_type as u8)) {
            panic!("Invalid TRB type given to next_misc_event_trb(): {:?}. Only event TRB types that are neither transfer events or command completion events can be used.", trb_type)
        }
        EventTrbFuture::Pending {
            state: FutureState {
                is_isoch_or_vf: false,
                state_kind: StateKind::Other(trb_type),
                message: Arc::new(Mutex::new(None)),
            },
            sender: self.irq_reactor_sender.clone(),
            doorbell_opt: None,
        }
    }
}

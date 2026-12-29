use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use common::io::Io;
use crossbeam_channel;
use log::{debug, info, warn};
use syscall::EAGAIN;

use crate::xhci::port::PortFlags;
use crate::xhci::{PortId, Xhci};

/// Attach debounce interval (USB 2.0 TATTDB) and pause between attempts.
const ATTACH_DEBOUNCE: Duration = Duration::from_millis(100);
const ATTACH_ATTEMPTS: u32 = 3;
/// How often root ports are checked for a stuck SuperSpeed link.
const LINK_CHECK_PERIOD: Duration = Duration::from_secs(2);
const PLS_SS_INACTIVE: u8 = 6;
const PLS_COMPLIANCE: u8 = 10;
/// Periodic attach retries for a connected port without a device, until
/// it disconnects (a device that keeps failing is left alone).
const CONNECTED_RETRIES: u32 = 3;

pub struct DeviceEnumerationRequest {
    pub port_id: PortId,
    /// The port reported a connect status change (CSC): a device that is
    /// connected now may have replaced the one we know.
    pub connect_change: bool,
}

pub struct DeviceEnumerator<const N: usize> {
    hci: Arc<Xhci<N>>,
    request_queue: crossbeam_channel::Receiver<DeviceEnumerationRequest>,
    /// Periodic attach retries made per root port since it last had no
    /// connection.
    retries: HashMap<u8, u32>,
}

impl<const N: usize> DeviceEnumerator<N> {
    pub fn new(hci: Arc<Xhci<N>>) -> Self {
        let request_queue = hci.device_enumerator_receiver.clone();
        DeviceEnumerator {
            hci,
            request_queue,
            retries: HashMap::new(),
        }
    }

    /// Resets a root port and waits for it to be enabled.
    fn reset(&self, port_id: PortId, port_array_index: usize) {
        debug!("Resetting port {}", port_id);
        //THIS LOCKS THE PORTS. DO NOT LOCK PORTS BEFORE THIS POINT
        if let Err(err) = self.hci.reset_port(port_id) {
            warn!("Port {} reset failed: {}", port_id, err);
        }

        let mut ports = self.hci.ports.lock().unwrap();
        let port = &mut ports[port_array_index];
        port.clear_prc();

        std::thread::sleep(Duration::from_millis(16)); //Some controllers need some extra time to make the transition.

        let flags = port.flags();
        let enabled_state = flags.contains(PortFlags::PP)
            && flags.contains(PortFlags::CCS)
            && flags.contains(PortFlags::PED)
            && !flags.contains(PortFlags::PR);
        if !enabled_state {
            warn!(
                "Port {} isn't in the enabled state! Current flags: {:?}",
                port_id, flags
            );
        }
    }

    /// Link state of a root port, if it exists.
    fn link_state(&self, port_array_index: usize) -> Option<u8> {
        let ports = self.hci.ports.lock().unwrap();
        ports.get(port_array_index).map(|port| port.state())
    }

    /// A USB 3 link that failed training or recovery sits in SS.Inactive or
    /// Compliance mode until a warm reset; the device behind it falls back
    /// to its USB 2 connection meanwhile. Some controllers send no event
    /// when a port enters Compliance mode, so ports are also checked
    /// periodically (as Linux does with XHCI_COMP_MODE_QUIRK).
    /// Returns whether the port was warm-reset.
    fn recover_superspeed(&self, port_id: PortId) -> bool {
        let state = match self.link_state(port_id.root_hub_port_index()) {
            Some(state @ (PLS_SS_INACTIVE | PLS_COMPLIANCE)) => state,
            _ => return false,
        };
        info!(
            "Port {}: SuperSpeed link in {}, warm reset",
            port_id,
            if state == PLS_SS_INACTIVE { "SS.Inactive" } else { "Compliance mode" }
        );
        // The device loses its address in the reset.
        if let Ok(true) = futures::executor::block_on(self.hci.detach_device(port_id)) {
            info!("Device on port {} was detached", port_id);
        }
        if let Err(err) = self.hci.warm_reset_port(port_id) {
            warn!("Port {} warm reset failed: {}", port_id, err);
        }
        std::thread::sleep(Duration::from_millis(16));
        true
    }

    /// A root port with a connection but no device attached: the connect
    /// event was missed or enumeration gave up early (a USB 3 device can
    /// drop off while its link is still training at start-up).
    fn missed_connect(&mut self, port_id: PortId) -> bool {
        let connected = {
            let ports = self.hci.ports.lock().unwrap();
            ports
                .get(port_id.root_hub_port_index())
                .is_some_and(|port| port.flags().contains(PortFlags::CCS))
        };
        let num = port_id.root_hub_port_num;
        if !connected {
            self.retries.remove(&num);
            return false;
        }
        if self.hci.port_states.contains_key(&port_id) {
            return false;
        }
        let retries = self.retries.entry(num).or_insert(0);
        if *retries >= CONNECTED_RETRIES {
            return false;
        }
        *retries += 1;
        info!("Port {} is connected without a device; enumerating again", port_id);
        true
    }

    /// A connect change on a port that still has a device: it was unplugged
    /// and something was plugged in (or the same device came back, e.g.
    /// after losing power) before we got to look. Forget the old device so
    /// the new one is enumerated.
    fn replaced(&self, port_id: PortId) {
        let connected = self.hci.ports.lock().unwrap()[port_id.root_hub_port_index()]
            .flags()
            .contains(PortFlags::CCS);
        if !connected || !self.hci.port_states.contains_key(&port_id) {
            return;
        }
        info!("Port {}: connection changed, detaching the previous device", port_id);
        if let Err(err) = futures::executor::block_on(self.hci.detach_device(port_id)) {
            warn!("Port {}: detaching the previous device failed: {}", port_id, err);
        }
    }

    /// A connect change still pending with no event for it: the controller
    /// reports a port only when a change bit goes from 0 to 1, so one that
    /// was never acknowledged silences the port for good (seen when a
    /// SuperSpeed device lost power and came back). Acknowledge it here.
    fn missed_change(&self, port_id: PortId) -> bool {
        let mut ports = self.hci.ports.lock().unwrap();
        let Some(port) = ports.get_mut(port_id.root_hub_port_index()) else {
            return false;
        };
        if !port.flags().contains(PortFlags::CSC) {
            return false;
        }
        port.clear_changes(crate::xhci::port::Port::EVENT_CHANGES);
        info!("Port {}: connect change without an event", port_id);
        true
    }

    pub fn run(&mut self) {
        loop {
            debug!("Start Device Enumerator Loop");
            let request = self.request_queue.recv_timeout(LINK_CHECK_PERIOD);
            // No hold while waiting for a device to appear. Once awakened,
            // keep the port powered through debounce, reset and enumeration.
            let _access = self.hci.power.wait();
            if !self.hci.power.is_online(&_access) {
                return;
            }
            let request = match request {
                Ok(req) => req,
                Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                    let ports = self.hci.ports.lock().unwrap().len();
                    for index in 0..ports {
                        let port_id = PortId {
                            root_hub_port_num: index as u8 + 1,
                            route_string: 0,
                        };
                        if self.missed_change(port_id) {
                            self.replaced(port_id);
                            self.handle(port_id);
                        } else if self.recover_superspeed(port_id) || self.missed_connect(port_id) {
                            self.handle(port_id);
                        }
                    }
                    continue;
                }
                Err(err) => {
                    panic!("Failed to received an enumeration request! error: {}", err)
                }
            };
            self.recover_superspeed(request.port_id);
            if request.connect_change {
                self.replaced(request.port_id);
            }
            self.handle(request.port_id);
        }
    }

    fn handle(&mut self, port_id: PortId) {
        {
            let port_array_index = port_id.root_hub_port_index();

            debug!("Device Enumerator request for port {}", port_id);

            let (len, flags) = {
                let ports = self.hci.ports.lock().unwrap();

                let len = ports.len();

                if port_array_index >= len {
                    warn!(
                        "Received out of bounds Device Enumeration request for port {}",
                        port_id
                    );
                    return;
                }

                (len, ports[port_array_index].flags())
            };

            // Attach debounce (USB 2.0 7.1.7.3, TATTDB): a device that is
            // still being plugged in connects and disconnects for a while.
            let flags = if flags.contains(PortFlags::CCS) {
                std::thread::sleep(ATTACH_DEBOUNCE);
                self.hci.ports.lock().unwrap()[port_array_index].flags()
            } else {
                flags
            };

            if flags.contains(PortFlags::CCS) {
                debug!(
                    "Received Device Connect Port Status Change Event with port flags {:?}",
                    flags
                );
                for attempt in 1..=ATTACH_ATTEMPTS {
                    let flags = self.hci.ports.lock().unwrap()[port_array_index].flags();
                    if !flags.contains(PortFlags::CCS) {
                        // A USB 3 device leaves its USB 2 port after the
                        // reset when it switches to SuperSpeed.
                        let states: Vec<u8> =
                            self.hci.ports.lock().unwrap().iter().map(|p| p.state()).collect();
                        info!(
                            "Device on port {} went away during enumeration (root port link states {:?})",
                            port_id, states
                        );
                        break;
                    }
                    // A USB 2 port must be reset to be enabled. A USB 3 port
                    // is enabled when it connects; it is reset only to retry.
                    if !flags.contains(PortFlags::PED) || attempt > 1 {
                        self.reset(port_id, port_array_index);
                    }

                    let result = futures::executor::block_on(self.hci.attach_device(port_id));
                    match result {
                        Ok(_) => {
                            info!("Device on port {} was attached", port_id);
                            break;
                        }
                        Err(err) if err.errno == EAGAIN => {
                            debug!("Received a device connect notification for an already connected device. Ignoring...");
                            break;
                        }
                        Err(err) => {
                            warn!(
                                "processing of device attach request failed (attempt {}/{}): {}",
                                attempt, ATTACH_ATTEMPTS, err
                            );
                            std::thread::sleep(ATTACH_DEBOUNCE);
                        }
                    }
                }
            } else {
                debug!(
                    "Device Enumerator received Detach request on port {} which is in state {}",
                    port_id,
                    self.hci.get_pls(port_id)
                );
                let result = futures::executor::block_on(self.hci.detach_device(port_id));
                match result {
                    Ok(was_connected) => {
                        if was_connected {
                            info!("Device on port {} was detached", port_id);
                        }
                    }
                    Err(err) => {
                        warn!(
                            "processing of device dettach request failed! Error: {}",
                            err
                        );
                    }
                }
            }
        }
    }
}

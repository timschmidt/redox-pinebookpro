//! Serialize controller restoration with the first operation after wake.
//! The pump and scheme may both acquire access. Neither may hold the
//! controller lock while acquiring it.

use std::io;
use std::sync::Mutex;

use common::resume::{DeviceAccess, ResumeGate, SuspendLock};
use log::info;

use crate::{a2dp, board, bring_up, hfp, BtNode, Controller};

pub struct Radio {
    pub node: BtNode,
    pub controller: Mutex<Option<Controller>>,
    power: Mutex<Power>,
}

struct Power {
    gate: ResumeGate,
    retry: bool,
}

// Disconnect shared PCM queues too. Otherwise the audio driver keeps
// writing successfully to a connection that no longer exists.
fn disconnect(controller: &mut Option<Controller>) {
    *controller = None;
    a2dp::set_active(false);
    hfp::set_active(false);
}

impl Radio {
    pub fn new(node: BtNode, controller: Option<Controller>, gate: ResumeGate) -> Self {
        Self {
            node,
            controller: Mutex::new(controller),
            power: Mutex::new(Power { gate, retry: false }),
        }
    }

    pub fn access(&self) -> io::Result<DeviceAccess> {
        let mut power = self.power.lock().unwrap_or_else(|e| e.into_inner());
        let Power { gate, retry } = &mut *power;
        gate.acquire(|generation| {
            let mut ctl = self.controller.lock().unwrap_or_else(|e| e.into_inner());
            if ctl.is_some() {
                disconnect(&mut ctl);
                *retry = true;
            }
            if *retry {
                // bring_up cycles BT_REG_ON and restores the host UART
                // before talking to the controller at its ROM speed.
                info!("restarting Bluetooth for resume {generation}");
                *ctl = Some(bring_up(&self.node, true).map_err(io::Error::other)?);
                *retry = false;
            }
            Ok(())
        })
    }

    pub fn set_power(&self, on: bool) -> io::Result<()> {
        if on {
            let _access = self.access()?;
            let mut ctl = self.controller.lock().unwrap_or_else(|e| e.into_inner());
            if ctl.is_none() {
                *ctl = Some(bring_up(&self.node, true).map_err(io::Error::other)?);
            }
        } else {
            // A power-off request must work even if firmware loading
            // failed. Inhibit suspend for the GPIO operation alone,
            // without requiring a successful UART restart first.
            let _access = SuspendLock::open()?.hold()?;
            let mut power = self.power.lock().unwrap_or_else(|e| e.into_inner());
            let mut ctl = self.controller.lock().unwrap_or_else(|e| e.into_inner());
            power.retry = false;
            disconnect(&mut ctl);
            board::power_off(&self.node).map_err(io::Error::other)?;
            info!("controller powered off");
        }
        Ok(())
    }
}

//! Serialize display requests and USB orientation changes in the same
//! worker. Other xHCI threads never access the PHY or the FUSB302.

use std::sync::{mpsc, OnceLock};
use std::thread;
use std::time::Duration;

use syscall::{Error, EBUSY, EIO, ENODEV, ENOENT};

use crate::tcphy::{dp, DisplayPhy};

enum Request {
    Open(mpsc::Sender<syscall::Result<DisplayPort>>),
    Status(dp::Token, mpsc::Sender<syscall::Result<dp::Link>>),
    Close(dp::Token),
}

static WATCHER: OnceLock<mpsc::Sender<Request>> = OnceLock::new();

fn query<T>(
    request: impl FnOnce(mpsc::Sender<syscall::Result<T>>) -> Request,
) -> syscall::Result<T> {
    let watcher = WATCHER.get().ok_or(Error::new(ENOENT))?;
    let (tx, rx) = mpsc::channel();
    watcher.send(request(tx)).map_err(|_| Error::new(EIO))?;
    rx.recv_timeout(Duration::from_secs(2))
        .map_err(|_| Error::new(EIO))?
}

/// One open file description on the USB-C controller. The orientation
/// worker serializes all transitions, including close after client exit.
#[derive(Debug)]
pub struct DisplayPort {
    token: dp::Token,
    snapshot: String,
}

impl DisplayPort {
    pub fn open() -> syscall::Result<Self> {
        query(Request::Open)
    }

    pub fn read(&mut self, buf: &mut [u8], offset: usize) -> syscall::Result<usize> {
        if offset == 0 {
            let link = query(|reply| Request::Status(self.token.clone(), reply))?;
            self.snapshot = format!(
                "orientation={}\ndp_pin=D\ndp_session={}\ndp_hpd={}\ndp_irq_count={}\n",
                if link.reverse { "reverse" } else { "normal" },
                link.session,
                u8::from(link.hpd),
                link.irqs,
            );
        }
        let rest = self.snapshot.as_bytes().get(offset..).unwrap_or_default();
        let n = buf.len().min(rest.len());
        buf[..n].copy_from_slice(&rest[..n]);
        Ok(n)
    }
}

impl Drop for DisplayPort {
    fn drop(&mut self) {
        if let Some(tx) = WATCHER.get() {
            let _ = tx.send(Request::Close(self.token.clone()));
        }
    }
}

#[derive(Default)]
struct Connector {
    reverse: Option<bool>,
    active: Option<dp::Active<DisplayPhy>>,
}

impl Connector {
    // Checking the token does not touch the PHY. A close from a
    // retired generation cannot supersede the current owner's close.
    fn owns(&self, token: &dp::Token) -> bool {
        self.active.as_ref().and_then(|a| a.status(token)).is_some()
    }

    fn release(&mut self) {
        if let Some(active) = self.active.take() {
            if let Err(err) = active.stop() {
                log::warn!("USB-C: {err}");
            }
        }
    }

    fn claim(&mut self, link: Option<dp::Link>) -> syscall::Result<DisplayPort> {
        if self.active.is_some() {
            return Err(Error::new(EBUSY));
        }
        let link = link
            .filter(|l| Some(l.reverse) == self.reverse)
            .ok_or(Error::new(ENODEV))?;
        let phy = DisplayPhy::map().map_err(|err| {
            log::warn!("USB-C: {err}");
            Error::new(EIO)
        })?;
        let (active, token) =
            dp::Active::start(phy, link, || dp::Link::parse(&super::read_typec_status())).map_err(
                |err| {
                    log::warn!("USB-C: {err}");
                    Error::new(EIO)
                },
            )?;
        self.active = Some(active);
        Ok(DisplayPort {
            token,
            snapshot: String::new(),
        })
    }

    fn service(&mut self, request: Option<Request>) {
        if let Some(Request::Close(token)) = request {
            if self.owns(&token) {
                self.release();
            }
            return;
        }

        let text = super::read_typec_status();
        let link = dp::Link::parse(&text);
        if self.active.as_mut().is_some_and(|a| !a.refresh(link)) {
            self.release();
        }
        if let Some(reverse) = dp::orientation(&text) {
            if self.reverse != Some(reverse) {
                // A failed reset invalidates even the previous direction.
                self.reverse = None;
                match crate::tcphy::usb3_power_on(0, reverse) {
                    Ok(()) => {
                        self.reverse = Some(reverse);
                        // A VBUS cycle would tear down the PD contract.
                        if text.lines().any(|line| line == "pd_mode=off") {
                            if let Err(err) = super::replug_typec() {
                                log::warn!("USB-C: cannot replug the port: {err}");
                            }
                        }
                    }
                    Err(err) => log::warn!("Type-C PHY0: {err}"),
                }
            }
        }
        match request {
            Some(Request::Open(tx)) => {
                let _ = tx.send(self.claim(link));
            }
            Some(Request::Status(token, tx)) => {
                let status = self.active.as_ref().and_then(|a| a.status(&token));
                let _ = tx.send(status.ok_or(Error::new(ENODEV)));
            }
            _ => {}
        }
    }
}

/// Own the shared PHY in one worker. Poll for detach even if a client
/// stops reading, and wake immediately for open, status and close.
pub(super) fn start(power: std::sync::Arc<crate::xhci::Power>) {
    let (tx, rx) = mpsc::channel();
    let spawned = thread::Builder::new().name("typec".into()).spawn(move || {
        let mut port = Connector::default();
        let mut generation = None;
        let mut pending_close = None;
        loop {
            let interval = if port.active.is_some() { 50 } else { 500 };
            let request = match rx.recv_timeout(Duration::from_millis(interval)) {
                Ok(request) => Some(request),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    if let Ok(guard) = power.access() {
                        if Some(guard.generation()) == generation {
                            port.release();
                        }
                    }
                    break;
                }
            };
            let access = match power.access() {
                Ok(access) if super::configured_orientation().is_some() => access,
                _ => {
                    // Never stop an old mode on an inaccessible PHY. Retain
                    // its close request in case only the counter read failed.
                    match request {
                        Some(Request::Open(tx)) => {
                            let _ = tx.send(Err(Error::new(ENODEV)));
                        }
                        Some(Request::Status(_, tx)) => {
                            let _ = tx.send(Err(Error::new(ENODEV)));
                        }
                        Some(Request::Close(token)) => {
                            if port.owns(&token) {
                                pending_close = Some(token);
                            }
                        }
                        None => {}
                    }
                    continue;
                }
            };
            if generation != Some(access.generation()) {
                port = Connector {
                    reverse: super::configured_orientation(),
                    active: None,
                };
                generation = Some(access.generation());
            }
            if let Some(token) = pending_close.take() {
                port.service(Some(Request::Close(token)));
            }
            port.service(request);
        }
    });
    match spawned {
        Ok(_) => {
            let _ = WATCHER.set(tx);
        }
        Err(err) => log::warn!("USB-C: cannot start the orientation watcher: {err}"),
    }
}

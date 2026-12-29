//! The PCI ISR byte is read-to-clear. With MSI-X disabled only one
//! thread per function may service it, even with multiple virtqueues.
use std::io::{self, PipeReader, PipeWriter, Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::sync::{Arc, Mutex};

use event::{EventFlags, RawEventQueue};
use pcid_interface::irq_helpers::InterruptVector;

use crate::transport::{Error, Queue};

pub(crate) const QUEUE: u8 = 1;
pub(crate) const CONFIG: u8 = 2;

/// A waitable notification for drivers polling their own virtqueues or
/// configuration. The IRQ worker acknowledges INTx before waking listeners.
pub enum Notification {
    Msix(InterruptVector),
    Intx(PipeReader),
}

impl AsRawFd for Notification {
    fn as_raw_fd(&self) -> RawFd {
        match self {
            Self::Msix(irq) => irq.irq_handle().as_raw_fd(),
            Self::Intx(reader) => reader.as_raw_fd(),
        }
    }
}

impl Notification {
    /// Call before inspecting the device. A single wake can cover multiple
    /// completions, or a different virtqueue on the same function.
    pub fn consume(&mut self) -> io::Result<()> {
        if let Self::Intx(reader) = self {
            loop {
                match reader.read(&mut [0; 128]) {
                    Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                    Ok(_) => continue,
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(e),
                }
            }
        }
        Ok(())
    }
}

#[derive(Default)]
struct Listeners {
    queues: Vec<Arc<Queue>>,
    notify: Vec<(u8, PipeWriter)>,
}

pub(crate) struct Intx {
    pub irq: InterruptVector,
    listeners: Arc<Mutex<Listeners>>,
}

impl Intx {
    /// # Safety
    /// The ISR byte must stay mapped for the lifetime of the driver.
    pub unsafe fn new(irq: InterruptVector, isr: usize) -> Result<Self, Error> {
        let mut file = irq.irq_handle().try_clone()?;
        let events = RawEventQueue::new()?;
        events.subscribe(file.as_raw_fd() as usize, 0, EventFlags::READ)?;
        let listeners = Arc::new(Mutex::new(Listeners::default()));
        let worker = listeners.clone();
        std::thread::spawn(move || {
            for _ in events.map(Result::unwrap) {
                let mut count = [0; size_of::<usize>()];
                if file.read(&mut count).unwrap() != count.len() {
                    continue;
                }
                // VIRTIO 1.2 sections 4.1.4.5 and 4.1.5.4. Deassert the
                // pin before unmasking it, even on a shared interrupt.
                let status = unsafe { std::ptr::read_volatile(isr as *const u8) };
                file.write_all(&count).unwrap();
                if status == 0 {
                    continue;
                }

                let mut listeners = worker.lock().unwrap();
                listeners.notify.retain_mut(|(mask, pipe)| {
                    if status & *mask == 0 {
                        return true;
                    }
                    match pipe.write_all(&[1]) {
                        Ok(()) => true,
                        // A pending wake already covers this event.
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => true,
                        Err(e) => {
                            log::warn!("virtio: dropping IRQ listener: {e}");
                            false
                        }
                    }
                });
                if status & QUEUE != 0 {
                    let queues = listeners.queues.clone();
                    drop(listeners);
                    for queue in queues {
                        queue.drain_used_ring();
                    }
                }
            }
        });
        Ok(Self { irq, listeners })
    }

    pub fn register(&self, queue: Arc<Queue>) {
        self.listeners.lock().unwrap().queues.push(queue);
    }

    pub fn subscribe(&self, mask: u8) -> Result<Notification, Error> {
        let (reader, writer) = io::pipe()?;
        for fd in [reader.as_raw_fd(), writer.as_raw_fd()] {
            syscall::fcntl(fd as usize, syscall::F_SETFL, syscall::O_NONBLOCK)
                .map_err(io::Error::from)?;
        }
        self.listeners.lock().unwrap().notify.push((mask, writer));
        Ok(Notification::Intx(reader))
    }
}

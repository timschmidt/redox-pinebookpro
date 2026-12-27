use std::cell::RefCell;
use std::rc::Weak;

use syscall::error::{Error, Result, EAGAIN, EINVAL, EIO, EPIPE, EWOULDBLOCK};
use syscall::flag::{EventFlags, F_GETFL, F_SETFL, O_ACCMODE, O_NONBLOCK};

use crate::pty::Pty;
use crate::resource::Resource;

// Not in this redox_syscall's EventFlags yet; poll maps them to POLLHUP and
// POLLERR.
const EVENT_HUP: EventFlags = EventFlags::from_bits_retain(4);
const EVENT_ERR: EventFlags = EventFlags::from_bits_retain(8);

/// Read side of a pipe
pub struct PtySubTerm {
    pty: Weak<RefCell<Pty>>,
    flags: usize,
    notified_read: bool,
    notified_write: bool,
}

impl PtySubTerm {
    pub fn new(pty: Weak<RefCell<Pty>>, flags: usize) -> Self {
        if let Some(pty) = pty.upgrade() {
            pty.borrow_mut().had_slave = true;
        }
        PtySubTerm {
            pty,
            flags,
            notified_read: false,
            notified_write: false,
        }
    }
}

impl Resource for PtySubTerm {
    fn pty(&self) -> Weak<RefCell<Pty>> {
        self.pty.clone()
    }

    fn flags(&self) -> usize {
        self.flags
    }

    fn path(&mut self, buf: &mut [u8]) -> Result<usize> {
        if let Some(pty_lock) = self.pty.upgrade() {
            pty_lock.borrow_mut().path(buf)
        } else {
            Err(Error::new(EPIPE))
        }
    }

    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        self.notified_read = false;

        if let Some(pty_lock) = self.pty.upgrade() {
            let mut pty = pty_lock.borrow_mut();

            pty.update();

            if let Some(packet) = pty.mosi.pop_front() {
                let mut i = 0;

                while i < buf.len() && i < packet.len() {
                    buf[i] = packet[i];
                    i += 1;
                }

                if i < packet.len() {
                    pty.mosi.push_front(packet[i..].to_vec());
                }

                Ok(i)
            } else if self.flags & O_NONBLOCK == O_NONBLOCK {
                Err(Error::new(EAGAIN))
            } else {
                Err(Error::new(EWOULDBLOCK))
            }
        } else {
            Ok(0)
        }
    }

    fn write(&mut self, buf: &[u8]) -> Result<usize> {
        if let Some(pty_lock) = self.pty.upgrade() {
            let mut pty = pty_lock.borrow_mut();

            if pty.miso.len() >= 64 {
                return Err(Error::new(EWOULDBLOCK));
            }

            pty.output(buf);

            Ok(buf.len())
        } else {
            // Hung up: the manager side is closed.
            Err(Error::new(EIO))
        }
    }

    fn sync(&mut self) -> Result<()> {
        if let Some(pty_lock) = self.pty.upgrade() {
            let mut pty = pty_lock.borrow_mut();

            pty.miso.push_back(vec![1]);

            Ok(())
        } else {
            Err(Error::new(EPIPE))
        }
    }

    fn fcntl(&mut self, cmd: usize, arg: usize) -> Result<usize> {
        match cmd {
            F_GETFL => Ok(self.flags),
            F_SETFL => {
                self.flags = (self.flags & O_ACCMODE) | (arg & !O_ACCMODE);
                Ok(0)
            }
            _ => Err(Error::new(EINVAL)),
        }
    }

    fn fevent(&mut self) -> Result<EventFlags> {
        self.notified_read = false; // resend
        self.notified_write = false;
        Ok(self.events())
    }

    fn events(&mut self) -> EventFlags {
        let mut events = EventFlags::empty();

        if self.pty.strong_count() == 0 {
            // Hung up: reads give end of file and writes fail.
            if self.notified_read {
                return events;
            }
            self.notified_read = true;
            return syscall::EVENT_READ | EVENT_HUP | EVENT_ERR;
        }

        if let Some(pty_lock) = self.pty.upgrade() {
            let pty = pty_lock.borrow();
            if pty.mosi.front().is_some() {
                if !self.notified_read {
                    self.notified_read = true;
                    events |= syscall::EVENT_READ;
                }
            } else {
                self.notified_read = false;
            }
        }

        if !self.notified_write {
            self.notified_write = true;
            events |= syscall::EVENT_WRITE;
        }

        events
    }
}

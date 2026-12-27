//! Control/manager side of a pseudoterminal (PTY).
use std::cell::RefCell;
use std::rc::{Rc, Weak};

use scheme_utils::FpathWriter;
use syscall::error::{Error, Result, EAGAIN, EINVAL, EIO, EWOULDBLOCK};
use syscall::flag::{EventFlags, F_GETFL, F_SETFL, O_ACCMODE, O_NONBLOCK};

use crate::pty::Pty;
use crate::resource::Resource;

/// Read side of a pipe
pub struct PtyControlTerm {
    pty: Rc<RefCell<Pty>>,
    flags: usize,
    notified_read: bool,
    notified_write: bool,
}

impl PtyControlTerm {
    pub fn new(pty: Rc<RefCell<Pty>>, flags: usize) -> Self {
        PtyControlTerm {
            pty,
            flags,
            notified_read: false,
            notified_write: false,
        }
    }
}

impl Resource for PtyControlTerm {
    fn pty(&self) -> Weak<RefCell<Pty>> {
        Rc::downgrade(&self.pty)
    }

    fn flags(&self) -> usize {
        self.flags
    }

    fn path(&mut self, buf: &mut [u8]) -> Result<usize> {
        FpathWriter::with(buf, "pty", |w| {
            write!(w, "ptmx").unwrap();
            Ok(())
        })
    }

    fn is_master(&self) -> bool {
        true
    }

    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        self.notified_read = false;

        if buf.is_empty() {
            return Ok(0);
        }

        let mut pty = self.pty.borrow_mut();

        if !pty.packet {
            // Plain data: strip each packet's status byte, and fill the buffer
            // from as many packets as are queued.
            let mut i = 0;
            while i < buf.len() {
                let Some(packet) = pty.miso.pop_front() else {
                    break;
                };
                let data = &packet[1..];
                let n = data.len().min(buf.len() - i);
                buf[i..i + n].copy_from_slice(&data[..n]);
                i += n;
                if n < data.len() {
                    let mut rest = Vec::with_capacity(data.len() - n + 1);
                    rest.push(packet[0]);
                    rest.extend_from_slice(&data[n..]);
                    pty.miso.push_front(rest);
                }
            }
            if i > 0 {
                return Ok(i);
            }
        } else if let Some(packet) = pty.miso.pop_front() {
            let mut i = 0;

            while i < buf.len() && i < packet.len() {
                buf[i] = packet[i];
                i += 1;
            }

            if i < packet.len() {
                let packet_remaining = &packet[i..];
                let mut new_packet = Vec::with_capacity(packet_remaining.len() + 1);
                new_packet.push(packet[0]);
                new_packet.extend(packet_remaining);
                pty.miso.push_front(new_packet);
            }

            return Ok(i);
        }

        if pty.had_slave && Rc::weak_count(&self.pty) == 0 {
            // Every slave-side handle is closed (hang-up).
            Err(Error::new(EIO))
        } else if self.flags & O_NONBLOCK == O_NONBLOCK || Rc::weak_count(&self.pty) == 0 {
            Err(Error::new(EAGAIN))
        } else {
            Err(Error::new(EWOULDBLOCK))
        }
    }

    fn write(&mut self, buf: &[u8]) -> Result<usize> {
        let mut pty = self.pty.borrow_mut();

        if pty.mosi.len() >= 64 {
            return Err(Error::new(EWOULDBLOCK));
        }

        pty.input(buf);

        Ok(buf.len())
    }

    fn sync(&mut self) -> Result<()> {
        Ok(())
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

        let pty = self.pty.borrow();
        // If pty is stopped (e.g. `tcflush(fd, TCOOFF)`), do not send the event
        // to the terminal to write the characters to the screen.
        if pty.stopped {
            return EventFlags::empty();
        }
        let hung_up = pty.had_slave && Rc::weak_count(&self.pty) == 0;
        if pty.miso.front().is_some() || hung_up {
            if !self.notified_read {
                self.notified_read = true;
                events |= syscall::EVENT_READ;
            }
        } else {
            self.notified_read = false;
        }

        if !self.notified_write {
            self.notified_write = true;
            events |= syscall::EVENT_WRITE;
        }

        events
    }

    fn timeout(&self, count: u64) {
        let mut pty = self.pty.borrow_mut();
        pty.timeout(count);
    }
}

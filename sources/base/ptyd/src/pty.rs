use std::collections::VecDeque;

use libredox::protocol::{ProcCall, ProcKillTarget};
use redox_termios::*;
use scheme_utils::FpathWriter;
use syscall::error::Result;
use syscall::CallFlags;

/// The session a terminal is the controlling terminal of (TIOCSCTTY).
#[derive(Clone, Copy)]
pub struct Ctty {
    pub sid: usize,
    /// The handle procmgr keeps while the session holds the terminal: its
    /// closing (the session leader exited) releases the terminal.
    pub handle: usize,
}

pub struct Pty {
    pub id: usize,
    pub pgrp: usize, // TODO remove when PtyPgrp read and write reimplemented
    pub locked: bool,
    pub stopped: bool,
    pub termios: Termios,
    pub winsize: Winsize,
    pub cooked: Vec<u8>,
    pub miso: VecDeque<Vec<u8>>,
    pub mosi: VecDeque<Vec<u8>>,
    pub timeout_count: u64,
    pub timeout_character: Option<u64>,
    pub pgrp_handle: Option<libredox::Fd>,
    /// Permission bits and owner of the terminal, as fstat reports them and
    /// fchmod/fchown set them (login programs such as sshd give the
    /// terminal to the user who logs in).
    pub mode: u16,
    pub uid: u32,
    pub gid: u32,
    /// Packet mode (Linux TIOCPKT): every master read starts with a status
    /// byte (0 for data). On by default because Redox's own terminals
    /// (getty, orbterm, redoxerd) expect it; relibc's posix_openpt turns it
    /// off, so programs written for other systems read plain data.
    pub packet: bool,
    /// A slave (subterminal) was opened. Once every slave-side handle is
    /// closed again the master reads EIO and polls readable, as on Linux:
    /// programs such as CPython's pty.spawn wait for that to see the child
    /// exit.
    pub had_slave: bool,
    pub ctty: Option<Ctty>,
}

impl Pty {
    pub fn new(id: usize) -> Self {
        Pty {
            id,
            pgrp: 0,
            locked: true,
            stopped: false,
            termios: Termios::default(),
            winsize: Winsize::default(),
            cooked: Vec::new(),
            miso: VecDeque::new(),
            mosi: VecDeque::new(),
            timeout_count: 0,
            timeout_character: None,
            pgrp_handle: None,
            mode: 0o666,
            uid: 0,
            gid: 0,
            packet: true,
            had_slave: false,
            ctty: None,
        }
    }

    pub fn path(&self, buf: &mut [u8]) -> Result<usize> {
        FpathWriter::with(buf, "pty", |w| {
            write!(w, "{}", self.id).unwrap();
            Ok(())
        })
    }

    pub fn input(&mut self, buf: &[u8]) {
        let ifl = self.termios.c_iflag;
        //let ofl = &self.termios.c_oflag;
        //let cfl = &self.termios.c_cflag;
        let lfl = self.termios.c_lflag;
        let cc = self.termios.c_cc;

        let is_cc = |b: u8, i: usize| -> bool { b != 0 && b == cc[i] };
        let is_vdisable = |i: usize| -> bool { cc[i] == _POSIX_VDISABLE };

        let inlcr = ifl & INLCR == INLCR;
        let igncr = ifl & IGNCR == IGNCR;
        let icrnl = ifl & ICRNL == ICRNL;

        let echo = lfl & ECHO == ECHO;
        let echoe = lfl & ECHOE == ECHOE;
        let echonl = lfl & ECHONL == ECHONL;
        let icanon = lfl & ICANON == ICANON;
        let isig = lfl & ISIG == ISIG;
        let iexten = lfl & IEXTEN == IEXTEN;
        let ixon = lfl & IXON == IXON;

        for &byte in buf {
            let mut b = byte;

            // Input translation
            if b == b'\n' {
                if inlcr {
                    b = b'\r';
                }
            } else if b == b'\r' {
                if igncr {
                    b = 0;
                } else if icrnl {
                    b = b'\n';
                }
            }

            // Link settings
            if icanon {
                if b == b'\n' {
                    if echo || echonl {
                        self.output(&[b]);
                    }

                    self.cooked.push(b);
                    self.mosi.push_back(self.cooked.clone());
                    self.cooked.clear();

                    b = 0;
                }

                if is_cc(b, VEOF) {
                    self.mosi.push_back(self.cooked.clone());
                    self.cooked.clear();

                    b = 0;
                }

                if is_cc(b, VEOL) {
                    if echo {
                        self.output(&[b]);
                    }

                    self.cooked.push(b);
                    self.mosi.push_back(self.cooked.clone());
                    self.cooked.clear();

                    b = 0;
                }

                if is_cc(b, VEOL2) {
                    if echo {
                        self.output(&[b]);
                    }

                    self.cooked.push(b);
                    self.mosi.push_back(self.cooked.clone());
                    self.cooked.clear();

                    b = 0;
                }

                if is_cc(b, VERASE) && !is_vdisable(VERASE) {
                    if let Some(_c) = self.cooked.pop() {
                        if echoe {
                            self.output(&[8, b' ', 8]);
                        }
                    }

                    b = 0;
                }

                if is_cc(b, VWERASE) && iexten {
                    println!("VWERASE");
                    b = 0;
                }

                if is_cc(b, VKILL) {
                    println!("VKILL");
                    b = 0;
                }

                if is_cc(b, VREPRINT) && iexten {
                    println!("VREPRINT");
                    b = 0;
                }
            }

            if isig {
                if is_cc(b, VINTR) && !is_vdisable(VINTR) {
                    self.signal_pgrp(libredox::flag::SIGINT as usize);

                    b = 0;
                }

                if is_cc(b, VQUIT) && !is_vdisable(VQUIT) {
                    self.signal_pgrp(libredox::flag::SIGQUIT as usize);

                    b = 0;
                }

                if is_cc(b, VSUSP) && !is_vdisable(VSUSP) {
                    self.signal_pgrp(libredox::flag::SIGTSTP as usize);

                    b = 0;
                }
            }

            if ixon {
                if is_cc(b, VSTART) {
                    println!("VSTART");
                    b = 0;
                }

                if is_cc(b, VSTOP) {
                    println!("VSTOP");
                    b = 0;
                }
            }

            if is_cc(b, VLNEXT) && iexten {
                println!("VLNEXT");
                b = 0;
            }

            if is_cc(b, VDISCARD) && iexten {
                println!("VDISCARD");
                b = 0;
            }

            if b != 0 {
                if echo {
                    self.output(&[b]);
                }

                // Restart timer after every byte
                self.timeout_character = Some(self.timeout_count);

                self.cooked.push(b);
            }
        }

        self.update();
    }

    pub fn output(&mut self, buf: &[u8]) {
        //TODO: more output flags
        if buf.is_empty() {
            return;
        }

        let ofl = &self.termios.c_oflag;

        let opost = ofl & OPOST == OPOST;
        let onlcr = ofl & ONLCR == ONLCR;

        let mut vec = Vec::with_capacity(buf.len() + 1);
        vec.push(0);

        for &b in buf {
            if opost && onlcr && b == b'\n' {
                vec.push(b'\r');
            }
            vec.push(b);
        }

        self.miso.push_back(vec);
    }

    pub fn update(&mut self) {
        let lfl = self.termios.c_lflag;
        let cc = self.termios.c_cc;
        let icanon = lfl & ICANON == ICANON;
        let vmin = usize::from(cc[VMIN]);
        let vtime = u64::from(cc[VTIME]);

        // http://unixwiz.net/techtips/termios-vmin-vtime.html
        if !icanon {
            if vtime == 0 {
                // No timeout specified
                if vmin == 0 {
                    // Polling read, return immediately with data
                    if self.mosi.is_empty() {
                        self.mosi.push_back(self.cooked.clone());
                        self.cooked.clear();
                    }
                } else {
                    // Blocking read, wait until vmin bytes are available
                    if self.cooked.len() >= vmin {
                        self.mosi.push_back(self.cooked.clone());
                        self.cooked.clear();
                    }
                }
            } else {
                // Timeout specified using vtime
                if vmin == 0 {
                    // Return when any data is available or the timer expires
                    if !self.cooked.is_empty() {
                        self.mosi.push_back(self.cooked.clone());
                        self.cooked.clear();
                    } else if let Some(timeout_character) = self.timeout_character {
                        if self.timeout_count >= timeout_character.wrapping_add(vtime) {
                            self.timeout_character = None;

                            if self.mosi.is_empty() {
                                self.mosi.push_back(self.cooked.clone());
                                self.cooked.clear();
                            }
                        }
                    } else {
                        // Start timer if not already started
                        self.timeout_character = Some(self.timeout_count);
                    }
                } else {
                    // Return when min bytes are received or the timer expires
                    // when any data is available
                    if self.cooked.len() >= vmin {
                        self.mosi.push_back(self.cooked.clone());
                        self.cooked.clear();
                    } else if !self.cooked.is_empty() {
                        if let Some(timeout_character) = self.timeout_character {
                            if self.timeout_count >= timeout_character.wrapping_add(vtime) {
                                self.timeout_character = None;

                                self.mosi.push_back(self.cooked.clone());
                                self.cooked.clear();
                            }
                        }
                    }
                }
            }
        }
    }

    pub fn timeout(&mut self, count: u64) {
        if self.timeout_count != count {
            self.timeout_count = count;

            self.update();
        }
    }

    /// Sends `sig` to the terminal's foreground process group, if it has one.
    ///
    /// The group set with tcsetpgrp (TIOCSPGRP) comes first: job control
    /// shells move it to each foreground job. The process group object
    /// sent at TIOCSCTTY only names the group that acquired the terminal
    /// (relibc sends it from a short-lived helper process), so it is used
    /// only while no foreground group was set.
    pub fn signal_pgrp(&self, sig: usize) {
        if self.pgrp != 0 {
            let _ = libredox::call::kill(-(self.pgrp as isize) as usize, sig as _);
        } else if let Some(fd) = &self.pgrp_handle {
            let _ = Pty::kill(fd, ProcKillTarget::ThisGroup, sig);
        }
    }

    /// Releases the terminal from its session, sending `signals` to the
    /// foreground process group (SIGHUP when the session leader exits,
    /// SIGHUP and SIGCONT for TIOCNOTTY, as Linux does).
    pub fn release_ctty(&mut self, signals: &[u32]) {
        if self.ctty.take().is_none() {
            return;
        }
        if self.pgrp != 0 {
            for &sig in signals {
                let _ = libredox::call::kill(-(self.pgrp as isize) as usize, sig);
            }
        }
        self.pgrp = 0;
    }

    fn kill(fd: &libredox::Fd, target: ProcKillTarget, sig: usize) -> Result<()> {
        Ok(fd
            .call_wo(
                &[],
                CallFlags::empty(),
                &[ProcCall::Kill as u64, target.raw() as u64, sig as u64],
            )
            .map(|_| ())?)
    }
}

impl Drop for Pty {
    /// The manager side closed: the terminal hangs up, and the session leader
    /// of the session it controls gets SIGHUP and SIGCONT.
    fn drop(&mut self) {
        if let Some(ctty) = self.ctty.take() {
            for sig in [libredox::flag::SIGHUP, libredox::flag::SIGCONT] {
                let _ = libredox::call::kill(ctty.sid, sig as u32);
            }
        }
    }
}

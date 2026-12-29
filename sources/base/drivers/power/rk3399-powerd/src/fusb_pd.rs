//! Polled USB PD transport for the FUSB302B. The autonomous CRC and retry
//! logic handles sub-millisecond deadlines. The host only exchanges SOP
//! packets on the selected CC pin. See onsemi FUSB302B tables 20–42.
use std::time::Instant;

use super::{
    pd, PdMode, TypeC, CONTROL0, FUSB302_ADDR, MASK, MASKA, MASKB, POWER, RESET, STATUS0,
    STATUS0_VBUSOK,
};

const SWITCHES1: u8 = 0x03;
const CONTROL1: u8 = 0x07;
const CONTROL3: u8 = 0x09;
const INTA: u8 = 0x3e;
const INTB: u8 = 0x3f;
const STATUS1: u8 = 0x41;
const INTERRUPT: u8 = 0x42;
const FIFO: u8 = 0x43;
const RX_EMPTY: u8 = 1 << 5;
const RX_FULL: u8 = 1 << 4;
const TX_FULL: u8 = 1 << 2;
const TX_SENT: u8 = 1 << 2;
const GOODCRC_SENT: u8 = 1;
const HARD_RESET: u8 = 1;
const RETRY_FAILED: u8 = 1 << 4;
const SOFT_FAILED: u8 = 1 << 5;
const OCP_TEMP: u8 = 1 << 7;
const COLLISION: u8 = 1 << 1;
const VBUS_CHANGED: u8 = 1 << 7;
const ALERT: u8 = 1 << 3;

pub(super) struct Link {
    since: Instant,
    pub(super) session: pd::Session,
}

// Interrupts may be coalesced or delivered out of order. Check the CRC
// stored with each FIFO packet instead of using the last packet's CRC_CHK.
fn valid_crc(header: &[u8], data: &[u8], crc: &[u8]) -> bool {
    let mut sum = !0_u32;
    for &b in header.iter().chain(data) {
        sum ^= u32::from(b);
        for _ in 0..8 {
            sum = (sum >> 1) ^ if sum & 1 != 0 { 0xedb88320 } else { 0 };
        }
    }
    (!sum).to_le_bytes() == crc
}

impl TypeC {
    fn quiet_pd(&self) -> Result<(), String> {
        self.w(SWITCHES1, 0)?; // neither transmit driver, no automatic responses
        self.w(RESET, 0x02)?; // PD logic only, keep CC pulls
        self.w(CONTROL1, 0x04)?; // RX_FLUSH
        self.w(CONTROL0, 0x64)?; // TX_FLUSH, global interrupt mask
        self.w(MASK, 0xff)?;
        self.w(MASKA, 0xff)?;
        self.w(MASKB, 0x01)?;
        self.w(POWER, 0x07)
    }

    pub(super) fn end_pd(&mut self) -> Result<(), String> {
        if self.link.take().is_some() {
            self.quiet_pd()?;
        }
        Ok(())
    }

    fn pd_power_valid(&self) -> Result<bool, String> {
        Ok(self.pd_enabled()
            && self.vbus_on() == (self.mode == PdMode::Source)
            && self.r(STATUS0)? & STATUS0_VBUSOK != 0)
    }

    fn bmc(&self, cc2: bool) -> u8 {
        // PD 2.0, AUTO_CRC, TXCC1/2, and the matching GoodCRC roles.
        let roles = if self.mode == PdMode::Source { 0x90 } else { 0 };
        roles | 0x24 | if cc2 { 2 } else { 1 }
    }

    pub(super) fn start_pd(&mut self, cc2: bool, now: Instant) -> Result<(), String> {
        let session = match self.mode {
            PdMode::Off => return Ok(()),
            PdMode::Sink => pd::Session::new(self.sink.ok_or("missing sink PDO")?),
            PdMode::Source => pd::Session::as_source(self.source.ok_or("missing source PDO")?),
        };
        self.quiet_pd()?;
        self.w(POWER, 0x0f)?;
        self.w(CONTROL3, 0x07)?; // automatic retries, no automatic resets
                                 // Keep INT_N globally masked in CONTROL0. Select the events we
                                 // consume in the read-to-clear interrupt registers.
        self.w(MASK, !(VBUS_CHANGED | ALERT | COLLISION))?;
        self.w(
            MASKA,
            !(OCP_TEMP | SOFT_FAILED | RETRY_FAILED | TX_SENT | HARD_RESET),
        )?;
        self.w(MASKB, 0)?;
        let a = self.r(INTA)?;
        self.r(INTB)?;
        let irq = self.r(INTERRUPT)?;
        if self.mode == PdMode::Source && (a & (OCP_TEMP | HARD_RESET) != 0 || irq & ALERT != 0) {
            return Err("FUSB302 fault before source start".into());
        }
        if !self.pd_power_valid()? {
            if self.mode == PdMode::Source {
                return Err("source VBUS lost".into());
            }
            return self.quiet_pd();
        }
        self.link = Some(Link {
            since: now,
            session,
        });
        self.w(SWITCHES1, self.bmc(cc2))
    }

    fn tx(&self, packet: pd::Tx) -> Result<(), String> {
        if !self.pd_power_valid()? {
            return Err("VBUS lost before PD transmission".into());
        }
        // Register, SOP1 x 3, SOP2, PACKSYM, header, optional object,
        // JAM_CRC, EOP, TXOFF, TXON. Write the complete packet atomically.
        let mut buf = [0u8; 16];
        buf[..6].copy_from_slice(&[FIFO, 0x12, 0x12, 0x12, 0x13, 0x82]);
        buf[6..8].copy_from_slice(&packet.header.to_le_bytes());
        let end = if let Some(object) = packet.object {
            buf[5] += 4;
            buf[8..12].copy_from_slice(&object.to_le_bytes());
            12
        } else {
            8
        };
        buf[end..end + 4].copy_from_slice(&[0xff, 0x14, 0xfe, 0xa1]);
        self.i2c
            .write(FUSB302_ADDR, &buf[..end + 4])
            .map_err(|err| format!("FUSB302 transmit: {err}"))
    }

    fn rx(&self, link: &mut Link, now: u64) -> Result<(), String> {
        let read = |buf: &mut [u8]| {
            self.i2c
                .read_regs(FUSB302_ADDR, FIFO, buf)
                .map_err(|err| format!("FUSB302 receive: {err}"))
        };
        let mut prefix = [0; 3];
        read(&mut prefix)?;
        let header = u16::from_le_bytes([prefix[1], prefix[2]]);
        let count = ((header >> 12) & 7) as usize;
        let mut payload = [0; 32];
        let len = count * 4;
        read(&mut payload[..len + 4])?;
        if prefix[0] & 0xe0 != 0xe0
            || !valid_crc(&prefix[1..], &payload[..len], &payload[len..len + 4])
        {
            link.session.fail("bad_packet");
            return Ok(());
        }
        let mut data = [0; 7];
        for (object, chunk) in data.iter_mut().zip(payload[..len].chunks_exact(4)) {
            *object = u32::from_le_bytes(chunk.try_into().unwrap());
        }
        if let Some(reply) = link.session.receive(now, header, &data[..count]) {
            self.tx(reply)?;
        }
        Ok(())
    }

    fn service_pd(&self, link: &mut Link, now: Instant) -> Result<(), String> {
        let now = now.saturating_duration_since(link.since).as_millis() as u64;
        let a = self.r(INTA)?;
        let b = self.r(INTB)?;
        let irq = self.r(INTERRUPT)?;
        if a & HARD_RESET != 0 || irq & VBUS_CHANGED != 0 {
            link.session.fail("power_reset");
        } else if a & (RETRY_FAILED | SOFT_FAILED) != 0 || irq & COLLISION != 0 {
            link.session.fail("tx_failed");
        } else if a & OCP_TEMP != 0 || irq & ALERT != 0 {
            link.session.fail("controller_fault");
        } else if a & TX_SENT != 0 || b & GOODCRC_SENT != 0 {
            // The receive FIFO holds 80 bytes, a control packet needs 7.
            // Bound a single service pass even with a continuously busy CC.
            for n in 0..=11 {
                let status = self.r(STATUS1)?;
                if status & (RX_FULL | TX_FULL | 0x03) != 0 {
                    link.session.fail("controller_fault");
                    break;
                }
                if status & RX_EMPTY != 0 {
                    break;
                }
                if n == 11 {
                    link.session.fail("fifo_overrun");
                    break;
                }
                self.rx(link, now)?;
                if link.session.failed() {
                    break;
                }
            }
        }
        if let Some(retry) = link.session.poll(now) {
            self.tx(retry)?;
        }
        if link.session.failed() && self.mode == PdMode::Sink {
            self.quiet_pd()?;
        }
        Ok(())
    }

    pub(super) fn poll_pd(&mut self, cc2: bool, now: Instant) -> Result<(), String> {
        if self.mode == PdMode::Source && self.r(SWITCHES1)? != self.bmc(cc2) {
            return Err("source BMC configuration lost".into());
        }
        if let Some(mut link) = self.link.take() {
            let result = if link.session.failed() {
                Ok(())
            } else {
                self.service_pd(&mut link, now)
            };
            self.link = Some(link);
            result
        } else {
            self.start_pd(cc2, now)
        }
    }
}

//! Cadence MHDP (RK3399 firmware 3.1). The APB mailbox uses big-endian
//! lengths and addresses, while the Xtensa memory windows take LE words.
//! Register and wire-format reference: Rockchip cdn-dp-reg.h.

const APB_CTRL: usize = 0;
const FULL: usize = 8;
const EMPTY: usize = 12;
const TX: usize = 16;
const RX: usize = 20;
const ALIVE: usize = 24;
const RESET: u32 = 1;
const RAM_ACCESS: u32 = 6;
const IMEM: usize = 0x10000;
const DMEM: usize = 0x20000;
const INSTRUCTIONS: usize = 65536;
const DATA: usize = 32768;
pub const FIRMWARE_SIZE: usize = 16 + INSTRUCTIONS + DATA;
const GENERAL: u8 = 10;
const DP: u8 = 1;
const MAILBOX_US: u64 = 500_000;

pub type Result<T> = std::result::Result<T, String>;

pub trait Bus {
    fn read(&self, reg: usize) -> u32;
    fn write(&self, reg: usize, value: u32);
    fn micros(&self) -> u64;
    fn delay(&self, us: u64);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Link {
    /// 8b/10b link symbol clock in kHz.
    pub symbol_khz: u32,
    pub lanes: u8,
}

pub struct Controller<B: Bus> {
    bus: B,
    // A short or mismatched reply leaves the byte stream out of sync.
    // Only a controller reset is safe after a transport error.
    synchronized: bool,
}

pub fn validate_layout(data: &[u8]) -> Result<()> {
    if data.len() != FIRMWARE_SIZE {
        return Err(format!("unexpected dptx.bin length {}", data.len()));
    }
    for (word, expected) in data[..16]
        .chunks_exact(4)
        .zip([FIRMWARE_SIZE, 16, INSTRUCTIONS, DATA])
    {
        if word != (expected as u32).to_le_bytes() {
            return Err("invalid dptx.bin memory layout".into());
        }
    }
    Ok(())
}

impl<B: Bus> Controller<B> {
    pub fn boot(bus: B, image: &[u8]) -> Result<(Self, u32)> {
        validate_layout(image)?;
        let mut tx = Self {
            bus,
            synchronized: false,
        };
        tx.bus.write(0x40, 100); // SW_CLK_H in MHz
                                 // Local clock and reset enables for the source, PHY and packet
                                 // engines. The external audio clocks and content protection stay off.
        for (reg, value) in [
            (0x904, 0xfff),
            (0x908, 3),
            (0x918, 15),
            (0x91c, 63),
            (0x920, 15),
            (0x924, 3),
            (0x6c, 3), // poll, mask APB interrupts
        ] {
            tx.bus.write(reg, value);
        }
        tx.bus.write(APB_CTRL, RESET | RAM_ACCESS);
        let (code, data) = image[16..].split_at(INSTRUCTIONS);
        for (base, region) in [(IMEM, code), (DMEM, data)] {
            for (i, word) in region.chunks_exact(4).enumerate() {
                tx.bus
                    .write(base + 4 * i, u32::from_le_bytes(word.try_into().unwrap()));
            }
        }
        tx.bus.write(APB_CTRL, 0);
        let deadline = tx.bus.micros() + 1_000_000;
        while tx.bus.read(ALIVE) == 0 {
            if tx.bus.micros() >= deadline {
                return Err("transmitter firmware did not start".into());
            }
            tx.bus.delay(2000);
        }
        let version =
            u32::from_le_bytes([0x1c, 0x20, 0x24, 0x28].map(|reg| tx.bus.read(reg) as u8));
        tx.synchronized = true;
        tx.active(true)?;
        tx.send(5, &[3, 0, 0, 0, 0])?; // HPD and training events
        Ok((tx, version))
    }

    fn wait_fifo(&self, reg: usize, deadline: u64) -> Result<()> {
        while self.bus.read(reg) != 0 {
            if self.bus.micros() >= deadline {
                return Err(format!("mailbox timeout at {reg:#x}"));
            }
            self.bus.delay(100);
        }
        Ok(())
    }

    // Bound an entire exchange, including its payload. Never drain a
    // firmware-supplied count or allocate based on the response header.
    fn exchange(&mut self, module: u8, op: u8, request: &[u8], reply: &mut [u8]) -> Result<()> {
        if !self.synchronized {
            return Err("mailbox needs reset".into());
        }
        let len = u16::try_from(request.len()).map_err(|_| "request too long")?;
        self.synchronized = false;
        let deadline = self.bus.micros() + MAILBOX_US;
        let [hi, lo] = len.to_be_bytes();
        for byte in [op, module, hi, lo]
            .into_iter()
            .chain(request.iter().copied())
        {
            self.wait_fifo(FULL, deadline)?;
            self.bus.write(TX, byte.into());
        }
        if !reply.is_empty() {
            let mut header = [0; 4];
            for byte in &mut header {
                self.wait_fifo(EMPTY, deadline)?;
                *byte = self.bus.read(RX) as u8;
            }
            let count = u16::from_be_bytes([header[2], header[3]]) as usize;
            if header[..2] != [op, module] || count != reply.len() {
                return Err(format!(
                    "unexpected mailbox reply {header:02x?} for module {module} op {op}"
                ));
            }
            for byte in reply {
                self.wait_fifo(EMPTY, deadline)?;
                *byte = self.bus.read(RX) as u8;
            }
        }
        self.synchronized = true;
        Ok(())
    }

    fn active(&mut self, enabled: bool) -> Result<()> {
        let mut state = [0];
        self.exchange(GENERAL, 1, &[enabled as u8], &mut state)?;
        if state[0] != enabled as u8 {
            return Err(format!("unexpected firmware state {}", state[0]));
        }
        Ok(())
    }

    pub fn standby(&mut self) -> Result<()> {
        self.active(false)
    }

    pub fn send(&mut self, op: u8, data: &[u8]) -> Result<()> {
        self.exchange(DP, op, data, &mut [])
    }

    pub fn write_reg(&mut self, address: u16, value: u32) -> Result<()> {
        let mut payload = [0; 6];
        payload[..2].copy_from_slice(&address.to_be_bytes());
        payload[2..].copy_from_slice(&value.to_be_bytes());
        self.send(6, &payload)
    }

    pub fn host(&mut self, reverse: bool) -> Result<()> {
        let mut hpd = [0];
        self.exchange(DP, 0x11, &[], &mut hpd)?;
        if hpd != [1] {
            return Err("transmitter sees no HPD".into());
        }
        // HBR2, two scrambled lanes, swing 2 / pre-emphasis 3, TPS1–4,
        // no fast training, orientation-dependent lane map, enhanced framing.
        let lanes = if reverse { 0xe4 } else { 0x1b };
        self.send(1, &[0x14, 0x12, 2, 3, 15, 0, lanes, 1])?;
        self.write_reg(0x280c, 3) // AUX host inversion
    }

    pub fn dpcd<const N: usize>(&mut self, address: u32) -> Result<[u8; N]> {
        if N == 0 || N > 16 || address > 0x100000 - N as u32 {
            return Err("DPCD read out of range".into());
        }
        let [_, hi, mid, lo] = address.to_be_bytes();
        let request = [0, N as u8, hi, mid, lo];
        let mut bytes = [0; 5 + 16];
        self.exchange(DP, 3, &request, &mut bytes[..5 + N])?;
        if bytes[..5] != request {
            return Err(format!("unexpected DPCD reply for {address:#x}"));
        }
        Ok(bytes[5..5 + N].try_into().unwrap())
    }

    pub fn edid(&mut self, block: u8) -> Result<[u8; 128]> {
        let segment = block / 2;
        let mut bytes = [0; 130];
        self.exchange(DP, 2, &[segment, block % 2], &mut bytes)?;
        let data = &bytes[2..];
        if bytes[..2] != [128, segment]
            || data.iter().copied().fold(0u8, u8::wrapping_add) != 0
            || (block == 0 && data[..8] != [0, 255, 255, 255, 255, 255, 255, 0])
        {
            return Err(format!("invalid EDID block {block}"));
        }
        Ok(data.try_into().unwrap())
    }

    pub fn train(&mut self, mut connected: impl FnMut() -> Result<()>) -> Result<Link> {
        connected()?;
        self.send(9, &[1])?;
        let deadline = self.bus.micros() + 500_000;
        loop {
            self.bus.delay(20_000);
            connected()?;
            let mut event = [0; 2];
            self.exchange(DP, 10, &[], &mut event)?;
            if event[1] & 0xe0 != 0 {
                return Err(format!("link training failed {event:02x?}"));
            }
            if event[1] & 8 != 0 {
                break;
            }
            if self.bus.micros() >= deadline {
                return Err("link training timed out".into());
            }
        }
        let mut status = [0; 10];
        self.exchange(DP, 11, &[], &mut status)?;
        if !matches!(status[0], 6 | 10 | 20) || !matches!(status[1], 1 | 2) {
            return Err(format!("invalid two-lane training result {status:02x?}"));
        }
        let link = Link {
            symbol_khz: 27_000 * u32::from(status[0]),
            lanes: status[1],
        };
        connected()?;
        self.check_link(link)?;
        Ok(link)
    }

    pub fn check_link(&mut self, link: Link) -> Result<()> {
        let [lanes, _, align] = self.dpcd::<3>(0x202)?;
        let bits = if link.lanes == 1 { 7 } else { 0x77 };
        if lanes & bits != bits || align & 1 == 0 {
            return Err(format!(
                "sink lost lane lock, status {lanes:#x} alignment {align:#x}"
            ));
        }
        Ok(())
    }
}

impl<B: Bus> Drop for Controller<B> {
    fn drop(&mut self) {
        self.bus.write(APB_CTRL, RESET);
    }
}

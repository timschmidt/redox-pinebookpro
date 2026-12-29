//! RK3399 clocks, pins, power domain and GPIOs for the Pinebook Pro audio
//! path, plus the ES8316 codec and the I2S1 controller.
//!
//! Register values follow Linux: drivers/clk/rockchip/clk-rk3399.c,
//! sound/soc/rockchip/rockchip_i2s.c and sound/soc/codecs/es8316.c, with the
//! DAPM power-up of the DAC -> headphone mixer -> headphone driver path
//! done statically.

use std::thread;
use std::time::{Duration, Instant};

use log::{info, warn};

use crate::i2c::{I2c, Timings};
use crate::mmio::{hiword_update, Mmio};

const CRU: usize = 0xff76_0000;
const GRF: usize = 0xff77_0000;
const PMU: usize = 0xff31_0000;
const GPIO0: usize = 0xff72_0000;
const GPIO4: usize = 0xff79_0000;
pub const I2C1: usize = 0xff11_0000;
pub const I2S1: usize = 0xff89_0000;
pub const I2S_TXDR: usize = 0x24;
pub const I2S_RXDR: usize = 0x28;

const fn clksel(n: usize) -> usize {
    0x100 + 4 * n
}
const fn clkgate(n: usize) -> usize {
    0x300 + 4 * n
}

const GRF_GPIO4A_IOMUX: usize = 0xe020;
const GRF_GPIO4D_IOMUX: usize = 0xe02c;

const GPIO_SWPORTA_DR: usize = 0x00;
const GPIO_SWPORTA_DDR: usize = 0x04;
const GPIO_EXT_PORTA: usize = 0x50;

/// Speaker amplifier enable: GPIO4_D3, active high.
const SPK_EN_PIN: u32 = 27;
/// Headphone detect: GPIO0_B0, high when headphones are plugged in.
const HP_DET_PIN: u32 = 8;

pub const ES8316_ADDR: u8 = 0x11;
/// 44.1 kHz x 256.
pub const MCLK_HZ: u64 = 11_289_600;

pub struct Hw {
    cru: Mmio,
    gpio0: Mmio,
    gpio4: Mmio,
    pub i2s: Mmio,
    pub i2c: I2c,
    speaker_on: Option<bool>,
}

fn pll_hz(cru: &Mmio, off: usize) -> u64 {
    let con0 = cru.r32(off);
    let con1 = cru.r32(off + 4);
    let con3 = cru.r32(off + 12);
    if (con3 >> 8) & 3 != 1 {
        return 24_000_000;
    }
    let fbdiv = u64::from(con0 & 0xfff);
    let refdiv = u64::from(con1 & 0x3f).max(1);
    let postdiv1 = u64::from((con1 >> 8) & 7).max(1);
    let postdiv2 = u64::from((con1 >> 12) & 7).max(1);
    24_000_000 * fbdiv / refdiv / postdiv1 / postdiv2
}

fn gcd(a: u64, b: u64) -> u64 {
    if b == 0 {
        a
    } else {
        gcd(b, a % b)
    }
}

impl Hw {
    pub fn new() -> Result<Self, String> {
        let cru = Mmio::map(CRU, 0x400, true)?;
        let grf = Mmio::map(GRF, 0x10000, true)?;
        let gpio0 = Mmio::map(GPIO0, 0x100, true)?;
        let gpio4 = Mmio::map(GPIO4, 0x100, true)?;
        let i2s = Mmio::map(I2S1, 0x100, true)?;

        Self::power_domain_on()?;

        // pclk_gpio4 (CLKGATE_CON31 bit 5); pclk_gpio0 is in the PMU CRU and
        // always on in practice (rk3399-powerd reads GPIO0 too).
        cru.w32(clkgate(31), hiword_update(0, 1, 5));

        // I2C1: clk_i2c1 (CLKSEL_CON61: [7] cpll/gpll, [6:0] div; gate
        // CLKGATE_CON10 bit 0) and pclk_rki2c1 (CLKGATE_CON22 bit 6).
        cru.w32(clkgate(10), hiword_update(0, 1, 0));
        cru.w32(clkgate(22), hiword_update(0, 1, 6));
        let sel = cru.r32(clksel(61));
        let parent = if sel & (1 << 7) != 0 {
            pll_hz(&cru, 0x80)
        } else {
            pll_hz(&cru, 0x60)
        };
        let i2c_hz = parent / u64::from((sel & 0x7f) + 1);
        info!("i2c1: clk {i2c_hz} Hz (CLKSEL_CON61 {sel:#x})");

        // Pins: GPIO4_A1/A2 = i2c1 (func 1); GPIO4_A0 = i2s_8ch_mclk,
        // GPIO4_A3..A7 = i2s1 sclk/lrck_rx/lrck_tx/sdi/sdo (func 1);
        // GPIO4_D3 = GPIO (func 0).
        for pin in 0..8 {
            grf.w32(GRF_GPIO4A_IOMUX, hiword_update(1, 3, pin * 2));
        }
        grf.w32(GRF_GPIO4D_IOMUX, hiword_update(0, 3, (SPK_EN_PIN % 8) * 2));

        let i2c = I2c::new("i2c1", I2C1)?;
        i2c.set_timings(
            i2c_hz,
            &Timings {
                bus_hz: 100_000,
                scl_rise_ns: 168,
                scl_fall_ns: 4,
            },
        );

        let mut hw = Self {
            cru,
            gpio0,
            gpio4,
            i2s,
            i2c,
            speaker_on: None,
        };
        hw.set_speaker(false);
        hw.clocks_on()?;
        Ok(hw)
    }

    /// PD_SDIOAUDIO (PMU_PWRDN_CON/ST bit 31, idle request bit 29).
    fn power_domain_on() -> Result<(), String> {
        let pmu = Mmio::map(PMU, 0x100, true)?;
        let st = pmu.r32(0x18);
        if st & (1 << 31) == 0 {
            info!("power domain sdioaudio is on (PMU_PWRDN_ST {st:#x})");
            return Ok(());
        }
        info!("power domain sdioaudio is off (PMU_PWRDN_ST {st:#x}); powering on");
        pmu.w32(0x14, pmu.r32(0x14) & !(1 << 31));
        let start = Instant::now();
        while pmu.r32(0x18) & (1 << 31) != 0 {
            if start.elapsed() > Duration::from_millis(100) {
                return Err("power domain sdioaudio did not power on".into());
            }
            thread::sleep(Duration::from_millis(1));
        }
        // Leave bus idle: clear the request and wait for the ack.
        pmu.w32(0x60, pmu.r32(0x60) & !(1 << 29));
        let start = Instant::now();
        while pmu.r32(0x68) & (1 << 29) != 0 {
            if start.elapsed() > Duration::from_millis(100) {
                return Err("power domain sdioaudio bus stays idle".into());
            }
            thread::sleep(Duration::from_millis(1));
        }
        Ok(())
    }

    /// MCLK = 11.2896 MHz: clk_i2s1_div (GPLL / 1) -> clk_i2s1_frac ->
    /// clk_i2s1 (I2S1 mclk) -> clk_i2sout (the codec's MCLK pin); hclk_i2s1;
    /// aclk_dmac0_perilp.
    fn clocks_on(&mut self) -> Result<(), String> {
        let cru = &self.cru;
        let gpll = pll_hz(cru, 0x80);
        if gpll < 20 * MCLK_HZ {
            return Err(format!("GPLL {gpll} Hz is too slow for the fractional divider"));
        }
        // CLKSEL_CON29: [9:8] mux = frac (1), [7] gpll, [6:0] div 0.
        cru.w32(
            clksel(29),
            hiword_update(1, 3, 8) | hiword_update(1, 1, 7) | hiword_update(0, 0x7f, 0),
        );
        let g = gcd(MCLK_HZ, gpll);
        let (num, den) = (MCLK_HZ / g, gpll / g);
        if num > 0xffff || den > 0xffff {
            return Err(format!("no exact fraction for {MCLK_HZ} / {gpll}"));
        }
        // CLKSEL_CON97: numerator [31:16], denominator [15:0] (plain write).
        cru.w32(clksel(97), ((num as u32) << 16) | den as u32);
        // CLKSEL_CON31: [1:0] i2sout_src = clk_i2s1, [2] clk_i2sout = src.
        cru.w32(clksel(31), hiword_update(1, 3, 0) | hiword_update(0, 1, 2));
        // CLKGATE_CON8: 6 i2s1_div, 7 i2s1_frac, 8 clk_i2s1, 12 clk_i2sout.
        for bit in [6, 7, 8, 12] {
            cru.w32(clkgate(8), hiword_update(0, 1, bit));
        }
        // hclk_i2s1 (CLKGATE_CON34 bit 1), aclk_dmac0_perilp (CON25 bit 5).
        cru.w32(clkgate(34), hiword_update(0, 1, 1));
        cru.w32(clkgate(25), hiword_update(0, 1, 5));
        info!(
            "mclk {} Hz: GPLL {gpll} Hz x {num}/{den}",
            gpll * num / den
        );
        Ok(())
    }

    pub fn headphones_plugged(&self) -> bool {
        self.gpio0.r32(GPIO_EXT_PORTA) & (1 << HP_DET_PIN) != 0
    }

    pub fn set_speaker(&mut self, on: bool) {
        if self.speaker_on == Some(on) {
            return;
        }
        let dr = self.gpio4.r32(GPIO_SWPORTA_DR);
        let bit = 1 << SPK_EN_PIN;
        self.gpio4
            .w32(GPIO_SWPORTA_DR, if on { dr | bit } else { dr & !bit });
        let ddr = self.gpio4.r32(GPIO_SWPORTA_DDR);
        self.gpio4.w32(GPIO_SWPORTA_DDR, ddr | bit);
        self.speaker_on = Some(on);
        info!("speaker amplifier {}", if on { "on" } else { "off" });
    }

    /// Speaker on unless headphones are plugged in.
    pub fn update_outputs(&mut self) {
        let hp = self.headphones_plugged();
        self.set_speaker(!hp);
    }

    pub fn codec_write(&self, reg: u8, val: u8) -> Result<(), String> {
        self.i2c
            .write_reg(ES8316_ADDR, reg, val)
            .map_err(|err| format!("es8316: write {reg:#04x}: {err}"))
    }

    fn codec_read(&self, reg: u8) -> Result<u8, String> {
        self.i2c
            .read_reg(ES8316_ADDR, reg)
            .map_err(|err| format!("es8316: read {reg:#04x}: {err}"))
    }

    /// Read-modify-write: set the bits of `mask` to those of `val`.
    fn codec_update(&self, reg: u8, mask: u8, val: u8) -> Result<(), String> {
        let cur = self.codec_read(reg)?;
        self.codec_write(reg, (cur & !mask) | (val & mask))
    }

    /// Bring up the ES8316 for 16-bit I2S playback (slave) to the headphone
    /// outputs, which also feed the speaker amplifier. This follows what
    /// Linux does (es8316_probe, set_dai_fmt, hw_params and DAPM) bit for
    /// bit and leaves every other bit at its reset value: some bits that
    /// the datasheet calls reserved matter.
    pub fn codec_init(&self) -> Result<(), String> {
        // Reset, then enable the current state machine (es8316_probe).
        self.codec_write(0x00, 0x3f)?;
        thread::sleep(Duration::from_millis(5));
        self.codec_write(0x00, 0x80)?;
        thread::sleep(Duration::from_millis(30));
        info!("es8316: reset values 0x00-0x53: {:02x?}", self.codec_dump());
        self.codec_write(0x0c, 0xff)?; // SYS_VMIDSEL (vendor value)
        self.codec_write(0x03, 0x32)?; // CLKMGR_ADCOSR (vendor value)

        // set_dai_fmt: codec slave, normal BCLK, I2S; MCLK and BCLK on.
        self.codec_update(0x09, 0xa0, 0x00)?; // SERDATA1
        self.codec_update(0x0a, 0x23, 0x00)?; // SERDATA_ADC
        self.codec_update(0x0b, 0x23, 0x00)?; // SERDATA_DAC
        self.codec_update(0x01, 0x60, 0x60)?; // CLKMGR_CLKSW

        // hw_params: MCLK / 2 is a supported multiple (128 fs) of 44.1 kHz,
        // so MCLK_DIV and an LRCK divider of 128; 16-bit words; BCLK
        // divider 128 / 4 / 16 = 2 (only used as master).
        self.codec_update(0x01, 0x80, 0x80)?;
        self.codec_update(0x0b, 0x1c, 0x0c)?;
        self.codec_update(0x0a, 0x1c, 0x0c)?;
        self.codec_update(0x09, 0x1f, 0x02)?;
        self.codec_update(0x04, 0x0f, 0x00)?;
        self.codec_update(0x05, 0xff, 0x80)?;
        self.codec_update(0x06, 0x0f, 0x00)?;
        self.codec_update(0x07, 0xff, 0x80)?;

        // Mixer controls: HPMIX_VOL 0 dB (11; reset is -12 dB), headphone
        // volume 0 dB (inverted, 0), DAC volume 0 dB.
        self.codec_update(0x16, 0xff, 0xbb)?;
        self.codec_update(0x18, 0x33, 0x00)?;
        self.codec_write(0x33, 0x00)?;
        self.codec_write(0x34, 0x00)?;
        // Left/right DAC to the headphone mixers.
        self.codec_update(0x14, 0x88, 0x88)?;

        // DAPM playback path, supplies first (bits set = powered down
        // unless noted):
        self.codec_update(0x0d, 0x19, 0x00)?; // SYS_PDN: DAC Vref, Bias, Analog power
        self.codec_update(0x01, 0x14, 0x14)?; // CLKSW: DAC clock, charge pump clock (set = on)
        self.codec_update(0x1a, 0x20, 0x00)?; // CPHP_PDN2: charge pump
        self.codec_update(0x19, 0x04, 0x00)?; // CPHP_PDN1: headphone out
        self.codec_update(0x18, 0x88, 0x00)?; // CPHP_ICAL_VOL: left/right ical
        self.codec_update(0x2f, 0x11, 0x00)?; // DAC_PDN: left/right DAC
        self.codec_update(0x15, 0x33, 0x00)?; // HPMIX_PDN: mixers and mixer outputs
        // CPHP_OUTEN (charge pumps and drivers) stays off until there is
        // something to play; see set_outputs_enabled.
        self.codec_update(0x17, 0x66, 0x00)?;
        // Unmute (es8316_mute).
        self.codec_update(0x30, 0x20, 0x00)?;

        info!("es8316: registers 0x00-0x34: {:02x?}", &self.codec_dump()[..0x35]);
        Ok(())
    }

    /// Power the capture path up or down: Mic Bias and the ADC supplies,
    /// the ADC clock, the line input PGA and the mono ADC, and the codec's
    /// I2S output (es8316 DAPM for MIC1 -> Differential Mux -> Line input
    /// PGA -> Mono ADC -> I2S OUT). The Pinebook Pro's microphone is on
    /// MIC1 (lin1/rin1).
    pub fn set_capture_enabled(&self, on: bool) -> Result<(), String> {
        if on {
            // SYS_PDN: ADC Vref (1), ADC bias (2), Mic Bias (5) on.
            self.codec_update(0x0d, 0x26, 0x00)?;
            // CLKSW: ADC clock (3) on.
            self.codec_update(0x01, 0x08, 0x08)?;
            // ADC_PDN_LINSEL: PGA (7) and ADC (6) on; [5:4] = lin1-rin1
            // with 20 dB boost.
            self.codec_update(0x22, 0xf0, 0x20)?;
            // PGA gain +15 dB ([7:4], 3 dB steps); Mic Boost (ADC_D2SEPGA
            // bit 0) on. At 0 dB, talking next to the laptop peaked
            // around -35 dBFS.
            self.codec_update(0x23, 0xf0, 0x50)?;
            self.codec_update(0x24, 0x01, 0x01)?;
            // Digital mic off, ADC volume 0 dB, ADC unmuted (bit 5).
            self.codec_update(0x25, 0x03, 0x00)?;
            self.codec_write(0x27, 0x00)?;
            self.codec_update(0x26, 0x20, 0x00)?;
            // SERDATA_ADC bit 6 (set = I2S OUT off).
            self.codec_update(0x0a, 0x40, 0x00)?;
        } else {
            self.codec_update(0x0a, 0x40, 0x40)?;
            self.codec_update(0x22, 0xc0, 0xc0)?;
            self.codec_update(0x01, 0x08, 0x00)?;
            self.codec_update(0x0d, 0x26, 0x26)?;
        }
        info!("capture path {}", if on { "on" } else { "off" });
        Ok(())
    }

    /// Registers 0x00-0x53 (0xee where a read fails).
    pub fn codec_dump(&self) -> [u8; 0x54] {
        let mut regs = [0u8; 0x54];
        for (reg, val) in regs.iter_mut().enumerate() {
            *val = self.codec_read(reg as u8).unwrap_or(0xee);
        }
        regs
    }

    /// Stop both DMA request lines before resetting either channel.
    pub fn i2s_stop(&self) {
        let requests = self.i2s.r32(0x10);
        self.i2s.w32(0x10, requests & !((1 << 8) | (1 << 24)));
        self.i2s.w32(0x1c, 0);
    }

    /// I2S1 as clock master: MCLK / 4 = BCLK = 64 fs, 16-bit, 2 channels,
    /// DMA request when the TX FIFO holds 16 words or fewer.
    pub fn i2s_init(&self) -> Result<(), String> {
        self.i2s_stop();
        let i2s = &self.i2s;
        i2s.w32(0x20, 3); // CLR: clear both RX and TX logic
        let start = Instant::now();
        while i2s.r32(0x20) & 3 != 0 {
            if start.elapsed() >= Duration::from_millis(10) {
                return Err("I2S1 FIFO clear timed out".into());
            }
        }
        let txcr = i2s.r32(0x00);
        i2s.w32(0x00, (txcr & !(0x1f | (3 << 15) | (1 << 5))) | 15);
        // CKR: master, MDIV 4, TSD = RSD = 64, TRCM tx/rx.
        let ckr = i2s.r32(0x08);
        let ckr = (ckr & !((1 << 27) | (3 << 28) | (0xff << 16) | 0xffff))
            | (3 << 16)
            | (63 << 8)
            | 63;
        i2s.w32(0x08, ckr);
        // RXCR: the same for the receiver.
        let rxcr = i2s.r32(0x04);
        i2s.w32(0x04, (rxcr & !(0x1f | (3 << 15) | (1 << 5))) | 15);
        // DMACR: TDL 16, RDL 16 (field is the level minus one).
        let dmacr = i2s.r32(0x10);
        i2s.w32(0x10, (dmacr & !(0x1f | (0x1f << 16))) | 16 | (15 << 16));
        info!(
            "i2s1: TXCR {:#x} RXCR {:#x} CKR {:#x} DMACR {:#x}",
            i2s.r32(0x00),
            i2s.r32(0x04),
            i2s.r32(0x08),
            i2s.r32(0x10)
        );
        Ok(())
    }

    /// Enable TX and RX DMA requests and start the I2S clocks.
    pub fn i2s_start(&self) {
        let dmacr = self.i2s.r32(0x10);
        self.i2s.w32(0x10, dmacr | (1 << 8) | (1 << 24));
        self.i2s.w32(0x1c, 0x3); // XFER: TXS | RXS (as Linux in master mode)
    }

    /// Headphone charge pumps (CPHP_OUTEN bits 6, 2) and drivers (5, 1).
    /// They are only powered while audio plays: the Pinebook Pro shares the
    /// headphone jack with the debug UART, and driven outputs clamp the
    /// UART lines of a serial cable in the jack.
    pub fn set_outputs_enabled(&self, on: bool) {
        if let Err(err) = self.codec_update(0x17, 0x66, if on { 0x66 } else { 0x00 }) {
            warn!("{err}");
        }
    }

    pub fn i2s_fifo_level(&self) -> u32 {
        self.i2s.r32(0x0c) & 0x3f
    }

    pub fn i2s_rx_fifo_level(&self) -> u32 {
        (self.i2s.r32(0x0c) >> 24) & 0x3f
    }

    pub fn warn_if_codec_missing(&self) -> bool {
        match self.codec_read(0x00) {
            Ok(_) => true,
            Err(err) => {
                warn!("{err}");
                false
            }
        }
    }
}

//! Two-lane DisplayPort on the shared RK3399 Type-C PHY. Only the
//! orientation worker touches the PHY once USB has initialized it.
//!
//! The register numbers below are PMA word indices. See the RK3399 TRM
//! Type-C PHY and the Cadence AUX bring-up in phy-rockchip-typec.c.

use std::time::Duration;

fn field<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    let mut values = text.lines().filter_map(|line| line.strip_prefix(name));
    let first = values.next()?;
    values.next().is_none().then_some(first)
}

pub(crate) fn orientation(text: &str) -> Option<bool> {
    match field(text, "orientation=")? {
        "normal" => Some(false),
        "reverse" => Some(true),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Link {
    pub reverse: bool,
    pub session: u64,
    pub hpd: bool,
    pub irqs: u32,
}

impl Link {
    pub fn parse(text: &str) -> Option<Self> {
        for (key, value) in [
            ("pd_mode=", "source"),
            ("pd_state=", "contract"),
            ("pd_contract_mv=", "5000"),
            ("vbus_out=", "1"),
            ("vbus_present=", "1"),
            ("dp_state=", "configured"),
            ("dp_pin=", "D"),
        ] {
            if field(text, key)? != value {
                return None;
            }
        }
        let session: u64 = field(text, "dp_session=")?.parse().ok()?;
        if session == 0 {
            return None;
        }
        Some(Self {
            reverse: orientation(text)?,
            session,
            hpd: match field(text, "dp_hpd=")? {
                "0" => false,
                "1" => true,
                _ => return None,
            },
            irqs: field(text, "dp_irq_count=")?.parse().ok()?,
        })
    }
}

pub(crate) trait Registers {
    fn read(&self, index: usize) -> u32;
    fn write(&self, index: usize, value: u32);
    fn route_to_phy0(&self);
    fn delay(&self, delay: Duration);
}

const MODE: usize = 0xc008;
const A0: u32 = 0xc101;
const A2: u32 = 0xc104;
const ANA1: usize = 0x5020;
const ANA2: usize = 0x5021;
const ANA3: usize = 0x5026;
const ANA4: usize = 0x5027;
const ANA5: usize = 0x5029;
const DIG2: usize = 0x5024;
const LATCH: u32 = 1 << 13;
const AUX: u32 = 1 << 15;
const POLARITY: u32 = 1 << 12;
const HIGH_Z: u32 = 1 << 15;
const REFCODE: u32 = 0x3f;

fn wait_ack(phy: &impl Registers, request: u32) -> bool {
    let ack = (request & 0xf) << 4;
    for _ in 0..100 {
        if phy.read(MODE) & 0xf0 == ack {
            return true;
        }
        phy.delay(Duration::from_millis(1));
    }
    false
}

/// PMA calibration values are unsigned 7-bit codes. The two adjustments
/// are signed bytes. Never let a bad trim overwrite the adjacent fields.
fn trim(phy: &impl Registers) -> Option<u32> {
    let mean = ((phy.read(0xe0) & 127) + (phy.read(0xf0) & 127)) / 2;
    let adjusted = mean as i32 + phy.read(0x108) as i8 as i32 + phy.read(0x10c) as i8 as i32;
    (0..=REFCODE as i32)
        .contains(&adjusted)
        .then_some(adjusted as u32)
}

fn calibrate(phy: &impl Registers, code: u32) {
    // Reinitialize only the AUX controls, retaining polarity and isolation
    // settings from USB setup. A reconnect can leave the latch asserted.
    let mut bias = phy.read(ANA1) & !(AUX | LATCH | 0x1f8);
    phy.write(ANA1, bias);
    let digital = (phy.read(DIG2) & !(REFCODE | HIGH_Z)) | code;
    phy.write(DIG2, digital);
    phy.delay(Duration::from_millis(10));
    bias |= LATCH;
    phy.write(ANA1, bias);
    phy.delay(Duration::from_micros(150));

    // Enable the transceiver decoupling and supply, one stage at a time.
    phy.write(0xc408, 0); // PHY_DP_TX_CTL
    phy.write(ANA2, 0x100);
    phy.delay(Duration::from_micros(1));
    phy.write(ANA2, 0x300);
    phy.write(ANA3, 0);
    bias |= 1 << 3;
    phy.write(ANA1, bias);
    phy.delay(Duration::from_micros(1));
    bias |= 1 << 4;
    phy.write(ANA1, bias);
    phy.write(ANA5, 0);
    phy.write(ANA4, 0x1001);

    // Hold the LDO for at least 5 us before enabling the bandgap.
    phy.write(ANA1, bias | 0x80);
    phy.delay(Duration::from_micros(5));
    phy.write(ANA1, bias | 0x180);
    phy.write(ANA2, 0x301);
    phy.delay(Duration::from_micros(1));
    phy.write(ANA2, 0x303);
    phy.write(ANA1, bias | AUX | 0x20);
    phy.delay(Duration::from_micros(1));
    phy.write(ANA1, bias | AUX | 0x60);

    phy.write(ANA4, 0);
    phy.write(0x5022, 0); // TXDA_COEFF_CALC_CTRL
    phy.write(0x5025, 0); // TXDA_CYA_AUXDA_CYA
    phy.write(DIG2, digital | HIGH_Z);
}

pub(crate) fn enable(phy: &impl Registers, reverse: bool) -> Result<(), &'static str> {
    // USB owns the common reset and the lane direction. Never reset a
    // SuperSpeed device here or take the other two lanes away from it.
    if phy.read(0xc800) & 1 == 0
        || phy.read(0xc000) & 0xffff != 0x5100
        || (phy.read(ANA1) & POLARITY == 0) != reverse
    {
        return Err("PHY is not ready in the requested two-lane configuration");
    }
    if !wait_ack(phy, A2) {
        return Err("no initial A2 acknowledgement");
    }
    let code = trim(phy).ok_or("invalid AUX calibration code")?;
    phy.route_to_phy0();
    calibrate(phy, code);
    phy.write(MODE, A0);
    if !wait_ack(phy, A0) {
        disable(phy)?;
        return Err("no A0 acknowledgement");
    }
    Ok(())
}

pub(crate) fn disable(phy: &impl Registers) -> Result<(), &'static str> {
    phy.write(MODE, A2);
    if wait_ack(phy, A2) {
        Ok(())
    } else {
        Err("no A2 acknowledgement on release")
    }
}

/// The token identifies one open file description. A late close from
/// a revoked descriptor must leave a new owner's link alone.
#[derive(Clone, Debug)]
pub(crate) struct Token(std::sync::Arc<()>);

pub(crate) struct Active<P: Registers> {
    token: Token,
    link: Link,
    phy: P,
}

impl<P: Registers> Active<P> {
    pub fn start(
        phy: P,
        link: Link,
        sample: impl FnOnce() -> Option<Link>,
    ) -> Result<(Self, Token), &'static str> {
        enable(&phy, link.reverse)?;
        let token = Token(std::sync::Arc::new(()));
        let mut active = Self {
            token: token.clone(),
            link,
            phy,
        };
        if !active.refresh(sample()) {
            disable(&active.phy)?;
            return Err("connection changed during AUX setup");
        }
        Ok((active, token))
    }

    pub fn refresh(&mut self, sample: Option<Link>) -> bool {
        if let Some(link) =
            sample.filter(|l| l.reverse == self.link.reverse && l.session == self.link.session)
        {
            self.link = link;
            return true;
        }
        false
    }

    pub fn status(&self, token: &Token) -> Option<Link> {
        std::sync::Arc::ptr_eq(&self.token.0, &token.0).then_some(self.link)
    }

    pub fn stop(self) -> Result<(), &'static str> {
        disable(&self.phy)
    }
}

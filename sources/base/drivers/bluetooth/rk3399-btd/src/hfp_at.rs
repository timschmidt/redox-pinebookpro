//! The audio gateway's side of the hands-free AT dialogue (HFP 1.8, CVSD
//! only, no telephony): the service level connection (BRSF, CIND, CMER),
//! volume reports, and polite answers to the call-related commands a
//! headset sends.

/// AG feature bits for +BRSF: none (no three-way calling, no codec
/// negotiation, no voice recognition, no in-band ring).
pub const AG_FEATURES: u32 = 0;

const CIND_TEST: &str = "+CIND: (\"service\",(0,1)),(\"call\",(0,1)),(\"callsetup\",(0-3)),(\"callheld\",(0-2)),(\"signal\",(0-5)),(\"roam\",(0,1)),(\"battchg\",(0-5))";

#[derive(Default)]
pub struct Ag {
    /// HF feature bits from AT+BRSF.
    pub hf_features: u32,
    /// The service level connection is up (after AT+CMER).
    pub slc: bool,
    /// Speaker and microphone gain the headset reported (0-15).
    pub speaker_gain: Option<u8>,
    pub mic_gain: Option<u8>,
    /// Battery charge for the battchg indicator (0-5).
    pub battery: u8,
    line: Vec<u8>,
}

fn ok() -> String {
    "\r\nOK\r\n".into()
}

fn error() -> String {
    "\r\nERROR\r\n".into()
}

fn result(text: &str) -> String {
    format!("\r\n{text}\r\n\r\nOK\r\n")
}

impl Ag {
    pub fn new(battery: u8) -> Self {
        Self { battery, ..Self::default() }
    }

    /// Data from the headset: returns our replies and the commands seen.
    pub fn feed(&mut self, data: &[u8]) -> (Vec<u8>, Vec<String>) {
        let mut out = String::new();
        let mut seen = Vec::new();
        for &b in data {
            match b {
                b'\r' | b'\n' => {
                    if !self.line.is_empty() {
                        let cmd = String::from_utf8_lossy(&self.line).trim().to_string();
                        self.line.clear();
                        out.push_str(&self.command(&cmd));
                        seen.push(cmd);
                    }
                }
                _ if self.line.len() < 256 => self.line.push(b),
                _ => {}
            }
        }
        (out.into_bytes(), seen)
    }

    fn command(&mut self, cmd: &str) -> String {
        let upper = cmd.to_ascii_uppercase();
        let arg = |prefix: &str| upper.strip_prefix(prefix).map(str::to_string);
        if let Some(v) = arg("AT+BRSF=") {
            self.hf_features = v.parse().unwrap_or(0);
            return result(&format!("+BRSF: {AG_FEATURES}"));
        }
        if upper == "AT+CIND=?" {
            return result(CIND_TEST);
        }
        if upper == "AT+CIND?" {
            // No phone network, no call; battery from the fuel gauge.
            return result(&format!("+CIND: 0,0,0,0,0,0,{}", self.battery.min(5)));
        }
        if upper.starts_with("AT+CMER=") {
            self.slc = true;
            return ok();
        }
        if upper == "AT+CHLD=?" {
            return result("+CHLD: (0)");
        }
        if let Some(v) = arg("AT+VGS=") {
            self.speaker_gain = v.parse().ok().filter(|g| *g <= 15);
            return ok();
        }
        if let Some(v) = arg("AT+VGM=") {
            self.mic_gain = v.parse().ok().filter(|g| *g <= 15);
            return ok();
        }
        if upper == "AT+COPS?" {
            return result("+COPS: 0");
        }
        const ACCEPTED: [&str; 13] = [
            "AT+BAC=", "AT+CLIP=", "AT+CCWA=", "AT+CMEE=", "AT+NREC=", "AT+BIA=", "AT+COPS=", "AT+BCS=", "AT+CKPD=",
            "AT+XAPL=", "AT+IPHONEACCEV=", "AT+XEVENT=", "AT+BIEV=",
        ];
        if ACCEPTED.iter().any(|p| upper.starts_with(p)) || matches!(upper.as_str(), "AT+CLCC" | "AT+CNUM" | "AT+BTRH?") {
            return ok();
        }
        // Calls, voice recognition, redial: there is no phone.
        error()
    }

    /// Unsolicited volume change for the headset (+VGS).
    pub fn set_speaker_gain(&mut self, gain: u8) -> Vec<u8> {
        let gain = gain.min(15);
        self.speaker_gain = Some(gain);
        format!("\r\n+VGS: {gain}\r\n").into_bytes()
    }
}

/// battchg (0-5) from a charge in percent.
pub fn battchg(percent: u8) -> u8 {
    (u16::from(percent.min(100)) * 5 / 100) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    fn say(ag: &mut Ag, cmd: &str) -> String {
        String::from_utf8(ag.feed(format!("{cmd}\r").as_bytes()).0).unwrap()
    }

    #[test]
    fn service_level_connection() {
        let mut ag = Ag::new(4);
        assert_eq!(say(&mut ag, "AT+BRSF=959"), "\r\n+BRSF: 0\r\n\r\nOK\r\n");
        assert_eq!(ag.hf_features, 959);
        assert!(say(&mut ag, "AT+CIND=?").contains("\"battchg\",(0-5)"));
        assert_eq!(say(&mut ag, "AT+CIND?"), "\r\n+CIND: 0,0,0,0,0,0,4\r\n\r\nOK\r\n");
        assert!(!ag.slc);
        assert_eq!(say(&mut ag, "AT+CMER=3,0,0,1"), "\r\nOK\r\n");
        assert!(ag.slc);
    }

    #[test]
    fn volume_and_calls() {
        let mut ag = Ag::default();
        assert_eq!(say(&mut ag, "AT+VGS=9"), "\r\nOK\r\n");
        assert_eq!(ag.speaker_gain, Some(9));
        assert_eq!(say(&mut ag, "at+vgm=12"), "\r\nOK\r\n");
        assert_eq!(ag.mic_gain, Some(12));
        assert_eq!(say(&mut ag, "ATD123;"), "\r\nERROR\r\n");
        assert_eq!(say(&mut ag, "AT+NREC=0"), "\r\nOK\r\n");
        // Two commands in one packet, split anywhere.
        let (out, seen) = ag.feed(b"AT+CLIP=1\rAT+CC");
        assert_eq!((out, seen.len()), (b"\r\nOK\r\n".to_vec(), 1));
        let (out, seen) = ag.feed(b"WA=1\r");
        assert_eq!((out, seen), (b"\r\nOK\r\n".to_vec(), vec!["AT+CCWA=1".to_string()]));
        assert_eq!(ag.set_speaker_gain(20), b"\r\n+VGS: 15\r\n");
        assert_eq!((battchg(100), battchg(50), battchg(0)), (5, 2, 0));
    }
}

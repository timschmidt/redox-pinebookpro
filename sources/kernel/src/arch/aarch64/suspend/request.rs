//! Commands accepted by /scheme/sys/suspend. Never default to sleeping.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Request {
    ParkTest,
    Mem { led: bool },
}

impl Request {
    pub(super) fn parse(arg: &[u8]) -> Option<Self> {
        let mut words = core::str::from_utf8(arg).ok()?.split_ascii_whitespace();
        match words.next()? {
            "park-test" if words.next().is_none() => return Some(Self::ParkTest),
            "mem" => (),
            _ => return None,
        }
        let mut led = false;
        let mut key_mode = false;
        let mut rails_off = false;
        for word in words {
            match word {
                // Older powerd passes through its own options.
                "edge" | "debounce" if !key_mode => key_mode = true,
                "rails-off" if !rails_off => rails_off = true,
                // Recognise the original Pinebook Pro diagnostic spelling.
                // The board code chooses the mapping, never the caller.
                "led=0xff720000,2,11" if !led => led = true,
                _ => return None,
            }
        }
        Some(Self::Mem { led })
    }
}

#[cfg(test)]
mod tests {
    use super::Request::{self, *};

    #[test]
    fn explicit_commands_and_legacy_powerd() {
        assert_eq!(Request::parse(b"park-test\n"), Some(ParkTest));
        assert_eq!(Request::parse(b"mem"), Some(Mem { led: false }));
        assert_eq!(
            Request::parse(b"mem edge rails-off led=0xff720000,2,11\r\n"),
            Some(Mem { led: true })
        );
    }

    #[test]
    fn typos_must_never_select_system_suspend() {
        for line in [
            "", "park-test extra", "park", "park_test", "memxxx", "mem edge debounce",
            "mem rails-off rails-off", "mem park-test", "mem led=0x1234,2,11", "mem led=bad",
        ] {
            assert_eq!(Request::parse(line.as_bytes()), None, "{line}");
        }
        assert_eq!(Request::parse(b"mem \xff"), None);
    }
}

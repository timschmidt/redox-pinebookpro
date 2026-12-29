//! Commands accepted by /scheme/sys/suspend and /scheme/sys/freeze. Never default to sleeping.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Request {
    ParkTest,
    Freeze { seconds: u8, wake: Option<u32> },
    Mem { led: bool },
}

impl Request {
    pub(super) fn freeze(arg: &[u8]) -> Option<Self> {
        let mut words = core::str::from_utf8(arg).ok()?.split_ascii_whitespace();
        let seconds = words.next()?.strip_prefix("timeout=")?;
        if !seconds.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        let seconds = seconds.parse::<u8>().ok()?;
        if !(1..=10).contains(&seconds) {
            return None;
        }
        let wake = match words.next() {
            None => None,
            Some(arg) => {
                let spi = arg.strip_prefix("wake-spi=")?;
                if !spi.bytes().all(|c| c.is_ascii_digit()) {
                    return None;
                }
                let spi = spi.parse::<u32>().ok()?;
                if !(32..1020).contains(&spi) {
                    return None;
                }
                Some(spi)
            }
        };
        words.next().is_none().then_some(Self::Freeze { seconds, wake })
    }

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
    fn freeze_needs_a_bound_and_only_accepts_shared_interrupts() {
        assert_eq!(Request::freeze(b"timeout=1"), Some(Freeze { seconds: 1, wake: None }));
        assert_eq!(
            Request::freeze(b"timeout=10 wake-spi=287\n"),
            Some(Freeze { seconds: 10, wake: Some(287) })
        );
        for line in [
            "freeze", "timeout=0", "timeout=11", "timeout=+1",
            "timeout=2 wake-spi=27", "timeout=1 wake-spi=1020",
            "timeout=1 wake-spi=32 edge", "timeout=1 timeout=2", "mem timeout=5",
        ] {
            assert_eq!(Request::freeze(line.as_bytes()), None, "{line}");
        }
    }

    #[test]
    fn typos_must_never_select_system_suspend() {
        for line in [
            "", "park-test extra", "park", "park_test", "memxxx", "mem edge debounce",
            "mem rails-off rails-off", "mem park-test", "mem led=0x1234,2,11", "mem led=bad",
            "freeze timeout=1", "timeout=1",
        ] {
            assert_eq!(Request::parse(line.as_bytes()), None, "{line}");
        }
        assert_eq!(Request::parse(b"mem \xff"), None);
    }
}

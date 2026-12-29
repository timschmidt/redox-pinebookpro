//! rustc --edition=2018 --test tests/tcphy.rs -o /tmp/xhcid-tcphy && /tmp/xhcid-tcphy
#[path = "../src/tcphy/dp.rs"]
mod dp;

use dp::{Active, Link, Registers};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::time::Duration;

const STATUS: &str = "orientation=normal
vbus_out=1
pd_mode=source
vbus_present=1
pd_state=contract
pd_contract_mv=5000
pd_contract_ma=1000
dp_state=configured
dp_pin=D
dp_hpd=1
dp_irq_count=32
dp_session=51
";

#[derive(Default)]
struct Phy {
    routed: Cell<bool>,
    timeout: Cell<u32>,
    regs: RefCell<HashMap<usize, u32>>,
    writes: RefCell<Vec<(usize, u32)>>,
    elapsed: Cell<Duration>,
}

impl Phy {
    fn ready(reverse: bool) -> Self {
        let phy = Self::default();
        phy.regs.borrow_mut().extend([
            (0xc800, 1),
            (0xc000, 0x5100),
            (0xc008, 0xc144),
            (0x5020, if reverse { 0x200 } else { 0x1200 }),
            (0x5024, 0x480),
            (0xe0, 0x4020),
            (0xf0, 0x4029),
            (0x108, 0x1fd),
            (0x10c, 1),
        ]);
        phy
    }
}

impl Registers for &Phy {
    fn read(&self, index: usize) -> u32 {
        self.regs.borrow().get(&index).copied().unwrap_or(0)
    }

    fn write(&self, index: usize, value: u32) {
        assert!(self.routed.get());
        self.writes.borrow_mut().push((index, value));
        let ack = if index == 0xc008 && value != self.timeout.get() {
            (value & 15) << 4
        } else {
            0
        };
        self.regs.borrow_mut().insert(index, value | ack);
    }

    fn route_to_phy0(&self) {
        self.routed.set(true);
    }

    fn delay(&self, delay: Duration) {
        self.elapsed.set(self.elapsed.get() + delay);
    }
}

#[test]
fn require_an_unambiguous_source_contract_and_configured_assignment_d() {
    for field in STATUS.lines().filter(|l| !l.starts_with("pd_contract_ma=")) {
        let missing = STATUS.replace(field, "");
        let duplicate = format!("{}{}\n", STATUS, field);
        assert_eq!(Link::parse(&missing), None, "missing {}", field);
        assert_eq!(Link::parse(&duplicate), None, "duplicate {}", field);
    }
    for (from, to) in [
        ("normal", "flipped"),
        ("source", "sink"),
        ("contract\n", "request\n"),
        ("5000", "9000"),
        ("vbus_out=1", "vbus_out=0"),
        ("vbus_present=1", "vbus_present=0"),
        ("configured", "available"),
        ("pin=D", "pin=C"),
        ("hpd=1", "hpd=2"),
        ("count=32", "count=-1"),
        ("session=51", "session=0"),
    ] {
        assert_eq!(Link::parse(&STATUS.replace(from, to)), None, "{}", from);
    }
}

#[test]
fn both_polarities_preserve_usb_and_latch_signed_trim_before_driving_aux() {
    for reverse in [false, true] {
        let phy = Phy::ready(reverse);
        dp::enable(&&phy, reverse).unwrap();
        assert!(phy.routed.get());
        assert_eq!((&phy).read(0x5024), 0x8480 | 34);
        assert_eq!((&phy).read(0x5020), if reverse { 0xa278 } else { 0xb278 });
        assert_eq!((&phy).read(0x5021), 0x303);
        assert_eq!(phy.elapsed.get(), Duration::from_micros(10159));
        let writes = phy.writes.borrow();
        assert_eq!(writes[0].1 & 0x2000, 0);
        assert_eq!(writes[1], (0x5024, 0x480 | 34));
        assert_eq!(writes[2].1 & 0x2000, 0x2000);
        assert_eq!(writes.last(), Some(&(0xc008, 0xc101)));
        assert!(writes.iter().all(
            |&(reg, _)| matches!(reg, 0xc008 | 0xc408 | 0x5020..=0x5022 | 0x5024..=0x5027 | 0x5029)
        ));
        drop(writes);
        dp::disable(&&phy).unwrap();
        dp::enable(&&phy, reverse).unwrap();
        assert_eq!((&phy).read(0x5024), 0x8480 | 34);
    }
}

#[test]
fn wrong_lane_configuration_unready_and_out_of_range_trims_leave_phy_alone() {
    for (reg, value) in [
        (0xc800, 0),
        (0xc000, 0),
        (0xc008, 0),
        (0x5020, 0),
        (0x108, 0x80),
        (0x10c, 0x7f),
    ] {
        let phy = Phy::ready(false);
        phy.regs.borrow_mut().insert(reg, value);
        assert!(dp::enable(&&phy, false).is_err());
        assert!(phy.writes.borrow().is_empty());
        assert!(!phy.routed.get());
    }
}

#[test]
fn timeouts_are_bounded_and_a_failed_start_requests_a2() {
    let phy = Phy::ready(false);
    phy.timeout.set(0xc101);
    assert!(dp::enable(&&phy, false).is_err());
    assert_eq!(phy.writes.borrow().last(), Some(&(0xc008, 0xc104)));
    assert!(phy.elapsed.get() < Duration::from_millis(111));
    phy.timeout.set(0xc104);
    assert!(dp::disable(&&phy).is_err());
    assert!(phy.elapsed.get() < Duration::from_millis(211));
}

#[test]
fn remove_during_setup_and_reconnect_in_the_same_orientation() {
    let phy = Phy::ready(false);
    let link = Link::parse(STATUS).unwrap();
    let next = Link {
        session: 52,
        ..link
    };
    for sample in [
        None,
        Some(next),
        Some(Link {
            reverse: true,
            ..link
        }),
    ] {
        assert!(Active::start(&phy, link, || sample).is_err());
        assert_eq!(phy.writes.borrow().last(), Some(&(0xc008, 0xc104)));
    }
    let (mut active, stale) = Active::start(&phy, link, || Some(link)).unwrap();
    let attention = Link {
        hpd: false,
        irqs: 33,
        ..link
    };
    assert!(active.refresh(Some(attention)));
    assert_eq!(active.status(&stale), Some(attention));
    assert!(!active.refresh(Some(next)));
    active.stop().unwrap();
    let (active, token) = Active::start(&phy, next, || Some(next)).unwrap();
    assert_eq!(active.status(&stale), None);
    assert_eq!(active.status(&token), Some(next));
    active.stop().unwrap();
}

// Run the actual worker protocol, including reads split across multiple
// syscalls, without mapping any hardware or depending on a Redox sysroot.
extern crate self as log;
extern crate self as syscall;
#[macro_export]
macro_rules! warn { ($($arg:tt)*) => { eprintln!($($arg)*) } }
pub const EIO: usize = 5;
pub const ENODEV: usize = 19;
pub const ENOENT: usize = 2;
pub const EBUSY: usize = 16;
#[derive(Debug, PartialEq)]
pub struct Error(usize);
impl Error {
    pub fn new(number: usize) -> Self {
        Self(number)
    }
}
pub type Result<T> = std::result::Result<T, Error>;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

mod xhci {
    use super::*;
    #[derive(Default)]
    pub struct Power {
        pub offline: AtomicBool,
        pub generation: AtomicU64,
    }

    pub struct Access(u64);
    impl Access {
        pub fn generation(&self) -> u64 {
            self.0
        }
    }

    impl Power {
        pub fn access(&self) -> Result<Access> {
            if self.offline.load(Ordering::Acquire) {
                return Err(Error(ENODEV));
            }
            Ok(Access(self.generation.load(Ordering::Acquire)))
        }
    }
}

fn configured_orientation() -> Option<bool> {
    Some(false)
}

static TEXT: Mutex<String> = Mutex::new(String::new());
static EVENTS: Mutex<Vec<&str>> = Mutex::new(Vec::new());
fn read_typec_status() -> String {
    TEXT.lock().unwrap().clone()
}
fn replug_typec() -> std::io::Result<()> {
    EVENTS.lock().unwrap().push("replug");
    Ok(())
}

mod tcphy {
    pub(crate) use super::dp;
    use super::{read_typec_status, Duration, Phy, Registers, EVENTS};

    pub(crate) struct DisplayPhy(Phy);
    impl DisplayPhy {
        pub fn map() -> Result<Self, String> {
            Ok(Self(Phy::ready(
                dp::orientation(&read_typec_status()).unwrap(),
            )))
        }
    }
    impl Registers for DisplayPhy {
        fn read(&self, index: usize) -> u32 {
            (&self.0).read(index)
        }
        fn write(&self, index: usize, value: u32) {
            (&self.0).write(index, value);
            if index == 0xc008 {
                EVENTS
                    .lock()
                    .unwrap()
                    .push(if value == 0xc101 { "A0" } else { "A2" });
            }
        }
        fn route_to_phy0(&self) {
            (&self.0).route_to_phy0();
        }
        fn delay(&self, duration: Duration) {
            (&self.0).delay(duration);
        }
    }
    pub fn usb3_power_on(port: u8, reverse: bool) -> Result<(), String> {
        assert_eq!(port, 0);
        EVENTS
            .lock()
            .unwrap()
            .push(if reverse { "reverse" } else { "normal" });
        Ok(())
    }
}

#[path = "../src/platform/typec.rs"]
mod worker;

#[test]
fn watcher_serializes_grants_release_and_orientation_across_clients() {
    use worker::DisplayPort;
    let post = |s: &str| *TEXT.lock().unwrap() = s.to_owned();
    assert_eq!(DisplayPort::open().unwrap_err(), Error(ENOENT));
    let power = Arc::new(xhci::Power::default());
    worker::start(power.clone());
    assert_eq!(DisplayPort::open().unwrap_err(), Error(ENODEV));
    post(STATUS);
    let mut first = DisplayPort::open().unwrap();
    assert_eq!(DisplayPort::open().unwrap_err(), Error(EBUSY));
    let mut buf = [0; 128];
    assert_eq!(first.read(&mut buf[..10], 0), Ok(10));
    post(&STATUS.replace("hpd=1", "hpd=0"));
    let n = first.read(&mut buf[10..], 10).unwrap() + 10;
    assert!(std::str::from_utf8(&buf[..n]).unwrap().contains("dp_hpd=1"));
    assert_eq!(first.read(&mut buf, n), Ok(0));
    let n = first.read(&mut buf, 0).unwrap();
    assert!(std::str::from_utf8(&buf[..n]).unwrap().contains("dp_hpd=0"));

    post(&STATUS.replace("normal", "reverse").replace("51", "52"));
    assert_eq!(first.read(&mut buf, 0), Err(Error(ENODEV)));
    let mut second = DisplayPort::open().unwrap();
    drop(first);
    assert!(second.read(&mut buf, 0).is_ok());
    drop(second);
    post("orientation=normal\npd_mode=off\n");
    assert_eq!(DisplayPort::open().unwrap_err(), Error(ENODEV));
    assert_eq!(
        *EVENTS.lock().unwrap(),
        ["A0", "A2", "reverse", "A0", "A2", "normal", "replug"]
    );

    post(STATUS);
    let mut idle = DisplayPort::open().unwrap();
    post("");
    // Detach must release the PHY even if the client is asleep.
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while EVENTS.lock().unwrap().last() != Some(&"A2") {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(idle.read(&mut buf, 0), Err(Error(ENODEV)));
    drop(idle);

    // Resume resets the PHY even when the PD session and orientation
    // look unchanged. Never apply the old lease's A2 to a new PHY.
    EVENTS.lock().unwrap().clear();
    post(STATUS);
    let mut stale = DisplayPort::open().unwrap();
    power.generation.fetch_add(1, Ordering::Release);
    assert_eq!(stale.read(&mut buf, 0), Err(Error(ENODEV)));
    let live = DisplayPort::open().unwrap();
    assert_eq!(*EVENTS.lock().unwrap(), ["A0", "A0"]);

    // Simulate a temporary error reading the resume counter. Both closes
    // reach the worker before it has permission to touch the registers.
    power.offline.store(true, Ordering::Release);
    drop(live);
    drop(stale);
    assert_eq!(DisplayPort::open().unwrap_err(), Error(ENODEV));
    assert_eq!(*EVENTS.lock().unwrap(), ["A0", "A0"]);
    power.offline.store(false, Ordering::Release);
    let next = DisplayPort::open().unwrap();
    assert_eq!(*EVENTS.lock().unwrap(), ["A0", "A0", "A2", "A0"]);
    drop(next);
}

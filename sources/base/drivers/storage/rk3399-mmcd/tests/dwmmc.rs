//! Standalone host tests for the real DesignWare host driver.
//! rustc --edition=2021 --test tests/dwmmc.rs -o /tmp/dwmmc-test
#![allow(unused_imports, dead_code)]
extern crate self as common;
extern crate self as driver_block;
extern crate self as log;
extern crate self as syscall;

#[macro_export]
macro_rules! info { ($($arg:tt)*) => { eprintln!($($arg)*) } }
#[macro_export]
macro_rules! debug { ($($arg:tt)*) => { eprintln!($($arg)*) } }
#[macro_export]
macro_rules! warn { ($($arg:tt)*) => { eprintln!($($arg)*) } }
#[macro_export]
macro_rules! error { ($($arg:tt)*) => { eprintln!($($arg)*) } }

const EINVAL: i32 = 22;
const EIO: i32 = 5;
const ENODEV: i32 = 19;

#[path = "../src/media.rs"]
mod media;
mod resume {
    use std::cell::Cell;
    thread_local! {
        pub static HELD: Cell<bool> = const { Cell::new(false) };
        pub static DENY: Cell<bool> = const { Cell::new(false) };
        pub static GENERATION: Cell<Option<u64>> = const { Cell::new(Some(0)) };
    }
    #[derive(Default)]
    pub struct ResumeWatch(u64);
    pub struct SuspendGuard;
    pub struct SuspendLock;
    impl SuspendLock {
        pub fn open() -> std::io::Result<Self> {
            Ok(Self)
        }
        pub fn supported(&self) -> bool {
            true
        }
        pub fn hold(&self) -> std::io::Result<SuspendGuard> {
            if DENY.get() {
                return Err(std::io::ErrorKind::PermissionDenied.into());
            }
            assert!(!HELD.replace(true), "nested suspend hold");
            Ok(SuspendGuard)
        }
    }
    impl Drop for SuspendGuard {
        fn drop(&mut self) {
            assert!(HELD.replace(false));
        }
    }
    impl ResumeWatch {
        pub fn open() -> std::io::Result<Self> {
            assert!(HELD.get());
            Ok(Self(GENERATION.get().unwrap()))
        }
        pub fn try_resumed(&mut self) -> std::io::Result<u64> {
            assert!(HELD.get());
            let now = GENERATION.get().ok_or(std::io::ErrorKind::InvalidData)?;
            Ok(now.wrapping_sub(std::mem::replace(&mut self.0, now)))
        }
    }
}
const EOVERFLOW: i32 = 75;
#[derive(Debug, PartialEq, Eq)]
struct Error(i32);
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "errno {}", self.0)
    }
}
impl Error {
    fn new(errno: i32) -> Self {
        Self(errno)
    }
}
type Result<T> = std::result::Result<T, Error>;
trait Disk {
    fn size(&self) -> u64;
    fn block_size(&self) -> u32;
    async fn read(&mut self, block: u64, buffer: &mut [u8]) -> Result<usize>;
    async fn write(&mut self, block: u64, buffer: &[u8]) -> Result<usize>;
}

#[path = "../src/card.rs"]
mod card;
#[path = "../src/dwmmc.rs"]
mod dwmmc;
#[path = "../src/phase.rs"]
mod phase;

mod cru {
    pub struct Cru;
    impl Cru {
        pub fn set_clk_sdmmc(&self, hz: u64) -> Option<u64> {
            Some(hz)
        }
        pub fn set_sdmmc_phases(&self, _: u32, _: u32) {}
    }
}

mod dma {
    use std::cell::Cell;
    use std::ops::{Deref, DerefMut};

    // A successful read returns a blank card's data. Losing the transfer
    // leaves the actual contents of the bounce buffer visible to the driver.
    thread_local! { pub static FILLED: Cell<bool> = const { Cell::new(false) }; }
    pub struct Dma<T> {
        memory: Box<T>,
        blank: Option<Box<T>>,
    }
    impl<T> Dma<T> {
        pub fn physical(&self) -> usize {
            if self.blank.is_some() {
                0x20000
            } else {
                0x1000
            }
        }
        pub unsafe fn assume_init(self) -> Self {
            self
        }
    }
    impl<const N: usize> Dma<[[u32; 4]; N]> {
        pub fn zeroed() -> Result<Self, &'static str> {
            Ok(Self {
                memory: Box::new([[0; 4]; N]),
                blank: None,
            })
        }
    }
    impl<const N: usize> Dma<[u8; N]> {
        pub fn zeroed() -> Result<Self, &'static str> {
            Ok(Self {
                memory: Box::new([0; N]),
                blank: Some(Box::new([0; N])),
            })
        }
    }
    impl<T> Deref for Dma<T> {
        type Target = T;
        fn deref(&self) -> &T {
            if FILLED.get() {
                if let Some(card) = &self.blank {
                    return card;
                }
            }
            &self.memory
        }
    }
    impl<T> DerefMut for Dma<T> {
        fn deref_mut(&mut self) -> &mut T {
            if self.blank.is_some() {
                FILLED.set(false);
            }
            &mut self.memory
        }
    }
}

mod hw {
    use std::cell::{Cell, RefCell};
    use std::time::Duration;

    thread_local! {
        pub static COMMANDS: RefCell<Vec<(u32, u32, bool)>> = const { RefCell::new(Vec::new()) };
        pub static FAIL_ID: Cell<bool> = const { Cell::new(false) };
        pub static STALE: Cell<bool> = const { Cell::new(false) };
        pub static SDUC: Cell<bool> = const { Cell::new(false) };
        pub static CID: Cell<u32> = const { Cell::new(0x1234_5601) };
    }

    pub struct Mmio(RefCell<[u32; 128]>);
    impl Mmio {
        pub fn map(_: usize, _: usize, _: bool) -> Result<Self, String> {
            let mut regs = [0; 128];
            regs[0x70 / 4] = 1 << 7; // 32-bit FIFO and IDMAC
            Ok(Self(RefCell::new(regs)))
        }

        pub fn r32(&self, off: usize) -> u32 {
            assert!(crate::resume::HELD.get());
            let mut regs = self.0.borrow_mut();
            match off {
                0x48 => regs[0x20 / 4].min(512) / 4 << 17,
                0x100 => {
                    regs[0x20 / 4] -= 4;
                    if regs[0x20 / 4] == 0 {
                        regs[0x44 / 4] |= 8;
                    }
                    0
                }
                _ => regs[off / 4],
            }
        }

        pub fn w32(&self, off: usize, val: u32) {
            assert!(crate::resume::HELD.get());
            let mut regs = self.0.borrow_mut();
            match off {
                0 => regs[0] = val & !7, // resets complete immediately
                0x80 => regs[off / 4] = val & !1,
                0x44 | 0x8c => regs[off / 4] &= !val,
                0x2c if val & (1 << 21) != 0 => {} // update clock
                0x2c => {
                    let cmd = val & 63;
                    let dma = regs[0] & (1 << 25) != 0;
                    COMMANDS.with_borrow_mut(|trace| trace.push((cmd, regs[0x28 / 4], dma)));
                    regs[0x44 / 4] |= 4; // command complete
                    regs[0x30 / 4..=0x3c / 4].fill(0);
                    regs[0x30 / 4] = match cmd {
                        2 if FAIL_ID.replace(false) => {
                            regs[0x44 / 4] |= 1 << 8; // response timeout
                            0
                        }
                        2 => CID.get(),
                        3 => 1 << 16,
                        8 => 0x1aa,
                        9 if SDUC.get() => {
                            // CSD v3 with C_SIZE = 2^22: one 512 KiB
                            // unit beyond the 32-bit command range.
                            regs[0x3c / 4] = 2 << 30;
                            regs[0x38 / 4] = 1 << 6;
                            0
                        }
                        9 => {
                            regs[0x3c / 4] = 1 << 30;
                            0
                        } // CSD v2
                        13 => (4 << 9) | (1 << 8),
                        41 => 0xc0ff_8000,
                        55 => 1 << 5,
                        17 | 18 if dma => {
                            crate::dma::FILLED.set(!STALE.get());
                            regs[0x8c / 4] |= 2;
                            regs[0x44 / 4] |= 8;
                            0
                        }
                        24 | 25 => panic!("unexpected SD data write"),
                        _ => 0,
                    };
                }
                _ => regs[off / 4] = val,
            }
        }
    }
    pub fn poll_until(_: Duration, mut cond: impl FnMut() -> bool) -> bool {
        (0..50).any(|_| cond())
    }
    pub use poll_until as poll_backoff;
    pub fn sleep_ms(_: u64) {}
    pub struct Deadline(Cell<u32>);
    impl Deadline {
        pub fn new(_: Duration) -> Self {
            Self(Cell::new(0))
        }
        pub fn expired(&self) -> bool {
            self.0.set(self.0.get() + 1);
            self.0.get() > 1000
        }
    }
    pub struct IrqWaiter;
    impl IrqWaiter {
        pub fn wait(&mut self, _: Duration) -> bool {
            unreachable!()
        }
        pub fn ack(&mut self) {
            unreachable!()
        }
    }
}

fn host() -> dwmmc::DwMmc {
    let opts = dwmmc::Options {
        pio: false,
        high_speed: false,
        max_hz: None,
        bus_width: 4,
        fifo_depth: Some(128),
        sample_phase: None,
    };
    dwmmc::DwMmc::new(0, 4096, 200_000_000, &opts, "test".into()).unwrap()
}

#[test]
fn insertion_checks_the_same_sectors_without_writing() {
    let mut disk = host();
    disk.insert_card().unwrap();
    assert!(disk.has_dma());
    let tail = (disk.size() / 512 - card::MAX_BLOCKS_PER_CMD as u64) as u32;
    hw::COMMANDS.with_borrow(|commands| {
        let reads: Vec<_> = commands
            .iter()
            .copied()
            .filter(|c| matches!(c.0, 17 | 18))
            .collect();
        assert_eq!(reads, [(17, 0, false), (18, tail, false), (18, tail, true)]);
    });
}

#[test]
fn false_completion_on_blank_card_falls_back_to_pio() {
    let mut disk = host();
    hw::STALE.set(true);
    disk.insert_card().unwrap();
    assert!(!disk.has_dma());
}

#[test]
fn failed_reinitialization_preserves_original_geometry_and_retries() {
    let (mut recovery, _setup) = media::Recovery::open().unwrap();
    let original = media::Card {
        cid: [123; 4],
        blocks: 1024,
        sectors: true,
    };
    assert_eq!(recovery.needs_reset(), Ok(false));
    resume::GENERATION.set(None);
    assert_eq!(recovery.needs_reset(), Err(Error(EIO)));
    resume::GENERATION.set(Some(2));
    assert_eq!(recovery.needs_reset(), Ok(true));
    let mut found = media::Card::default();
    let failed = Err("tuning failed".into());
    assert_eq!(
        recovery.verify("slot", &mut found, original, failed),
        Err(Error(EIO))
    );
    assert!(found == original);
    assert_eq!(recovery.needs_reset(), Ok(true));
    // If a second suspend interrupts re-initialization, try again.
    resume::GENERATION.set(Some(3));
    assert_eq!(
        recovery.verify("slot", &mut found, original, Ok(())),
        Err(Error(EIO))
    );
    assert_eq!(recovery.needs_reset(), Ok(true));
    recovery
        .verify("slot", &mut found, original, Ok(()))
        .unwrap();
    assert_eq!(recovery.needs_reset(), Ok(false));
}

#[test]
fn identity_size_and_address_mode_must_all_match() {
    let original = media::Card {
        cid: [123; 4],
        blocks: 1024,
        sectors: true,
    };
    for mut found in [
        media::Card {
            cid: [124; 4],
            ..original
        },
        media::Card {
            blocks: 2048,
            ..original
        },
        media::Card {
            sectors: false,
            ..original
        },
    ] {
        let (mut recovery, _setup) = media::Recovery::open().unwrap();
        let mismatch = recovery.verify("slot", &mut found, original, Ok(()));
        assert_eq!(mismatch, Err(Error(ENODEV)));
        assert!(found == original);
        assert!(recovery.replaced());
        assert_eq!(recovery.needs_reset(), Err(Error(ENODEV)));
    }
}

fn complete<F: std::future::Future>(future: F) -> F::Output {
    let mut ctx = std::task::Context::from_waker(std::task::Waker::noop());
    match std::pin::pin!(future).poll(&mut ctx) {
        std::task::Poll::Ready(result) => result,
        std::task::Poll::Pending => panic!("unexpected asynchronous operation"),
    }
}

fn mounted() -> dwmmc::DwMmc {
    let mut disk = host();
    disk.insert_card().unwrap();
    hw::COMMANDS.with_borrow_mut(Vec::clear);
    disk
}

#[test]
fn same_card_resumes_only_once_per_generation() {
    let mut disk = mounted();
    let mut buf = [1; 512];
    resume::GENERATION.set(Some(1));
    for lba in [2, 3] {
        assert_eq!(complete(disk.read(lba, &mut buf)), Ok(buf.len()));
    }
    assert_eq!(buf, [0; 512]);
    hw::COMMANDS.with_borrow(|commands| {
        assert_eq!(commands.iter().filter(|cmd| cmd.0 == 2).count(), 1);
        let reads: Vec<_> = commands
            .iter()
            .filter(|cmd| cmd.0 == 17 && cmd.2)
            .map(|cmd| cmd.1)
            .collect();
        assert_eq!(reads, [2, 3]);
    });
}

#[test]
fn failed_identification_blocks_io_until_a_new_identification() {
    let mut disk = mounted();
    let size = disk.size();
    let mut buf = [0; 512];
    resume::GENERATION.set(None);
    assert_eq!(complete(disk.write(2, &buf)), Err(Error(EIO)));
    assert!(hw::COMMANDS.with_borrow(|cmds| cmds.is_empty()));
    resume::GENERATION.set(Some(1));
    hw::FAIL_ID.set(true);
    assert_eq!(complete(disk.write(2, &buf)), Err(Error(EIO)));
    assert_eq!(disk.size(), size);
    assert_eq!(complete(disk.read(2, &mut buf)), Ok(512));
    assert_eq!(
        hw::COMMANDS.with_borrow(|cmds| cmds.iter().filter(|cmd| cmd.0 == 2).count()),
        2
    );
}

#[test]
fn same_size_swap_during_sleep_cannot_reuse_a_mounted_card() {
    let mut disk = mounted();
    let size = disk.size();
    let mut buf = [1; 512];
    hw::CID.set(0xabc0_0101);
    resume::GENERATION.set(Some(1));
    assert_eq!(complete(disk.write(2, &buf)), Err(Error(ENODEV)));
    assert_eq!(disk.size(), size);
    assert!(disk.replaced());
    hw::COMMANDS.with_borrow_mut(Vec::clear);
    assert_eq!(complete(disk.read(2, &mut buf)), Err(Error(ENODEV)));
    assert_eq!(complete(disk.write(2, &buf)), Err(Error(ENODEV)));
    assert!(hw::COMMANDS.with_borrow(|cmds| cmds.is_empty()));
    // The slot driver removes the disk from the scheme before this.
    disk.remove_card();
    disk.insert_card().unwrap();
    assert!(!disk.replaced());
    assert_eq!(complete(disk.read(2, &mut buf)), Ok(512));
}

#[test]
fn a_failed_hold_never_reaches_the_card() {
    let mut disk = mounted();
    assert!(!resume::HELD.get());
    resume::DENY.set(true);
    assert_eq!(complete(disk.write(2, &[0; 512])), Err(Error(EIO)));
    assert_eq!(complete(disk.read(2, &mut [0; 512])), Err(Error(EIO)));
    assert!(hw::COMMANDS.with_borrow(|cmds| cmds.is_empty()));
    assert!(!resume::HELD.get());
    resume::DENY.set(false);
    assert_eq!(complete(disk.read(2, &mut [0; 512])), Ok(512));
    assert!(!resume::HELD.get());
}

#[test]
fn address_limits_cover_the_whole_command_in_both_modes() {
    for (sectors, stride) in [(true, 1u64), (false, 512)] {
        let capacity = (1u64 << 32) / stride;
        let mut card = media::Card {
            sectors,
            ..media::Card::default()
        };
        assert!(card.check_capacity().is_err());
        card.blocks = capacity;
        card.check_capacity().unwrap();
        assert_eq!(
            card.command_arg(capacity - 2, 2),
            Some(((capacity - 2) * stride) as u32)
        );
        assert_eq!(card.command_arg(capacity - 1, 2), None);
        assert_eq!(card.command_arg(0, 0), None);
        assert_eq!(card.command_arg(u64::MAX, 2), None);
        card.blocks += 1;
        assert!(card.check_capacity().is_err());
        assert_eq!(card.command_arg(capacity - 1, 2), None);
        assert_eq!(card.command_arg(capacity, 1), None);
        card.blocks = u64::MAX;
        assert!(card.check_capacity().is_err());
    }
}

#[test]
fn sduc_beyond_two_tib_stops_before_selection_and_data_commands() {
    hw::SDUC.set(true);
    let mut disk = host();
    assert!(disk.insert_card().unwrap_err().contains("32-bit sector"));
    hw::COMMANDS.with_borrow(|cmds| {
        assert_eq!(cmds.last().map(|cmd| cmd.0), Some(9));
        assert!(cmds
            .iter()
            .all(|cmd| !matches!(cmd.0, 7 | 17 | 18 | 24 | 25)));
    });
}

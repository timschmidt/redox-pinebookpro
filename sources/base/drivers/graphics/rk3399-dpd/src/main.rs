//! On-demand Pinebook Pro USB-C display transmitter. The power and USB
//! services own the clocks and the shared PHY respectively. This process
//! maps only the Cadence transmitter, after a successful power lease.

mod controller;
mod video;

use common::{MemoryType, PhysBorrowed, Prot};
use controller::{Bus, Controller, FIRMWARE_SIZE};
use sha2::{Digest, Sha256};
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::FileExt;
use std::time::{Duration, Instant};

const FIRMWARE: &str = "/usr/lib/firmware/rockchip/dptx.bin";
const DIGEST: &str = "203c5f061fb5075e4ca5398f8becc74e7cc450b494af857da5400788a7eae20b";
const POWER: &str = "/scheme/power/displayport";
const PHY: &str = "/scheme/usb.fe800000_xhci/dp";
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

struct Apb {
    pages: PhysBorrowed,
    start: Instant,
}

impl Apb {
    fn map() -> Result<Self> {
        let pages = PhysBorrowed::map(0xfec0_0000, 0x28000, Prot::RW, MemoryType::DeviceMemory)
            .map_err(|e| format!("map Cadence APB: {e}"))?;
        Ok(Self {
            pages,
            start: Instant::now(),
        })
    }

    fn reg(&self, offset: usize) -> *mut u32 {
        assert!(offset % 4 == 0 && offset <= self.pages.mapped_len() - 4);
        self.pages.as_ptr().cast::<u8>().wrapping_add(offset).cast()
    }
}

impl Bus for Apb {
    fn read(&self, reg: usize) -> u32 {
        unsafe { self.reg(reg).read_volatile() }
    }
    fn write(&self, reg: usize, value: u32) {
        unsafe { self.reg(reg).write_volatile(value) }
    }
    fn micros(&self) -> u64 {
        self.start.elapsed().as_micros() as u64
    }
    fn delay(&self, us: u64) {
        std::thread::sleep(Duration::from_micros(us));
    }
}

fn firmware() -> Result<Vec<u8>> {
    let mut image = Vec::with_capacity(FIRMWARE_SIZE + 1);
    File::open(FIRMWARE)
        .map_err(|e| format!("{FIRMWARE}: {e}"))?
        .take(FIRMWARE_SIZE as u64 + 1)
        .read_to_end(&mut image)?;
    controller::validate_layout(&image)?;
    if format!("{:x}", Sha256::digest(&image)) != DIGEST {
        return Err("dptx.bin differs from the pinned Rockchip 3.1 image".into());
    }
    Ok(image)
}

fn acquire(path: &str) -> Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(|e| format!("open {path}: {e}").into())
}

fn snapshot(file: &File) -> Result<String> {
    let mut bytes = [0; 256];
    let n = file.read_at(&mut bytes, 0)?;
    if n == bytes.len() || !bytes[..n].ends_with(b"\n") {
        return Err("incomplete display status".into());
    }
    Ok(std::str::from_utf8(&bytes[..n])?.to_owned())
}

fn field<'a>(text: &'a str, name: &str) -> Result<&'a str> {
    let mut values = text.lines().filter_map(|line| line.strip_prefix(name));
    let value = values.next().ok_or_else(|| format!("missing {name}"))?;
    if values.next().is_some() {
        return Err(format!("ambiguous {name}").into());
    }
    Ok(value)
}

fn connection(phy: &File, power: &File, session: u64) -> Result<(bool, u32)> {
    let state = snapshot(phy)?;
    let reverse = match field(&state, "orientation=")? {
        "normal" => false,
        "reverse" => true,
        _ => return Err("unknown USB-C orientation".into()),
    };
    if field(&state, "dp_pin=")? != "D"
        || field(&state, "dp_hpd=")? != "1"
        || field(&state, "dp_session=")?.parse::<u64>()? != session
        || field(&snapshot(power)?, "dp_session=")?.parse::<u64>()? != session
    {
        return Err("USB-C display connection changed".into());
    }
    Ok((reverse, field(&state, "dp_irq_count=")?.parse()?))
}

#[derive(Clone, Copy)]
enum Action {
    Probe,
    Train,
    Mirror(Option<Duration>),
}

fn run(action: Action, image: &[u8]) -> Result<()> {
    let mut power = acquire(POWER)?;
    let ready = snapshot(&power)?;
    let session = field(&ready, "dp_session=")?.parse::<u64>()?;
    if session == 0 || field(&ready, "core_mhz=")? != "100" {
        return Err("invalid transmitter clock or USB-C session".into());
    }
    common::init();
    let (mut controller, version) = Controller::boot(Apb::map()?, image)?;
    println!("firmware_version={version:08x}");
    let phy = acquire(PHY)?;
    let result = (|| -> Result<()> {
        let (reverse, _) = connection(&phy, &power, session)?;
        power.write_all(b"hpd")?;
        controller.host(reverse)?;
        let caps = controller.dpcd::<16>(0)?;
        let edid = controller.edid(0)?;
        connection(&phy, &power, session)?;
        println!(
            "dpcd_rev={:02x} max_rate_code={:02x} max_lanes={}",
            caps[0],
            caps[1],
            caps[2] & 31
        );
        // Keep monitor and adapter serial numbers out of boot logs.
        println!("edid={}.{} extensions={}", edid[18], edid[19], edid[126]);
        if !matches!(action, Action::Probe) {
            let link = controller.train(|| {
                connection(&phy, &power, session)
                    .map(|_| ())
                    .map_err(|e| e.to_string())
            })?;
            println!(
                "trained_lanes={} symbol_khz={}",
                link.lanes, link.symbol_khz
            );
            if let Action::Mirror(duration) = action {
                power.write_all(b"panel")?;
                let panel = snapshot(&power)?;
                let raster = video::Raster {
                    htotal: field(&panel, "htotal=")?.parse()?,
                    vtotal: field(&panel, "vtotal=")?.parse()?,
                    pixel_khz: field(&panel, "pixel_khz=")?.parse()?,
                };
                println!("panel={raster:?}");
                let mode = raster.select(&edid, |n| controller.edid(n))?;
                connection(&phy, &power, session)?;
                mode.configure(&mut controller, link)?;
                power.write_all(format!("mirror {}", mode.positive).as_bytes())?;
                // Allow VOPL to latch the route at the next frame boundary.
                std::thread::sleep(Duration::from_millis(40));
                let (_, mut irqs) = connection(&phy, &power, session)?;
                controller.check_link(link)?;
                controller.send(12, &[1])?;
                println!("mirroring=1920x1080");
                let start = Instant::now();
                let mut last = start;
                let monitor = (|| -> Result<()> {
                    while duration.is_none_or(|limit| start.elapsed() < limit) {
                        std::thread::sleep(Duration::from_millis(50));
                        let (_, current) = connection(&phy, &power, session)?;
                        if current != irqs || last.elapsed() >= Duration::from_secs(1) {
                            controller.check_link(link)?;
                            if current != irqs && controller.edid(0)? != edid {
                                return Err("display changed during mirror".into());
                            }
                            irqs = current;
                            last = Instant::now();
                        }
                    }
                    Ok(())
                })();
                let idle = controller.send(12, &[0]);
                monitor?;
                idle?;
            }
        }
        Ok(())
    })();
    let off = power.write_all(b"off");
    drop(phy);
    let standby = controller.standby();
    result?;
    off?;
    standby?;
    Ok(())
}

fn main() -> std::process::ExitCode {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let result = (|| -> Result<()> {
        match args.as_slice() {
            [arg] if arg == "--check-firmware" => {
                firmware()?;
                println!("RK3399 DPTX firmware 3.1 verified");
                Ok(())
            }
            [arg] if arg == "--probe" => run(Action::Probe, &firmware()?),
            [arg] if arg == "--train" => run(Action::Train, &firmware()?),
            [arg] if arg == "--mirror" => run(Action::Mirror(None), &firmware()?),
            [arg, secs] if arg == "--mirror" => {
                let seconds = secs.parse::<std::num::NonZeroU64>()?;
                run(
                    Action::Mirror(Some(Duration::from_secs(seconds.get()))),
                    &firmware()?,
                )
            }
            _ => Err(
                "usage: rk3399-dpd --check-firmware | --probe | --train | --mirror [SECONDS]"
                    .into(),
            ),
        }
    })();
    match result {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("rk3399-dpd: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}

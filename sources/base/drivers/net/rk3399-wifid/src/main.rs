//! Pinebook Pro Wi-Fi driver: Broadcom BCM43456 (AP6256 module) on the
//! RK3399 SDIO0 controller, with the vendor firmware (brcmfmac protocol).
//!
//! `rk3399-wifid --probe` brings the chip up from a shell and logs what it
//! finds, without registering a network scheme.

use std::process;
use std::time::Duration;

use log::{error, info, warn};

mod backplane;
mod board;
mod bus;
mod chip;
mod crypto;
mod ctl;
mod fw;
mod hw;
mod net;
mod sdio;
mod wl;

use backplane::{Backplane, FUNC1, SBSDIO_FUNC1_CHIPCLKCSR};
use hw::poll_until;

const F1_BLOCK_SIZE: usize = 64;
const SBSDIO_FORCE_ALP: u8 = 0x01;
const SBSDIO_ALP_AVAIL_REQ: u8 = 0x08;
const SBSDIO_FORCE_HW_CLKREQ_OFF: u8 = 0x20;
const SBSDIO_ALP_AVAIL: u8 = 0x40;
/// ChipCommon is at the start of the enumeration space; its first register
/// is the chip id.
const SI_ENUM_BASE: u32 = 0x1800_0000;

fn bring_up(dtb: &[u8]) -> Result<(Backplane, u16, Option<String>), String> {
    let fdt: board::Fdt<'_> =
        fdt::Fdt::new_unaligned(dtb).map_err(|e| format!("bad device tree: {e:?}"))?;
    let wifi = board::find_wifi(&fdt).ok_or("no SDIO Wi-Fi controller in the device tree")?;
    info!(
        "SDIO Wi-Fi on {} at {:#x}, {}-bit{}",
        wifi.name,
        wifi.reg,
        wifi.bus_width,
        if wifi.high_speed { ", high speed" } else { "" }
    );
    log::debug!("{wifi:?}");

    board::apply_pinmux(&wifi.pins)?;
    board::apply_pinmux(&wifi.reset_pins)?;
    let ciu_hz = board::setup_clocks(u64::from(sdio::HS_CLOCK_HZ))?;
    board::power_cycle(&wifi, 50)?;

    let mut host = sdio::SdioHost::new(wifi.reg, wifi.size, ciu_hz, wifi.fifo_depth)?;
    let card = host.init_card(wifi.bus_width, wifi.high_speed)?;
    if let Some(hz) = std::env::var("WIFI_SDIO_HZ")
        .ok()
        .and_then(|v| v.parse().ok())
    {
        host.set_clock(hz)
            .map_err(|e| format!("WIFI_SDIO_HZ clock change failed: {e:?}"))?;
    }
    info!(
        "SDIO card: {} functions, vendor {:#06x} device {:#06x}, {} at {} Hz",
        card.functions,
        card.vendor,
        card.device,
        if card.high_speed {
            "high speed"
        } else {
            "default speed"
        },
        host.clock_hz()
    );

    // Enable function 1 and wait until it is ready.
    host.write8(0, sdio::CCCR_IOEX, 1 << FUNC1)
        .map_err(|e| format!("enabling F1 failed: {e:?}"))?;
    let mut ready = 0;
    if !poll_until(Duration::from_millis(500), || {
        ready = host.read8(0, sdio::CCCR_IORX).unwrap_or(0);
        ready & (1 << FUNC1) != 0
    }) {
        return Err(format!("F1 never became ready (IORx {ready:#x})"));
    }
    host.set_block_size(FUNC1, F1_BLOCK_SIZE)
        .map_err(|e| format!("setting F1 block size failed: {e:?}"))?;

    // Request the ALP clock so the backplane can be accessed.
    let req = SBSDIO_FORCE_HW_CLKREQ_OFF | SBSDIO_ALP_AVAIL_REQ;
    host.write8(FUNC1, SBSDIO_FUNC1_CHIPCLKCSR, req)
        .map_err(|e| format!("CHIPCLKCSR write failed: {e:?}"))?;
    let mut csr = 0;
    if !poll_until(Duration::from_millis(500), || {
        csr = host.read8(FUNC1, SBSDIO_FUNC1_CHIPCLKCSR).unwrap_or(0);
        csr & SBSDIO_ALP_AVAIL != 0
    }) {
        return Err(format!(
            "ALP clock never became available (CHIPCLKCSR {csr:#x})"
        ));
    }
    host.write8(
        FUNC1,
        SBSDIO_FUNC1_CHIPCLKCSR,
        SBSDIO_FORCE_HW_CLKREQ_OFF | SBSDIO_FORCE_ALP,
    )
    .map_err(|e| format!("CHIPCLKCSR force ALP failed: {e:?}"))?;
    info!("ALP clock available (CHIPCLKCSR {csr:#04x})");

    let mut bp = Backplane::new(host);
    let id = bp
        .read32(SI_ENUM_BASE)
        .map_err(|e| format!("chip id read failed: {e:?}"))?;
    info!(
        "chip id {:#06x} rev {} package {} cores {} type {} (raw {id:#010x})",
        id & 0xffff,
        (id >> 16) & 0xf,
        (id >> 20) & 0xf,
        (id >> 24) & 0xf,
        if (id >> 28) & 0xf == 1 { "AXI" } else { "SB" }
    );
    Ok((bp, card.device, wifi.irq))
}

fn read_fw(name: &str) -> Result<Vec<u8>, String> {
    let path = format!("{}/{name}", fw::FW_DIR);
    std::fs::read(&path).map_err(|e| format!("cannot read {path}: {e}"))
}

/// Everything bringing the chip up reads from files, kept so the chip can
/// be restarted after a system suspend (from the null namespace).
pub struct Blobs {
    dtb: Vec<u8>,
    image: Vec<u8>,
    nvram: Vec<u8>,
    clm: Option<Vec<u8>>,
}

impl Blobs {
    fn load() -> Result<Self, String> {
        Ok(Self {
            dtb: board::read_dtb().ok_or("no device tree")?,
            image: read_fw("brcmfmac43456-sdio.bin")?,
            nvram: fw::nvram_blob(&read_fw("brcmfmac43456-sdio.txt")?)?,
            clm: read_fw("brcmfmac43456-sdio.clm_blob").ok(),
        })
    }
}

/// Bring the chip up, download the firmware and start the station.
pub fn start_firmware(blobs: &Blobs) -> Result<(wl::Wl, Option<String>), String> {
    let (bp, device, irq) = bring_up(&blobs.dtb)?;
    let bus = bus::Bus::start(bp, device, &blobs.image, &blobs.nvram)?;
    Ok((wl::Wl::init(bus, blobs.clm.as_deref())?, irq))
}

const CONFIG: &str = "/etc/net/wifi.conf";

/// `ssid=` and `psk=` lines (psk: 8-63 character passphrase or 64 hex
/// digits; absent for an open network).
/// `power_save=on|off` from the config (default on).
fn power_save_setting(text: &str) -> bool {
    text.lines()
        .filter_map(|l| l.trim().strip_prefix("power_save="))
        .last()
        .is_none_or(|v| !matches!(v.trim(), "off" | "0" | "no" | "false"))
}

fn read_config(text: &str) -> Option<wl::Network> {
    let mut ssid = None;
    let mut psk = None;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('#') {
            continue;
        }
        if let Some(v) = line.strip_prefix("ssid=") {
            ssid = Some(v.as_bytes().to_vec());
        } else if let Some(v) = line.strip_prefix("psk=") {
            psk = Some(v.as_bytes().to_vec()).filter(|p| !p.is_empty());
        }
    }
    let ssid = ssid.filter(|s| !s.is_empty() && s.len() <= 32)?;
    Some(wl::Network {
        ssid,
        passphrase: psk,
    })
}

fn probe() -> Result<(), String> {
    let (_resume, _access) = common::resume::ResumeGate::open().map_err(|e| e.to_string())?;
    let (mut wl, _irq) = start_firmware(&Blobs::load()?)?;
    let e = |err| format!("{err:?}");
    wl.start_scan().map_err(e)?;
    while wl.scanning() {
        wl.poll().map_err(e)?;
        hw::sleep_ms(10);
    }
    if let Ok(ssid) = std::env::var("WIFI_SSID") {
        let psk = std::env::var("WIFI_PSK").ok();
        wl.configure(Some(wl::Network {
            ssid: ssid.into_bytes(),
            passphrase: psk.map(String::into_bytes),
        }));
        let start = std::time::Instant::now();
        while !wl.is_up() && start.elapsed() < std::time::Duration::from_secs(30) {
            wl.poll().map_err(e)?;
            hw::sleep_ms(10);
        }
        if !wl.is_up() {
            return Err("did not connect".into());
        }
        if let Some(ip) = std::env::var("WIFI_ARP")
            .ok()
            .and_then(|v| v.parse::<std::net::Ipv4Addr>().ok())
        {
            // ARP request "who has ip, tell 0.0.0.0" (an ARP probe).
            let mut f = vec![0xffu8; 6];
            f.extend_from_slice(&wl.mac);
            f.extend_from_slice(&[0x08, 0x06, 0, 1, 0x08, 0, 6, 4, 0, 1]);
            f.extend_from_slice(&wl.mac);
            f.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
            f.extend_from_slice(&ip.octets());
            for _ in 0..3 {
                if let Err(err) = wl.bus.send_data(&f) {
                    log::warn!("ARP send failed: {err:?}");
                }
                hw::sleep_ms(300);
                wl.poll().map_err(e)?;
            }
        }
        // WIFI_PING=src_ip,dst_ip,size,...: ICMP echo requests to the AP's
        // MAC (the BSSID), to test frame sizes without the network stack.
        if let Ok(spec) = std::env::var("WIFI_PING") {
            let parts: Vec<&str> = spec.split(',').collect();
            let src: std::net::Ipv4Addr = parts[0].parse().map_err(|_| "bad WIFI_PING src")?;
            let dst: std::net::Ipv4Addr = parts[1].parse().map_err(|_| "bad WIFI_PING dst")?;
            let wl::Link::Up(ap) = wl.link.clone() else {
                return Err("link down".into());
            };
            for (seq, size) in parts[2..]
                .iter()
                .filter_map(|p| p.parse::<usize>().ok())
                .enumerate()
            {
                let f = icmp_echo(&wl.mac, &ap, src, dst, seq as u16, size);
                let before = wl.bus.stats.rx_data;
                if let Err(err) = wl.bus.send_data(&f) {
                    log::warn!("ping send failed: {err:?}");
                }
                let start = std::time::Instant::now();
                let mut reply = None;
                while start.elapsed() < std::time::Duration::from_secs(2) && reply.is_none() {
                    wl.poll().map_err(e)?;
                    while let Some(r) = wl.bus.rx.pop_front() {
                        if r.len() > 34 && r[12..14] == [8, 0] && r[23] == 1 && r[34] == 0 {
                            reply = Some(r.len());
                        }
                    }
                    hw::sleep_ms(2);
                }
                info!(
                    "ping {size} bytes payload: frame {} bytes, reply {:?} after {:?} (rx_data +{})",
                    f.len(),
                    reply,
                    start.elapsed(),
                    wl.bus.stats.rx_data - before
                );
            }
        }
        // Watch the link for a while and count received frames.
        let start = std::time::Instant::now();
        let mut frames = 0;
        while start.elapsed() < std::time::Duration::from_secs(10) {
            wl.poll().map_err(e)?;
            while let Some(f) = wl.bus.rx.pop_front() {
                frames += 1;
                if frames <= 5 {
                    info!(
                        "rx {} bytes: dst {} src {} type {:02x}{:02x}",
                        f.len(),
                        wl::mac_str(&f[0..6]),
                        wl::mac_str(&f[6..12]),
                        f[12],
                        f[13]
                    );
                }
            }
            hw::sleep_ms(10);
        }
        info!(
            "received {frames} frames in 10 s; link {:?}; {:?}",
            wl.link, wl.bus.stats
        );
    }
    Ok(())
}

fn csum(b: &[u8]) -> u16 {
    let mut sum: u32 = b
        .chunks(2)
        .map(|c| u32::from(u16::from_be_bytes([c[0], *c.get(1).unwrap_or(&0)])))
        .sum();
    while sum > 0xffff {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

fn icmp_echo(
    mac: &[u8; 6],
    dst_mac: &[u8; 6],
    src: std::net::Ipv4Addr,
    dst: std::net::Ipv4Addr,
    seq: u16,
    size: usize,
) -> Vec<u8> {
    let mut icmp = vec![8, 0, 0, 0, 0x12, 0x34];
    icmp.extend_from_slice(&seq.to_be_bytes());
    icmp.extend((0..size).map(|i| i as u8));
    let c = csum(&icmp);
    icmp[2..4].copy_from_slice(&c.to_be_bytes());
    let total = 20 + icmp.len();
    let mut ip = vec![
        0x45,
        0,
        (total >> 8) as u8,
        total as u8,
        0,
        1,
        0x40,
        0,
        64,
        1,
        0,
        0,
    ];
    ip.extend_from_slice(&src.octets());
    ip.extend_from_slice(&dst.octets());
    let c = csum(&ip);
    ip[10..12].copy_from_slice(&c.to_be_bytes());
    let mut f = dst_mac.to_vec();
    f.extend_from_slice(mac);
    f.extend_from_slice(&[0x08, 0x00]);
    f.extend_from_slice(&ip);
    f.extend_from_slice(&icmp);
    f
}

fn main() {
    common::init();
    if std::env::args().nth(1).as_deref() == Some("--probe") {
        common::setup_logging(
            "net",
            "dt",
            "rk3399-wifid",
            log::LevelFilter::Debug,
            common::file_level(),
        );
        match probe() {
            Ok(()) => info!("probe done"),
            Err(e) => {
                error!("probe failed: {e}");
                process::exit(1);
            }
        }
        return;
    }
    daemon::Daemon::new(daemon);
}

fn daemon(daemon: daemon::Daemon) -> ! {
    common::setup_logging(
        "net",
        "dt",
        "rk3399-wifid",
        common::output_level(),
        common::file_level(),
    );
    if common::driver_disabled("rk3399-wifid") {
        info!("disabled by DRIVER_DISABLE");
        daemon.ready();
        process::exit(0);
    }
    let power = match common::resume::ResumeGate::open() {
        Ok(power) => power,
        Err(err) => {
            error!("cannot monitor device power: {err}");
            daemon.ready();
            process::exit(1);
        }
    };
    let started = Blobs::load().and_then(|blobs| Ok((start_firmware(&blobs)?, blobs)));
    let ((mut wl, irq), blobs) = match started {
        Ok(v) => v,
        Err(e) => {
            error!("{e}");
            daemon.ready();
            process::exit(0);
        }
    };
    // Kept open for the wifi scheme, which rewrites it when the user picks
    // a network, after the daemon has left its namespace.
    let config = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(CONFIG)
        .inspect_err(|err| warn!("cannot open {CONFIG} for writing: {err}"))
        .ok();
    let mut power_save = true;
    let network = match std::fs::read_to_string(CONFIG) {
        Ok(text) => {
            power_save = power_save_setting(&text);
            if !power_save {
                info!("power save off");
                if let Err(err) = wl.set_power_save(false) {
                    warn!("cannot turn power save off: {err:?}");
                }
            }
            read_config(&text)
        }
        Err(err) => {
            info!("no {CONFIG} ({err}); not joining a network");
            None
        }
    };
    match &network {
        Some(n) => info!(
            "configured network \"{}\" ({})",
            String::from_utf8_lossy(&n.ssid),
            if n.passphrase.is_some() {
                "WPA2-PSK"
            } else {
                "open"
            }
        ),
        None => {
            // Show what is around, to help writing the config.
            wl.log_scan = true;
            let _ = wl.start_scan();
        }
    }
    let joining = network.is_some();
    wl.configure(network);
    if joining {
        // dhcpd starts right after the network stack and tries once, so
        // give the link a chance to come up before reporting ready.
        let start = std::time::Instant::now();
        while !wl.is_up() && start.elapsed() < Duration::from_secs(15) {
            if let Err(err) = wl.poll() {
                error!("{err:?}");
                break;
            }
            hw::sleep_ms(10);
        }
        if !wl.is_up() {
            log::warn!("link not up yet; continuing in the background");
        }
    }
    net::run(
        daemon,
        wl,
        irq,
        config,
        net::Restart { blobs, power_save },
        power,
    )
}

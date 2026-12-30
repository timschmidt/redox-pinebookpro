# Redox on Pinebook Pro

[Build a bootable board image](docs/recovery.md) · [Image verification and build inputs](docs/verification/README.md) · [Hardware checks still needed](docs/board-checks.md) · [Patch queue](upstream/README.md)

This port of Redox OS runs on the PINE64 Pinebook Pro (Rockchip RK3399).
The laptop boots from eMMC to the Orbital desktop with all six CPUs,
a persistent RedoxFS root, keyboard, touchpad, backlight, audio, Wi-Fi,
Bluetooth and USB. The SD card holds user data. The [405-package full installation](docs/board-checks.md#full-installation-on-emmc)
in slot A is confirmed and selected by default. Slot B retains the
previous full system. Check the running slot before following the
[staging examples](docs/diagnostic-trial.md).
Read the [battery and supply observations](docs/board-checks.md#battery-and-external-power)
before relying on the charge indicator or testing on external power.

Boot chain: the laptop's existing U-Boot (eMMC sectors 64–65535; its
`u-boot.itb` now carries TF-A v2.16.0, see [Firmware](#firmware)) → UEFI → Redox bootloader on the eMMC's EFI partition → Redox
kernel → initfs → RedoxFS root on the eMMC. U-Boot tries USB, then the SD
card, then the eMMC, so a bootable Redox SD card still takes precedence.

The kernel starts 18.3 s after power-on: TF-A and U-Boot take 12.9 s, the
boot menu waits 3 s, and the bootloader loads the kernel and initfs in
2 s. The bootloader passes its timings to the kernel as `BOOT_TIMES_MS`,
`BOOT_FS_MS` and `BOOT_READS` (see `/scheme/sys/log`).

## Current state (verified on hardware)

| Area | State |
| --- | --- |
| CPU / SMP | All 6 cores (4× A53, 2× A72; `/scheme/sys/cpu` and `lscpu` list each core's model and the crypto extensions), GICv3, generic timer, PSCI. TLB shootdown uses broadcast `tlbi …is` (ARMv8.0 has no LSE; lock backoff avoids LL/SC livelock). The scheduler ticks every 10 ms, and each core's timer also fires for its next sleeper, so sleeps end on time instead of at the next tick (a 2 ms `nanosleep` takes 2.01 ms; it took 17 ms). |
| CPU frequency | `rk3399-powerd` scales each cluster between the Linux OPPs every 20 ms from its load in `/scheme/sys/stat` (an ondemand governor: top speed above 60% busy, slowing down after 300 ms). LITTLE runs from 600 to 1416 MHz and big from 600 to 1800 MHz; at idle both sit at 600 MHz. Supply voltages change with them: the driver raises the supply before speeding up (RK808 BUCK2, SYR827). The top speed steps down at 70/75/80 °C. `/scheme/power/thermal` shows the current clocks. `DRIVER_DISABLE=cpufreq` keeps U-Boot's 600 MHz. |
| Thermal | TSADC CPU temperature in `/scheme/power/thermal`, checked every 2 s; powers off after two readings at or above 95 °C. Six busy cores settle around 55 °C at full speed. |
| Serial console | UART2, 1.5 Mbaud, login shell. Magic keys: 3× Ctrl-\\ resets the board, 3× Ctrl-] prints a per-CPU liveness report with CoreSight PC samples. |
| Watchdog | RK3399 watchdog. Its first timeout prints the hang report on CPU 1; its second resets the board. |
| Display | 1920×1080 firmware (GOP) framebuffer via `vesad`; Orbital desktop. Backlight brightness: `echo 50 > /scheme/power/backlight` (PWM0, percent). OpenGL is GPU-accelerated (see GPU); programs linked to OSMesa directly still use the software renderer (llvmpipe). |
| Keyboard / touchpad | Internal USB HID devices on the OHCI controller (`ohcid` + `usbhidd`). `ohcid` takes completion interrupts from the device tree (`/scheme/irq/phandle-1/0,28,4,0`), so input does not depend on polling. The Fn keys work: Fn+F1/F2 step the backlight by 10 %, and mute and volume down/up change the system volume (via Orbital); USB keyboards' consumer-page media keys are mapped too. [Physical key presses](docs/board-checks.md#attended-lid-and-input-checks-december-30-2026-utc) verified both Caps Lock letter case in `inputd` and the keyboard LED driven by `usbhidd` with SET_REPORT. The kernel's GICv3 runs in EOImode 1: an interrupt waiting for its driver no longer blocks other interrupts on that CPU. |
| USB 2 | `ohcid` drives both RK3399 USB2 hosts from the device tree: the EHCI controllers (generic-ehci) for high speed, and the companion OHCI controllers (generic-ohci) for full/low speed devices on the root ports, which EHCI hands over (the internal keyboard). The right USB-A port and the webcam sit behind a GL850G hub at 480 Mbit/s. A USB flash drive there reads at about 30 MB/s. A [mouse worked after attachment and reconnection](docs/board-checks.md#attended-lid-and-input-checks-december-30-2026-utc) on the right port. Its speed was not captured, so coverage of full/low speed split transactions remains unconfirmed. Hub ports are enumerated one at a time. The webcam is described in its own row below. `DRIVER_DISABLE=ehcid` falls back to OHCI only. |
| USB 3 ports | `xhcid --dt` drives both DWC3 controllers. The left USB-A port runs at USB 3 SuperSpeed: `xhcid` brings up its Type-C PHY (`tcphy.rs`). USB flash drives work through `usbscsid` (`/scheme/disk.usb-…+<port>-scsi`, port 2 at SuperSpeed and port 1 at high speed), reading at 65–95 MB/s at SuperSpeed and 27–33 MB/s at high speed. Completions are interrupt-driven (`DRIVER_DISABLE=xhcid-irq` polls instead). Root ports are debounced and retried on attach, and a SuperSpeed link stuck in SS.Inactive or Compliance mode gets a warm reset. `xhcid` serves its scheme from several threads, so a transfer that waits on a device does not hold up the others. |
| USB-C | `rk3399-powerd` drives the FUSB302: it detects what is plugged in (DRP toggling), switches the port's 5 V on for a device (after checking its Rd and that nothing else drives VBUS) and off again on removal, suspend and power-off, and reports the state and plug orientation in `/scheme/power/typec`. `xhcid` sets up Type-C PHY 0 for that orientation, so devices run at SuperSpeed. The PHY starts out in the normal orientation; when a device turns up the other way round, `xhcid` sets the PHY up again and has `rk3399-powerd` replug the port (tested by starting in the wrong orientation on purpose). Writing `replug` to `/scheme/power/typec` power-cycles the port; `xhcid` then detaches the device and enumerates it again (tested repeatedly with the Ethernet adapter). Charger detection and the experimental [5 V USB PD sink and one-shot source](docs/usb-c.md) await physical testing. Negotiation is off by default. [DisplayPort discovery and two-lane negotiation](docs/usb-c.md#displayport-discovery) feed a manual [1080p mirror driver](docs/displayport.md). Register and protocol tests run on the host. Physical video output is unverified. |
| USB Ethernet | `usbnetd` drives CDC ECM and CDC NCM adapters (`/scheme/network.<controller>.<port>`). NCM batches frames into transfer blocks (NTB16) sized from the device's NTB parameters. When a device offers both, `usbnetd` picks ECM: the RTL8156 receives in its NCM configuration, but nothing it sends there reaches the wire. `netstack` takes every adapter, including ones plugged in later: it checks for new network schemes every 2 s and names them eth0–eth3 (Wi-Fi is eth0 when it is up at boot). It also drops adapters that disappear, with their routes. `dhcpd` configures any interface that has no address and resends Discover after 2, 4, 8 and 16 s; while it runs, netstack keeps DHCP on that adapter. The newest default route wins. Tested with a Plugable 2.5G adapter (RTL8156) on the USB-C port, at SuperSpeed on a wired LAN. It gets an address about 15 s after it appears, while Wi-Fi keeps its own subnet, and https and ping work through it. Measured (2026-12-14): 50 MiB host to board over TCP in 19–23 s (18.5–21.7 Mbit/s). (It used to stall for good seconds into any transfer, which was an `xhcid` interrupt bug; see Notes.) Replugging works: when an adapter's driver goes away, `netstack` drops the link and opens the new driver under the same name (cycling USB-C VBUS with `echo replug > /scheme/power/typec`, eth1 was back with its DHCP address in under 41 s). A physical unplug is untested. The netstack log is in `/scheme/logging/net/stack/netstack.log`. |
| SD card | `rk3399-mmcd` (DesignWare MMC): read/write; storage mounted at `/scheme/sdcard` (`~/SD`), or the root when booting Redox from the card. The card runs at 50 MHz high speed: the driver sets clk_sdmmc and the clock phases like Linux, and overrides U-Boot's 20 MHz `max-frequency` with `--max-khz 50000`. Block transfers use the controller's internal DMA, checked against PIO with read-only transfers on the card's last 128 KiB. The driver waits for DMA completion on the controller interrupt and sleeps through card busy periods, so I/O does not keep a CPU spinning. Cold file reads run at about 17-18 MB/s, writes at about 4 MB/s. No UHS modes (SDR50/104 need 1.8 V signalling and tuning). |
| [SPI flash](docs/storage.md#spi1-boot-flash) | `rk3399-spinord` drives the 16 MiB GigaDevice GD25Q128 on SPI1 (Rockchip SPI controller, polled, 9.9 MHz from the device tree's limit). `/scheme/spinor/flash` is the whole chip: anyone may read it (about 890 KiB/s), root may write at any offset; sectors are erased only when needed, only changed pages are programmed, and every written sector is read back. `/scheme/spinor/info` shows the JEDEC ID and write counts. The chip ships blank. The boot ROM tries SPI flash before the eMMC, so a U-Boot written to its start (idbloader at offset 0) would boot from there. Writes were tested near the end of the chip only. |
| eMMC | `rk3399-mmcd emmc --rw` (Arasan SDHCI 5.1) runs in the initfs, so the root filesystem can live on the eMMC. It uses ADMA2 with completion interrupts at HS200 timing: 198 MHz, 8 bits wide, with SDHCI hardware tuning (re-run after transfer errors). If HS200 fails it falls back to High Speed at 49.5 MHz. The driver sets clk_emmc to 198 MHz like Linux; U-Boot leaves 24.75 MHz. Raw reads run at 58 MB/s with 1 MiB requests (41 MB/s at 128 KiB, 14 MB/s at 4 KiB); file writes run at about 41 MB/s. Writes to sectors 34–65535 (idbloader and U-Boot) are always refused. Erase, write-protect and lock commands are never sent. Without `--rw` the device is read-only. RedoxFS keeps recently read file records decompressed (16 MiB): files are stored lz4-compressed in 128 KiB records, and every read, however small, used to decompress a whole record. Changes are committed in batches: RedoxFS made every request that changed something (each `write`, create, chmod, rename, unlink) a complete copy-on-write commit, about 3.4 ms on this eMMC whatever its size. `cp` of 32 MiB took 13.6 s and now takes 2.5 s; 32 MiB in 8 KiB writes went from 11.5 s to 1.6 s; creating 300 small files takes 0.85 s and `git init`, `add` and `commit` of the Lua source 3.5 s. Changes reach the disk at 4 MiB, on `fsync`, at unmount, or about a second after the first uncommitted one. They are committed as one transaction, so a crash loses at most that second and leaves the filesystem as of the last commit, never half of a rename or a file. If a filesystem daemon dies, processes waiting on it get `ENODEV` (they used to hang until killed). |
| Battery / AC / RTC | `rk3399-powerd` serves the CW2015 gauge, DC-in detect and RK808 RTC through `/scheme/power/{battery,ac,rtc}`. Without a gauge profile or above the design maximum it reports unknown capacity and status. The DC input stayed asserted after unplugging. See the [physical readings and power check](docs/board-checks.md#battery-and-external-power). The RTC sets the system clock at boot. Root can set it with `echo time=2026-12-09T12:00:00Z > /scheme/power/rtc`. |
| Audio | `rk3399-audiod` drives the ES8316 codec over I2S1 with PL330 DMA and serves `/scheme/audiohw` for `audiod`: 16-bit stereo at 44.1 kHz, e.g. `cat file.pcm > /scheme/audio`, volume with `echo 80 > /scheme/audio/volume`. The speakers play unless the headphone-detect line is high, which it also is while the debug serial cable sits in the jack. Headphone output is untested. Root can poke codec registers with `echo "17 66" > /scheme/audiohw/codec` (`dump` logs them all). The built-in microphone records through `/scheme/audio/record` (any user; 16-bit stereo at 44.1 kHz from the moment it is opened, e.g. `head -c 1764000 /scheme/audio/record > ten-seconds.pcm`); its codec path is powered only while something records. |
| Webcam | The built-in Sonix USB camera (UVC, behind the hub on the high-speed EHCI controller) works through `uvcd`, which `ohcid` starts for UVC devices. `ohcid`'s EHCI backend streams isochronous IN endpoints (a ring of 64 iTDs, 64 ms of buffering); `uvcd` negotiates the stream, reassembles frames and serves `/scheme/camera`: `info` (`WIDTH HEIGHT FORMAT FPS`), `modes`, `mode` (write e.g. `320x240`, `1280x720@10`) and `frame` (the camera streams while it is open; each read returns the next frame, YUYV, `WIDTH*HEIGHT*2` bytes). Measured: 640×480 at a steady 20 fps, 1280×720 at about 6–10 fps depending on light. The Camera app (launcher, `camera`) shows the picture, saves PNG snapshots to `~/Pictures` (S or Space), mirrors with M and switches size with 1/2/3; at 640×480 the whole pipeline uses about three quarters of one core. The camera only offers uncompressed YUYV; MJPEG frames would be passed through undecoded. No isochronous OUT, full-speed isochronous (split transactions) or USB 3 (xhcid) isochronous yet. |
| Power key / lid | `rk3399-powerd` polls the device tree's `gpio-keys` every 20 ms. A short press of the power key shuts down like `shutdown`. Closing the lid turns the backlight off and opening restores it; `/scheme/power/lid` shows the state. The [attended full-system test](docs/board-checks.md#lid-transitions-on-the-full-system) confirmed backlight blanking and restoration. Earlier closed-lid samples sometimes still reported open. |
| Shutdown / reboot | `shutdown` powers off through the RK808: TF-A's PSCI SYSTEM_OFF only halts on this board. Reboot uses PSCI SYSTEM_RESET. |
| Wi-Fi | `rk3399-wifid` drives the BCM43456 (AP6256) on SDIO0 at 50 MHz, 4-bit. It loads the `brcmfmac43456-firmware` package, joins open and WPA2-PSK networks through the firmware supplicant, and registers `network.wifi` for `netstack`, so `dhcpd`, DNS, `curl` and `pkg` work over Wi-Fi. Write the network to `/etc/net/wifi.conf` (root-only) and reboot: `ssid=NAME` and `psk=PASSPHRASE` lines, without `psk` for an open network. Receive is interrupt-driven. Measured (2026-12-12, 65 Mbit/s link): TCP at 4.3 MB/s receiving and about 5 MB/s sending; pinging the AP takes 8–13 ms. (Board-to-host TCP used to stall for good after a lost segment: `netstack` gave smoltcp 0.14 a clock that stood still, so no retransmission timer ever fired. It is fixed in `netstack`, which affects every Redox target.) Long transfers used to stop all networking after a few GB: the kernel could lose the sleep timer of a scheme daemon that had been switched to directly, and `rk3399-wifid` then slept forever in a 1 ms `nanosleep` (fixed in the scheduler; 2×20 GB over Wi-Fi since, no stall). The card also queues frames without announcing them, so `rk3399-wifid` reads on every 100 ms tick as well. Power save (PM_FAST) is on by default, so incoming connections can wait 1–3 s when the link is idle; `power_save=off` in the file brings that to a few ms. `/scheme/wifi` (`status`, `scan`, `connect`, `disconnect`) backs the taskbar applet: a signal icon next to the clock opens `wifi-picker` to scan, join (WPA2 passphrase prompt) and disconnect; joined networks are saved to `/etc/net/wifi.conf`. No WPA3 or enterprise auth. |
| Bluetooth | `rk3399-btd` drives the BCM4345C5 (AP6256) on UART0: it powers the controller from the device tree GPIOs and loads the `BCM4345C5.hcd` patch RAM at 1.5 Mbaud (0.7 s). It serves `/scheme/bluetooth`: `info` shows the address, firmware and line errors; reading `scan` runs a BR/EDR inquiry with remote names plus an LE scan (about 10 s); `devices` holds the last scan; root writes `0`/`1` to `power`. It is also a small LE host for keyboards and mice (HID over GATT). As root, `echo AA:BB:CC:DD:EE:FF > /scheme/bluetooth/connect` connects to an advertising device and pairs with it (LE legacy pairing, Just Works). It then subscribes to its input reports and starts `usbhidd --stream`, so input goes through the same code as USB HID. Bonds are kept in `/var/lib/bluetooth/le-bonds`. Bonded devices reconnect by themselves when they advertise; the background scan uses 10% of the shared radio, which costs Wi-Fi about 10% of its throughput while a bonded device is away. Classic (BR/EDR) keyboards and mice work too. `connect` uses BR/EDR for devices the last scan found by inquiry (or add `bredr`). It pairs with Secure Simple Pairing: Just Works, or for keyboards a passkey shown in the log and in `/scheme/bluetooth/pairing`, typed on the keyboard followed by Enter. It reads the HID descriptor over SDP and opens the HID control and interrupt channels. Link keys and descriptors are kept in `/var/lib/bluetooth/bredr-bonds`. The controller does page scan, so a bonded classic device reconnects by itself when it wakes up. Other files: `connections` (link type, encryption, battery, report count), `bonds`, `disconnect`, `unpair`. `BT_LOG=debug` or `trace` in the service environment logs more. Tested against BlueZ HID peripherals (LE and classic) on a USB dongle, not yet with real keyboards or mice. When the peer radio also carries 2.4 GHz Wi-Fi, BR/EDR inquiry and paging can miss it; retrying helps. Headphones and speakers work as an A2DP source: `connect` to a device without a HID service sets up an SBC stream (44.1 kHz, bitpool up to 53), or the device sets it up itself after connecting. While the stream runs, `rk3399-audiod` sends its output to `/scheme/bluetooth/audio` in place of the speakers, still paced by the I2S clock, and switches back when the stream ends. The board publishes an A2DP Source SDP record. Tested against BlueZ/PipeWire as the sink in both directions, with a bit-exact check of the decoded signal; not yet with real headphones. Headset buttons work through AVRCP 1.0 (target role): play/pause, stop, next/previous and volume become Orbital key events, so the volume buttons change `/scheme/audio/volume` like the keyboard's (tested with BlueZ's `MediaControl1`: all eight buttons arrived, the volume moved). To let headphones or a phone pair with the board, root writes a number of seconds to `/scheme/bluetooth/discoverable` (`on` = 120): the board then answers inquiries as "Pinebook Pro (Redox)" and accepts connections from devices without a bond (Secure Simple Pairing). Headsets also get a hands-free (HFP 1.8) audio gateway: the board publishes the SDP record (RFCOMM channel 3) and answers the AT dialogue up to the service level connection, reporting the battery level. While a program has `/scheme/bluetooth/voice` open, an SCO/eSCO voice link carries 16-bit mono 8 kHz PCM both ways: reads are the headset's microphone, writes go to its speaker. A2DP pauses meanwhile. There is no telephony, so dialling from the headset is refused. `rk3399-audiod` uses the voice link like a laptop switching to a headset for a call: while a hands-free headset is connected and something records (`/scheme/audio/record`), recording takes the headset's microphone (upsampled to 44.1 kHz stereo) and playback goes to its speaker (mixed down to 8 kHz); the built-in microphone and speakers come back when the last recorder closes. Tested against the Linux kernel's RFCOMM and SCO as the hands-free unit, with tones received in both directions at the expected rate and level, also through `/scheme/audio` (a 500 Hz headset tone in the recording, the system's 1 kHz tone at the headset); not yet with a real headset. Bluetooth shares the radio with Wi-Fi, so idle audio links give it back: an A2DP stream is suspended after 4 s of silence and restarts with the next sound, and classic links with nothing to do go into sniff mode after 5 s. With a connected but idle headset, 20 MiB over Wi-Fi took about 17 s in sniff, against 50 s with the link active and 5 s with no link. |
| Light sleep | [Timed freeze](docs/light-sleep.md) restarted all five secondary CPUs and restored the backlight setting on the [physical desktop trial](docs/board-checks.md#desktop-trial-on-emmc). Power-key wake still needs a physical test. |
| Suspend (partial) | Root requests deep sleep through `/scheme/power/suspend`. Direct kernel requests bypass [wake setup and PMIC restoration](docs/board-checks.md#rk808-regulator-checks). The kernel moves to CPU 0, parks the other five CPUs and calls PSCI SYSTEM_SUSPEND; TF-A powers down the SoC's power domains and resumes all six CPUs. Drivers poll `/scheme/sys/resume_count` and restore what the power-down lost. Updated power daemons expose the last attempt in [`/scheme/power/wake`](docs/board-checks.md#reading-wake-observations). Updated eMMC and SD drivers [re-identify the card](docs/storage.md#mmc-recovery-after-deep-sleep) before the next transfer. Wi-Fi reloads the chip's firmware and rejoins; the USB host controllers restart and enumerate again; audio re-initialises the codec, I2S and DMA. By default powerd preserves the enabled board supplies in sleep, turns the backlight and the green LED off, arms the power key, and afterwards restores the panel (replaying the VOP registers and U-Boot's eDP link training) and sets the clock from the RTC (the CPU counters stop while suspended). Verified with `mem edge` (wakes at once, for testing): eMMC (HS200), Wi-Fi (rejoined within 4 s), the USB keyboard, touchpad and webcam, and audio all came back. **Power-key wake remains unverified.** With the GPIO bank interrupt alone, pressing the key failed to wake the board and a forced power-off was needed. The updated driver also arms the GPIO0_A5 falling-edge wake bit in the PMU. The [awake test](docs/board-checks.md#power-key-wake) verified the bit on this laptop. `mem edge` (also with the test option `rails-off`) does not wake reliably either. postmarketOS reports the same broken deep suspend on Linux with mainline firmware. Bluetooth restarts its controller after a resume (untested). The Rust port of the panel restore is untested (the registers survived the verified cycle; its Python prototype worked). |
| PCIe / NVMe | `pcid` brings up the RK3399 root complex itself (clocks, resets, PHY, link training, address windows, root port bridge, endpoint BARs). It is started late, from the rootfs (`40_pcie-rk3399`, `pcid-spawner --rk3399`), not in the initfs: the controller never times out a request the device does not answer, so the CPU that asks stalls for good. pcid and nvmed record each probe in `/var/lib/pcid/` (`probing`, `ok`, `skipped`, `failed`); a probe that never finished makes the next boot leave the device alone once. Requests go to the endpoint only while the link is in L0; an SError from user code now ends that process instead of rebooting. INTx only (no MSI: no GIC ITS support). `nvmed` serves the SSD as `/scheme/disk.pci-0000-01-00.0-nvme`; `mountd` offers its volumes (`mountd mount nvme1-1p0`). Tested with an Intel Optane M10 (16 GB): x2 at 2.5 GT/s (the device tree limits it to Gen1). nvmed sizes commands from the drive's MDTS (128 KiB here) and uses PRP lists: about 210 MB/s for 1 MiB reads (was 80 MB/s with 8 KiB commands). That drive is unreliable here: on some boots it answers nothing or answers with errors, and only an occasional boot recovers it (a 500 ms PERST# hold made this rarer). Redox has no swap, so the SSD serves as storage. |
| GPU | Mali-T860 MP4 (r2p0): `rk3399-gpud` brings it up: clock from CPLL (≤200 MHz), soft reset, L2/tiler/shader power, a Mali LPAE page table per address space, and the job manager. `rk3399-gpud --selftest` runs Write Value jobs and a fragment job that clears a render target, checked pixel by pixel. `12_rk3399-gpud.service` powers the GPU off completely at boot (cores, bus idle, power domain, clock gates) and serves `/scheme/mali/render`, a Panfrost-compatible DRM render node; the GPU is powered only while a client has it open. Mesa 24.0.8 Panfrost on top gives OpenGL ES 3.1 and OpenGL 3.1: EGL windows in Orbital and SDL2 GL programs (`sdl2_gears`, Neverball) render on the GPU, e.g. 485 fps against 166 fps on llvmpipe for a 320×240 test window. `LIBGL_ALWAYS_SOFTWARE=1` (EGL) or `SDL_ORBITAL_OSMESA=1` (SDL) forces software rendering. Details and limits: [docs/gpu.md](docs/gpu.md). |
| Shell utilities | Rust tools throughout: uutils coreutils (with `timeout`, `nohup`, `stty`, `tty`, `sync`, `groups`, `who`, `users`, `pinky`, `install`, `chown`), sed, grep, `awk` (uutils awk, with gawk's extensions such as `asort`/`asorti` and `PROCINFO["sorted_in"]` with predefined orders or comparison functions, and two-way pipes `|&` with `close(cmd, "to")`; `gawk` stays installed too), diffutils (`diff`, `diff3`, `sdiff`, `cmp`), findutils (`find`, `xargs`), `fd`, util-linux (`cal`, `column`, `dmesg`, `flock`, `getopt`, `hexdump`, `last`, `logger`, `look`, `script`, `lscpu`, `renice`, `whereis`, ...), procps (`top` incl. `top -b`, `free`, `vmstat`, `w`, `pgrep`, `pkill`, `killall`, `watch`), `uptime`, `hostname`, `mount`/`umount`/`lsblk` (mountd: list file systems, mount removable volumes at `/scheme/media.ID`, list disks and partitions with file systems and the root's device), `ip` (`ip addr`, `ip link`, `ip route`, adding addresses and routes, from netstack's netcfg), `netstat` and `ss` (TCP and UDP sockets, from netstack's `/scheme/netcfg/sockets`), `host` and `nslookup` (DNS queries in BIND's formats), `traceroute` (UDP probes; netstack passes the ICMP errors for a UDP port through `/scheme/icmp/udp/ADDR/PORT`), `lsusb` (all USB controllers and hubs, `-t`, `-v`) and `lspci` (`-nn`, `-v` with PCIe link speed and width, `-x`; pcid serves each function's configuration space read-only at `/scheme/pci/ADDR/config`), extrautils (`less`, `gzip`, `tar`, Info-ZIP compatible `zip` and `unzip`, a POSIX `ed` with GNU extensions, `screen` (detachable sessions with several windows), and `lsof` and `fuser` (root sees every process's files: the process manager serves `/scheme/proc/fds/PID` and each descriptor at `/scheme/proc/fds/PID/N`, through a new kernel file-table call like Linux's `pidfd_getfd`)), `ouch` (zip, 7z and tar.gz/xz/bz2/zst/lz4 archives); also `xz`, `tree`, `bc`/`dc`, `vi` (vim) and `strings` (LLVM). `dmesg` shows logd's backlog (kernel, drivers and daemons, which log from user space on Redox, and syslog messages; logd serves it at `/scheme/log/backlog`), and `syslog()` messages now reach logd (relibc never flushed them, and dropped every message that named a facility). Sockets: `IP_TTL` works, settings made before `bind`/`connect` (`IP_TTL`, `SO_RCVTIMEO`, `SO_SNDTIMEO`) are kept, socket timeouts give EAGAIN, and netstack gives back released ports (it ran out after 16384 connections). `killall`, `whereis`, `look` and `logger` are new in the uutils branches. `diff3` is new in the uutils branch (GNU formats incl. `-m` merges and ed scripts); `vmstat` reads the kernel's statistics (CPU, interrupts, context switches, memory) instead of Linux's `/proc`. bash process substitution works (`/dev/fd`). Globs work inside `/scheme` (`ls /scheme/disk.*`, `cd /scheme/sys; echo *`): schemes list entries with inode 0, which bash took for deleted entries, and most schemes don't resolve `.` in relative paths; relibc now covers both. Named pipes work: `mkfifo` makes a FIFO node in RedoxFS, and opening it connects to a kernel pipe (blocking opens wait for the other end, `O_NONBLOCK` writers get ENXIO, `O_RDWR` never blocks). Load averages come from `/scheme/sys/loadavg` (`uptime`, `top`, `getloadavg()`). Pipes report no path (as on Linux), so `... | tail -N` reads its input instead of reopening a new, empty pipe, and `lseek` on a pipe fails with ESPIPE. Python 3.12 is built from source: all 62 extension modules import, including `asyncio`, and `os.getloadavg()` works. Login records: relibc has the utmpx functions (`getutxent`, `pututxline`, `updwtmpx`, ...), `login` and `orblogin` record sessions in `/var/run/utmp` (cleared at boot) and `/var/log/wtmp`, so `who`, `users`, `pinky`, `w` and `last` show them. Archive tools restore file times: crates.io's `filetime` sets them through Rust std's `File::set_times`, which std refuses on Redox, so a fork (`filetime/`, branch `pinebookpro-0.2.29`) uses relibc's `futimens`/`utimensat` (the libc crate's Redox `UTIME_OMIT` is also wrong). |
| Package manager | `pkg` installs from the official aarch64 repository (static.redox-os.org, 137 packages) over HTTPS: verified `pkg test`, `search`, `info`, `install --yes kibi` (downloaded, installed, ran) and `remove`. Do not run a bare `pkg update`: it updates every installed package, and the image's own builds (`base`, `kernel`, `relibc` and the rest of this port) are installed packages too, so upstream's would replace them; `redox-slot` installs system updates instead. |
| SSH server | OpenSSH `sshd`: public-key and password logins, commands, interactive terminals (window size, Ctrl-C), `scp` and `sftp`. Off by default: `touch /etc/ssh/sshd_enabled` starts it at every boot (`init.d/45_sshd.service`), `sshd-start` starts it now. Host keys are made on first start and kept, with the switch, across A/B slot updates. Root logs in with a key only (`~/.ssh/authorized_keys`); other users with a key or their password. Redox has no `chroot`, so the pre-login process only drops to the `sshd` user. |
| strace | `strace [-o FILE] [-t] COMMAND` or `strace -p PID` prints a program's system calls with their arguments and results: the path given to `openat`, the data of `read` and `write` (first 32 bytes), errors by name, and as root the file each `openat` opened. The kernel makes syscall entry and exit stops for a thread with a trace session (proc `trace` handle; procmgr's `/scheme/proc/trace/PID` gives the main thread's to root or the process's own user), and syscalls skip all of it while no session is open. The tracer reads arguments by mapping pages of the thread's current address space through its trace handle (this follows exec). Only the main thread is traced |
| Debugging (gdb) | `gdbserver :PORT PROGRAM [ARGS]` or `gdbserver --attach :PORT PID` on the machine, then `gdb PROGRAM` and `target remote HOST:PORT` on another (verified with Fedora's gdb): breakpoints, `bt`, `print`, `finish`, `next`, `step`/`stepi`, watchpoints (`watch`, `rwatch`, `awatch`), faults (SIGSEGV at the faulting line), Ctrl-C (stops at the program's next system call), attach and detach, exit status. Dynamic programs: gdb reads the shared library list from `ld.so` (`set sysroot` to a directory with the machine's `libc.so`/`ld.so.1`). The kernel gives each traced thread its own hardware breakpoints (6) and watchpoints (4, up to 8 aligned bytes each) and single-step, loaded at context switches; breakpoint, watchpoint, step and fault exceptions stop the thread for its tracer, and exec is reported. Breakpoints are always hardware breakpoints, because program text is a shared mapping of the file. Limits: one thread; registers written: x0-x30, sp, pc, condition flags; set breakpoints on libc functions once `main` is reached (`ld.so.1` is libc itself, and gdb drops the interpreter's breakpoints when the library list arrives). libc is built with unwind tables, so backtraces go through libc functions (a `qsort` comparator: `cmp` ← `qsort` ← `main`). |
| Compilers | **C and C++:** `clang` and `clang++` 21 (`clang21`, cross-built for the image: upstream has no aarch64 package) compile and link natively with `ld.lld` against relibc and libstdc++; `cc` and `c++` work too. GCC's start files, `libgcc` and the libstdc++ headers are installed as a GCC installation (`/usr/lib/gcc/aarch64-unknown-redox/13.2.0`, `/usr/include/c++/13.2.0`), which clang picks up. The LLVM tools (`llvm-ar` as `ar`, `llvm-nm`, `llvm-objdump`, ...) are installed. A C file with threads and libm builds in about 10 s, an iostream C++ one in about a minute; C++ exceptions work. The first clang run after boot takes about 3.5 s, nearly all of it reading LLVM's two 80 MB libraries; RedoxFS then keeps them (it keeps released file mappings up to a quarter of free memory, at most 320 MiB, and gives them back as memory runs short), so later runs start in 0.65 s and compile a small file in 0.75 s. **Build tools:** GNU `make`, `cmake`, `m4`, `autoconf`, `automake`, `libtool` and `pkg-config` (an automake project runs `autoreconf -i`, `./configure` and `make` on the machine); SDL2_image, SDL2_mixer, SDL2_ttf, fontconfig and harfbuzz are installed for ports. `/usr/lib/ld.so.1 PROGRAM` runs a program under the dynamic linker. **Rust:** `rustc` and `cargo` (1.98) run on the machine. `cc` sends compile jobs to clang and still links rustc's link commands with `ld.lld` directly (always dynamically: libc.so, libgcc_s.so.1; `CC_VERBOSE=1` shows the command). `cargo new`, `cargo run` and crates.io dependencies work, including crates that compile C through the `cc` crate (a build script compiling a C file with clang and archiving it with `llvm-ar` built and ran in 80 s). relibc accepts the `sysconf` constants Rust's `libc` crate still uses, so `std::thread::available_parallelism()` works. |
| C library tests | relibc's own test suite (`recipes/tests/relibc-tests-bins`, 327 programs: stdio, signals, threads, pty, dlopen, ...) passes on the machine. Running it found aarch64-only bugs (signals never used the alternate signal stack) and general ones (`access` errors, `forkpty`, `ptsname`, the init/fini arrays of programs linked with lld running twice). Later finds: returning from a signal handler lost register x18, which the compilers use like any other register, so a signal could corrupt the code it interrupted. It showed as dynamic programs started from Ion failing in `ld.so` (Ion sends SIGCONT to each new job); the kernel now restores all registers (an aarch64 `sigreturn` call). `setitimer`/`getitimer` (`ITIMER_REAL`) work, and POSIX timers now disarm, re-arm and keep their period (`getitimer` of a running periodic timer no longer reads 0 between expiry and re-arm). File mappings follow POSIX: writes to a `MAP_PRIVATE` mapping are copied on write (they used to hang the writer, and with it the root filesystem) and stay out of the file, also after `fork` (a child's private writes used to reach the file); `MAP_PRIVATE` with `PROT_WRITE` works on read-only files; `msync` checks its arguments and succeeds (shared mappings already show their writes to readers; they reach storage at `munmap`). File locks work: `flock()` used to do nothing and report success; it now takes a real whole-file lock (owned by the open file, so shared by `dup`/`fork` and released at close, as on Linux), blocking `fcntl` locks (`F_SETLKW`, Python's `fcntl.lockf`) wait instead of failing with EINVAL, `SEEK_CUR`/`SEEK_END` ranges work, and RedoxFS releases a file's `flock` locks when it is closed (they used to stay until reboot). The `flock` command (uutils util-linux, new) behaves like util-linux's. `exec` maps a program's segments from its file (copy-on-write) instead of reading the whole binary into new memory for every process: 40 concurrent `sleep`s (uutils, one 10.9 MB binary) take 134 MB instead of 600 MB. Processes sharing an open file (`cmd > log` with background jobs) no longer overwrite each other's output: read, write and lseek are atomic per file description. |
| System tests (`acid`) | Redox's `acid` suite (the prebuilt `recipes/tests/acid-bins`) runs on the machine: processes, signals, job control, threads, TLS, pipes, Unix sockets and fd passing pass. Fixed along the way: `pthread_exit` on the main thread unmapped the main stack (other threads crashed), and `sendmsg` on a datagram `socketpair` blocked forever. Threads used to leak: every thread left two handles open (its own, and the one it ends itself through, which also kept the dead thread's kernel state alive), threads detached after they had exited (what Rust does with each `JoinHandle` it drops) were never freed, and a freed thread left its TLS mapped. Thread creation and `fork` got slower with every thread a process or the system had ever made, until long runs (`thread_spawn`, fork loops) stalled the machine and `fork` failed with EEXIST. Now 12,000 threads in one process cost 2–3 ms per round of four throughout, and the fork benchmarks run repeatedly without errors. The remaining failures are not about the port: they use scheme paths this tree no longer has (`thisproc:`, `shm:`, `open(":name")`), hard-coded fd numbers, or fixed timeouts shorter than an exec on this machine (`/usr/bin/true` takes about 150 ms). `fork_exec_tree_bench` (1,023 concurrent copies of the 10.9 MB `coreutils`) passes now that exec maps programs from their file; its tree takes about 30 s, and the process manager's work per process grows with the number of live processes (open). `thread_spawn` needs over 1,000 s by design (10,000 rounds that each sleep 100 ms). |
| Awaiting hardware verification | USB-C DisplayPort output and waking from deep suspend. See the [board test queue](docs/board-checks.md). |

## Building an image

Use an x86-64 Linux host with Git, Python 3.11+, a case-sensitive filesystem
with symlink support, working FUSE and internet access. Allow at least
120 GiB of free space for a full build. Choose a checkout path containing
only letters, digits, slashes, dots, hyphens and underscores.

```sh
git clone https://github.com/timschmidt/redox-pinebookpro.git
cd redox-pinebookpro
python3 scripts/setup-pinebookpro.py
```

On a new build host, review and run `(cd redox && ./native_bootstrap.sh -d)`
to install native dependencies. This can invoke sudo and install Rust tools.
Make sure `rustup`, `just`, `cbindgen`, `nasm` (or Yasm), GNU Make, GCC,
curl, wget, patch, pkg-config and FUSE development files are installed.
The Rust toolchain file selects nightly-2026-05-24. Run the actual build
as your regular user with access to `/dev/fuse`. On hosts with wget2,
the [host wrapper](scripts/host-bin/wget) normalizes output paths. For
Cookbook HTTPS archives it retries network and TLS failures with curl
7.71 or newer. It also retries if wget reports success but leaves a
missing or empty archive. The retry uses a separate temporary file.
Recipe hashes and certificate checks still apply.

### Build and verify in a separate directory

For a clean build with a boot test, install `mtools`, `sfdisk`, AArch64
QEMU and EDK II as well. Start from the checkout root. The following
command creates an independent source tree and Cargo home under
`.build/reproduction`. It does its own setup and leaves any existing
`redox/` development tree alone.

```sh
scripts/reproduce-images.py --all --work .build/reproduction \
    --firmware /usr/share/edk2/aarch64/QEMU_EFI.silent.fd
```

Omit `--all` for minimal alone, or repeat `--profile` to select images.
The script prepares pinned binary inputs, builds each persistent disk,
boots a snapshot on six emulated cores and compares the guest's installed
packages with the installer log before starting the next build. Look in
`redox/build/aarch64/<profile>/harddrive.img` and
`evidence/<profile>/{inputs.json,result.json,serial.log}` **under the
work directory**. A complete three-image run also writes
`evidence/images.json` and `evidence/packages.tsv`.
The separate builder sets `COOKBOOK_CLEAN_TARGET=true` to free each
successful recipe's build directory and dependency copies. Its stages,
packages and logs remain available for verification and resume. Regular
development builds keep their own Cookbook settings.

The Make images use the machine's existing UEFI firmware. To include
the RK3399 boot stages as well, follow [boot and recovery images](docs/recovery.md).
The builder creates a new disk file with one or two systems and an
adjacent verification manifest. No board backup is required.

If a step fails after setup, repeat the command with `--resume`. Check
the named log first. A boot timeout can be increased with `--seconds`.
The checkpoint records input fingerprints, generated source revisions,
completed disks and pending boot tests. Resume requires the same checkout
inputs, work path and firmware. Once all requested images are verified,
you can extend the selection in build order. For example, add
`--resume --all` to the original minimal build command to build desktop
and full in the same workspace. Replace any previous `--profile` options.
The builder verifies the original disks and reports before extending the
checkpoint. Use a new directory for changed sources. Keep that directory private, including local signing keys and
build logs. `--cache` selects a shared [binary input cache](inputs/README.md).
`--offline-inputs` requires a populated cache and still allows recipe and
Cargo source downloads.

### Build in the development tree

```sh
# From the checkout root. Full needs Autoconf 2.69 and X11 macros.
scripts/build-host-tools.sh
python3 scripts/image_inputs.py prepare
export COOKBOOK_BINARY_REPO="$PWD/.build/image-inputs/pkg"
export COOKBOOK_CONFIG_SUB="$PWD/inputs/gnu-config/config.sub"

cd redox
export PATH="$PWD/../.build/bin:$PATH"
export ACLOCAL_PATH="$PWD/../.build/share/aclocal${ACLOCAL_PATH:+:$ACLOCAL_PATH}"
# Choose one image.
make build/aarch64/minimal/harddrive.img CONFIG_NAME=minimal   # console, 512 MiB
make build/aarch64/desktop/harddrive.img CONFIG_NAME=desktop   # Orbital, 1 GiB
make build/aarch64/full/harddrive.img CONFIG_NAME=full         # eMMC system, 8 GiB
```

After building, run `../scripts/check-initfs.sh` from `redox/` to verify
that the filesystem server in initfs matches the RedoxFS recipe. If
it reports a stale copy, run `make cr.base CONFIG_NAME=full` (adjust the
profile as needed) and repeat the image build.

**Use full to reproduce the development system.** Its package list and
installed files are in `redox/config/aarch64/pinebookpro/full.toml`.
It builds the board forks, patched utilities and graphics stack, and
includes the desktop, development tools, applications, games and SD card
mount. The smaller profiles build the same kernel, bootloader, base,
relibc, RedoxFS and board firmware recipes but use more upstream binaries.

The [binary input lock](inputs/README.md) pins the three cross-compiler
archives, the Redox public key, package index, metadata and signed
packages. Preserve the verified cache in case files at static.redox-os.org
change. The build also fetches Git and Cargo dependencies, source archives
and firmware. `redox/cookbook.lock` records recipe Git revisions. Locally
generated signing keys and filesystem identifiers can change the image
hash. `harddrive.img` contains the UEFI loader and a persistent
Redox filesystem. It needs an existing UEFI-capable U-Boot on the board
(see [Firmware](#firmware)). `make live CONFIG_NAME=minimal` builds a
RAM-backed variant. Either loader toggles live mode with `l` at its prompt.

### Boot-test an image without the board

For the [two-cycle PSCI suspend regression](docs/light-sleep.md#firmware-suspend-in-qemu)
use the separate QEMU EL3 firmware. The kernel reached its physical
resume entry and restarted all five secondary CPUs in that test.
Pinebook Pro wake remains an attended hardware check.

Install QEMU's AArch64 system emulator and AArch64 EDK II firmware.
Run from the checkout root, changing the firmware path for your host.
Use a fresh, unmodified test image with the build's default login.

```sh
profile=minimal  # or desktop or full
python3 scripts/test-redox-qemu.py --cpus 6 --package-test \
    --firmware /usr/share/edk2/aarch64/QEMU_EFI.silent.fd \
    --image "redox/build/aarch64/$profile/harddrive.img" \
    --output ".build/qemu-$profile"
```

The runner uses a temporary disk overlay, boots through UEFI on QEMU
`virt` and checks six online CPUs, the secondary CPUs' interrupt and
timer self-tests, serial login, `uname` and a timed sleep. The optional
`--package-test` records the guest's `pkg list` output. When present,
`scripts/record-images.py` compares it with the installer log. See
`result.json`, `serial.log` and `qemu.log` in the output directory.
The test also rejects crash dumps, failed units, missing daemon readiness
notifications and unexpected interrupts. Use `--gic-version 2` for the
older interrupt controller. The Pinebook Pro itself uses GICv3.
See [NVMe bring-up and fault tests](docs/storage.md) for the optional second drive.
Both the default NVMe disk and `--disk virtio` use PCI INTx on AArch64.
Add `--disk virtio --virtio-gpu --virtio-net` to test all three virtio
drivers on the same boot. This checks the IRQ setup at each PCI address,
disk capacity, an active display and DHCP through QEMU's restricted
user network. The last two options need the virtio GPU and user networking
modules on split QEMU installations. The test passed on GICv3 with
device-tree discovery, and on GICv2 with `--acpi on --pci-slot 7`.
For [graphical login, typing and keyboard hotplug](docs/verification/README.md#usb-input-through-orbital)
use `--desktop-test` with the desktop image. The virtual devices leave
the RK3399 hardware checks to the [board session](docs/board-checks.md).

To test IRQ sharing, use `--acpi on --require-shared-intx --virtio-gpu
--virtio-net` with `--disk virtio --pci-slot 5` (GPU and disk on GSI
36) or `--disk nvme --pci-slot 6` (NIC and disk on GSI 37). The runner
checks the two firmware routes as well as driver activity. PCI clients
open `/scheme/irq/phandle-<controller>/<cells>/shared`. All participating
drivers must acknowledge every interrupt, including those raised by
another device. Without the suffix, the reservation remains exclusive.

For a direct check of shared interrupts above the old 224-entry limit,
create a **QEMU-only** copy at an unused path. The test uses a private
qtest socket pair. The emulated `virt` controller must have 288 lines.

```sh
python3 scripts/check-image.py --irq-copy .build/irq-test.img
for version in 2 3; do
    python3 scripts/test-redox-qemu.py --cpus 6 --irq-test \
        --gic-version "$version" --image .build/irq-test.img \
        --firmware /usr/share/edk2/aarch64/QEMU_EFI.silent.fd \
        --output ".build/qemu-irq-$version"
done
```

The guest verifies IRQs 223, 224, 255, 256 and 287. It checks that two
owners see the same count, the second interrupt waits for the last owner
to close or acknowledge, and a new owner starts with the next delivery.
GICv2 uses an asserted input pin. On GICv3 the host inspects active and
enabled bits, sets a second pending interrupt and signals the guest on
IRQ 286. This test never installs the helper on the laptop.

Add `--park-test` to run two CPU parking cycles on a fresh guest.
The test calls PSCI CPU_OFF on each secondary CPU, restarts it with
CPU_ON and checks the kernel log and a zero system resume count. The
guest must still run `uname` and complete its timed sleep. Both GIC
versions passed on six CPUs using the device tree. This exercises the
CPU portion of the suspend path without powering down the system.
The physical board still needs the [attended checks](docs/board-checks.md).

With the `--irq-copy` image, `--park-test --inhibit-test` first checks
[driver holds](docs/light-sleep.md#driver-suspend-inhibitors). The same
diagnostic image accepts [`--input-test`](docs/verification/README.md#input-device-removal)
to check modifier and button releases when a driver exits. Use
[`--fork-test`](docs/verification/README.md#fork-grant-enumeration) on
that copy to exercise the address space used when starting USB drivers.

Run the [six-core QEMU suspend suite](docs/light-sleep.md#run-all-ten-checks)
to cover process creation, input, CPU parking, timer and interrupt wake,
and two firmware cycles per USB configuration.
For a bounded light-sleep test, see [timer and GPIO wake](docs/light-sleep.md).
Use the new `freeze` files only. The older installed kernel can interpret
unknown writes to `sys/suspend` as a request for deep sleep.

To test a missed interrupt, use a separate Git export and the
[test-only patch](tests/missed-park-ipi.patch). It skips CPU 1's first
park interrupt. Never install this diagnostic build. The first request
must fail before any CPU powers off, then both normal rounds must pass.
The shell uses `printf park-test | cat > /scheme/sys/suspend`. Direct
redirection from the buffered `printf` retried the request after EBUSY.

```sh
set -eu
efi=/usr/share/edk2/aarch64/QEMU_EFI.silent.fd
mkdir -p .build
miss=$(mktemp -d "$PWD/.build/park-XXXXXX")
git archive HEAD | tar -x -C "$miss"
patch -d "$miss/sources/kernel" -p1 --fuzz=0 < tests/missed-park-ipi.patch
"$miss/scripts/reproduce-images.py" --work "$miss/work" --firmware "$efi" \
    --cache "$PWD/.build/image-inputs"
scripts/test-redox-qemu.py --cpus 6 --firmware "$efi" --park-test --missed-ipi \
    --image "$miss/work/redox/build/aarch64/minimal/harddrive.img" \
    --output "$miss/check"
```

To check a CPU that completes shutdown late, repeat the block with
the [delayed shutdown patch](tests/delayed-cpu-off.patch) in place of
`missed-park-ipi.patch` and `--delayed-off` in place of `--missed-ipi`.
Use a fresh directory for each test. The patch delays CPU 1 for 1.3 s
after it has accepted the request. When the one-second deadline expires,
the kernel must restart all five CPUs before reporting the timeout.
The old implementation restarted only four and rejected another attempt.

Use `--acpi on` to test an ACPI-described guest. The runner recovers
early kernel messages from `/scheme/sys/log` since the ACPI console
starts after interrupt setup. It checks the active hardware backend
and the interrupt route reported for the disk. Moving the NVMe disk
from the default slot to `--pci-slot 7` changed the global system
interrupt from 36 to 38 in QEMU. Redox uses the firmware's
[`_PRT` table](https://uefi.org/sites/default/files/resources/ACPI_Spec_6_5_Aug29.pdf#page=436)
for PCI root-bus devices. Interrupt pin routing through secondary
bridges remains untested.
The Pinebook Pro uses the device-tree path.

### Check the installed files and runtime

With Cargo, `sfdisk` and mtools installed, compare the image's EFI loader,
kernel, initfs, libc, shared libgcc, filesystem server, package manager, slot tool, board drivers and audio
service with the staged recipe outputs. The checker also compares the
radio files, display transmitter firmware and Rockchip notice against
their packages. The graphical profiles also
check the launcher, Wi-Fi picker and camera. This reads the original disk
image without mounting it. Omit `--runtime-copy` for just the comparison.
The optional copy needs an unused path and enough space for another image.

```sh
python3 scripts/check-image.py --profile minimal --runtime-copy .build/runtime.img
python3 scripts/test-redox-qemu.py --cpus 6 --runtime-probe \
    --firmware /usr/share/edk2/aarch64/QEMU_EFI.silent.fd \
    --image .build/runtime.img --output .build/qemu-runtime
```

The added tests locate code in the main executable using
`dl_iterate_phdr` under both static and dynamic linking. A static Rust
program captures a backtrace and unwinds through a caught panic on
two threads. A C++ program throws through shared libstdc++, checks a
destructor ran and catches the exception by its base class. See the
[unwinder regression](docs/verification/README.md#shared-c-unwinding).
The diagnostic copy is for the emulator only.

To check the context switch itself, use Clang and LLD on the host
after the image check. This builds a separate, static assembly probe
and reads it back from a copy of the disk.

```sh
python3 scripts/prepare-yield-probe-image.py \
    --image redox/build/aarch64/minimal/harddrive.img --output .build/yield
python3 scripts/test-redox-qemu.py --cpus 6 --yield-probe \
    --firmware /usr/share/edk2/aarch64/QEMU_EFI.silent.fd \
    --image .build/yield/redox-yield-probe.img --output .build/qemu-yield
```

The probe checks the integer registers and stack, both 64-bit halves
of each of the 32 SIMD registers, FPCR and FPSR across 1,000 yields.
It checks NZCV separately with timer interrupts enabled. Its deliberate
`BRK 0x600d` signals success. Exception codes `0xbad0` through `0xbad7`
identify the failed check in [the assembly](tests/aarch64-yield-probe.S).

## Source layout and updates

See [patch staging](upstream/README.md) for component histories and upstream eligibility.

`sources/` contains the build system and board forks, including both
filetime versions and relibc's openlibm and dlmalloc-rs sources.
`sources/revisions.json` records the original commits and trees before
path substitution, submodule expansion and build configuration changes.
The older `upstream-*.json` files support the bring-up scripts.

Setup creates independent Git repositories beside `sources/` for Cookbook
to clone. It substitutes local paths in recipes, patches and Cargo files,
and updates the local dependency IDs in the lockfiles. Run it once per
fresh checkout. Synthetic commits use fixed author and committer metadata.
Their IDs repeat for identical inputs at the same absolute path. Setup refuses to replace existing development trees.
To try another snapshot without disturbing those trees, run
`python3 scripts/setup-pinebookpro.py /absolute/path/to/new-build` and
build from that directory's `redox/`. Run
`scripts/build-host-tools.sh /absolute/path/to/new-build` in the original
checkout first for the full image. From the original checkout, run
`python3 scripts/image_inputs.py prepare --redox /absolute/path/to/new-build/redox`
and export `COOKBOOK_BINARY_REPO` as above. Set `PATH` and `ACLOCAL_PATH`
from the new build's `redox/` directory. The helper checks the download hashes
and installs only under the destination's `.build`. libX11, libfontenc
and the Orbital video driver need the X.Org macros from `xorg-macros.m4`,
`xtrans.m4`, `fontutil.m4` and `xorg-server.m4` during source preparation,
before Cookbook creates their target sysroots.

Changes in the generated checkouts stay local. To publish a change, update
the corresponding tracked source under `sources/` and record its origin in
`sources/revisions.json`. Preserve the `@PBP_ROOT@` placeholders. Test a
fresh setup with `python3 tests/test_image_sources.py`. For a local
development iteration after committing in `base/`, run from `redox/`:

```sh
git -C recipes/core/base/source pull --ff-only origin pinebookpro
make cr.base CONFIG_NAME=full
make build/aarch64/full/harddrive.img CONFIG_NAME=full
```

The image target checks the package index for changes. An older build
checkout can report an existing image as current even immediately after
`make cr.base`. To force package selection and assembly for a profile,
use `make -W config/aarch64/pinebookpro/full.toml build/aarch64/full/harddrive.img CONFIG_NAME=full`.
This replaces that profile's build image. Save any changes made in a
booted copy first. Rebuild the prefix after changes to relibc and
relink the affected static binaries. When changing Cookbook's Rust
sources, rebuild the host tools with `cargo build --release --locked`
in `redox/` before using Make.

## Booting from SD

To run an image from an SD card instead, write it to the card (e.g. `dd`),
insert it and power on; U-Boot boots it before the eMMC system.

Without a card reader, use the serial cable: stop U-Boot with
`scripts/pbp-uboot.py`, then run:

```sh
gzip -1 -c harddrive.img > img.gz
scripts/pbp-send.py --dest 0x10000000 img.gz
scripts/sercmd.py "gzwrite mmc 1 0x10000000 <size of img.gz in hex>" -t 2400 --until "=> "
```

`mmc 1` is the SD card. A 1 GiB image takes about 35 minutes.

## Installing to the eMMC

This replaces whatever OS is on the eMMC (U-Boot stays). It needs Redox
running from an SD card with Wi-Fi configured, plus `pbp-recv`
(`tools/pbp-recv`, built with `../../scripts/redox-cargo.sh build --release`
and added with `mk-initfs.sh … overlay/usr/bin/pbp-recv=…`).

1. On the board: `pbp-recv /scheme/disk.emmc/0 &`
2. On the host: `scripts/pbp-flash.py redox/build/aarch64/full/harddrive.img`
   (`--host` is the board's address). It writes a new GPT that leaves
   sectors 64–65535 alone, the ESP at sector 65536 and the RedoxFS after
   it, skips all-zero chunks and verifies everything by SHA-256 on the
   board. 1 GiB of data takes about 9 minutes over Wi-Fi.
3. On the board: `redoxfs-resize /scheme/disk.emmc/0p1 max` grows the root
   to the whole eMMC (58 GiB), or convert the disk to A/B system slots
   instead (next section). Copy `/etc/net/wifi.conf` into it if wanted
   (mount it with `redoxfs /scheme/disk.emmc/0p1 emmc`).
4. Test from U-Boot with `run bootcmd_mmc0` while the SD card is still in.

To turn the SD card into storage afterwards, from U-Boot:

```
gpt write mmc 1 "name=STORAGE,start=1MiB,size=-,type=linux"
mw.b 0x10000000 0 0x100000; mmc dev 1; mmc write 0x10000000 0x800 0x800
```

then `boot` (it falls through to the eMMC) and, as root,
`redoxfs-mkfs /scheme/disk.sdmmc/0p0` and reboot. At boot the first
partition of the card is mounted at `/scheme/sdcard` and linked from
`~/SD`; `chown 1000:1000 /scheme/sdcard` once to let `user` write to it.
A card without RedoxFS on its first partition is simply not mounted.

## A/B system slots and updates

**Before updating an older installation, read the
[reformat warning](docs/recovery.md#updating-older-installations).**
The old installer can report success on an unreadable slot. Use a
fresh build of the manager performing the install or migration.

The eMMC can hold two complete systems: GPT partition 1 is the ESP,
2 is slot A, 3 is slot B. The Redox bootloader boots the slot named in
`redox/slot` on the ESP (a fixed 256-byte file: `default=a`, and while an
update is on trial `try=b` and `tries=N`). Each trial boot counts down
`tries`; the new system confirms itself late in boot
(`init.d/35_redox-slot-good` runs `redox-slot mark-good`) and becomes the
default. A trial that never confirms falls back to the default once its
tries are used up. The current loader also uses the default if it
cannot save the reduced retry count. A missing root can fall back
only to an eligible slot on that same disk. In the boot menu, `s`
boots the other slot once. The kernel environment carries
`REDOX_SLOT` and, for an actual trial, `REDOX_SLOT_TRIAL=1`.

Fresh A/B images and new migrations identify the boot disk with
`REDOX_SLOT_DISK` in `redox/env`. Preserve this line when editing
the ESP. A single older untagged disk still works. See
[disk selection and QEMU tests](docs/recovery.md#verify-the-disks).

`redox-slot` (base) manages it:

- `redox-slot status`
- `redox-slot stage IMAGE` replaces and verifies the inactive system
  without changing the boot partition. It keeps the same paths as
  `install`. After checking the result, schedule it separately with
  `redox-slot try SLOT --tries 1`. Use the new subcommand with a
  current manager. Older managers can ignore unknown install flags.
- `redox-slot install IMAGE`: copies the RedoxFS in IMAGE (a RedoxFS
  image, or a disk image such as `harddrive.img`) into the slot that is
  not running, keeps `/home`, users, hostname, Wi-Fi networks and
  Bluetooth bonds of the running system (not the image itself), and tries the new slot on the next boot.
  To prepare a small image on the host: cut partition 3 out of
  `harddrive.img`, `redoxfs-resize root.img min`, and truncate the file to
  just above the reported size. 1.2 GiB installs in about 2–3 minutes.
- `redox-slot try SLOT [--tries N]`, `set-default SLOT`, `mark-good`.
  Explicitly setting the default cancels a pending trial. Run `stage`,
  `install` and `put` from the default slot with no pending trial.
- `redox-slot compare SLOT FILE PATH` compares a regular file with an
  absolute path on the unmounted slot. For example, on B use
  `redox-slot compare a /usr/lib/boot/kernel /usr/lib/boot/kernel`.
  A mismatch or read error returns a failure status. No file contents
  are printed and the destination is opened read-only.
- `redox-slot put SLOT FILE PATH` copies into the inactive slot. It
  syncs and reopens RedoxFS and compares the contents for a single
  regular file. For a directory or symlink only the filesystem
  identity and generation are checked. This does not schedule a trial.
- `redox-slot boot-ls [DIR]`, `boot-get PATH FILE`, `boot-put FILE PATH`:
  list, read and write files on the shared EFI partition (`boot-put` reads
  the file back to check it), e.g. to install a new bootloader as
  `EFI/BOOT/BOOTAA64.EFI`.
- `redox-slot migrate`: converts a single-system eMMC in place. Put
  `REDOX_AB_MIGRATE=dry-run` (prints the plan) or `REDOX_AB_MIGRATE=1`
  into the ESP's `redox/env` and reboot: the initfs shrinks the root to
  slot A (half the space), rewrites the GPT and copies A into a new slot
  B before mounting the root, then clears the request. On the 58 GiB eMMC
  the shrink took 12 minutes and the copy of 1.2 GiB 4.5 minutes. An
  interrupted migration continues on the next boot.

User data lives in each slot: `install` copies it into the new system,
but changes made afterwards in one slot do not appear in the other. Files
outside the kept paths (for example an update image) stay in their slot.
The ESP's development overrides (`redox/kernel`, `redox/initfs`) apply to
both slots; without them each slot boots its own kernel and initfs.

## Development loop (serial)

The laptop's headphone-jack UART runs at 1.5 Mbaud. `scripts/serial-daemon.py`
owns the port and logs to `~/.cache/pbp-serial/serial.log`.
`scripts/sercmd.py` sends a line and prints the reply.
`scripts/lastboot.sh` prints the log of the latest boot.

On Linux with Python 3.11 and PySerial, start or restart the logger with

```sh
scripts/serial-daemon-restart.sh 1500000 --port /dev/serial/by-id/usb-1a86_USB_Serial-if00-port0
scripts/sercmd.py -t 2 ''
```

Check the adapter identity first. The logger and upload helpers remember
the selected port and baud. When a device disappears the logger closes
the command FIFO and retries the same path. After reconnecting, check
the prompt before resending anything. Interrupted transfers do not
resume automatically. The [December 29 console checks](docs/board-checks.md#serial-return-path)
explain which operations need a working return wire.

- `scripts/pbp-uboot.py` resets into U-Boot from any state (magic key).
- `scripts/pbp-esp-install.py LOCAL:ESP_PATH … [--rm ESP_PATH] --boot`
  writes files to the eMMC's EFI partition from U-Boot and boots
  (`--dev "mmc 1:2"` targets a bootable Redox SD card instead). The
  bootloader prefers `redox/kernel` and `redox/initfs` there over the image's
  copies, and appends lines of `redox/env` to the kernel environment, e.g.
  `DRIVER_HOST_LOG_LEVEL=debug` or `DRIVER_DISABLE=ohcid`.
- `scripts/build-kernel.sh` builds `.build/kernel/kernel` (`KERNEL_FEATURES`
  passes cargo features).
- `scripts/redox-cargo.sh build --release -p <crate>` builds a crate of
  `base/` for Redox.
- `scripts/mk-initfs.sh OUT overlay/usr/lib/drivers/X=PATH …` repacks the
  initfs with an `overlay/` tree. `00_devoverlay.service` copies it over `/`
  early in boot, which replaces rootfs drivers without reflashing. On the
  persistent root these copies remain; reflash or delete them to undo.
- `devmem ADDR [COUNT] | devmem -w ADDR VALUE` (root) reads and writes
  physical MMIO on the board.

### Serial input with Wi-Fi replies

On the development host, NetworkManager's `pbp-test` hotspot runs on
the USB Wi-Fi adapter (`wlan0`, host `10.42.0.1`). The laptop joins as
`10.42.0.139`. Check the current addresses before use. The daemon above
must be running with an idle, logged-in Ion shell on the full image.
The helper never sends login credentials, interrupts a job or resets
the machine. If the UART receive wire fails, the shell can still take
commands and send its output over Wi-Fi.

```sh
nmcli device status
iw dev wlan0 station dump
ip neigh show dev wlan0
ping -I wlan0 -c 3 10.42.0.139
scripts/pbp-status.py --host 10.42.0.1 --board 10.42.0.139
```

Use an isolated test network. Each call starts a short-lived Python
listener bound to the board's Wi-Fi address and accepts the specified
host. The protocol is plaintext. The host requests a fixed set of
diagnostics and checks a per-run marker and length. Output can contain
device names and filesystem IDs. Keep it local.

For a desktop trial without Python or Bash, see the
[manual confirmation procedure](docs/diagnostic-trial.md). It includes
the `--trial-copy` image, the QEMU check and a Rust status reporter
invoked with `scripts/pbp-status.py --native`.

With the full image's normal non-profiling kernel and the rebuilt
`profiled` staged locally, run `scripts/pbp-status.py --test-profiled`.
The board checks the received binary against its SHA-256 sent over
UART, runs it in a temporary directory and reports its exit status.
Expect `0:Found no CPUs with profiling enabled, exiting`. This leaves
the installed daemon unchanged.

Run `scripts/pbp-status.py --test-runtime` to build and transfer the
four [runtime checks](#check-the-installed-files-and-runtime) one at
a time. Use `--redox /path/to/build/redox` for an alternate prefix.
The static probes exercise the host build's libc on the laptop. The
dynamic probes exercise the laptop's installed loader, libc and C++
runtime. Each
successful check prints the SHA-256 of the program it ran. The same
UART digest check and temporary-directory cleanup apply.

After building full or `make r.host:go CONFIG_NAME=full`, run
`scripts/pbp-status.py --test-go`. The host's Redox Go compiler builds
a small AArch64 program that exchanges data between goroutines through
a pipe and checks timer delivery. Use `--test-slots` to run only
`status` with the staged slot manager. Both support `--redox` and
leave the installed programs and boot selection alone.

To exercise the power-key and optional timer wake registers while the
board stays awake, build the standalone driver and run the
[foreground checks](docs/board-checks.md#power-key-wake) separately.
Leave the power key released and avoid concurrent suspend requests.

```sh
(cd base && ../scripts/redox-cargo.sh build --release --locked -p rk3399-powerd)
scripts/pbp-status.py --test-wake
scripts/pbp-status.py --test-timeout
```

The updated power daemon accepts `mem timeout=10` on
`/scheme/power/suspend` for an attended experiment. This requests an
additional PMU wake after about ten seconds. The board passed the
awake register checks. Actual timer wake is unverified and a forced
power-off may still be necessary. See the [board checklist](docs/board-checks.md#one-attended-session).

## Firmware

The eMMC's `u-boot.itb` (sector 0x4000, 0x744 blocks) is Manjaro's U-Boot
2021.10 with its TF-A BL31 replaced by mainline TF-A v2.16.0, for the
suspend/resume fixes since v2.5. `scripts/board_firmware.py` reproduces
the boot files from public Manjaro and TF-A inputs. The lower-level
`scripts/rebuild-uboot-itb.py` also accepts a known boot-area backup.
Follow the [verified firmware reconstruction](docs/firmware.md) first.
The following sizes apply only to that exact reference image. To flash
it from the U-Boot prompt: `loady 0x10000000` (send the
file with `scripts/pbp-loady.py`), `mmc dev 0`,
`mmc write 0x10000000 0x4000 0x744`, then `mmc read 0x20000000 0x4000 0x744`
and `crc32 0x20000000 0xe8800` must match the script's output. To go back,
write the same blocks from the dump. A broken `u-boot.itb` leaves U-Boot
SPL unable to boot from the eMMC; recovering then needs an SD card with
U-Boot.

## Notes on RK3399 quirks handled

- U-Boot gates the USB2 PHY 480 MHz clocks (CRU CLKGATE_CON6 bits 5/6) when
  it exits boot services. OHCI register reads then stall the bus forever.
  `ohcid` ungates them and resumes the PHY host port (GRF `0xe458/0xe468`)
  before touching the controller.
- DMA buffers are mapped uncached on aarch64. The kernel cleans and
  invalidates the cacheable linear-map alias of newly zeroed frames;
  otherwise evicted dirty lines corrupt descriptors.
- Switching TTBR0 needs an ISB before the TLB flush. All address spaces
  share ASID 0. Without the ISB, a Cortex-A72 can keep walking the previous
  process's table after the flush, while speculatively fetching the
  predicted ERET target. The process then dies with an undefined-instruction
  exception on the instruction after `svc`, even though memory holds the
  right code. The kernel prints a diagnostic for such exceptions: TTBR0, a
  table walk, and what the data side reads at the PC.
- AArch64 instruction caches are not coherent with data writes. The kernel
  (rmm `Arch::sync_icache`) cleans and invalidates when user code pages are
  mapped executable. It does the same when exec unmaps the writable alias
  it loaded a child's code through.
- xHCI bulk transfers over 64 KiB were built wrongly upstream (same buffer
  address in every TRB, 16-entry rings). Link TRBs also lacked the chain
  bit, so a TD that wrapped around the ring broke. Halted endpoints were
  never recovered: `xhcid` now reports stalls, and `usbscsid` resets the
  endpoint and clears the halt. All of these are fixed.
- Many USB flash drives reject READ(16)/WRITE(16). `usbscsid` uses the
  10-byte commands when the range fits, like Linux.
- The Wi-Fi module's 32 kHz sleep clock is the RK808's CLKOUT2, off after
  reset. Without it the BCM43456 never answers on SDIO. `rk3399-powerd`
  enables it for the device tree nodes that reference it.
- Rockchip's dw_mshc reports the SDIO card interrupt on RINTSTS bit 24
  (Linux: `sdio_id0 = 8`), not bit 16 as in the generic DesignWare docs.
- Redox's `netstack` did not answer pings (smoltcp was built without
  `auto-icmp-echo-reply`), and its 64 KiB TCP buffers ruled out window
  scaling. Both are fixed.
- `netstack` never closed an accepted TCP connection: accept counted a
  reference to its socket twice, so the socket outlived its file. No FIN
  was sent (a client reading to end of stream waited forever), and each
  connection leaked 320 KiB of buffers, slowing the stack down over a
  long uptime. Closing now sends what is still buffered and a FIN before
  the socket goes. accept also handed out connections before the
  handshake had completed, and their first read returned end of stream;
  with Wi-Fi power save this hit the first connection after an idle
  period. And `connect` returned before the handshake, so it never failed:
  a refused connection only showed up at the first read or write. A
  blocking `connect` now waits for the handshake and returns
  ECONNREFUSED on a reset (relibc asks netstack for a `connected` dup);
  non-blocking sockets still return at once. All of these are fixed.
- `xhcid` stalled every transfer on a controller seconds into steady
  traffic (a USB Ethernet adapter under TCP). It had two bugs:
  - Its interrupt reactor armed a 50 ms safety-net check only if
    transfers were outstanding when it went to sleep. A transfer
    submitted afterwards relied on its interrupt alone, so one missed
    interrupt left the reactor asleep for good. A request now wakes it.
  - Interrupts were missed so often because Event Handler Busy was
    cleared after every event, not once per batch as Linux does. The
    controller then skipped most interrupts: about a thousand misses
    per 50 MiB, at 5 Mbit/s. Now none are missed and it runs at
    18.5 Mbit/s.
- A futex wait that timed out stayed on the futex's queue in the kernel. A
  later wake on that address then cut short whatever the thread waited on
  by then (a sleep or event queue read returned EINTR), and the real waiter
  could miss the wake. The desktop taskbar died from such an EINTR, which
  logged the user out. Fixed in the kernel (timed-out waiters leave the
  queue); the taskbar also retries on EINTR now.
- relibc's "C" locale is UTF-8. Cross-compiled GNU programs guess
  otherwise, and gnulib's replacement `mbrtowc` then treats bytes
  0x80–0xff as characters: `grep -i` with several patterns aborted. The
  grep recipe now tells configure the truth
  (`gl_cv_C_locale_sans_EILSEQ=yes`); other gnulib-based recipes may need
  the same. A second wrong guess (that `gettimeofday` and `tzset` clobber
  `localtime`'s buffer) made gnulib wrap `localtime` with a wrapper that
  called itself: `diff -u` and `diff -c` overflowed the stack and printed
  nothing. diffutils is now built from source with
  `gl_cv_func_gettimeofday_clobber=no gl_cv_func_tzset_clobber=no`; the
  upstream binary package has the bug. sed is built from source with the
  same values, so `s/äpfel/X/I` matches non-ASCII letters too.
- The board slowed down over hours of uptime (pings of 50–1400 ms, a
  transfer crawling at 0.2 MB/s). The kernel's timeout registry, which it
  scans on every timer interrupt, only dropped an entry when it expired:
  every write to a `/scheme/time` handle added one, and `netstack` re-arms
  its timer on every poll. The registry grew from 13 entries to 177 in
  50 idle minutes, and to thousands under load. Re-arming now replaces the
  handle's entry and closing removes it: after 2 GB over Wi-Fi it holds
  13. Two smaller process fixes from the same hunt: when a process exited,
  the process manager moved each child's own exit statuses to init (a live
  child lost them) and dropped the exiting process's (init could never
  reap those zombies); and a scheme without `fcntl` made `F_GETFL` fail on
  all of its files, so `cat` and `awk` could not read `/scheme/proc/ps`.
- Terminal signals: ptyd sent Ctrl-C, Ctrl-\\ and Ctrl-Z to the process
  group named when the terminal was acquired (relibc sends it from a
  helper process that exits at once), not to the foreground group set
  with `tcsetpgrp`. A program in a pty without a job control shell got
  nothing, and window size changes sent no SIGWINCH at all. ptyd now
  signals the `tcsetpgrp` group and sends SIGWINCH when the size
  changes; relibc's `TIOCSCTTY` makes the caller's group the foreground
  group, as on Linux. Separately, the `libc` crate's Redox `struct termios`
  had a `c_line` byte that relibc's lacks, shifting every control
  character by one for Rust programs (`stty -a` printed `intr = ^\`,
  and `stty min 1` set `time`). uutils is built against a fork
  (`libc/`, branch `pinebookpro-0.2.189`) with the layout fixed; other
  Rust programs that touch `c_cc` through `libc` or `nix` need the same
  `[patch.crates-io]`.
- The RK808 RTC has a bogus November 31. Like Linux, the driver compensates
  for every 30 November → 1 December transition since 2016, so Linux and
  Redox agree on the time.

## References

- [Redox build system](https://gitlab.redox-os.org/redox-os/redox/)
- [Pinebook Pro documentation](https://pine64.org/documentation/Pinebook_Pro/)
- [Linux Pinebook Pro device tree](https://github.com/torvalds/linux/blob/master/arch/arm64/boot/dts/rockchip/rk3399-pinebook-pro.dts)
- [Linux RK3399 SoC device tree](https://github.com/torvalds/linux/blob/master/arch/arm64/boot/dts/rockchip/rk3399-base.dtsi)
- RK3399 TRM (CRU, GRF, USB2 PHY, DesignWare MMC, rk3x I2C)
- RK3399 datasheet V2.1: `docs/datasheets/` (overview, pinout and electrical
  data; register details are in the TRM)

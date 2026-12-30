# Pinebook Pro hardware checks

## Full installation on eMMC

On December 30, 2026 UTC the laptop booted the 405-package full image
in A and confirmed it as the default. B retains the prior full system.
Both slots are 29 GiB. The new root reported 24.6 GiB free. The SD
card and NVMe namespace were left in place. No boot firmware was flashed.

The production input was the [full Make image](verification/images.json)
with SHA-256 `482755ca103b94cc44b1fcf5ce0e9da43962653f24558666cf10931dc408d488`.
Use the [production staging procedure](diagnostic-trial.md#stage-a-production-image).
The QEMU test used desktop B and a 33,351,680-sector A/B disk. The
4.4 GiB copy took 911 seconds in the guest. The guest confirmed A
automatically after a separate stage and try. On the laptop the
receiver verified the 2,323,906,143-byte archive and unpacked root.
The slot manager verified the staged filesystem and compared its
kernel, initfs, slot manager, confirmation service and Wi-Fi settings
while B was still the default.

At 12:04 UTC, after scheduling one attempt from B, `shutdown -r`
left the screen black with the power light on. The keyboard did not
respond. No fresh DHCP lease or serial output appeared during the
watchdog window. A single attended power cycle restored the display
stack and Wi-Fi. The boot stage that stalled is unknown. Capture UART
from firmware through kernel startup on the next attended restart.
The successful cold start does not establish reliable warm reboot.

At 12:15 UTC the physical checks showed:

* `redox-slot status` on `/scheme/disk.emmc/0` reported
  `running: slot A (trial boot, confirmed)` and `default: slot A`.
  The previous B filesystem retained its identity.
* Redox 0.5.12 AArch64 kernel `d24141f8032597a9e8524c76254fd87515a2c42f`
  ran with CPUs 0–5 online. The profiling service exited cleanly with
  no CPUs enabled. The framebuffer driver, Orbital and orblogin ran.
* [Both installation checks](verification/README.md#check-a-full-installation)
  passed. All 405 package names matched the QEMU inventory. The six
  directory digests matched across 3,487 files and links including
  25 Orbital launchers and 28 desktop integration files. Programs were
  not individually launched. The prior B installation had 404 packages
  and lacked `rk3399-dptx-firmware`.
* SHA-256 readback matched all 39 recorded `/usr` files, including the
  boot files, drivers and DisplayPort firmware. This excludes the EFI
  executable on the shared ESP.
* The new system reported the lid open and brightness 100. The
  [attended close and open cycles](#lid-transitions-on-the-full-system)
  were observed on B before staging A.

## Physical checks, December 29, 2026 UTC

The laptop responded through the USB Wi-Fi hotspot and input-only CH340
console. The UART still accepted shell commands even though no prompt
or terminal output reached the serial log. SSH was off. See the
[reproduction procedure](../README.md#serial-input-with-wi-fi-replies).

* Redox 0.5.12 AArch64, kernel
  `db9e0ba427f5a31ede5d53e08b287f110962b43e`, all four A53 and both
  A72 cores online. The temperature was about 48 °C on AC power.
* eMMC slot B was running and default. Both slots were 29 GiB. The
  shared EFI redox directory contained an empty env and the slot record.
  The SD card contained a 953.6 GiB FAT32 filesystem. Preserve it.
  An NVMe namespace with a 13.4 GiB RedoxFS partition was listed.
* The HAILUCK keyboard, USB hub and Sonix camera enumerated. Camera
  metadata reported 640×480 YUYV at 20 fps. The Wi-Fi, audio, Bluetooth,
  Mali and SPI schemes were present. The FUSB302 reported ID 0x81 with
  nothing attached. These checks did not exercise every peripheral.
* The installed kernel, initfs, RedoxFS, redox-slot, Wi-Fi and MMC
  executables matched the staged builds by SHA-256. The installed power
  and audio drivers and profiled differed. The boot log contained
  profiled's readiness panic. A temporary run of the rebuilt profiled
  (SHA-256 `98e9aa70697a3a27ad57c7a10529985769155fbb1c92ccd57433477abace86e9`)
  returned status zero after reporting no CPUs with profiling enabled.
  These initial checks ran before the slot A trial below.
* The three temporary runtime checks passed over the same connection.
  The static C program located its own load segment via `dl_iterate_phdr`
  with the updated relibc. The dynamic C program passed using the
  installed loader. The static Rust test captured backtraces and caught
  panics on two threads. The current `scripts/pbp-status.py --test-runtime`
  also checks C++ exceptions. That fourth check has only run in QEMU.
* With the charger disconnected, a temporary program built by the
  updated host Go compiler printed `PBP_GO_OK redox arm64 go1.27.3`.
  The newly built `redox-slot status` recognized eMMC, slot B running
  and default, and the inactive RedoxFS in slot A. Use `--test-go`
  and `--test-slots` separately. These checks left the boot selection
  unchanged and did not install any packages.
* A temporary build of `redox-slot compare` matched the Wi-Fi settings,
  Python 3.12, Bash and the slot confirmation unit in the unmounted A
  slot to B. The kernel, initfs and several drivers differed. No file
  contents were returned by the comparison.

## Desktop trial on eMMC

On December 29, 2026 UTC the [manual trial procedure](diagnostic-trial.md)
ran on the same laptop. The desktop used the sources in repository
commit `0204cce`. The test checkout reported kernel `c2f52df11531edc92b0006faba30283fb9b9aaca`.
Its Git tree `99e61ded4216658da0d32d2b838035c5e1175e8b` matches
kernel patch queue revision `a15bd485`. The base tree was
`af19252278a21b1a4610e970a15291750d895114` at queue revision `4be32339`.
Local build commits, paths, filesystem metadata and installed settings
can differ between reproductions. These SHA-256 values identify this test.

| Artifact | SHA-256 |
| --- | --- |
| Desktop disk tested under QEMU and used to prepare the transfer | `e385ec390bc67cf65cca803151200a8942f254c2806396b7ad8619c7b124e94f` |
| /usr/lib/boot/kernel | `285b03d89e867567d88ba96baaa35a594dd5dfc90404bd6bc59937c8938f91d5` |
| /usr/lib/boot/initfs | `cfb8a9c2011e919693f1ca5875c30d5b3f27454435f44e6332c91e6d9711224f` |
| /usr/lib/drivers/rk3399-powerd | `65de86c1a3f137c791c06ef19163b58216f6f789fc58c7c823781b2542ed89ad` |
| /usr/bin/redox-slot | `bbd20d8ebfaabeb9388256f1fe7091501c05888d11add4b95e65524a76671d3b` |
| /usr/bin/pbp-report | `e4d6b6b9466c2dd71b4fe1533ddcd025dd0f2fab0737680b25d9126b09f9db8d` |

The bundled manager staged A from B and compared the boot files,
slot manager, reporter, confirmation service and Wi-Fi settings before
requesting one attempt. After `shutdown -r` at 10:19 UTC, Wi-Fi
reassociated in about 25 seconds and ping replied after 33 seconds.
The native report showed A running, B default and zero tries left.
All five file hashes above matched on the running laptop. The serial
console still accepted input without returning output.

| Test on A | Result from /scheme/sys/log |
| --- | --- |
| Kernel freeze for 1 second | Timer after 1,000 ms, 148 waits, 5 of 5 CPUs restarted |
| Park and restart twice | 5 of 5 CPUs restarted both times |
| Power driver freeze for 3 seconds, twice | Timer after 3,000 ms, 299 waits, 5 of 5 CPUs restarted each time |

The second power driver run restored a requested brightness of 57%.
The check put it back at 100%. These were register and scheme checks.
Panel appearance and key wake need an observer. The deep resume count
remained zero. At 10:22 UTC `sys/trial_ok` cleared the kernel watchdog
deadline without promoting the trial. B remained the fallback. No deep
sleep or firmware update was attempted.

The trial exposed a failed metadata lookup for `sys/freeze` despite
successful writes. The corrected kernel passes the metadata and wake
tests in QEMU. At 49.5 MHz the SD controller selected 180 degrees
after CRC errors at phase zero. Its initial log showed a signature of
`0000` while a direct read returned `55 aa`. The updated MMC driver
reads the sector again at the selected phase before reporting success.

## Attended lid and input checks, December 30, 2026 UTC

The [desktop trial](#desktop-trial-on-emmc) was still running in A
with B as default. With the barrel adapter disconnected, the operator
reported a working panel. `scripts/pbp-status.py --native` returned
`state=open` from `/scheme/power/lid` at 11:05:00 with the lid open,
at 11:05:30 and 11:05:32 with it fully closed, and at 11:06:07 after
reopening. The panel was already lit when first visible. This build
of the reporter did not include a backlight reading. These samples
do not exclude a transient switch event.

On the built-in keyboard the operator typed `abc`, toggled Caps Lock,
typed the same keys again and toggled it back. Both the letter case
and the physical Caps Lock LED changed as expected. Fn+F1 visibly
dimmed the display and Fn+F2 restored it. The backlight responded to
the keyboard independently of the failed lid test.

A mouse on the right USB-A port moved the pointer and clicked both
on first attachment and after reconnection. The built-in touchpad
worked with the mouse unplugged. The test did not capture the mouse's
negotiated speed or the hub transaction trace.

[PINE64 locates the lid magnet](https://pine64.org/documentation/Pinebook_Pro/Features/Additional_hardware/#lid-closed-magnet)
on the right display bezel, about 38 mm above the bottom. The
[Linux device tree](https://github.com/torvalds/linux/blob/master/arch/arm64/boot/dts/rockchip/rk3399-pinebook-pro.dts)
uses GPIO1_A1, active low with a pull-up. Compare the live pin mux,
direction, bias and input level before attributing the result to
the Hall sensor or magnet.

### Inspect the raw signal on the full image

On December 30 the next normal boot selected B. The UART return path
worked again. The driver reported GPIO1 pin 1 as active low and
inactive at startup. At 11:17:28 UTC with the lid fully shut the
following read-only checks on B returned:

| Register or file | Value | GPIO1_A1 interpretation |
| --- | --- | --- |
| PMUGRF GPIO1A IOMUX, 0xff320010 | 0x00008000 | GPIO function |
| PMUGRF GPIO1A P, 0xff320050 | 0x00004a68 | Bits 3:2 = 2, pull-down |
| GPIO1 SWPORTA DDR, 0xff730004 | 0x00402009 | Input |
| GPIO1 EXT PORTA, 0xff730050 | 0x007dbc83 twice | Bit 1 high, inactive |
| `/scheme/power/lid` | `state=open` | Agrees with the pin |

The [schematic](https://files.pine64.org/doc/PinebookPro/pinebookpro_schematic_v21a_20220419.pdf#page=10)
routes HALL_SEN to GPIO1_A1. The [RK3399 pin controller](https://github.com/torvalds/linux/blob/master/drivers/pinctrl/pinctrl-rockchip.c)
uses the default bias encoding for GPIO1. The observed bias differs
from the device tree's pull-up. This alone does not explain a high
input with an internal pull-down. The existing driver sets the mux
but does not apply the bias phandle.

To repeat on a full boot with the power driver active, run
`scripts/pbp-status.py --lid` from the host before closing, while
closed, and after reopening. This reads only the known, clocked
registers above. The tool brackets the scheme reads with two input
samples. Discard samples during movement and allow for two 20 ms
polls of debounce. Look for stable levels 1, 0, 1 and states open,
closed, open. Check brightness falls to zero and returns to the
initial setting. Check the panel visually too. The serial log also
contained an isolated earlier `lid closed` message without a matching
open event or synchronized observation. It cannot establish a
successful cycle.

### Lid transitions on the full system

On December 30, 2026 the observer saw the panel go dark and come
back on slot B (kernel `db9e0ba427f5a31ede5d53e08b287f110962b43e`).
The driver log at `/scheme/logging/misc/power/rk3399-powerd.log`
recorded these UTC times.

| Closed | Opened | Elapsed |
| --- | --- | ---: |
| 11:31:19.123 | 11:31:24.103 | 4.980 s |
| 11:31:25.483 | 11:31:29.083 | 3.600 s |
| 11:34:03.904 | 11:34:04.377 | 0.473 s |

The first two pairs fell within a temporary pull-up test. The UART
return went silent before the test, so there is no independent
readback of the intermediate value. At 11:33:14 the diagnostic over
Wi-Fi showed the original pull-down. The register read back as
`0x4a68` before and after the third pair. The observer confirmed
the same panel behavior in this control test. On reopening, the
scheme reported open and brightness 100.

This confirms the switch can drive the backlight with the stock
setting. It does not establish reliable detection at every lid angle
or explain the earlier missed closures. Keep the original pin bias.
These transitions do not request system sleep.

## Serial return path

At 11:00 UTC on December 29 the host had the CH340 at 1,500,000 baud,
8N1 with receive enabled and flow control off. Reopening the port and
resetting only that USB device did not restore output. The host logger
still drove the console and received answers via the Wi-Fi procedure.

On the running desktop trial, `devmem 0xff77e028` returned `0x8150`.
GPIO4_C3 and C4 were both function 1, matching the UART2C group in
the Linux and U-Boot device trees. UART2 line control at `0xff1a000c`
was `0x03`. While the console was printing, the transmit FIFO level
at `0xff1a0080` was 1 and line status at `0xff1a0014` was 0. Two idle
samples one second apart read FIFO level 0 and line status `0x60`.
These observations cannot establish electrical continuity to the host.
Do not use blind U-Boot commands or a serial upload in this state.

## CPU frequency scaling

At 09:55:13 UTC the old driver logged `cpufreq: Big: read 0x0: timeout
in STOP (IPD 0x3)` after more than six hours of uptime. Both clusters
stopped scaling. The next thermal report showed 46.25 °C, LITTLE at
1416 MHz and big at 1200 MHz. The log is available on Redox with

```sh
grep cpufreq /scheme/logging/misc/power/rk3399-powerd.log
cat /scheme/power/thermal
```

This boot predates the I²C progress deadline fix. The timeout alone
cannot identify its cause. The current governor also retries a timed-out
regulator selector read once after the controller stops. It never retries
a voltage write. The host tests exercise both clusters against simulated
registers, including failed verification and throttling after recovery.
For a longer board run, record the elapsed time, read retries, transition
count and any `cpufreq=disabled` line along with the USB-C errors below.

On the desktop trial at 10:50 UTC the ondemand governor reported
4,812 transitions, 620 checks, 48.75 °C and frequencies of 1,416 and
1,800 MHz. A temporary copy of the extended Rust reporter saw counters
advance on all six CPUs and counted the three freezes and two park
tests recorded above. The copy was removed. The trial had run for
about 31 minutes at that point, much less than the earlier boot.
At 11:39 UTC, about 80 minutes after boot, ondemand was still active
after 12,305 transitions with zero read retries and a reported CPU
temperature of 47.5 °C. Testing stopped because of the battery reading.

## Battery and external power

On December 29 the installed image reported AC online, 100% charge
and 4,815,950 to 4,873,290 µV across four readings. The CW2015
reported version 0x70, mode 0x00 and config 0x18. The profile flag
was clear. The owner reported an unmodified machine on the 5 V barrel
supply. With that supply disconnected the same boot stayed reachable
over Wi-Fi. These are **gauge readings**. Actual cell voltage has not
been independently measured.

| Supply | Reported voltage (µV) | GPIO4_D0 | Reported capacity |
| --- | ---: | --- | --- |
| Barrel adapter | 4,815,950–4,873,290 | Low | 100% |
| Disconnected, 09:28 UTC | 4,145,255 | Low on subsequent reads | 100% |
| Disconnected, 09:29 UTC | 4,140,070 | Low | 100% |
| Disconnected, 09:30 UTC | 4,130,615 | Low | 100% |
| Disconnected, 09:45 UTC | 4,101,640 | Low | 98% |
| Disconnected, 09:55 UTC | 4,051,315 | Low | 94% |

After reconnection and booting the trial, the driver reported
`profile_loaded=0`, `gauge_soc=100`, `capacity=unknown` and
`status=unknown`. At 10:30 UTC the reading immediately after a timed
wake was 4,352,960 µV. The driver flagged it as above the design
maximum. The next three samples were 4,284,335, 4,301,720 and
4,294,705 µV. The high readings recurred while awake.

| Trial time (UTC) | Reported voltage (µV) |
| --- | --- |
| 11:24 | 4,356,620, 4,365,465, 4,372,785, 4,367,600 |
| 11:33 | 4,361,500 |
| 11:39 | 4,902,570 |

The last report still had `alert=0` and `gauge_soc=100`. Neither
field establishes that charging is safe. The trial remained
unconfirmed with the original full installation as the fallback.

USB-C reported no attachment or VBUS. With the barrel supply disconnected,
`GPIO4_SWPORTA_DDR` was `0x0c000000`, `GPIO4_EXT_PORTA` was `0x048f3f0f`
then `0x049f3f06`, `GRF_GPIO4D_IOMUX` was zero and `GRF_GPIO4D_P` was
`0xaa89`. Pin 24 was a GPIO input with pull-up as specified by the
[device tree](https://github.com/torvalds/linux/blob/666539eecdf4db623f5e3c3e55cf9f2dfad24aa4/arch/arm64/boot/dts/rockchip/rk3399-pinebook-pro.dts#L793-L796).
The pin was low both at boot and after unplugging. The scheme's
`online=1` follows this active-low signal. Do not rely on it to decide
whether external power is available for an update.

The driver uses the CW2015's 305 µV per step, consistent with the
[Linux gauge driver](https://github.com/torvalds/linux/blob/master/drivers/power/supply/cw2015_battery.c#L285-L308).
The [pinned Pinebook Pro battery node](https://github.com/torvalds/linux/blob/666539eecdf4db623f5e3c3e55cf9f2dfad24aa4/arch/arm64/boot/dts/rockchip/rk3399-pinebook-pro.dts#L33-L39)
specifies a maximum design voltage of 4,350,000 µV. The updated driver
resolves the gauge's `monitored-battery` phandle and uses the original
board value when older Pinebook Pro firmware lacks the link.

The [V2.1 schematic, pages 11–12](https://files.pine64.org/doc/PinebookPro/pinebookpro_schematic_v21a_20220419.pdf#page=11)
shows the gauge's CELL pin connected through R89 to VCC_BAT+.
[PINE64's charging notes](https://pine64.org/documentation/Pinebook_Pro/_full/)
describe hardware charge control. Investigate the unexpectedly high
reading independently before resuming charging.

`/scheme/power/battery` now includes the raw `gauge_soc` byte,
`profile_loaded` and the design maximum when known. Above that maximum
or with no profile flag it reports unknown capacity and status, keeps
the measured voltage and alert, and discards the cached estimate. It
does not program a battery profile or control charging. Host tests
replay both sets of samples. The initial readings came from the older
daemon in B. The A trial used the updated reporting logic.

### Orbital battery display

Both graphical profiles build the launcher from the same pinned
Orbutils source. The normal user's login namespace includes `power`
for status reads. The daemon checks for root before accepting writes.
The launcher polls `/scheme/power/battery` every five seconds on one
worker. An unprofiled gauge shows voltage instead of a percentage.
The taskbar highlights high voltage, a gauge alert or at most 10%
remaining. A failed read or 15 seconds without a fresh reading replaces
the previous measurement with `Battery ?`. Systems that have never
reported a battery show no indicator.

Run `scripts/test-powerd.sh` to exercise the parser and stale readings.
The QEMU desktop without a power scheme showed no battery label. On the
board compare the displayed value with `cat /scheme/power/battery`
from the user account once the power issue has been resolved. Use the
recorded inputs for warning tests. Do not try to recreate a high
voltage condition on hardware.

## Power-key wake

On December 29 the live DT identified an active-low power key on
GPIO0_A5. The GPIO data direction bit was clear (input) and the
released pin read high. The PMU falling-edge enable was clear.
The [RK3399 TRM, part 1, pp. 497–499](https://opensource.rock-chips.com/images/e/ee/Rockchip_RK3399TRM_V1.4_Part1-20170408.pdf#page=497)
describes the individual edges in CFG0–3 and the group enables in CFG4.
[TF-A v2.16.0](https://github.com/ARM-software/arm-trusted-firmware/blob/v2.16.0/plat/rockchip/rk3399/drivers/pmu/pmu.c#L887)
sets the GPIO group bit before entering sleep. Its resume path clears
the status and CFG4, so reading them later cannot tell us what woke
the machine. The [optional TF-A wake trace](firmware.md#optional-wake-trace)
captures those registers before the clear on a diagnostic build.

The [foreground check](../README.md#serial-input-with-wi-fi-replies)
runs `rk3399-powerd --check-wake` only. Keep the key released and avoid
concurrent suspend requests. It maps GPIO read-only and saves, sets,
reads back and restores bit 5 of PMU_WAKEUP_CFG1 at 0xff310004. It never
enters sleep or starts a daemon. Observed with kernel db9e0ba and driver
source ae279e9a on the installed system

```text
0:PBP_WAKE_OK PMU_WAKEUP_CFG1 0x0 -> 0x20 -> 0x0
rk3399-powerd f9e2bf938bd53572cd92497d8797488c365a65c72c7c9ecea76cdd1c6820b27f
```

Independent register reads confirmed CFG1 returned to zero and
`resume_count` stayed at zero. This checks the awake register path.
Whether the input reaches the PMU with pads clamped in sleep remains
an open question. The driver keeps the GPIO bank interrupt enabled
during a suspend attempt and restores both routes on return.

Run the host regression without hardware using

```sh
rustc --edition=2021 --test tests/rk3399_wake.rs -o /tmp/pbp-wake
/tmp/pbp-wake
```

## PMU timer wake

The power scheme accepts one optional `timeout=N` on a `mem` request.
N is a whole number of seconds from 1 to 31. The driver programs the
20-bit timeout counter at `0xff3100bc` before enabling bit 10 of
WAKEUP_CFG4 at `0xff310010`. It declines to take over an active timer,
checks both writes and restores the original count after a failed
attempt or resume. Without this argument it leaves the timer alone.
The option belongs to the power daemon. The kernel receives only the
validated kernel arguments.

The [RK3399 TRM, part 1, pp. 499 and 542](https://opensource.rock-chips.com/images/e/ee/Rockchip_RK3399TRM_V1.4_Part1-20170408.pdf#page=499)
defines these fields. The timing estimate uses 32,768 ticks per second
based on [TF-A's power mode clock selection](https://github.com/ARM-software/arm-trusted-firmware/blob/v2.16.0/plat/rockchip/rk3399/drivers/pmu/pmu.c#L887).
The firmware [initializes the count at boot](https://github.com/ARM-software/arm-trusted-firmware/blob/v2.16.0/plat/rockchip/rk3399/drivers/pmu/pmu.c#L801).

The December 29 awake check used `scripts/pbp-status.py --test-timeout`
with the temporary `rk3399-powerd --check-timeout` program. The values
below are hexadecimal. Independent reads before and after agreed, and
`/scheme/sys/resume_count` stayed at zero.

```text
0:PBP_TIMEOUT_OK PMU_WAKEUP_CFG4,TIMEOUT_CNT (0, 5dc0) -> (400, 50000) -> (0, 5dc0)
rk3399-powerd 29376c36a3918dd62664fcc18214853a751db48fc0baa62ba665de947a3972c7
```

This verifies register access only. Neither wake from sleep nor the
elapsed time has been established on the board.

## RK808 regulator checks

The board's PMU PLL uses LDO3 at 1.8 V (selector 10). The
[RK808 datasheet, rev. 1.6](https://atta.szlcsc.com/upload/public/pdf/source/20240425/B8E89E0BC9643290D08B666B9768CB43.pdf#page=59)
defines a four-bit selector for this output. Its entry for code 13
differs from the [Linux voltage table](https://github.com/torvalds/linux/blob/666539eecdf4db623f5e3c3e55cf9f2dfad24aa4/drivers/regulator/rk808-regulator.c#L225).
The driver declines to set either 13 or the undocumented code 14.
It leaves active voltages alone and verifies changed selectors
before enabling the corresponding output.

For a power-scheme deep-sleep request the daemon now saves the
[RK808 sleep settings](../sources/base/drivers/power/rk3399-powerd/src/rk808/sleep.rs),
programs and checks the sleep selectors of the enabled outputs, and
restores the changed registers on return. The optional `rails-off`
diagnostic applies the [board's suspend-off group](https://github.com/torvalds/linux/blob/666539eecdf4db623f5e3c3e55cf9f2dfad24aa4/arch/arm64/boot/dts/rockchip/rk3399-pinebook-pro.dts#L454)
(BUCK1/2, SWITCH1/2 and LDO5/7). It no longer writes undocumented
selector 0x13 to the unused LDO1/2 outputs. Both settings leave the
running voltage registers alone. The earlier hardware checks predate
this change.

On a new build, compare `/scheme/power/pmic` before and after the test.
Check 0x25–0x26 and the sleep selectors at 0x30, 0x34, 0x39 and even
addresses 0x3c–0x4a. Running BUCK2 at 0x33 can change with CPU load.
If `pmic_restored=0` appears in the wake report or sleep settings
disagree, stop suspend testing and retain the PMIC log. The driver
continues restoring other outputs after an error and returns a failed
write to the caller. Calling the kernel directly bypasses this work.

Run `scripts/test-bringup.sh` for simulated I²C transfers, RK808
selector checks, battery, CPU frequency, wake, kernel and storage
tests. The test binaries are temporary.

## Reading wake observations

The [Pinebook Pro schematic, sheets 2 and 11](https://files.pine64.org/doc/PinebookPro/pinebookpro_schematic_v21a_20220419.pdf#page=3)
connects RK808 CLK32KOUT1 to GPIO0_A0 via R1 (`RTC_CLKO_SOC`).
TF-A selects the external low-frequency clock and the clock input mux
when it configures sleep. These observations establish the intended
source. A running signal in sleep still needs measurement.

Read `/scheme/power/wake` after an attended test. Reading this file
retrieves a saved report without touching any registers. The attempt
count starts at zero in each daemon and advances when deep sleep gets
as far as the final key check. Light sleep, earlier setup errors and
direct kernel requests leave the report alone. The report is lost on
power-off. Both Wi-Fi status reports include it on updated images.

* `requested=0` means the key was held or already pending. The daemon
  skipped the kernel call. `resumed=1` means the call succeeded or the
  kernel counted a new resume. Check `errno` too. For instance a CPU
  restart can fail after wake. Compare with `/scheme/sys/resume_count`.
* `rtc_elapsed_s` uses two RK808 readings. It includes time spent
  entering sleep and restoring devices, has one-second resolution and
  can be unknown. Compare with an independent clock.
* The before and after lines capture GPIO0_A5 input release, raw GPIO
  interrupt, PMU falling-edge latch, PMU wake status, PMU interrupt
  status and wake configuration 4. The GPIO guard acknowledges the
  interrupt **after** the second sample. A bit present in both samples
  may be stale. No key or timeout cause is inferred.
* [TF-A clears wake status and CFG4](https://github.com/ARM-software/arm-trusted-firmware/blob/v2.16.0/plat/rockchip/rk3399/drivers/pmu/pmu.c#L1456)
  before Redox runs. Expect zeros there on return even on a successful
  wake. See the [optional UART trace](firmware.md#optional-wake-trace)
  for the firmware-side values. The [TRM, part 1](https://rockchip.fr/Rockchip%20RK3399%20TRM%20V1.4%20Part1.pdf#page=511)
  describes PMU_INT_ST, GPIO0_NEG_INT_ST and WAKEUP_STATUS.

The readout has been exercised with simulated MMIO. Actual latch
retention and RTC timing still need the checks below.

## One attended session

1. Verify the power setup first. [PINE64's hardware guide](https://pine64.org/documentation/Pinebook_Pro/Guides/Caring/)
   requires the battery to be disconnected when the bypass is in use.
   Check the actual battery voltage and DC detection with qualified
   help before further charging or high-load testing. Save any open work.
   Check the [UART return path](#serial-return-path) with a known-good
   Pinebook Pro debug cable. Confirm the plug seats fully and capture
   both U-Boot and Redox output. Keep the USB Wi-Fi hotspot active. A working return
   path is particularly useful for early boot and suspend diagnostics.
2. Have a spare bootable test SD card and a separate recovery card
   available. Identify which card may be overwritten. Start with the
   [SD boot procedure](../README.md#booting-from-sd) and the **full**
   image. Keep the installed eMMC and firmware intact. Verify that
   the root device is the SD card with `lsblk` before testing changes.
   Check for EFI overrides if the kernel or initfs differs.
   For the [PCIe checks](storage.md#rk3399-link-and-address-assignment),
   record `lsblk`, `lspci`, the files under `/var/lib/pcid` and the
   lines containing `rk3399 pcie` or `nvmed` from `/scheme/sys/log`.
   Compare cold boots and warm restarts with a known-good drive if
   available. Power down before any hardware change. Leave the existing
   NVMe partition intact.
3. Repeat the [lid and keyboard checks](#attended-lid-and-input-checks-december-30-2026-utc)
   on the updated image. Compare `/scheme/power/lid` and the backlight
   before, during and after closing the lid. Repeat the mouse test on
   the right USB-A hub with a known low-speed device and record the speed.
   Unplug and reconnect the USB-C Ethernet adapter in both orientations.
   Verify address renewal and a transfer after each reconnection.
4. If available, bring a USB-C charger, inline PD analyzer, wired
   headphones and Bluetooth keyboard, mouse and headset. Check charger
   detection in the default mode. With the battery reading resolved and
   an analyzer available, run the [5 V sink test](usb-c.md#experimental-5-v-sink)
   in both orientations. Confirm zero VBUS output, the current limit,
   detach and return to dual-role mode. If a protected PD test sink
   and an unmarked cable are also available, check the
   [one-shot source](usb-c.md#experimental-5-v-source) on the bench,
   including shutdown and both orientations. With a DP-capable test
   sink, also check [discovery](usb-c.md#displayport-discovery) and
   [two-lane negotiation](usb-c.md#two-lane-mode-negotiation). If HPD
   goes high and the monitor supports 1080p60, run the
   [probe, training and 15-second mirror checks](displayport.md#mirror-test).
   Keep the analyzer attached and confirm that USB 3 survives both
   orientations and that unplugging restores panel-only operation.
   Check headphone
   routing with UART mode disabled, pairing and reconnect, playback,
   media keys and microphone capture. Restore UART mode for debugging.
5. Leave sleep tests until last, with saved work, a recovery path
   and someone present to power the machine back on. See the
   [suspend limitations](../README.md#current-state-verified-on-hardware).
   On the new kernel, start with `printf park-test | cat > /scheme/sys/suspend`.
   Use the unbuffered writer for suspend requests. Direct redirection
   from this image's `printf` repeated a rejected request on exit.
   Look for five of five CPUs restarted, unchanged `resume_count` and
   a responsive keyboard. Next test the new
   [light-sleep file](light-sleep.md#power-key-and-timing) once with
   the timer and once with the power key. **Never use a suspend file
   as a fallback if the freeze file is missing.** For deep sleep use
   the power scheme so it
   can prepare the wake source and restore the peripherals.
   Even `mem edge` can leave the board asleep. On the updated image
   try `printf 'mem timeout=10' | cat > /scheme/power/suspend` first and
   wait without touching the key.
   If the timer works, repeat and press the key early. Record elapsed
   time, key response, `/scheme/sys/resume_count` and the
   [wake report](#reading-wake-observations) for each cycle.
   With the NVMe drive attached, read a file on its mounted partition
   or read one sector of `1p0` if unmounted. Look for `rk3399 pcie:
   restored endpoint` followed by `nvmed: restored controller and
   namespaces` with the current resume count in `/scheme/sys/log`.
   A size query alone can use cached metadata.
   After a successful timed wake, repeat with a
   [Mali job prepared before sleep](gpu.md#keeping-the-render-node-open-across-suspend).
   If resume works, repeat with the USB Ethernet adapter on each
   [xHCI host](light-sleep.md#usb-3-hosts). Look for
   `host controller restored for resume` for both `fe800000_xhci`
   and `fe900000_xhci`, a new port speed report and a new class driver.
   Compare the speed with the pre-sleep value. Try both plug
   orientations on USB-C.
   Check that `/scheme/power/typec` reports the correct orientation
   and `vbus_out=1` again, then verify a transfer. In a separate cycle
   replace the adapter with a charger during sleep. Check that the
   laptop keeps `vbus_out=0` and recognises the external supply.

## Checks on the updated image

Use `scripts/pbp-status.py` over Wi-Fi or capture the boot with
`scripts/lastboot.sh` if UART output works. Keep raw output private. Check the kernel revision, all six CPUs, root device, thermal
readings and `/scheme/power/typec`. Confirm that the full image prints
`Found no CPUs with profiling enabled, exiting` without a profiled panic.
Check the log for USB-C errors during CPU and disk activity, idle time
and adapter traffic. Record duration and attach/detach times.

```sh
scripts/lastboot.sh | grep -aE 'FUSB302 .*timeout|VBUS off|profiled|panicked at'
```

The pre-fix serial log contained 17 FUSB302 timeouts since the last
bootloader banner, eight in READ and nine in STOP. The host regression
reproduces a deadline race. Only a comparable board soak can establish
the effect on disconnects. Exercise the built-in audio codec as well,
since its daemon shares the I²C implementation.

Run `scripts/test-powerd.sh` for the I²C, wake and USB-C host regressions.
The FUSB302 simulation checks both CC lines, retaining the pull-downs
for an attached charger, loss of chip state, an I²C timeout and rejecting
a source or accessory in place of a sink. After any suspend attempt
the daemon checks the controller again before it can supply VBUS.

## Remaining development

Power-key wake from deep suspend remains unresolved. The 5 V USB PD
sink and source are experimental. [DisplayPort negotiation](usb-c.md#two-lane-mode-negotiation) and
[video output](displayport.md) have host simulations. QEMU checks the
native firmware reader and board guard. Test USB-C
separately from the I²C regression. Physical NVMe reliability also needs
repeat cold boots on a known-good drive. QEMU uses a different controller
and cannot settle those questions.

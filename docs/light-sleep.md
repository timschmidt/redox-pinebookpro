# Light sleep and CPU restart

The port has separate paths for testing CPU restart, timed light sleep
and suspend to RAM. The first two passed on the [Pinebook Pro
desktop trial](board-checks.md#desktop-trial-on-emmc) and in QEMU. A real
power-button wake and reliable deep sleep still require
[an attended board session](board-checks.md#one-attended-session).
No automatic lid or idle policy requests either sleep state.

| File | Write as root | Expected behavior |
| --- | --- | --- |
| `/scheme/sys/suspend` | `park-test` | Park and restart the secondary CPUs without sleeping |
| `/scheme/sys/freeze` | `timeout=1` | Park the secondaries and wait on the boot CPU for one second |
| `/scheme/power/freeze` | `timeout=5` | Darken the display and end light sleep on GPIO0 activity or after five seconds |
| `/scheme/power/suspend` | `mem timeout=10` | Attempt deep suspend with a PMU timer. Can require a forced power-off |

**Never send a light-sleep command to either suspend file.** The installed
kernel db9e0ba treats unfamiliar writes to `sys/suspend` as requests for
deep sleep. Both light-sleep files are new. A missing file indicates that
the corresponding component needs an update. The driver never falls
back to the old suspend file.

## Driver suspend inhibitors

The AArch64 kernel exposes `/scheme/sys/suspend_inhibit` to root.
Drivers can open it for writing before entering the null namespace.
Write the exact bytes `hold` before starting a transfer. Keep the same
file open and write `release` after stopping the hardware. Neither
command includes a newline. Each open file description holds at most
one inhibitor. Duplicates share it. Last close releases an outstanding
hold, including on process exit. A repeated hold or an unmatched
release returns `EINVAL`.

All three kernel operations (CPU parking, freeze and deep sleep)
and driver holds share an atomic counter. One caller may reserve
the next idle interval. The kernel yields for up to 50 ms to let
active transfers finish before parking. A driver may need another
driver to complete a transfer, so new holds remain possible until
the count first reaches zero. The final release gives the reservation
exclusive access. New holds and competing suspend requests then get
`EBUSY`. On timeout the kernel releases only the reservation and
returns `EBUSY` without parking any CPU. Check the resume
count **after** successfully acquiring the hold. Do not operate on
a controller until reinitialization has succeeded. Keep holds short.
A device that needs a continuous stream requires its own stop policy.

A driver with several simultaneous operations can share
`common::resume::DevicePower`. Acquire access before using the controller.
The first user holds the inhibitor and samples the absolute resume
counter. Overlapping requests share that hold, including requests on
other threads. The last user releases it. Compare the generation on
each access with the last **successful** device setup. Keep access
alive through hardware completion, including asynchronous callbacks.

In a serialized driver loop use `common::resume::ResumeGate::open`
before setting up hardware. Keep the initial guard through setup and
release it before waiting for requests. Acquire again for **every**
hardware event. If recovery fails, the gate releases the hold, leaves
the old generation pending and waits one second before another reset
attempt. A new generation is eligible immediately.

On a disposable minimal image run the following command pair to
exercise the controls, including duplicate descriptors, overlapping
holds and release on close. It then requires two successful CPU
parking cycles. The test never requests deep suspend.

```sh
work=.build/reproduction
scripts/check-image.py --redox "$work/redox" --profile minimal \
    --irq-copy "$work/inhibit.img"
scripts/test-redox-qemu.py --image "$work/inhibit.img" --cpus 6 \
    --park-test --inhibit-test --output "$work/inhibit-test"
```

## Bluetooth

The controller pump and scheme requests in `rk3399-btd` share the same
recovery gate. On a new generation, the first caller drops the old UART,
clears queued headset samples and reloads the controller. Failed starts
are retried. Powering Bluetooth off cancels a pending retry and the next
wake leaves the controller off. The separate voice reader checks its
own UART generation and retires on power-off, including when it already
holds a reference to the FIFO.

The host tests pause that reader between taking the reference and
acquiring hardware access. They check that neither power-off nor
suspend lets it read the replacement device. Hardware checks still
need a live headset and an input device reconnect.

## Audio

`rk3399-audiod` checks the generation on scheme requests and timer
events. Pending blocking PCM writes and reads wait for recovery through
the usual Redox scheme readiness mechanism. Closing the last microphone
handle defers any required codec access until the device is available.

The driver reapplies clocks and pins, disables both I²S DMA request lines,
stops both PL330 channels, resets the codec and clears both FIFOs before
reusing the original buffers. Recording resumes on the internal microphone
only if it was in use. A failed stop leaves both buffers allocated and
untouched. The register tests in `scripts/test-bringup.sh` cover a stuck
channel, a receive FIFO timeout, codec and microphone errors and a
fault after playback starts. These tests do not exercise physical I²S
timing or the analogue path.

## Wi-Fi

`rk3399-wifid` can receive an SDIO interrupt or a request on either
of its schemes before its first timer event. It reloads the cached
firmware under the hold and checks the MAC and any subscribed interrupt
route before replacing the adapter. The new instance rejoins the
configured network asynchronously. If it cannot enable interrupts
it polls at 5 ms intervals.

Until recovery succeeds the network interface behaves as a down link,
control operations return `ENETDOWN`, stale frames are discarded and a
pending interrupt stays masked. Split writes to `wifi/connect` that
failed during the outage cannot join a partial network name on close.
The host tests check identity and request handling. The SDIO path still
needs a board run with traffic across sleep.

## USB 2 hosts

The OHCI and EHCI drivers hold an inhibitor from startup through IRQ
setup, then once per event batch. Pending interrupt transfers such as
an idle keyboard read can span a sleep. On wake the first event may
be an interrupt, a timer or a scheme request. The driver checks the
generation before touching registers in all three cases.

Both RK3399 companion controllers verify their shared USB2 PHY
reference clock and host mode, then allow 2 ms for UTMI to settle.
The driver invalidates old port and endpoint handles, stops the
controller before freeing its DMA buffers, restarts the schedules and
re-enumerates devices. An old transfer cannot address a replacement
device at the same port. If the PHY or host fails to return, new opens
fail while the driver retries once a second.

On AArch64 the root filesystem also includes a PCI binding for
the OHCI and EHCI controllers emulated on QEMU virt. The matches are
limited to Apple 106b:003f and Intel 8086:24cd with the corresponding
USB interfaces. The PCI path checks BAR0 through `pcid` and uses
legacy INTx when available. Both paths use the same controller,
scheme and class drivers. DMA buffers must fit below 4 GiB.

Unmount removable USB filesystems before deep sleep. Class drivers
are restarted and their open files do not survive. After an attended
wake, look for `host controller restored for resume` in the host logs,
try the keyboard and touchpad and open a fresh webcam stream.

## USB 3 hosts

The xHCI scheme stays registered during recovery. Each poll of an
asynchronous request holds the inhibitor while it can program a
transfer or examine a completion. Waiting for a key or a network packet
does not hold it. The event thread checks for wake on each pass, with
a 500 ms timeout even on an idle interrupt line. Enumeration holds the
inhibitor through port reset and class driver startup.

After a generation change the event thread verifies the PCI function
and BAR, or sets up the DWC3 core, PHY and orientation again. It checks
the capability layout, stops the host and waits for reset before
cancelling pending transfers. A failed check leaves DMA storage pinned
for a later retry. Once the workers have returned, the driver keeps the
scheme root, invalidates other handles and stops the old class drivers.
It allocates new device contexts, scratchpads and command and event rings
before announcing recovery and enumerating the ports. An old keyboard
read can return `ENODEV` during this handoff.

On the Pinebook Pro, the USB-C orientation worker uses the same power
guard. A DisplayPort lease from the old generation cannot control a
freshly configured PHY. Reopen clients after wake. Unmount removable
disks before sleeping and close any external display test first. The
[board checks](board-checks.md) cover the DWC3 and PHY work.

## QEMU checks

### Run all ten checks

Use one minimal build, an ordinary AArch64 UEFI image in `$efi`, and
the [EL3 ROM](firmware.md#qemu-virt-el3-firmware). Choose a new output
directory for each run. Set `QEMU_AARCH64` to select the QEMU executable.

```sh
work=.build/reproduction
scripts/qemu_firmware.py --redox "$work/redox" --output .build/qemu-el3
scripts/test-resume.sh "$work/redox" "$efi" .build/qemu-el3/flash.bin "$work/resume"
```

The suite checks fork and input driver state, CPU parking with a driver
hold, timer and unclaimed interrupt wake, then direct interrupt wake on
GICv3 and GICv2 with DT and on GICv2 with ACPI. The three EL3 boots
exercise USB 2 and USB 3 sharing an interrupt with NVMe, then USB 3
polling. Each uses two firmware suspend cycles. All tests use six CPUs.
The runner removes its temporary probe copy, keeps the individual
`result.json` and serial logs, and returns failure if any boot fails.
Inspect the corresponding top-level log if a case exits before QEMU
starts. These tests cannot validate RK3399 power rails or the physical
wake signal.

On December 29, 2026 all ten cases passed with the minimal profile
built from `252a9b3`. Each direct wake test reported one wait for each
of timer, interrupt and timer, with five of five secondary CPUs back.
The unclaimed interrupt case took 23 waits on that run. The USB 2 and
USB 3 interrupt tests each reported shared GIC interrupt 36. Both and
the polling control recovered NVMe, read fresh disk data and checked
the keyboard after each of two firmware returns. The firmware can
return immediately on QEMU. These timings do not measure sleep power.

### Individual checks

Start with a newly built [minimal image](../README.md#building-an-image)
and a host QEMU with qtest support. Set the paths below to match the build.

```sh
set -eu
work=.build/reproduction
efi=/usr/share/edk2/aarch64/QEMU_EFI.silent.fd
disk="$work/redox/build/aarch64/minimal/harddrive.img"
for gic in 2 3; do
    for acpi in off on; do
        scripts/test-redox-qemu.py --image "$disk" --firmware "$efi" \
            --cpus 6 --gic-version "$gic" --acpi "$acpi" --seconds 150 \
            --freeze-test --output "$work/freeze-$gic-$acpi"
    done
done
```

The test first checks that root can stat the three kernel controls
and the live resume counter. It requires two full one-second waits and a shorter interrupt
wake between them. It asserts SPI 287 on the virtual 288-line GIC through
a private QEMU socket during the five-second wait. It requires the kernel
to report the wake reason, wait count and return of every CPU. It also
checks that `resume_count` stayed at zero and runs `uname` and a timed
sleep. Repeat with `--cpus 1` to exercise the path without an AP trampoline.
See the [parking tests](../README.md#boot-test-an-image-without-the-board)
for separate interrupt loss and late shutdown fixtures.

### Direct interrupt wake

The basic test above watches an unclaimed SPI, exercising the polling
fallback. To test a driver-owned level interrupt, use a probe copy
created from the same checkout.

```sh
scripts/check-image.py --redox "$work/redox" --profile minimal \
    --qemu-copy "$work/wake.img"
scripts/test-redox-qemu.py --image "$work/wake.img" --firmware "$efi" \
    --cpus 6 --freeze-test --wake-irq --output "$work/wake-irq"
```

The guest requests SPIs 286 and 287 and selects only 287 for wake.
QEMU raises 286, waits 150 ms, then raises 287. The guest must receive
each IRQ exactly once and acknowledge both after the host lowers the
lines. On GICv3 the host also reads back both priorities and checks
that both interrupts stay active until acknowledged. A six-core run
took 30 WFI entries for the interrupt wait before direct wake and one
afterwards. The tests with ACPI and the device tree both passed on
GICv2 and GICv3. See `wake_irq_delivery_verified` and `freeze_waits`.

## Firmware suspend in QEMU

To cover the boot CPU's physical resume entry and PSCI
`SYSTEM_SUSPEND`, build the [QEMU EL3 boot ROM](firmware.md#qemu-virt-el3-firmware).
Use a standard three-partition image on a snapshot NVMe drive.

```sh
work=.build/reproduction
scripts/qemu_firmware.py --redox "$work/redox" --output .build/qemu-el3
scripts/test-redox-qemu.py --cpus 6 --suspend-test --nvme-limits \
    --firmware .build/qemu-el3/flash.bin \
    --image "$work/redox/build/aarch64/minimal/harddrive.img" \
    --output "$work/evidence/system-suspend"
```

The runner enables the secure world and checks that DT selected the
SMC conduit. TF-A parks the non-boot CPUs, accepts a resume entry and
context, waits for interrupt and calls back into the kernel. On each
of two cycles the test requires the return through the resume entry,
a successful PSCI result, five secondary CPUs restarted, an incremented
`resume_count`, a timer wait, a [controller and namespace check](storage.md#nvme-after-deep-sleep)
and a fresh sector read from the unmounted
BIOS partition. It then checks the disk size, locks and end-of-partition
behavior and runs `uname` and a final sleep. Inspect `serial.log` and
`result.json`, including `system_suspend_ms` and `nvme_resume_verified`.

On December 29 the two-cycle test took 30.06 seconds on the host.
The guest counter measured intervals of 1 and 9 ms. The [QEMU firmware implementation](https://github.com/ARM-software/arm-trusted-firmware/blob/v2.16.0/plat/qemu/common/qemu_pm.c)
can return immediately on a pending interrupt. A reading of zero is
possible. The VM does not switch RK3399 rails, enter DRAM retention or
test the lid, PMU timer or power key.

### USB input and storage over two firmware cycles

On the host, add both emulated USB 2 controllers to the same test.

```sh
scripts/test-redox-qemu.py --cpus 6 --suspend-test --usb2-test --nvme-limits \
    --firmware .build/qemu-el3/flash.bin \
    --image "$work/redox/build/aarch64/minimal/harddrive.img" \
    --output "$work/evidence/usb-hosts"
```

Both USB tests use a private QMP socket. The runner makes a temporary
sparse copy of the boot disk, writes HID logging settings to `redox/env`
on its EFI partition with mtools and reads them back. This avoids a race
with the boot menu timeout. Use a fresh build without an existing
`redox/env`. The runner reports the original and temporary image hashes
separately and removes both temporary disks on exit.

In each of generations 0, 1 and 2 the runner waits for the keyboard
and disk class drivers and checks both LED transitions. It deliberately
leaves Caps Lock on through the first sleep and off through the second.
The initial output reports on the QEMU keyboard must be `00`, `02`, then
`00`, in that order. It reads a sector
with a new per-run marker from an 8 MiB read-only USB disk. Only then
does it proceed. Each host must show its own completion status during
an interrupt in every generation. Both hosts must restart and attach
fresh class drivers on both wakes.

The `inputd` producer file supplies a one-byte Caps Lock snapshot on
each read (0 or 1). A new HID keyboard reads it at attachment and after
processing keyboard reports. Changes on another device reach an idle
keyboard on its next report. With an older input service the driver
falls back to local state after one failed read.

The old driver acknowledged `00` at the first wake with the lock still
on. The updated keyboard driver passed both cycles with shared PCI
interrupts on USB 2 (88.95 s) and USB 3 (84.58 s). The USB 3 polling
control also preserved the lock state (96.68 s).

The December 29 trial passed in 24.02 s. The shared interrupt run with
the EFI environment file passed in 29.77 s. See `usb2_resume_verified`,
`nvme_resume_verified` and `system_suspend_ms` in `result.json`.
Add `--pci-slot 5 --require-shared-intx` to exercise [three drivers sharing
one interrupt](storage.md#a-disk-sharing-its-interrupt) and check
`shared_usb_nvme_irq` in the report.
These PCI controllers do not emulate the board's companion-port handoff
or UTMI clock gates.

### USB 3 keyboard and SuperSpeed disk

Use `--usb3-test` in place of `--usb2-test` with a separate output
directory. This puts both devices on one `qemu-xhci` controller.
The keyboard on connector 1 enumerates on companion port 5 and the disk
on connector 2 must report speed ID 4 on port 2. The same LED and
read-only sector checks run three times. Look for
`usb3_resume_verified` and `nvme_resume_verified`.

Before the change the test stopped waiting for enumeration after the
first return at 65.02 s. With the PCI polling path the test completed
both cycles in 46.00 s, including the SuperSpeed check and restricted
NVMe queues. The counter intervals were 6 and 0 ms. QEMU exercises the
controller reset and queue replacement. The RK3399 clocks, PHY and
plug orientation still need hardware verification.

AArch64 PCI hosts now use the same interrupt handler as DWC3. With
`--pci-slot 5 --require-shared-intx`, the test requires a successful
transfer during an interrupt in each generation and matching routes
for xHCI and NVMe. That test passed in 33.21 s on interrupt 36. The
six-CPU desktop test also passed in 68.93 s.

For the polling control use `--pci-slot 5 --nvme-limits --usb3-poll`
along with `--suspend-test --usb3-test`. The runner adds
`DRIVER_DISABLE=xhcid-irq` to the test environment. xHCI disables
both interrupt enable bits so NVMe can still use the shared line.
This run took 39.98 s. Check `usb3_interrupts_verified` or
`usb3_polling_verified` for the selected mode.

## Checking a trial over Wi-Fi

Use the [current diagnostic trial](diagnostic-trial.md) with the
backlight on, the power key released and an idle serial login. Check
[external power](board-checks.md#battery-and-external-power) and save
work first. Only the second command below requests sleep.

```sh
scripts/pbp-status.py --native
scripts/pbp-status.py --test-light
```

The test reads the initial counters, then asks Ion over UART to
write `timeout=3` to `/scheme/power/freeze`. It never writes to a
suspend file. A new report after wake must show one additional freeze,
a timer wake after at least three seconds, five restarted secondary
CPUs, progress on all six CPUs, and unchanged brightness, park-test
count and deep resume count. Success prints `PBP_LIGHT_OK`. The tool
rejects missing counters before requesting sleep. A log wrap, concurrent
test, key press or network interruption can prevent verification. Check
the console before retrying. Test visual restoration separately.

## Power key and timing

Use the new power driver on spare media after the
[power checks](board-checks.md#battery-and-external-power). Save open work,
stop transfers and leave the key released. From a root shell run

```sh
cat /scheme/sys/resume_count
printf 'timeout=5' | cat > /scheme/power/freeze
cat /scheme/sys/resume_count
```

First let the timer expire. Then repeat and briefly press the power key
after the backlight goes dark. Use the unbuffered `cat` output path.
A buffered `printf` redirected directly to a control file retried an
unsuccessful write during exit in QEMU. The key that ended the wait
must not initiate a shutdown. Check the kernel log for the reason
and five restarted CPUs, the restored brightness and an unchanged
resume count.

The driver takes only a whole-second timeout from 1 through 10. It
obtains the interrupt from the device tree and requires a successful
IRQ claim. The pinned Pinebook Pro DTB specifies SPI index 14, giving
GIC interrupt ID 46. The driver configures a falling edge on GPIO0_A5
and checks the registers. It restores the previous GPIO settings,
green LED and brightness on return, including failures. The whole GPIO
bank shares this interrupt, so another source on the bank can also
end the wait. The PMU wake configuration, PMIC rails, display link,
USB-C state and RTC are left alone.

## Kernel behavior and limits

The [parking code](../sources/kernel/src/arch/aarch64/suspend.rs) waits
for every secondary before granting permission to call PSCI CPU_OFF.
A missed interrupt cancels the round. Once granted, shutdown can still
be slow. The kernel watches for late OFF transitions during the two-second
recovery interval and allows each CPU 20 ms to settle before CPU_ON.
It rejects further attempts while a previous handler is outstanding.

During light sleep the BSP uses the [architected timer](../sources/kernel/src/arch/aarch64/device/generic_timer.rs)
and WFI with IRQs masked in DAIF. The [GIC code](../sources/kernel/src/arch/aarch64/device/irqchip/idle.rs)
temporarily prioritizes the timer and sets the local priority mask
so ordinary pending device interrupts cannot keep WFI returning
immediately. It disables the timer interrupt while changing its
priority, following the [Arm GIC specification](https://documentation-service.arm.com/static/67eaa4d098aa3c3b6eea7351#page=73).
Timer-only waits use the requested deadline, splitting it only if the
remaining interval exceeds the signed 32-bit timer range. A one-second
request on six-core QEMU virt took 49–50 waits with the scheduler timer
limit and one wait with the dedicated deadline. The four-core GICv2
test also took one wait. See `freeze_waits` in the probe result.
This counts WFI entries and does not measure battery savings.

If `wake-spi=ID` selects a driver-enabled level interrupt routed to the
boot CPU, the kernel raises its priority for the wait and restores the
previous setting on exit. The same disable, priority change and enable
sequence applies to the SPI. See [Arm GIC architecture, section 4.8.8](https://documentation-service.arm.com/static/67eaa4d098aa3c3b6eea7351#page=83).
Lines that are disabled, edge-triggered, pending, active or routed
elsewhere keep their settings. The kernel checks their pending or
active state about every 20 ms. Device drivers retain ownership
of acknowledgement and completion. Normal timer delivery is rearmed
immediately after the wait.

This is a **bounded diagnostic**. User processes and normal IRQ service
pause while devices and DMA can keep running. CPU shutdown and restart
add time outside the requested interval. A firmware hang can still
prevent return. There is no device quiesce protocol, measured battery
saving or proof of GPIO wake on this board. The light-sleep path
never invokes PSCI SYSTEM_SUSPEND or increments the system resume count.

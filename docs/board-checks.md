# Pinebook Pro hardware checks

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
  Neither slot was replaced. The new I²C code still needs a test boot.
* The three temporary runtime checks passed over the same connection.
  The static C program located its own load segment via `dl_iterate_phdr`
  with the updated relibc. The dynamic C program passed using the
  installed loader. The static Rust test captured backtraces and caught
  panics on two threads. Repeat with `scripts/pbp-status.py --test-runtime`.

## One attended session

1. Save any open work. Check the UART return path with a known-good
   debug cable. Keep the USB Wi-Fi hotspot active. A working return
   path is particularly useful for early boot and suspend diagnostics.
2. Have a spare bootable test SD card and a separate recovery card
   available. Identify which card may be overwritten. Start with the
   [SD boot procedure](../README.md#booting-from-sd) and the **full**
   image. Keep the installed eMMC and firmware intact. Verify that
   the root device is the SD card with `lsblk` before testing changes.
   Check for EFI overrides if the kernel or initfs differs.
3. At the keyboard, toggle Caps Lock and check both the LED and typed
   letters. Close and reopen the lid and compare `/scheme/power/lid`
   and the backlight. Try a low-speed mouse on the right USB-A hub.
   Unplug and reconnect the USB-C Ethernet adapter in both orientations.
   Verify address renewal and a transfer after each reconnection.
4. If available, bring a USB-C charger, wired headphones and Bluetooth
   keyboard, mouse and headset. Check charger detection, headphone
   routing with UART mode disabled, pairing and reconnect, playback,
   media keys and microphone capture. Restore UART mode for debugging.
5. Leave deep suspend until last, with saved work, a recovery path
   and someone present to power the machine back on. See the
   [suspend limitations](../README.md#current-state-verified-on-hardware).
   Even `mem edge` can leave the board asleep. Record the power key
   response and `/scheme/sys/resume_count` before and after any cycle.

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

## Remaining development

Power-key wake from deep suspend remains unresolved. USB Power Delivery
negotiation and DisplayPort alt mode are unimplemented. The existing
USB-C driver supports default-current operation. Test those features
separately from the I²C regression. Physical NVMe reliability also needs
repeat cold boots on a known-good drive. QEMU uses a different controller
and cannot settle those questions.

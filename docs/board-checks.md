# Pinebook Pro hardware checks

The December 28 host session reached the CH340 serial daemon at 1.5 Mbaud.
The daemon acknowledged a baud request. Neither a carriage return nor the
kernel's three Ctrl-] liveness request elicited board output. This does
not distinguish a disconnected cable, power loss or a wedged system.
The session did not reset the board or write its storage.

## One attended session

1. Save any open work. Confirm the laptop has power and the headphone
   jack is in UART mode. Reseat the serial cable and check for a prompt
   with `timeout 6 scripts/sercmd.py -t 3 ''`. If the board is off,
   power it on with the logger running. Leave the machine connected.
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

## Checks after serial access returns

Capture the boot with `scripts/lastboot.sh` and keep the raw output
private. Check the kernel revision, all six CPUs, root device, thermal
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

# Pinebook Pro DisplayPort bring-up

The internal eDP panel and the USB-C DisplayPort transmitter are
different devices. The latter uses the Cadence controller at
`0xfec00000` and shares Type-C PHY 0 with USB 3. See the
[connector and PHY protocol](usb-c.md#shared-phy-and-aux) for the
assignment D contract, protected test setup and release rules.

## Transmitter firmware

All three Pinebook Pro profiles select the Cookbook package
`rk3399-dptx-firmware`, which fetches version 3.1 from
[linux-firmware 20250410](https://gitlab.com/kernel-firmware/linux-firmware/-/blob/20250410/WHENCE#L5939-5944).
It installs the unmodified image and the matching
[Rockchip notice](https://gitlab.com/kernel-firmware/linux-firmware/-/blob/20250410/LICENCE.rockchip).
Preserve the notice with redistributed images. The recipe verifies
both downloads before packaging.

| Installed file | SHA-256 |
| --- | --- |
| `/usr/lib/firmware/rockchip/dptx.bin` | `203c5f061fb5075e4ca5398f8becc74e7cc450b494af857da5400788a7eae20b` |
| `/usr/share/licenses/rk3399-dptx-firmware/LICENCE.rockchip` | `7fb58459645a17bc8bbcf39f3e112fad7404f804027279b6c3a7f13401e5f380` |

The 98,320-byte container starts with four little-endian 32-bit lengths.
They describe the whole file, the 16-byte header, 64 KiB of instruction
RAM and 32 KiB of data RAM. Loading the two sections is volatile. It
does not update the laptop's boot media.

## Clocks, reset and hot plug

The U-Boot tree extracted by the [board firmware build](firmware.md)
enables `/dp@fec00000`. The pinned Linux tree disables it. To exercise
the enabled description without changing the default DTB, build the
separate variant below. Its provenance includes the one DTS change.

```sh
python3 scripts/build-board-dtb.py
python3 scripts/build-board-dtb.py --offline --displayport
PBP_BOARD_DTB="$PWD/.build/board/rk3399-pinebook-pro.dtb" \
PBP_DP_DTB="$PWD/.build/board/displayport/rk3399-pinebook-pro.dtb" \
  scripts/test-dtb.sh
scripts/test-displayport.sh
```

Use `PBP_DP_DTB` with the extracted U-Boot DTB for the same checks.
The driver requires the Pinebook Pro, enabled controller and PHY 0,
the expected memory windows, clock and reset providers and HDCP domain.

The display client opens `/scheme/power/displayport` as root with
`O_RDWR`. This holds a single session open while the DP sink asserts
HPD. The power driver checks for a live HDCP domain and bus, chooses
a locked PLL that divides exactly to 100 MHz, ungates the clocks and
pulses the DP core, UPHY0_DPTX and UPHY0_APB resets. It leaves shared
PLLs and the USB reset lines alone. A powered-down or idle HDCP bus
currently prevents probing. Read at offset zero for `dp_session` and
`core_mhz`. The ID must match the power and USB-C PHY snapshots.

The driver forwards HPD through GRF_SOC_CON26 only after the client
writes `hpd` with the PHY lease held. A low HPD or a new session revokes
the handle. Clocks stay on until last close to allow outstanding APB
transactions to finish. The power service blocks sleep until then.
The transmitter also holds `/scheme/sys/suspend_inhibit` throughout
its lifetime on kernels with that interface. A direct kernel suspend
therefore cannot turn off the domain while the client has its APB
window mapped. The hold ends after the final clock restore, including
when the client exits unexpectedly.
The client writes `off` before releasing the PHY, then closes the
power handle to restore the original clock, reset and HPD fields.

For the register definitions see the [RK3399 TRM, part 1](https://rockchip.fr/Rockchip%20RK3399%20TRM%20V1.4%20Part1.pdf)
under CRU_CLKSEL_CON46, CRU_CLKGATE_CON11/29, GRF_SOC_CON26 and
PMU_BUS_IDLE_REQ/ST/ACK. The [controller node](https://github.com/torvalds/linux/blob/666539eecdf4db623f5e3c3e55cf9f2dfad24aa4/arch/arm64/boot/dts/rockchip/rk3399-base.dtsi#L602-L617)
specifies the clocks, resets, domain and PHY references.

The clock and HPD tests use simulated registers. Neither a live sink nor
physical display output has been verified.

## Probe a connected sink

`rk3399-dpd` is a foreground Redox driver. The board does not start it
at boot. Use the [protected source and assignment D procedure](usb-c.md#two-lane-mode-negotiation)
first. Wait for `dp_state=configured`, `dp_pin=D` and `dp_hpd=1`.
With the transmitter package installed, run one command at a time.

```sh
/usr/lib/drivers/rk3399-dpd --check-firmware
/usr/lib/drivers/rk3399-dpd --probe
/usr/lib/drivers/rk3399-dpd --train
```

The first command checks length, layout and SHA-256 without opening a
device. Probe repeats those checks, acquires the power lease, loads the
two memories, waits up to one second for firmware startup, then acquires
the PHY. It reads the DPCD capabilities and checks the base EDID header
and checksum. The log omits sink serial numbers. Training also requests
clock recovery and channel equalization, accepts one or two lanes at RBR,
HBR or HBR2 and checks the sink's lane status and interlane alignment.
All three commands exit without changing panel output.

A mailbox exchange uses a fixed reply buffer and a shared 500 ms deadline.
A short or unexpected response ends the session. The client drops HPD,
releases the PHY, puts responsive firmware into standby and resets the
controller before releasing clocks. The
[register definitions](https://github.com/torvalds/linux/blob/666539eecdf4db623f5e3c3e55cf9f2dfad24aa4/drivers/gpu/drm/rockchip/cdn-dp-reg.h)
and [controller sequence](https://github.com/torvalds/linux/blob/666539eecdf4db623f5e3c3e55cf9f2dfad24aa4/drivers/gpu/drm/rockchip/cdn-dp-reg.c)
describe the firmware interface.

## Verification boundary

```sh
python3 scripts/test-redox-qemu.py --image "$IMAGE" --cpus 6 \
  --displayport-test --output .build/dp-check
```

On QEMU virt this checks the real AArch64 binary and installed firmware,
then requires `ENODEV` at the missing power service. A disposable copy
of the clean minimal system with the driver and firmware passed. The
host tests exercise the mailbox and lane logic using simulated replies.
Neither test runs the firmware on an RK3399.

## Sharing the internal display

Only the power service changes the display routing. It already owns
panel restore. On a connected transmitter handle, `panel` inspects the
live VOPL window and adds `htotal`, `vtotal` and `pixel_khz` to its
status. It requires a running 1920×1080 progressive RGB panel at
59.5–60.5 Hz. The clock comes from the live VOP1 source, PLL parameters
and integer or fractional divider. A stopped clock, sleeping domain,
invalid timing or disabled VOPL device blocks the request.

With HPD high, `mirror N` checks the raster again and gates the same
pixel stream to DisplayPort. N is a two-bit positive sync mask with
horizontal in bit 0 and vertical in bit 1. The driver updates only
GRF_SOC_CON9 bit 12 (select VOPL), VOP_DSP_CTRL1 bits 19–16 (DP
polarity), VOP_SYS_CTRL bit 11 (DP enable) and the frame latch.
Framebuffer addresses, eDP timing, clocks and scanout ownership stay
unchanged. An `off` command, HPD loss, invalid session or last close
restores the original fields while preserving unrelated changes.
See the [VOP Lite register definitions in the RK3399 TRM, part 3](https://rockchip.fr/Rockchip%20RK3399%20TRM%20V1.1%20Part3.pdf#page=179)
and the [output masks](https://github.com/torvalds/linux/blob/666539eecdf4db623f5e3c3e55cf9f2dfad24aa4/drivers/gpu/drm/rockchip/rockchip_vop_reg.c#L907-L922).
These are driver-to-driver writes on one file description. Separate
shell redirections would close the lease between commands.

## Mirror test

Use a protected, two-lane capable USB-C sink with a 1080p60 display.
Run the probe and training checks first. Capture the reported link
rate and lane count. Leave the operator at the machine and run a
short mirror test with a moving window on the panel.

```sh
/usr/lib/drivers/rk3399-dpd --mirror 15
```

The optional argument is a positive whole number of seconds. Without
it the process runs until stopped, disconnected or a link check fails.
Success requires a stable external picture, the same content and color
order as the panel, a working internal display throughout and a clean
return to panel-only output. The `mirroring` log line records activation.
Confirm the actual picture on the monitor. Exercise both plug orientations and verify
SuperSpeed traffic on a multi-function adapter. Check termination with a
cable removal, process exit and an incompatible monitor. Close the client
before requesting `dp-exit`. No external audio or independent desktop is
configured.

The monitor must advertise an 8-bit-capable digital mode through an
EDID detailed timing or CTA video descriptor 16. The implementation
checks the 128-byte block headers and checksums, limits extension
reads to four and requires the same horizontal and vertical totals
and a pixel clock within 0.5% of the live 1080p panel. It uses the
sink's sync placement within that raster. This allows the standard
CTA porches on a 2200×1125 display even when the panel has different
porches. A sink with a different line period is rejected.

At 148.5 MHz the RGB stream needs 3.564 Gbit/s before 8b/10b encoding.
Two HBR lanes supply 4.32 Gbit/s of payload. Two RBR lanes supply just
2.592 Gbit/s. The driver searches even transfer unit sizes from 32 to 64
and requires four stuffing symbols and a fractional utilization between
0.10 and 0.85. It leaves video idle until the VOPL update has latched
and the sink reports lane lock. During output it samples the leases every
50 ms, checks lane lock at least once a second and rereads the EDID base
block on HPD IRQ.

The tests compare the complete RGB register sequence and exercise
insufficient bandwidth, invalid EDID, malformed CTA blocks, mode changes
and interrupted teardown. All physical display checks remain in the
[single board session](board-checks.md).

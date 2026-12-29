# Pinebook Pro DisplayPort bring-up

The internal eDP panel and the USB-C DisplayPort transmitter are
different devices. The latter uses the Cadence controller at
`0xfec00000` and shares Type-C PHY 0 with USB 3. See the
[connector and PHY protocol](usb-c.md#shared-phy-and-aux) for the
assignment D contract, protected test setup and release rules.

## Transmitter firmware

The Cookbook package `rk3399-dptx-firmware` fetches version 3.1 from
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
The client writes `off` before releasing the PHY, then closes the
power handle to restore the original clock, reset and HPD fields.

For the register definitions see the [RK3399 TRM, part 1](https://rockchip.fr/Rockchip%20RK3399%20TRM%20V1.4%20Part1.pdf)
under CRU_CLKSEL_CON46, CRU_CLKGATE_CON11/29, GRF_SOC_CON26 and
PMU_BUS_IDLE_REQ/ST/ACK. The [controller node](https://github.com/torvalds/linux/blob/666539eecdf4db623f5e3c3e55cf9f2dfad24aa4/arch/arm64/boot/dts/rockchip/rk3399-base.dtsi#L602-L617)
specifies the clocks, resets, domain and PHY references.

The clock and HPD tests use simulated registers. Neither a live sink nor
physical display output has been verified.

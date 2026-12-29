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

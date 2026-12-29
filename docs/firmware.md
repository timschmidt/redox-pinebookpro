# Reproducing the Pinebook Pro firmware

The Redox image needs working UEFI firmware. Installing Redox does not
require rewriting the board's boot firmware. This procedure reconstructs
the FIT used during bring-up and stops at a local file. Keep the original
boot media, a recovery SD card with working U-Boot and a bidirectional
serial console before considering firmware changes.

## Build from public inputs

The [Manjaro ARM minimal Pinebook Pro 22.02 release](https://github.com/manjaro-arm/pbpro-images/releases/tag/22.02)
contains the same early loader, U-Boot and board DTB as the reference
laptop. The [package list](https://github.com/manjaro-arm/pbpro-images/releases/download/22.02/Manjaro-ARM-minimal-pbpro-22.02-pkgs.txt)
identifies `uboot-pinebookpro 2021.10-2`. No disk dump is needed.

Build a Redox disk first for its cross GCC. Install GNU Arm Embedded
GCC for the Cortex-M0 (`arm-none-eabi-gcc`), GNU Make, Git, tar, curl,
Python 3 with lzma and the device tree compiler (`dtc`). From the
checkout root, choose a new output directory and run

```sh
scripts/board_firmware.py --redox .build/reproduction/redox \
    --output .build/board-firmware
```

For an in-tree build omit `--redox`. The script downloads the first MiB
of the compressed release using HTTP Range. It checks that prefix by
SHA-256 before decompressing only the bytes needed for the boot region.
It also fetches a pinned TF-A revision and its
[`contrib/dtc` source](https://git.kernel.org/pub/scm/utils/dtc/dtc.git/commit/?id=8f48565e5cfedc74d3f7512f1e0188e9d85dc1de).
Keep `.build/firmware-inputs` or specify `--cache`. Pass `--offline`
and a new output directory to rebuild from these cached files.

The output contains `loader.bin` (the padded first-stage region from
sector 64 up to sector 0x4000), `factory.itb`, `bl31.elf`, `u-boot.itb`,
`rk3399-pinebook-pro.dtb` and `firmware.json`. Only BL31 is compiled. The Manjaro loader,
U-Boot and DTB are extracted from the pinned binary distribution.
The generated FIT must match the tested replacement before publication.
On December 29, 2026 the clean public build and an offline rebuild
using two separate Redox build trees produced identical files. The
loader region, factory FIT and replacement FIT matched the archived
reference bytes.

The separate DTB is the board description embedded in U-Boot, before
any runtime firmware fixups. Its SHA-256 is
`080e7eb23bea31e862c052748c2b334d81824f45d585223626474f51d48b4e6b`.
Use it to exercise the driver parsers alongside the pinned Linux DTB.
It does not need a separate partition or an EFI override.

```sh
PBP_BOARD_DTB="$PWD/.build/board-firmware/rk3399-pinebook-pro.dtb" scripts/test-dtb.sh
.build/dtb-test-target/debug/check-board-dtb .build/board-firmware/rk3399-pinebook-pro.dtb
```

Use [the board image builder](recovery.md) to place the verified
files at the correct offsets in a fresh GPT image alongside the EFI
and RedoxFS partitions.

## Optional wake trace

The [TF-A patch](../upstream/external/trusted-firmware-a/001-rk3399-wake-trace.patch)
prints two PMU snapshots on the boot UART. It is a diagnostic for an
[attended wake test](board-checks.md#one-attended-session). Its effect
on wake timing and the physical console is untested. A working UART,
safe external power and recovery media are essential before trying it.
Use a spare boot device. A firmware change precedes EFI slot selection
and the system slot watchdog cannot undo it.

These commands only create local files. Both steps require explicit
selection. The first also builds and verifies the usual `u-boot.itb`.
Without the second `--trace-wake` the disk uses the usual FIT even if
the firmware directory contains both.

```sh
work=.build/reproduction
scripts/board_firmware.py --redox "$work/redox" --trace-wake \
    --output "$work/trace-firmware"
scripts/board_image.py --image "$work/redox/build/aarch64/minimal/harddrive.img" \
    --firmware "$work/trace-firmware" --trace-wake --output "$work/wake-test.img"
```

The build applies the checked patch to a private TF-A export after
building the reference firmware. The diagnostic uses its own build
directory with `RK3399_PM_TRACE=1`. The disk manifest identifies
`u-boot-wake-trace.itb` at byte 8,388,608. On December 29 the two
minimal board images agreed at every byte outside the 952,320-byte FIT.

| File | SHA-256 |
| --- | --- |
| bl31-wake-trace.elf | `70579d74de8c2f7c4a122a748965a40c397bbe1ff5253d7d59dbf336845c9dab` |
| u-boot-wake-trace.itb | `36267138bfc06097e023f164f7524cb7d163d7a528fd3500a43ef43bb3cfe8b9` |

Look for `RK3399 PMU suspend` after sleep setup and `RK3399 PMU resume`
before TF-A clears the wake status. Compare the hexadecimal values.

* `cfg1` bit 5 enables a falling edge on the Pinebook Pro's GPIO0_A5
  power key. `gpio0_neg` records the GPIO0 falling-edge interrupt status.
* `cfg4` bit 2 enables the GPIO wake group. Bit 10 enables timeout
  wake. For a ten-second test the programmed `ticks` should be `0x50000`.
* In `status`, look for newly set bits 2 (GPIO) and 10 (timeout).
  A group indication cannot identify the key on its own. Retain the
  full values, including any bits already pending before sleep.

See the [RK3399 TRM wake status register](https://opensource.rock-chips.com/images/e/ee/Rockchip_RK3399TRM_V1.4_Part1-20170408.pdf#page=522)
and the [awake register tests](board-checks.md#power-key-wake).
Missing resume output alone cannot distinguish a failed UART restore
from failure to wake. Check the kernel resume counter and the recovery
paths separately. No deep sleep test runs as part of either build.

## Reference inputs and manual verification

* Manjaro U-Boot 2021.10-2 for Pinebook Pro, built 2021-12-25 16:31:17
  UTC. Use the public `factory.itb` above or a known-good local backup.
  The [helper](../scripts/rebuild-uboot-itb.py) accepts a 32 MiB backup of
  the boot area or just its **0x744 sectors starting at sector 0x4000**
  (512 bytes per sector). Both the TF-A 2.5 original and the port's
  TF-A 2.16.0 replacement are recognized. The complete FIT region is
  checked before extracting the two payloads. Other boards and builds
  need an independent layout check. Keep disk dumps out of Git.
* [TF-A v2.16.0](https://github.com/ARM-software/arm-trusted-firmware/tree/87cc230066271910096e025cf07376dba6c361d8),
  Redox cross GCC 13.2.0, GNU Arm Embedded GCC 15.2.0 (Fedora 43),
  GNU Make, Python 3 and the device tree compiler `dtc`.
  The Redox toolchain is installed during the [image build](../README.md#building-an-image).

### Manual build

Run from the checkout root. The helper refuses to overwrite existing output files. The fixed
build message preserves the exact timestamp in the tested release binary.

```sh
set -eu
backup=.build/board-firmware/factory.itb
export PATH="$PWD/redox/prefix/aarch64-unknown-redox/sysroot/bin:$PATH"
work=$(mktemp -d "$PWD/.build/firmware.XXXXXXXX")
git clone --branch v2.16.0 --depth 1 \
    https://github.com/ARM-software/arm-trusted-firmware.git "$work/tf-a"
test "$(git -C "$work/tf-a" rev-parse HEAD)" = 87cc230066271910096e025cf07376dba6c361d8
git -C "$work/tf-a" submodule update --init --depth 1 contrib/dtc
test "$(git -C "$work/tf-a/contrib/dtc" rev-parse HEAD)" = 8f48565e5cfedc74d3f7512f1e0188e9d85dc1de
make -C "$work/tf-a" -j6 BUILD_BASE="$work/build" \
    CROSS_COMPILE=aarch64-unknown-redox- M0_CROSS_COMPILE=arm-none-eabi- \
    BUILD_STRING=v2.16.0 'BUILD_MESSAGE_TIMESTAMP="09:22:44, Dec 12 2026"' \
    PLAT=rk3399 bl31
elf="$work/build/rk3399/release/bl31/bl31.elf"
sha256sum "$elf"
python3 scripts/rebuild-uboot-itb.py --require-reference "$backup" "$elf" "$work/u-boot.itb"
```

The loadable segments come from the ELF program headers. TF-A's
file-backed data after text is placed at its physical offset. The PMU
and M0 each have their own SRAM payload. BSS is omitted. The memory
windows follow TF-A's RK3399 linker script and shared platform headers.

| Artifact | SHA-256 |
| --- | --- |
| Compressed Manjaro 22.02 minimal image, bytes 0–1048575 | `0420264479cd7781fe9e75a43e122fd84fa0c6526764df5acbc5b23745aea882` |
| Padded early loader, sectors 64–16383 | `21591c14219a3f3802ce7c7334c2fbbb9669514f35e9f173c5a06db5ef1a7fd8` |
| Factory FIT region, including sector padding | `f1069aedb30f91907fa4367ed2b4450d31f265177f48c4b8d10bae710e0e2485` |
| U-Boot payload | `f097150a5fa2060cec2707b493719fb9341cccfc2d5285604491b6040a03a31f` |
| Board DTB | `080e7eb23bea31e862c052748c2b334d81824f45d585223626474f51d48b4e6b` |
| Rebuilt BL31 ELF | `ebb2e091eb8fe91ecd06d0c339195e9750afac71df869584b43d9fbc5c0c559a` |
| Rebuilt FIT, 952320 bytes, CRC32 `9fc5f7ed` | `e58acf553533f5c240a141fbd72ad49477bdb2895765db51a6ad62aea6bd133e` |

A clean BL31 build in a new build directory and the reconstructed FIT
matched both archived artifacts byte for byte on 2026-12-29. The SHA-256
of the ELF includes non-loaded sections. The FIT check is decisive for
the bytes that reach the board. If it fails, inspect the toolchain,
build banner, program headers and DTB before proceeding.

## QEMU virt EL3 firmware

For the six-CPU suspend regression, build a separate QEMU boot ROM.
**Never install this virtual-machine ROM on the laptop.** It runs TF-A
at EL3 on QEMU virt with GICv3 and passes control to EDK2 at EL2.
Ordinary QEMU boots in this repository use EDK2 alone.

Use a prepared Redox cross compiler, host C compiler, make, dtc,
OpenSSL development headers, libarchive's `bsdtar`, curl, tar and Git.

```sh
scripts/qemu_firmware.py --redox .build/reproduction/redox \
    --output .build/qemu-el3
sha256sum .build/qemu-el3/flash.bin
```

The builder shares the TF-A and dtc source pins with the board
builder. It downloads the [Fedora 43 edk2-aarch64 RPM](https://dl.fedoraproject.org/pub/fedora/linux/updates/43/Everything/x86_64/Packages/e/edk2-aarch64-20260812-6.fc43.noarch.rpm),
checks the archive and extracts only `QEMU_EFI.kernel.fd`. This
kernel-mode variant is the BL33 payload in the
[TF-A QEMU secure flash layout](https://trustedfirmware-a.readthedocs.io/en/latest/plat/qemu.html).
The script places BL1 at zero and the firmware image package at
0x40000, then checks the resulting ROM against SHA-256
`f4a76c6ce5d50766f7408f405af06c1c5d2933d1b46066e6ac04b7628d991c68`.
The output includes `firmware.json` with all source identifiers.
An empty-cache build and an offline rebuild produced identical bytes.

For another build use a new output directory and `--offline` with
the same cache. Either the checked RPM or the exact extracted
`QEMU_EFI.kernel.fd` may be placed in `.build/firmware-inputs` in
advance. No board firmware files are needed for this test.

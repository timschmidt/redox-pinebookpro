# Reproducing the Pinebook Pro firmware

The Redox image needs working UEFI firmware. Installing Redox does not
require rewriting the board's boot firmware. This procedure reconstructs
the FIT used during bring-up and stops at a local file. Keep the original
boot media, a recovery SD card with working U-Boot and a bidirectional
serial console before considering firmware changes.

## Inputs

* Manjaro U-Boot 2021.10-2 for Pinebook Pro, built 2021-12-25 16:31:17
  UTC. Keep the U-Boot binary and board DTB from the working unit.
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

## Build and verify

Run from the checkout root. Set `backup` to a private local backup
file. The helper refuses to overwrite existing output files. The fixed
build message preserves the exact timestamp in the tested release binary.

```sh
set -eu
backup=/path/to/emmc-boot-area.bin
export PATH="$PWD/redox/prefix/aarch64-unknown-redox/sysroot/bin:$PATH"
work=$(mktemp -d "$PWD/.build/firmware.XXXXXXXX")
git clone --branch v2.16.0 --depth 1 \
    https://github.com/ARM-software/arm-trusted-firmware.git "$work/tf-a"
test "$(git -C "$work/tf-a" rev-parse HEAD)" = 87cc230066271910096e025cf07376dba6c361d8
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

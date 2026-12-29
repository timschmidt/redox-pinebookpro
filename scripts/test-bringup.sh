#!/usr/bin/env bash
# Run the board-independent checks with the same editions as their drivers.
set -euo pipefail
cd "$(dirname "$0")/.."
scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT
for test in tests/{bringup,aarch64_suspend,slots,storage}.rs tools/pbp-report.rs; do
    rustc --edition=2024 --test "$test" -o "$scratch/check"
    "$scratch/check" "$@"
done
for test in tests/rk3399_{i2c,wake,battery}.rs \
    sources/base/drivers/storage/rk3399-spinord/tests/{spi,nor}.rs \
    sources/base/drivers/common/tests/mmio_region.rs \
    sources/base/drivers/common/src/resume.rs \
    sources/base/drivers/audio/rk3399-audiod/tests/host/restart.rs \
    sources/base/drivers/bluetooth/rk3399-btd/tests/host/resume.rs \
    sources/base/drivers/inputd/src/pressed.rs \
    sources/base/drivers/graphics/rk3399-gpud/tests/host/render.rs \
    sources/base/drivers/usb/ohcid/tests/host/phy.rs \
    sources/base/drivers/storage/rk3399-mmcd/tests/dwmmc.rs \
    sources/base/drivers/power/rk3399-powerd/tests/{cpufreq,rk808}.rs; do
    rustc --edition=2021 --test "$test" -o "$scratch/check"
    "$scratch/check" "$@"
done
rustc --edition=2018 --test sources/base/drivers/usb/xhcid/src/xhci/transfer/guarded.rs -o "$scratch/check"
"$scratch/check" "$@"

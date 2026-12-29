#!/usr/bin/env bash
# Driver tests with emulated PD packets and MMIO. No target or sysroot required.
set -euo pipefail
cd "$(dirname "$0")/.."
scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT
drivers=sources/base/drivers
rustc --edition=2021 --test "$drivers/power/rk3399-powerd/tests/typec.rs" -o "$scratch/typec"
"$scratch/typec" "$@"
rustc --edition=2021 --test "$drivers/power/rk3399-powerd/tests/dptx.rs" -o "$scratch/dptx"
"$scratch/dptx" "$@"
rustc --edition=2018 --test "$drivers/usb/xhcid/tests/tcphy.rs" -o "$scratch/tcphy"
"$scratch/tcphy" "$@"
rustc --edition=2021 --test "$drivers/graphics/rk3399-dpd/tests/cadence.rs" -o "$scratch/cadence"
"$scratch/cadence" "$@"

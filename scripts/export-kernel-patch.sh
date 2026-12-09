#!/usr/bin/env bash
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root/kernel"
expected=8f0e965e99856fc6215294663fa1a9d1018a7eb2
[[ $(git rev-parse HEAD) == "$expected" ]] || {
    echo "Kernel base revision differs from the pinned recipe" >&2
    exit 1
}
patch="$root/redox/recipes/core/kernel/pinebookpro.patch"
temporary=$(mktemp)
trap 'rm -f "$temporary"' EXIT
git diff --binary HEAD -- src > "$temporary"
for file in src/devices/uart_dw_apb.rs src/dtb/irqcell.rs \
    src/arch/aarch64/device/irqchip/gicv3_regs.rs \
    src/arch/aarch64/device/irqchip/gicv3_cpu.rs \
    src/arch/aarch64/device/irqchip/gicv3_sgi.rs \
    src/dtb/interrupts.rs src/dtb/testdata/interrupts.dts src/dtb/testdata/interrupts.dtb; do
    if ! git ls-files --error-unmatch "$file" >/dev/null 2>&1; then
        # diff exits 1 when it successfully describes a difference.
        result=0
        git diff --no-index --binary -- /dev/null "$file" >> "$temporary" || result=$?
        [[ $result -le 1 ]] || exit "$result"
    fi
done
[[ -s "$temporary" ]] || { echo "Empty port patch" >&2; exit 1; }
cp "$temporary" "$patch"

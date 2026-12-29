#!/usr/bin/env bash
# Exercise one minimal image with ordinary UEFI and with the QEMU EL3 ROM.
set -euo pipefail
if [[ $# -ne 4 ]]; then
    echo "Usage: $0 REDOX_DIR QEMU_EFI.fd EL3_FLASH.bin NEW_RESULTS_DIR" >&2
    exit 2
fi
scripts=$(cd "$(dirname "$0")" && pwd)
redox=$(realpath -e -- "$1")
efi=$(realpath -e -- "$2")
el3=$(realpath -e -- "$3")
output=$4
disk=$redox/build/aarch64/minimal/harddrive.img
for path in "$disk" "$efi" "$el3"; do
    if [[ ! -f $path || ! -s $path ]]; then
        echo "Missing or empty file $path" >&2
        exit 1
    fi
done
mkdir -- "$output"
scratch=$(mktemp -d -- "$output/probes.XXXXXXXX")
trap 'rm -f -- "$scratch/check.img"; rmdir -- "$scratch"' EXIT
"$scripts/check-image.py" --redox "$redox" --profile minimal \
    --qemu-copy "$scratch/check.img" > "$output/files.json"

# Keep the remaining results if one guest fails. Each boot has a fresh
# snapshot, monitor and serial log. The normal image never gains probes.
failed=0
boot_case() {
    local name=$1 firmware=$2 image=$3
    shift 3
    printf '%s ' "$name"
    if "$scripts/test-redox-qemu.py" --image "$image" --firmware "$firmware" \
        --cpus 6 --output "$output/$name" "$@" > "$output/$name.log" 2>&1; then
        echo passed
    else
        echo "failed (see $output/$name.log)"
        failed=1
    fi
}

probe=$scratch/check.img
boot_case fork "$efi" "$probe" --fork-test
boot_case input "$efi" "$probe" --input-test
boot_case park "$efi" "$probe" --park-test --inhibit-test
boot_case freeze "$efi" "$disk" --freeze-test
boot_case wake-v3 "$efi" "$probe" --freeze-test --wake-irq
boot_case wake-v2 "$efi" "$probe" --freeze-test --wake-irq --gic-version 2
boot_case wake-acpi "$efi" "$probe" --freeze-test --wake-irq --acpi on --gic-version 2
suspend=(--suspend-test --nvme-limits --pci-slot 5)
boot_case usb2 "$el3" "$disk" "${suspend[@]}" --usb2-test --require-shared-intx
boot_case usb3 "$el3" "$disk" "${suspend[@]}" --usb3-test --require-shared-intx
boot_case polling "$el3" "$disk" "${suspend[@]}" --usb3-test --usb3-poll
exit "$failed"

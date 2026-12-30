# A manually confirmed Pinebook Pro desktop trial

**Check the slot names first.** The examples below start from B and
replace A. The [December 30 installation](board-checks.md#full-installation-on-emmc)
now boots A by default. Do not overwrite that installation when
repeating an earlier experiment.

This procedure is for a development laptop already running the full
system on eMMC with an idle, logged-in serial console and Wi-Fi. It
keeps the original bootloader, firmware and default system. The trial
image boots the desktop, leaves the fallback selected and adds one
standalone Rust program, `/usr/bin/pbp-report`. There is no resident
network service. Normal images retain automatic confirmation.

See the [physical trial log](board-checks.md#desktop-trial-on-emmc)
for the tested source trees, file hashes, slot state and wake results.

## Prepare and test on the host

Build distinct roots for [the A/B install test](recovery.md#build-from-a-clean-checkout).
Use `before-update.img` with no pending trial and a separate desktop
root. The following steps only create new files on the host. Use the
same checkout and AArch64 toolchain that built the desktop.

```sh
work=.build/reproduction
efi=/usr/share/edk2/aarch64/QEMU_EFI.silent.fd
scripts/check-image.py --redox "$work/redox" --profile desktop \
    --trial-copy "$work/trial.img"
scripts/test-redox-qemu.py --image "$work/before-update.img" \
    --install-test "$work/trial.img" --stage-first --manual-confirm \
    --firmware "$efi" --cpus 6 --seconds 300 --output "$work/check-trial"
scripts/pbp-stage.py --image "$work/trial.img" --evidence "$work/check-trial"
```

The copy replaces the action of `35_redox-slot-good.service` with
`redox-slot status`. QEMU must see the running trial, old default and
decremented attempts before it runs `mark-good`. It then checks the
new default. The last command checks the image hash against the test
and prepares a temporary transfer on the host. Its default mode does
not access the laptop. Preserve the verified image and reports together.

## Stage on the laptop

**This erases the named inactive eMMC slot**, including any files unique
to that slot. Save anything needed from it first. The manager carries
over the [running system's settings and home directories](../README.md#ab-system-slots-and-updates).
Use a stable power source and review the
[external power observations](board-checks.md#battery-and-external-power).
Keep other slot jobs and suspend requests off the console throughout.

Check the addresses and serial daemon as in
[serial input with Wi-Fi replies](../README.md#serial-input-with-wi-fi-replies).
These commands assume the default addresses and a normal boot of slot
B. The host sends a fixed command with the expected archive digest
and selected slot over UART. The temporary Python receiver on B only
accepts the given host address and runs the bundle after verifying
all bytes. This is a plaintext lab protocol. Use an isolated network.

```sh
scripts/pbp-status.py --test-slots --redox "$work/redox"
scripts/pbp-stage.py --image "$work/trial.img" --evidence "$work/check-trial" \
    --replace-inactive A
scripts/pbp-status.py --test-slots --redox "$work/redox"
```

The receiver verifies the uncompressed root and calls the bundled
manager's `stage` operation on `/scheme/disk.emmc/0`. It reads back
the kernel, initfs, slot manager, diagnostic binary, confirmation unit
and Wi-Fi settings and requires the original boot selection. It does
not write the shared EFI partition or reboot. A lost response does
not identify how far the update got. Check status before retrying and
leave the current system selected until verification succeeds.

## One boot

From the running B console use `redox-slot try a --tries 1`, check
`redox-slot status` and run `shutdown -r`. Log into the serial console
after boot and run the following on the host.

```sh
scripts/pbp-status.py --native
```

The reporter accepts the specified host, sends one bounded report and
exits. Only the UART can request it. It never reads commands from the
network. The report can contain device names and UUIDs. Store it privately.
Use `pbp-report --local` at the laptop for the same report without a
socket. The current reporter includes CPU ticks, backlight setting
and the number and last outcome of completed park tests and freezes
still in the kernel log. It returns no raw kernel log text. The original
December 29 trial image predates these extra fields.

Expect slot A running unconfirmed, B default and zero attempts left.
The trial watchdog on this board allows 420 seconds to confirm. Use
`redox-slot mark-good` on A only if the new installation should become
the default. To return to B, reboot before the deadline without marking
the trial good. For a longer diagnostic session on a healthy trial,
`printf 1 | cat > /scheme/sys/trial_ok` clears only the watchdog deadline.
The EFI record still selects B on the next boot. The kernel watchdog
cannot recover every firmware or early boot failure. Keep a working
[recovery path](recovery.md) available.

After checking power and the recovery path, the [optional light sleep
check](light-sleep.md#checking-a-trial-over-wi-fi) can verify a single
timer cycle on a newly built trial.

## Stage a production image

For a normal full installation, use an unchanged Make disk with the
standard confirmation service. Start from [the recovery image build](recovery.md#build-from-a-clean-checkout)
and create the [desktop fallback disk](recovery.md#stage-a-full-update-into-a)
through the `before-full.img` step. Use new output directories.
Do not create a diagnostic copy for this procedure.

```sh
full="$images/full/harddrive.img"
scripts/test-redox-qemu.py --image "$work/before-full.img" --pci-slot 2 \
    --install-test "$full" --stage-first --firmware "$efi" --cpus 6 \
    --seconds 3600 --output "$work/check-production"
scripts/pbp-stage.py --production --image "$full" --evidence "$work/check-production"
```

The dry run checks the exact disk digest, the QEMU installation and
automatic confirmation, and the service action in the image. On the
board the transfer needs temporary space for the compressed archive and
the unpacked root outside the preserved home directories. Check available
disk space, power and the recovery path first. Save any files unique to
the target slot. To **replace A** from a normal full boot of B, use

```sh
scripts/pbp-stage.py --production --image "$full" --evidence "$work/check-production" \
    --replace-inactive A
```

Wait for the verification receipt. The staging operation leaves B
selected. Check `redox-slot status` on the laptop, then request one
attempt with `redox-slot try a --tries 1`. Check status again before
`shutdown -r`. On reaching the confirmation service, Redox selects A
automatically. Verify the running slot and default with `redox-slot status`.
The normal image uses `scripts/pbp-status.py` without `--native`.

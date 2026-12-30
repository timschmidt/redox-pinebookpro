# Pinebook Pro boot and recovery images

Use a new image file for these checks. No step here writes to the laptop,
a block device or existing boot media. Preserve the installed A/B system
and the FAT32 SD card described in [board checks](board-checks.md).

## Build from a clean checkout

Follow [the build prerequisites](../README.md#building-an-image) and
[firmware prerequisites](firmware.md#build-from-public-inputs). Add
`sgdisk` (GPT fdisk), util-linux `sfdisk`, GNU `cp` and mtools including
`mcopy`, `mdir`, `mattrib` and `mmd`. Run from the repository root with
new output names. Set `efi` to your host's AArch64 EDK II firmware.

```sh
set -eu
efi=/usr/share/edk2/aarch64/QEMU_EFI.silent.fd
work=.build/reproduction
scripts/reproduce-images.py --work "$work" --all --firmware "$efi"
scripts/board_firmware.py --redox "$work/redox" --output .build/board-firmware
images="$work/redox/build/aarch64"
scripts/board_image.py --image "$images/minimal/harddrive.img" \
    --sectors 4194304 --output "$work/rescue.img"
scripts/board_image.py --image "$images/minimal/harddrive.img" \
    --slot-b "$images/desktop/harddrive.img" --tries 2 --output "$work/ab.img"
scripts/board_image.py --image "$images/full/harddrive.img" \
    --output "$work/full.img"
# A separate A/B disk with no pending trial. Leave desktop for the update.
scripts/board_image.py --image "$images/minimal/harddrive.img" \
    --slot-b "$images/full/harddrive.img" --output "$work/before-update.img"
```

Skip the first two commands that build artifacts when using verified
existing outputs. For just the first two disks, select `--profile minimal
--profile desktop` in place of `--all` and omit both commands that use full.
A full production root can also occupy either slot. A and B must come
from different filesystem creations with the same EFI loader. To build
two copies of one profile, use two separate work directories. Copying
the same root twice duplicates its RedoxFS UUID, which the initfs uses
to find the boot filesystem. Avoid attaching any two disks with shared
root UUIDs, even when only one disk uses slots.

The single-system rescue image is 2 GiB to leave space for the migration
test. With no `--sectors`, the builder uses a compact layout. To prepare
a file for specific media, pass its exact size in 512-byte sectors. The
backup GPT belongs at the end of the actual disk. The spare partition
space is available for future filesystem growth. Root filesystem sizes
and UUIDs are preserved.

## What gets written

| Region | Start sector | Content |
| --- | ---: | --- |
| Protective MBR and primary GPT | 0 | Disk and partition GUIDs derived from ordered root identities and disk size |
| Early loader | 64 | Pinned Manjaro first stage with its padding |
| Boot FIT | 16384 | Existing U-Boot and board DTB with the rebuilt TF-A 2.16 payload |
| Partition 1, EFI | 65536 | Bootable FAT ESP from the first input, verified against its ARM64 EFI loader |
| Partition 2 | After EFI | `REDOX` or `REDOX_A` |
| Partition 3, A/B only | After A | `REDOX_B`, the same partition size as A |
| Backup GPT | End of disk | Backup table and header |

The builder verifies the public firmware bytes against the pinned
digests, checks the source GPTs and RedoxFS bounds, and reads back each
copied region. It checks for a fresh ESP containing only
`EFI/BOOT/BOOTAA64.EFI`. Start with clean Make images. The complete
root partitions are copied, including any private data and unused blocks
present in a used image. The builder checks boot files and does no data
sanitization.

Keep `NAME.img.json` beside `NAME.img`. The manifest records the SHA-256
of the entire output, the copied byte ranges and hashes, both kinds of
UUID, the EFI hash and any requested trial. Reassembly from the same
input bytes gave identical results with mtools 4.0.50 on this host.
A fresh Make build creates new RedoxFS identities and timestamps.

## Verify the disks

```sh
check_disk() {
    scripts/test-redox-qemu.py --cpus 6 --seconds 240 --firmware "$efi" "$@"
}
check_disk --image "$work/rescue.img" --package-test --output "$work/check-rescue"
check_disk --image "$work/full.img" --package-test --output "$work/check-full"
check_disk --image "$work/ab.img" --slot-test --output "$work/check-trial"
check_disk --image "$work/ab.img" --slot-test --slot-switch --output "$work/check-menu"
check_disk --image "$work/ab.img" --slot-test --slot-readonly --output "$work/check-readonly"
check_disk --image "$work/ab.img" --slot-test --slot-rollback --output "$work/check-rollback"
check_disk --image "$work/rescue.img" --migration-test --interrupt-copy \
    --output "$work/check-migration"
check_disk --image "$work/before-update.img" --pci-slot 2 \
    --install-test "$images/desktop/harddrive.img" --output "$work/check-install"
```

Each successful boot reaches serial login on six CPUs and runs `uname`
and a timed sleep. QEMU starts at EDK II. The firmware bytes in the raw
disk are checked separately. QEMU virt cannot demonstrate that RK3399
BootROM, DRAM initialization, TF-A, U-Boot or physical MMC work together.

* A trial starts with default A. The bootloader saves one fewer attempt
  before opening B. The init service confirms B and the guest reads the
  new default back with `redox-slot status`.
* A manual switch boots A without consuming an attempt. A read-only
  `redox/slot` file forces A with the original attempt count intact.
* The rollback check accepts one to three attempts. On a private copy
  it stops QEMU after each trial opens its root and reads back the
  256-byte record through mtools. The final boot must use A and report
  B as the failed trial.
* The migration check starts from the single-system disk. It requests
  migration in a private copy, lets initfs split the disk, schedules
  a B trial from the shell, checks both GPT copies, the existing EFI
  override and the new RedoxFS identity, and boots the clone. With
  `--interrupt-copy` it also interrupts after the GPT change and requires
  the next boot to resume. Inspect `migration.json` and both boot reports.
* The install check boots a private A/B copy and attaches a third,
  independent RedoxFS in a snapshot of a Make disk. It creates a test
  file in the running system and exercises `redox-slot put` and
  `compare` on the inactive slot. It runs the guest's `redox-slot install`
  against the update partition and compares the kept file in the guest.
  The host checks the GPT, original root
  identity and ESP trial record. It reopens the new filesystem and
  compares the test file, kernel, initfs and slot manager before
  booting the trial. Inspect `install.json` and the `install` and `trial`
  subdirectories. Set `--default b` when assembling the A/B image to
  test installing A instead. Allow extra time for copying larger roots.
  Repeat with `--stage-first` to use `redox-slot stage`, read back
  the original default and absence of a trial, compare the marker,
  then use a separate `redox-slot try` before the test reboot.
* To exercise two disks, supply `--pci-slot 2 --peer-image OTHER.img` to
  any `--slot-test` command. Use an independent A/B image with its own
  manifest. The peer sorts first in Redox. The test verifies that the
  other disk refuses an explicit `mark-good` and still has the expected
  state. Both images remain unchanged.

### Stage a full update into A

To exercise the reverse direction with a full system, start with desktop
in B and size both slots for the larger update. Use the sector count of
the minimal/full disk built above. The desktop and minimal inputs must
have distinct identities from the full input. This check needs Python 3,
the host tools used for [diagnostic trials](diagnostic-trial.md) and
room for an 8 GiB trial copy and a private copy of the two-slot disk.

```sh
sectors=$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["sectors"])' \
    "$work/before-update.img.json")
scripts/board_image.py --image "$images/minimal/harddrive.img" \
    --slot-b "$images/desktop/harddrive.img" --default b --sectors "$sectors" \
    --output "$work/before-full.img"
scripts/check-image.py --redox "$work/redox" --profile full \
    --trial-copy "$work/full-trial.img"
scripts/test-redox-qemu.py --image "$work/before-full.img" --pci-slot 2 \
    --install-test "$work/full-trial.img" --stage-first --manual-confirm \
    --firmware "$efi" --cpus 6 --seconds 3600 --output "$work/check-full-install"
```

The trial copy disables automatic confirmation. The test must see B
remain the default through staging and the first boot of A. It then
runs `redox-slot mark-good` inside the guest and checks that A becomes
the default. Keep the normal full image for regular boots.

### December 29–30 recovery checks

The minimal, desktop and full builds from `252a9b3` booted with 22, 31
and 405 packages respectively. The builder checked each list in the guest.
The kernel built as `d24141f8032597a9e8524c76254fd87515a2c42f` from
tree `ff55623ecdd91dd5a296fd299af09673fddb70c5`, the result of
[kernel patch 119](../upstream/downstream/kernel/119-fork-grant-snapshot.patch).
The generated Git origin uses its own commit history.

| Artifact | SHA-256 on this build |
| --- | --- |
| Minimal input | `beb56d39cd6d1abefe6f6b65cc6efa222e7620323e7ac915a616998adbad492d` |
| Desktop input | `2c9fa4c95594192466184b343f8e8f35fc37b591f929909917ea29ba5ab87b1d` |
| Full input | `482755ca103b94cc44b1fcf5ce0e9da43962653f24558666cf10931dc408d488` |
| Full disk, 16840704 sectors | `b1b71142ec45c0cd757b1e8afad5c8eef3f471f4970560daf8fb3631c42f857d` |
| Rescue disk, 4194304 sectors | `d5731ea7628a0722da199f066308439717995a8a46b7b2a2d1e1f1ef1c9c14f4` |
| Minimal A and desktop B, two tries | `bbd81aa406b3dd36bbcb3e209204bd8ec247ba2913eec569f0cdd6d4de3dbfdb` |

Using the standard firmware, two assemblies of the rescue and A/B disks
produced byte-identical disks and identical JSON manifests, checked
with `cmp`. The six-core rescue and full boots passed.
Both returned the same package lists as the original input disks. The interrupted migration
reported both `resumed` and `trial_confirmed`. The two-slot disk passed
trial confirmation, manual switch, read-only fallback and rollback.
The desktop disk also passed Orbital keyboard and pointer hotplug.

Both installation directions passed on private copies of 33,351,680-sector
disks. The desktop update into B confirmed automatically. For the
[full update into A](#stage-a-full-update-into-a), the guest took 1,067 s
to copy 4.4 GiB. It reported A running unconfirmed with B still the
default, then confirmed A on request. Both runs preserved the user
marker and passed host readback of the kernel, initfs and slot manager.

| Update test input | SHA-256 on this build |
| --- | --- |
| Minimal A, full B before desktop install | `c9652daa69ec1366eb9d008b6aa78ced8cc22d9759adf5fa95f18462509df293` |
| Minimal A, desktop B before full install | `483a338bcced4451999de98d31b1bd181b7eb8a31747cc3661320f618a6dca88` |
| Full trial copy | `080fe2492e8d227acbef5a7a030231176848342debb9fb307a82eb55f08db8e7` |

These results cover QEMU and disk assembly. The
[physical trial](board-checks.md#desktop-trial-on-emmc) used an earlier
build.

## Updating older installations

**Do not use the old installed slot manager to overwrite a used slot.**
On one test it reported success while 138 headers from the previous
filesystem still outranked the 118 headers of the new copy. Reopening
the volume failed. The same issue can affect a resumed migration.
The updated formatter clears the old headers. The updated manager
checks boot files, syncs, reopens the copy and verifies its UUID and
generation before scheduling a trial. Look for `redox-slot: verified
slot` in the log. These checks cannot guarantee recovery from power
loss. Back up both slots and the ESP before any real conversion.

Rebuild the **running** slot manager and the migration initfs from
this checkout. Putting the fix in the update image alone leaves the
old installer in charge. Test on independent spare media first.

## Boot disk selection

New A/B images and migrations put a stable 32-digit hexadecimal
`REDOX_SLOT_DISK` value in `redox/env`. Keep this line when editing the
file. It identifies the ESP that supplied the boot environment. The
slot letter alone cannot distinguish an SD boot from an eMMC boot.
An existing single untagged installation still works. Automatic
selection refuses ambiguous matches. An explicit `--disk` can inspect
another disk, while `install` and `mark-good` reject conflicting disk
identities. The marker is for identification and provides no authentication.

These scripts stop at local disk files. Review [the physical checks](board-checks.md)
before selecting any media for a board boot.

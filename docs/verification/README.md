# Image verification, December 29–30, 2026

The [disk and installed file hashes](images.json) and
[package inventory](packages.tsv) come from an isolated build with the
sources and recipe inputs at `252a9b3`. For reproduction, use
`763c0b7` or later for the [build and verification scripts](../../README.md#build-and-verify-in-a-separate-directory).
The script changes through that commit leave the image sources unchanged.
See [recovery checks](../recovery.md#december-2930-recovery-checks) for the
kernel tree and board disk hashes.

The build started with an empty work directory and Cargo home. It used
`--offline-inputs` with the [pinned binary cache](../../inputs/README.md)
and fetched recipe sources over the network. The first run selected
minimal and desktop. The second used `--resume --all` to append full.
All three regular disk images used the same kernel and EFI loader.
FFmpeg, libxmlb and Servo built without manually supplied archives or
Cargo checkouts. The final capture was repeated on the same full disk
after fixing the parser to exclude SQLite's `+ json` configure line.

## Boot results

| Profile | Disk size | Installed packages | CPUs online | Guest test |
| --- | ---: | ---: | ---: | ---: |
| minimal | 512 MiB | 22 | 6 | 15.40 s |
| desktop | 1 GiB | 31 | 6 | 15.09 s |
| full | 8 GiB | 405 | 6 | 17.23 s |

Each NVMe snapshot reached serial login, listed packages with the
guest's `pkg`, ran `uname -a` and completed a two-second sleep. Each
sorted package list matched the corresponding Redox Installer log.
All three EFI partitions matched the staged BOOTAA64.EFI. Full logged
a clean profiled exit with profiling disabled. The
[native compiler workload](#native-compilation-on-the-full-image)
passed in 89.74 s. The [suspend suite](../light-sleep.md#run-all-ten-checks)
and desktop hotplug results are from separate boots.

The inventory gives each package's source identifier and pkgar header
digest at installation. A dash indicates missing metadata, including
some dependency-only packages. The binary `bash-completion` metadata
reports `no_tar_blake3_hash_info`. Its pkgar and metadata are both
pinned in the [binary input lock](../../inputs/redox/sha256.json).
Generated Git history, build paths, signing keys, filesystem UUIDs and
timestamps can differ across builders. Use the captured hashes to identify
this run. Check exact disk equality when reassembling the same inputs.

## Check a full installation

From the host, with the [serial console and Wi-Fi link](../../README.md#serial-input-with-wi-fi-replies)
ready on a full boot, compare the package list with the same build's
QEMU report. Compare the installed applications with the
[reference hashes](applications.json) for the disk above.

```sh
scripts/pbp-status.py --check-packages "$work/evidence/full/result.json"
scripts/pbp-status.py --check-apps docs/verification/applications.json
```

For a different build, generate its own reference on a private copy.
This uses the build's RedoxFS FUSE tool and its hexadecimal 4096-byte
block offset. The Make disk has 512-byte sectors. Use an empty mount
directory and unmount it before discarding the copy.

```sh
(
    set -eu
    image="$work/redox/build/aarch64/full/harddrive.img"
    scratch=$(mktemp -d)
    mkdir "$scratch/mnt"
    cp --sparse=always "$image" "$scratch/disk.img"
    start=$(sfdisk --json "$image" | python3 -c '
import json, sys
table = json.load(sys.stdin)["partitiontable"]
assert table["sectorsize"] == 512
root, = [part for part in table["partitions"] if part["name"] == "REDOX"]
print(root["start"])')
    test "$((start % 8))" = 0
    "$work/redox/build/fstools/bin/redoxfs" "$scratch/disk.img" "$scratch/mnt" \
        "$(printf '%x' "$((start / 8))")"
    trap 'fusermount3 -u "$scratch/mnt" && rm -f "$scratch/disk.img" && rmdir "$scratch/mnt" "$scratch"' EXIT
    python3 scripts/application_inventory.py "$scratch/mnt" > "$work/applications.json"
)
scripts/pbp-status.py --check-apps "$work/applications.json"
```

The digest includes relative names in sorted traversal order, executable
flags, SHA-256 of regular files and symbolic link targets. It covers
the six listed directories, including game assets and the Servo binary
behind the launcher. This checks installation. Individual programs may
still need runtime tests, game data or a display server.

## Related development checks

* Rebuilt base, cross-built rk3399-powerd and rk3399-audiod, and compared
  the initfs RedoxFS executable against its staged recipe. The polled
  I²C regression failed before the fix and passed after it. The stalled
  controller still timed out.
* Used the local AArch64 package cache with Redox Installer and FUSE.
  Rebuilt profiled after its parent panicked on the first full boot.
  The emulator used QEMU 10.1.5, GICv3, six Cortex-A72 CPUs, ACPI off,
  EDK II `edk2-20260812-6.fc43` and snapshot-mode NVMe. The firmware
  file's SHA-256 was
  `570d81fe13f08cf184890afcba054781c48e7f8601b8630a5dffc503726d389a`.
* The GICv3 probe passed at EL1 and EL2. All 12 boot handoff variants
  passed across Cortex-A53, Cortex-A72 and QEMU max, with caches on and
  off, at both exception levels. The host suites passed 17 bring-up,
  six device-tree, four handoff and three I²C tests. Setup and the Python
  suite also passed from a fresh Git export.
* The earlier virtio-blk test reached userspace but failed to mount
  persistent root because of MSI-X. The NVMe test exercises the
  persistent filesystem through INTx. Spurious GIC ID 1023 messages,
  absent board peripherals and a skipped developer overlay can still
  appear in the log. The test checks the serial shell and startup panics.
  It does not qualify graphics, radio, sleep or physical storage.

The earlier development run at `7f290e2` reused third-party builds. A fresh
build can fetch different upstream binary packages and toolchains.
Synthetic Git IDs also differ from the development history. Image UUIDs
and timestamps vary. Use the reports to investigate changes, not as a
requirement for byte-identical output. See the [attended board checks](../board-checks.md)
before installing on hardware.

## Shared C++ unwinding

On December 29, two copies of a minimal image in six-CPU QEMU
differed only in the installed `/usr/lib/libgcc_s.so.1`. With the
prebuilt library (SHA-256
`b90736b396d978e22485b13bc919c6f70191a900cc924b68787869213101c262`)
a Clang++ program aborted in `__cxa_throw` before reaching its catch
block. Replacing that library with the one from the pinned cross
toolchain (`c2a019b1ab1c9c1d04f1f2ad5aa3de0fe3a14939615d9b95655c69485c3b06fc`)
let both Clang++ and G++ variants catch the exception. The second
library imports `dl_iterate_phdr` to find unwind tables at runtime.

All three profiles now select the source recipe for libgcc. It packages
the cross toolchain's libraries. Use a fresh checkout to avoid reusing a
binary package left by an older profile. The
[runtime check](../../README.md#check-the-installed-files-and-runtime)
compares the installed library to this recipe, then tests exception
propagation and destructor cleanup in the guest. All three rebuilt
profiles printed `PBP_UNWIND_OK`, `PBP_CXX_OK` and `PBP_SHELL_OK`.

## Auxiliary vector at startup

On an earlier full build, `gdk-pixbuf-query-loaders --update-cache`
triggered a GLib error during boot. `getauxval(AT_SECURE)` returned zero
with `errno=ENOENT`. The shell still came up and `pkg list` printed 404
entries. Two separate six-CPU QEMU boots reproduced the crash.

The fixed relibc records the IDs from Redox's process manager before
library constructors run. A successful zero is distinct from a missing
entry, as specified by [getauxval(3)](https://man7.org/linux/man-pages/man3/getauxval.3.html).
Replacing only `/usr/lib/libc.so` on a disposable copy let startup
complete without a crash. The GTK loader cache regenerated successfully.

To exercise this independently, copy
[`getauxval.c`](../../sources/relibc/tests/sys_auxv/getauxval.c)
to the full system and run `cc getauxval.c -o check-auxv && ./check-auxv`.
The check runs in a constructor. For a static test cross-link the
same file with `aarch64-unknown-redox-gcc -static`, adding
`-I "$stage/usr/include" -B "$stage/usr/lib/" -L "$stage/usr/lib"`
where `stage` is the unstripped relibc installation directory or an
extracted relibc package. Both modes passed in QEMU. The tests also
require an unknown entry to set ENOENT.

### CPU feature discovery

Starting Cargo twice on the first full image produced 14 synchronous
exceptions in the kernel log. The program caught the signals and
continued. Its shared OpenSSL library was probing for optional AArch64
instructions. The Redox build now queries `getauxval(AT_HWCAP)` where
the header is available. Check `cat /scheme/sys/hwcap` and compare
`/scheme/sys/log` before and after `cargo --version`. In three QEMU
trials with the rebuilt library no Cargo instruction exceptions
appeared. The library imports `getauxval` as verified by
`readelf -Ws /usr/lib/libcrypto.so.3`.

## Native compilation on the full image

Run the [compiler workload](../../tests/guest-toolchain.sh) in a new
full-system guest with the following command.

```sh
python3 scripts/test-redox-qemu.py --cpus 6 --compiler-test \
    --image redox/build/aarch64/full/harddrive.img \
    --output .build/native-compiler
```

The runner attaches the script on a temporary second NVMe disk. The guest
uses an empty Cargo home, runs a C pthread example, catches an exception
in C++ and invokes `cargo run --offline`. A native build script compiles
and archives a C function. A Rust thread calls it and checks its result.
The runner records the script digest and requires all execution markers in
order. The test takes a snapshot of the system disk. On a running full
install, `bash guest-toolchain.sh` runs the same workload under `TMPDIR`.

Four December 29 boots stalled during Rust code generation. A diagnostic
kernel's thread registers and syscall trace showed a pass initializer
waiting on another `std::call_once` while a second worker held the
libstdc++ global once mutex and waited for the first initializer. GCC 13
documents this deadlock in its `<mutex>` implementation for builds without
`_GLIBCXX_HAVE_TLS` (PR 97949). The LLVM 21 recipe selects LLVM's existing
per-flag implementation for that configuration on Redox. The source
revision remains pinned by `cookbook.lock`. This addresses LLVM pass
registration. Other users of the affected C++ library can still encounter
the underlying issue.

The first successful diagnostic boot replaced the LLVM shared library
on a disposable copy with the relibc and OpenSSL updates. Four more
boots used the standard kernel, source-built linker and archiver. All
five passed. The standard-kernel tests took 80.69 to 81.31 seconds each. The
image checker compares all three LLVM components, Clang and libcrypto
against the local packages, including the separate `llvm21.runtime`
archive.

## USB input through Orbital

Use the `desktop` profile with the stock Orbital Terminal launcher and
the firmware framebuffer. Run this on the host from the repository root.

```sh
python3 scripts/test-redox-qemu.py --cpus 6 --seconds 200 --desktop-test \
    --image redox/build/aarch64/desktop/harddrive.img \
    --output .build/desktop-input
```

The runner attaches an xHCI controller, keyboard and relative mouse. It
waits for the blue login screen, submits the default user's empty password,
clicks the first launcher after the menu and types a 142-character
`mkdir` command in Orbital Terminal. Press and release reports cross a
256-entry transfer ring. The serial console lists the result and the
running processes. Success requires the entire fresh name, ownership by
`user`, the launcher and terminal running as UID 1000, both HID drivers
and no lost completion or keyboard LED error. QEMU uses a disk snapshot.
The output includes `login.ppm`, `desktop.ppm`, `pointer.ppm`,
`terminal.ppm`, the serial log and `result.json`. The test checks that
the pointer is over the terminal launcher before clicking. It depends on
the stock desktop layout.

Add `--desktop-hotplug` to type an extra uppercase Z with Shift held.
QMP removes that keyboard, plugs in a new one on the same connector,
waits for a second HID driver and types the lowercase suffix. A six-CPU
run took 99.28 s. See `desktop_hotplug_verified`. A normal unplug also
worked with the previous input multiplexer. The descriptor test below
isolates the case where a producer exits without reporting key-up.

On December 29 the original driver twice logged a lost transfer event
(type 32, completion code 1). Tracing showed the hardware could finish
the transfer before the future had registered its waiter. A six-CPU
desktop rebuild with the waiter registered before changing the cycle bit
passed the command and ownership checks. This tests the shared xHCI
code on QEMU PCI. The Rockchip DWC3, OHCI and built-in keyboard paths
still require separate hardware checks.

## Fork grant enumeration

Use `scripts/check-image.py --profile minimal --qemu-copy /tmp/pbp-fork.img`
on a built tree, then run
`scripts/test-redox-qemu.py --image /tmp/pbp-fork.img --cpus 6 --fork-test`.
Keep the probe image disposable. It adds test executables to the filesystem.

The xHCI enumerator starts subdrivers while other threads map and unmap
buffers. During a failed keyboard launch the parent reported its 564-page
text mapping at 0x400000 twice, first at index 15 of the batch beginning
at 64, then at index 0 of the next batch. The second fixed mapping failed
with EEXIST. Retrying process creation would leave the reverse case, a
skipped mapping, undetected.

The [probe](../../tests/aarch64-fork-probe.rs) maps 48 separate pages,
duplicates the address space with `exclusive`, removes the first page and
adds a new one during enumeration. The original handle must still resolve
the first file and enumerate exactly the original list. An independent
handle must see the changes. The previous kernel returned EINVAL for the
removed address. The corrected kernel printed `PBP_FORK_OK` and passed the
shell and sleep check. This covers metadata and file identity while the
source file remains open. A file that loses its last reference before the
lookup can still abort the fork with EAGAIN.

## Input device removal

The `inputd` scheme tracks held scancodes and pointer buttons for each
open producer. Last close generates releases for keys and buttons that
no other producer still holds. This also covers forced class driver
exit during USB controller recovery.

Run on a disposable minimal image. The test opens and activates a fresh
virtual terminal. The diagnostic copy includes the interrupt and
inhibitor tests as well. `--irq-copy` is an alias for `--qemu-copy`.

```sh
python3 scripts/check-image.py --qemu-copy .build/producers.img
python3 scripts/test-redox-qemu.py --cpus 6 --input-test \
    --image .build/producers.img --output .build/producer-test
```

The probe keeps a duplicate of a producer open after pressing Shift.
Closing only the original must leave uppercase input intact. Last close
must deliver a Shift release before the next lowercase letter. The old
driver sent another uppercase A with no release. The probe then overlaps
two Shift keys and two sets of mouse buttons. It checks the exact events
on each disconnect. It also reads Caps Lock from the same producer
before and after a toggle, then verifies both the state and uppercase
mapping from a replacement producer. Look for `PBP_INPUT_CLOSE`,
`PBP_INPUT_OK` and
`input_verified`. The six-CPU run passed in 37.26 s and the single-CPU
run in 23.30 s. With the Caps Lock check added, the six-CPU test passed
in 34.84 s.

## Use a local binary repository

Cookbook accepts `COOKBOOK_BINARY_REPO=/absolute/path/to/pkg`. The
directory contains `id_ed25519.pub.toml` and
`aarch64-unknown-redox/{repo.toml,NAME.toml,NAME.pkgar}`. Only the
public package key belongs here. Use a fresh build directory when
switching to a different snapshot. A missing file for a package in
the index is an error. The local source also works when Cookbook
is offline. This setting only affects recipes using binary packages.
Source recipes still need their own downloads.

To test the loader, run `scripts/test-package-cache.py` after a
networked minimal build. Use `--redox` for another checkout. The test
creates temporary repositories and stages the signed netdb package.
It also checks rejection of an absent index or archive, unrelated
package metadata and a different signed archive.

## Collect another report

Start with the [build prerequisites and setup](../../README.md#building-an-image)
in a fresh checkout. Install mtools and util-linux (`sfdisk`). Run
these commands in Bash at its root, adjusting
the firmware path. Reserve space for all three images. Keep the logs
local as they can contain user paths and terminal input.

```bash
set -euo pipefail
scripts/build-host-tools.sh
export PATH="$PWD/.build/bin:$PATH"
export ACLOCAL_PATH="$PWD/.build/share/aclocal${ACLOCAL_PATH:+:$ACLOCAL_PATH}"
firmware=/usr/share/edk2/aarch64/QEMU_EFI.silent.fd
out="$PWD/.build/evidence"
mkdir -p "$out"
for p in minimal desktop full; do
    img="build/aarch64/$p/harddrive.img"
    (cd redox && make "$img" CONFIG_NAME="$p") >"$out/$p.log" 2>&1
    scripts/check-initfs.sh
    python3 scripts/test-redox-qemu.py --cpus 6 --firmware "$firmware" \
        --image "redox/$img" --output "$out/$p"
    python3 scripts/record-images.py "$out" --capture "$p"
done
python3 scripts/record-images.py "$out"
diff -u docs/verification/packages.tsv "$out/packages.tsv"
```

A cached Make target that skips the installer produces no package list.
Use the original complete build log for that image. The recorder checks
the disk hash against each successful smoke report, the package archive
sizes against the local metadata and selected files on the EFI and Redox
partitions against their recipes. Run `--capture`
before changing profiles so a later package of the same name cannot
replace the metadata for that build. Distinct variants occupy separate
rows. If an image or boot test changes, repeat its capture. These checks
do not independently authenticate downloads.

`COOKBOOK_CLEAN_TARGET=true` discards extracted stages and intermediate
build directories. [The package reader](../../tools/package-file/src/main.rs)
uses the checked-in pkgar and initfs libraries. It checks each selected
file in `stage.pkgar` against its signed entry with the build's local
public key and compares it with the extracted stage when present.
It follows `/bin/redoxfs` inside the packed initfs, checks that it is
executable and compares its contents with `/usr/bin/redoxfs` in the
RedoxFS package. The disk check also compares the entire installed
initfs with the one from the base package. Run `scripts/check-initfs.sh`
to check the embedded server separately. This command also works with
unpackaged build trees.

For the standalone checks after setup, run from the checkout root.

```bash
python3 -m unittest discover -s tests
cargo test --locked --manifest-path tools/package-file/Cargo.toml --target-dir .build/host-tools-target
scripts/test-bringup.sh
scripts/test-displayport.sh
scripts/test-dtb.sh
scripts/test-boot-handoff.sh
scripts/test-gicv3-qemu.sh
scripts/test-boot-handoff-qemu.sh
```

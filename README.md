# Redox on Pinebook Pro

Work in progress toward a usable Redox OS port for the PINE64 Pinebook Pro
(Rockchip RK3399). **The third physical trial boots the Redox kernel and
userspace, with a working serial login.** A syscall/signal return fix now passes
QEMU command tests and is awaiting a physical retry. The full port is not yet usable.

The intended boot chain is existing RK3399 firmware (TF-A and U-Boot/Tow-Boot)
→ AArch64 UEFI Redox bootloader → Redox kernel → Redox userspace. First tests
will use removable media. The kernel ELF alone is not a flashable image.

## Current state

| Area | Evidence / remaining work |
| --- | --- |
| Source baseline | Official Redox mirrors checked out in `redox/`, `kernel/`, `bootloader/`; revisions in `upstream-revisions.json`. |
| Kernel build | AArch64 release ELF links with upstream's `nightly-2026-05-24`; output `.build/kernel/kernel`, full symbols in `kernel.all` and `kernel.sym`. |
| Serial | Added 32-bit/stride-4 DesignWare APB console; retains firmware settings, defers RX interrupts, acknowledges DW busy status. UART2 at `0xff1a0000` now supports physical serial login and shell input. The capture drops some output characters at 1.5 Mbaud. |
| Interrupt descriptions | Four-cell GICv3 descriptions accepted, including RK3399 UART SPI 100 and virtual timer PPI 11. Nonzero PPI partition phandles are rejected explicitly. |
| Interrupt controller | Added GICv3 distributor/redistributor programming and affinity routing, inherited DT parents and maintenance-PPI handling. QEMU SGI/SPI/timer delivery passes; physical kernel boot and serial input work. Hardware timer timing and broader interrupt validation remain. |
| OS build integration | Pinebook Pro board profile and pinned kernel recipe/patch added. A 512 MiB live image combines checksum-verified upstream AArch64 server userspace with the local kernel, EFI loader and board DTB. All injected artifacts are read back and checked. Full source rebuild of userspace remains pending. |
| UEFI handoff | The third physical trial passes R1C/R1E/R2 and boots kernel/userspace after a stackless assembly transition with cache maintenance. Matching EFI readback and physical capture are retained in `.build/native-trial-003/`. |
| SMP | Experimental GICv3 secondary activation passes QEMU boots with 6 and 10 CPUs, including each secondary's SGI/timer checks. GICv2 regression passes with 4 CPUs. Native six-core activation and TLB shootdowns remain unverified; the frozen fifth hardware image uses one CPU. |
| Storage | Physical RAM-root live boot works. Native SD/eMMC, USB/NVMe storage still need controller integration/drivers. |
| Display and input | Firmware framebuffer is mapped by kernel/userspace on hardware. The built-in keyboard remains unresponsive; native USB host, keyboard and touchpad support remain. |
| Other laptop functions | Wi-Fi/BT, audio, battery/charging, thermal management, suspend and shutdown remain to be implemented or verified. |

## Build and test

On a normal networked host, install Rust's pinned toolchain and `llvm-objcopy`:

```sh
rustup toolchain install nightly-2026-05-24 --component rust-src
scripts/test-bringup.sh
scripts/build-kernel.sh
```

`test-bringup.sh` compiles the actual UART, interrupt-cell and GICv3 register
modules in a host harness: 17 tests cover firmware handoff, interrupt decoding,
redistributor selection, SPI affinity, PPI/SPI register selection, trigger
configuration and timeout behavior. `scripts/test-dtb.sh` has six parser tests
(three interrupt-cell cases shared with the first harness) covering inherited
parents, extended interrupts, self-references and malformed records.

For the connected test laptop, start with it powered off and the existing fifth
trial card inserted. From this directory run:

```sh
python3 scripts/pinebookpro-test.py --takeover
```

Power on when prompted. The runner interrupts U-Boot, temporarily switches the
UART and the in-memory DTB console setting to 115200 baud, loads the EFI payload
and board DTB, selects live boot, logs in, and runs `ls`, `uname -a`, and a timed
two-second sleep. It answers terminal cursor queries automatically. It saves
raw `serial.log`, progress `status.json`, and final `result.json` under a unique
`.build/auto-hardware/` directory. A stopped serial stream fails after 30 seconds
of silence; the initial power-on wait allows ten minutes. `--takeover` closes
only picocom or our raw capture holding the selected serial device.

For a cycle that also writes a new image, put the previously confirmed spare
card in its SDDR-B531 reader, keep the laptop off, and run:

```sh
sudo python3 scripts/pinebookpro-test.py --takeover --flash /dev/sdc \
  --image .build/signal-return-boot/redox-pinebookpro-live.img
```

The runner checks the confirmed reader/card geometry, unmounts that card's
partitions, writes the image, and compares a full readback SHA-256. Move the
card to the laptop and power on when prompted; the remaining steps are
automatic. Without `--flash`, the report explicitly records that this run has
not verified the card contents. No U-Boot environment is saved. A power cycle
restores the firmware's original baud; a running session remains at 115200.
The default image is the preserved fifth trial, independent of newer builds.

`python3 tests/test_pinebookpro_runner.py` checks the real runner with a simulated
UART/U-Boot peer, including baud changes, login, timed commands, failure handling,
capture takeover, and image write/readback. `python3 tests/test_serial_capture.py`
checks full raw logging while terminal output is blocked and refusal of a busy
port. Physical operation of the automated runner still needs its first trial.

`scripts/test-gicv3-qemu.sh` runs the actual kernel register and CPU-interface
modules in a bare-metal guest, both from EL1 and through an EL2→EL1 handoff.
Both runs receive SGI 0, SPI 132 and timer PPI 27, then read spurious INTID 1023.
This proves emulated interrupt delivery, not RK3399 hardware behavior.

Build the loader and board DTB, then prepare the live image:

```sh
scripts/vendor-deps.py --include-bootloader  # optional offline build preparation
scripts/build-bootloader.sh
scripts/test-boot-handoff.sh
scripts/test-boot-handoff-qemu.sh
scripts/build-board-dtb.py
scripts/prepare-live-image.py --fetch
```

The DTB uses the pinned Linux revision in `linux-board-dtb.json`; its contract
was checked with the same DT parser used by the kernel (UART2, GICD/GICR,
virtual timer and all six CPU affinities). `upstream-live-image.json` pins the
userspace archive and SHA-256. Outputs are under `.build/full-boot/`, including
`redox-pinebookpro-live.img` and `provenance.json`. The preparation script
only writes regular image files and does not flash physical devices.

`scripts/test-redox-qemu.py` boots the image, selects its video mode, logs in
over serial and runs `uname -a && sleep 2 && printf ...`. It uses an ephemeral
disk overlay. Older builds, including the stock upstream GICv2/ACPI baseline,
abort in `uname`/`sleep`. The signal-return build passes this unchanged test in
three fresh boots (`.build/redox-qemu-signal-return-{001,002,003}/`). This proves
serial login, those commands and timed userspace wakeup in QEMU, while broader
stability and physical timing remain to be verified. The prebuilt PCI virtio-blk driver aborts because
its AArch64 MSI-X path is unimplemented. The root filesystem runs from RAM.
Logs and machine-readable results are under `.build/redox-qemu/` and
`.build/redox-qemu-baseline/`.

Further testing of the experimental SMP build found another userspace signal
fault on its single-CPU path: the AArch64 libc signal trampoline saves x1/x2
in the opposite order from its restore. The pinned relibc source and recipe
patch now correct that order; a rebuilt libc and runtime verification remain
pending. The three earlier passing runs do not establish general stability.

`tests/aarch64-yield-probe.S` is a separate static userspace diagnostic. It
checks 1000 yield results, selected GPRs, stack data and NZCV over a timed
loop without libc startup. Prepare a separate image with
`scripts/prepare-yield-probe-image.py --image PATH --output DIR`, then run
`scripts/test-redox-qemu.py --yield-probe --image DIR/redox-yield-probe.img`.
It deliberately terminates with BRK 0x600d on success; 0xbad0..4 identify
failures. The runner reports this separately from its normal shell/sleep test.
Both the old and fixed kernel pass this probe, narrowing the startup bug to
signal interaction. `redoxfs-image create-exec` creates the probe exclusively
in a regular image file; ordinary replacement rejects symlinks/non-files.
GDB can use `--gdb-pipe --gdb-wait` and `scripts/qemu-gdb-pipe.py` without
network sockets; `--gdb-port` alternatively binds only to 127.0.0.1.

This workspace also has the pinned toolchain installed locally under
`.build/toolchain` to avoid modifying the host Rust installation. The build
script uses it when present. Crates can be vendored with
`scripts/vendor-deps.py` (Python 3.12+ and curl/git); `--offline` uses cached
archives. The generated `.build/offline.toml` preserves upstream lockfiles.
The AArch64 release link passed; the current log is
`.build/kernel-build.log` (an earlier check is in `.build/kernel-check.log`). Existing upstream
warnings remain. The full host kernel test suite currently fails to compile
because two scheduler tests call `Context::new` without its new `Kstack`
argument; the focused harness avoids those unrelated tests.

After changing kernel or loader code, refresh the OS recipes' patches:

```sh
scripts/export-kernel-patch.sh
scripts/export-bootloader-patch.sh
```

Once the remaining image prerequisites and boot blockers are addressed, the
board configuration is selected from `redox/` using
`make ARCH=aarch64 BOARD=pinebookpro CONFIG_NAME=minimal live`. This command
has **not** produced a validated Pinebook Pro image yet. Native storage is
not assumed to work; do not use a disk-backed root filesystem as the first
hardware boot test.

## Hardware validation

The user has a Pinebook Pro and an older UART cable. The cable's idle output
was measured at **3.3 V**. The UART switch is enabled and serial capture works
at the firmware's configured **1,500,000 baud**. The host sees a CH341 adapter
at `/dev/ttyUSB0`; the sandbox hides physical device nodes, so the user runs
`scripts/capture-serial.sh` in a host terminal. The shared log is
`.build/pinebookpro-serial.log`.

The capture identifies Manjaro U-Boot 2021.10-2, RK3399 and 3.9 GiB RAM.
`help bootefi` confirms EFI payload and DT configuration-table support.
`boot_targets=usb0 mmc1 mmc0 nvme0 pxe dhcp sf0` and
`fdt_addr_r=0x01f00000`, `kernel_addr_r=0x02080000`; `loadaddr` is unset. Temporary `stdout` and `stderr`
were set to `serial,vidconsole`; no environment was saved and internal
firmware/storage have not been flashed. The user confirmed the spare card
as host `/dev/sdc` (7.5 GiB SDDR-B531 reader); the prepared image was written
with host-terminal instructions and inserted into the Pinebook Pro. U-Boot
confirmed the SD controller as `mmc1`, the EFI volume as partition 2, and read
164864 bytes for `EFI/BOOT/BOOTAA64.EFI` and 67181 bytes for the board DTB.

The first physical test has reached **the Redox EFI loader**: it reports EL2,
the transferred DTB, the SD RedoxFS volume, and 1920×1080 display output.
The user reports that copying the 509 MiB live filesystem into RAM completed
and the display stopped at `kernel_entry(...)` and `KernelArgs { ... }`.
The host terminal and saved serial log stopped earlier, at `live: 232/509 MiB`.
These are separate checkpoints; kernel execution and userspace on physical
hardware are not yet verified. The frozen first card image
has SHA-256 `82afbd1c389537461dc1b89d3906588865c097e04ac7e4399e1e41b32b9317fb`;
`.build/full-boot/provenance.json` records its components.

The second image (`.build/diagnostic-boot/`) has SHA-256
`cece6a7ca12469ad0828f0e495515a2183e34da24bfd0912852ba1d4bf69e1e7`.
The physical capture in `.build/native-trial-002/serial.log` now records the
complete live copy, kernel arguments, R0 before firmware shutdown, and R1
after shutdown/runtime remapping. R2 after enabling EL1 page tables does not
appear. This trial failed between R1 and R2.
The kernel in this build establishes serial before graphical diagnostics.

The third image (`.build/cache-handoff-boot/`) has SHA-256
`c2ff8cbf77cbb64d4faa2985267b23c4c58cd979da2d539f190e95b003a9f938`.
Its loader keeps the complete cache/EL/MMU transition in assembly, with no
stack spills, cleans/invalidates the architected data-cache levels, invalidates
the instruction cache, then installs EL1 tables and tail-branches with `x0`.
New markers R1C and R1E distinguish cache synchronization from EL1 entry.
The kernel and DTB match the second image, so this physical trial can update
only the spare card's EFI file. The expected EFI SHA-256 is
`b1aa630ff1376451b1ec311283bc266eed46d4c348875b70591fd36018cb35e3`.
An EFI-only update does not produce the prepared full image's exact hash;
`.build/native-trial-003/card-update.json` records the expected components.
The user has returned the card; it remains unmounted `/dev/sdc`, removable
7.5 GiB, in the SDDR-B531 reader. Internal firmware/storage are untouched.

All three changed/new loader source files are reproduced by its recipe patch
on the pinned base. Four host tests check bounded UART diagnostics and
preservation of the firmware settings. `test-boot-handoff-qemu.sh` executes
the actual assembly in 12 combinations of A53/A72/max, EL1/EL2 and initial
MMU/caches on/off, checking both translation roots, the high stack, argument
and payload, EL1/cache state and interrupt masking. All pass. QEMU does not
model dirty hardware cache behavior; its tested CPUs report CCIDX=0, so the
extended CCSIDR format remains unverified at runtime. The full third image
reaches login and runs `uname`, then faults in `sleep`. On the physical
laptop this third build reaches a root Ion prompt and accepts serial input,
but `ls` reproduces the same libc startup abort. The user's initial report
of a serial lockup was corrected; the USB keyboard is still unresponsive.
Build artifacts and the physical capture are retained per trial.
`capture-serial.sh` accepts an optional third argument for a separate trial log.

GDB confirmed the startup fault: `signal_handler` saves resume IP `0xc19090`
and old x0 `-1` during the initial yield in `relibc_start_v1`; the userspace
signal trampoline restores that old x0 and libc aborts at `0xc19724`.
The AArch64 exception return path now saves the syscall result before checking
signals; `sched_yield` keeps its existing signal check on other architectures.
The new kernel recipe patch reproduces all 23 changed/new source and fixture
files on the pinned base. The frozen fifth build is
`.build/signal-return-boot/redox-pinebookpro-live.img`, SHA-256
`001253d40fbab88d295bf9faceee9c0e17a3962d163bd20dc20b662f52a40165`.
It passes three fresh QEMU login/uname/sleep tests and the static yield probe.
The trace and test reports are retained in `.build/native-trial-005/`.
The physical retry reached the login screen, but both picocom and a separate
raw capture stopped during the live copy. Raw capture ends at `live: 113/509 MiB`;
the user powered off the laptop. Its physical command/timer behavior remains
unverified. The automated retry uses 115200 baud to investigate this failure.

The existing Manjaro 5.16.11 kernel panics with an asynchronous SError while
reading NVMe; this happened before any Redox hardware boot. Keep this
baseline failure separate from Redox bring-up.

With the laptop off and unplugged, use PINE64's disassembly instructions to
enable its UART switch (toward the display hinges). Connect a verified
3.3 V cable via the headphone jack, then connect USB to the host. Start
`picocom -b 1500000 /dev/ttyUSB0` before powering the laptop on; choose the
actual device path. Tow-Boot may use 115200 instead. Capture the firmware
banner and boot messages. This test boots the existing OS.

For voltage checks, keep the cable disconnected from the laptop, power its
USB end only, and use a DC voltmeter between the plug tip (adapter TX) and
ground. For TRS plugs, ground is the sleeve; for TRRS plugs, it is the second
ring from the tip and the sleeve is unused. A 5 V reading is unsuitable.
An idle DC reading does not measure switching overshoot.

Completion requires hardware evidence of boot, timer/scheduler operation,
serial input, userspace login, persistent storage, display/input, and the
remaining laptop functionality. Build success alone does not establish a port.

## Primary references

- [Redox build system](https://gitlab.redox-os.org/redox-os/redox/)
- [Pinebook Pro documentation](https://pine64.org/documentation/Pinebook_Pro/)
- [PINE64 UART and hardware instructions](https://pine64.org/documentation/Pinebook_Pro/_full/#uart)
- [PINE64 serial plug diagram](https://pine64.org/documentation/images/PinePhone_Serial_Cable.png)
- [Linux Pinebook Pro device tree](https://github.com/torvalds/linux/blob/master/arch/arm64/boot/dts/rockchip/rk3399-pinebook-pro.dts)
- [Linux RK3399 SoC device tree](https://github.com/torvalds/linux/blob/master/arch/arm64/boot/dts/rockchip/rk3399-base.dtsi)
- [DesignWare UART binding](https://github.com/torvalds/linux/blob/master/Documentation/devicetree/bindings/serial/snps-dw-apb-uart.yaml)
- [U-Boot Rockchip firmware build instructions](https://docs.u-boot.org/en/latest/board/rockchip/rockchip.html)

# Downstream technical review only

These are **not candidates for submission**. See the [eligibility decision](../README.md).
The original non-merge changes credit Timothy Schmidt and Claude Opus 5.5.
Codex partitioned and checked the diffs. The indexes preserve the source
IDs and historical subjects, including descriptions of unfinished work.
Use the indexes for review within this port. There are no MR descriptions,
sign-offs or claims of independent human authorship here.

Read each numbered series in order against its historical base. A shared
source ID across adjacent files denotes parts of one change. Review them
together, including the final integration diff. Intermediate files are
not necessarily buildable. Large new drivers are separated by module.
Merge-only history, reverted experiments and superseded changes within
folded fixes are omitted. These are raw diffs, so use the
[isolated verifier](../README.md#replay-a-series-locally) or `git apply`,
not a mail client.

## Review order and cross-project dependencies

| Area | Review together | What to check |
| --- | --- | --- |
| Package archive extraction | [pkgutils](pkgutils/) and [build system](redox/) | Independent LZMA2 streams, signed binary packages and matching guest inventories. |
| Early boot | [bootloader](bootloader/), [kernel](kernel/) 1–5, [base](base/) 1–5 | UEFI handoff, interrupt cells, GICv3, UART and root storage. Kernel scope 1–5 is one bootstrap unit. |
| Filesystems | [RedoxFS 0.8 boot reader](redoxfs-boot/), [RedoxFS 0.9 runtime](redoxfs/), [scheme](redox-scheme/), [FAT](fatfs-0.3.6/) | Keep the boot reader separate from the runtime. Check close notifications, lock ownership and F_GETLK with the kernel and relibc. Check crash recovery before using deferred writes. |
| Runtime | [relibc](relibc/), [openlibm](openlibm/) | Review signal frames and static TLS first. Test each changed interface with C coverage. Follow arithmetic changes in the math library separately. |
| Device services | [base](base/), [kernel](kernel/) | Match controller registration to init scripts and DT nodes. Separate debug facilities, overlay and devmem from normal operation. Review power, DMA and suspend on hardware. |
| Processes and tracing | [kernel](kernel/), [base](base/), [strace](strace-redox/), [gdbserver](gdbserver-redox/) | Trace sessions and procmgr handles precede the two new local tools. Check fork, exec, exit and signal delivery together. The new tools have no assumed upstream base. |
| Accounts and commands | [userutils](userutils/), [netutils](netutils/), [extrautils](extrautils/) | Check utmpx against relibc and init, names against netstack, and archive timestamps against filetime. |

## Boundaries and evidence

* Kernel, openlibm, netutils, userutils and the two new tool trees reproduce
  their snapshot tree IDs. The kernel ASID, base process-memory and relibc
  math experiments were each reverted in the source history.
* Base omits the imported fsd/fatfs directory. Its two changed Rust files
  are isolated against fatfs 0.3.6. Current rust-fatfs already handles
  short dot entries, FAT32 root parents and directory moves. Retain these
  as backport evidence only. Bootloader omits vendor/redoxfs. Its single
  library change is isolated against RedoxFS 0.8.0. For complete builds,
  use the [vendored trees](../../sources/) with their original licenses.
* Relibc keeps upstream submodule URLs and gitlinks. The local openlibm
  changes have their own queue. Extrautils keeps its public filetime
  dependency instead of embedding a workstation URL. These changes are
  intentional differences from the installed snapshot.
* RedoxFS uses the recipe's patch order on 581378a4. Its source directory
  matched the local patched build byte for byte. The 0.12.0 redox-scheme
  change is applied separately by the recipe. The host RedoxFS library
  suite overflowed its default debug test stack. With
  `RUST_MIN_STACK=33554432 cargo test --locked --lib`, 49 tests passed
  and one was ignored. Patch 25 also passed all 39 tests on 581378a4
  alone. The new reformat test failed there before applying the patch.
  These tests do not exercise the Redox mount service.
* GitLab had advanced beyond the recorded kernel, bootloader, base,
  relibc and build-system bases when checked. Replay verifies the recorded
  tree, not compatibility with later upstream history. No per-patch boot
  or target CI result is implied.

## Embedded dependencies

These are technical reviews of port-specific changes from the Redox
recipes. Their source IDs refer to the build-system history. Each series
replays against its own base. No new runtime tests were run for these.

* [Go](go/) uses [willnode/go](https://github.com/willnode/go), branch
  go-1.27-redox. Review target selection, linker, runtime and syscall
  changes together before the final scheduler change. Check generated
  constants and layouts against relibc. [lazygit](lazygit/) uses
  [willnode/lazygit](https://github.com/willnode/lazygit), branch redox.
  Its vendored x/sys/unix changes overlap Go's copy. Resolve these in one
  dependency before considering vendor updates.
* [Coreutils](coreutils/) isolates the 0.11.0 backports. It excludes
  the existing locale workaround and local libc and filetime overrides.
  Check for fixes already in main, particularly tty. Audit signal errors
  in timeout and symlink traversal in install. Follow the
  [project instructions](https://github.com/uutils/coreutils/blob/main/AGENTS.md)
  on provenance, issue history and Rust regression tests before considering
  any surviving change.
* [Icon lookup](freedesktop-icons/) isolates three files against
  [pop-os/freedesktop-icons](https://github.com/pop-os/freedesktop-icons)
  and preserves upstream benchmarks. Check invalidation after theme
  changes and measure cold and repeated lookups.

## Build system and image profiles

[Build-system index](redox/) starts with the cookbook script and shared
configuration. Review packaging per recipe. Orbutils splits camera,
login accounting and Wi-Fi before enabling them in the recipe. Review
minimal, desktop and full in that order. Treat full as an integration
example, including its package selection and postinstall scripts.

The diffs assume the corresponding component changes have landed first.
They restore public source declarations in place of workstation URLs,
retain the old procps patch for its existing pin, and omit wiring for
the private tool rewrites, excluded awk and local filetime and libc
overrides. Go, lazygit, coreutils, RedoxFS and icon library changes are
reviewed separately above. The redox-scheme patch is also retained in
the recipe because its build script applies it. Superseded kernel,
bootloader and relibc recipe patches are omitted.

This series checks packaging scope and replay only. The public pins alone
lack the port changes. Use the [image build instructions](../../README.md)
and [complete recipes](../../sources/redox/) to reproduce the tested images.

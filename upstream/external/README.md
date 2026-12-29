# External component review

See the [unsent maintainer review notes](review-notes.md) for each series.

All queues are pending human review under the [staging rules](../README.md).
Each uutils series targets the named repository's main branch at the
commit in its manifest. Changes retain the original authors and Claude
trailers. Codex assisted with splitting, formatting, adapting context,
dependency resolution and local testing. No issues or requests were filed.

| Series | Scope and dependencies | Local checks |
| --- | --- | --- |
| [trusted-firmware-a](trusted-firmware-a/) · [base](https://github.com/ARM-software/arm-trusted-firmware/commit/87cc230066271910096e025cf07376dba6c361d8) | Optional RK3399 wake diagnostics for v2.16.0 | [Release and trace builds](../../docs/firmware.md#optional-wake-trace), default BL31 unchanged, invalid flag rejected, checkpatch with sign-off check disabled. Hardware test pending. |
| [pci_types](pci_types/) · [base](https://github.com/rust-osdev/pci_types/commit/eff856b6bab81adbe1bda0ab750009f3786cb8d3) | Conventional capability traversal, BAR sizes and MSI-X bounds, with regression tests. Codex assistance recorded in each patch. | Six tests, Clippy and rustdoc passed. |
| [sed](uutils-sed/) · [base](https://github.com/uutils/sed/commit/a38db064da7ae422d35c9256093be898fcfca946) | NUL-delimited records, then case conversion. New cases follow existing upstream tests. | 1,214 passed, 2 ignored |
| [diffutils](uutils-diffutils/) · [base](https://github.com/uutils/diffutils/commit/19a4449854e7daf49d6a3ce5094f32089b052271) | Compare and merge behavior, cmp limit, output styles. Formatting folded into the originating changes. | 1,158 passed |
| [findutils](uutils-findutils/) · [base](https://github.com/uutils/findutils/commit/e4a008f10f301f54b956066d936c4342402a67f5) | User and group lookups | 14 passed with the names filter |
| [hostname](uutils-hostname/) · [base](https://github.com/uutils/hostname/commit/005a651641840b61ee21d7a0356a4bc5971ac57a) | Redox networking declarations and hostname handling | 1 passed |
| [util-linux](uutils-util-linux/) · [base](https://github.com/uutils/util-linux/commit/64d8f901ff49c20648270f592dda49df412594cc) | One utility per change. Review dmesg backlog after kernel log support. Split logger, look and whereis with their own manifests and tests. | 99 passed, 2 ignored with the changed utilities enabled |
| [procps](uutils-procps/) · [base](https://github.com/uutils/procps/commit/ee3cc3a25186e18eb37eb1827690768ea3a12f92) | Review process parsing before the consumers. The port's private sysinfo override is removed. Cargo reconciled a stale thiserror lock entry. | 6 killall tests passed with free, top, w, pgrep, vmstat and killall enabled |
| [sysinfo](sysinfo/) | Targets [jackpot51/sysinfo redox-0.39](https://github.com/jackpot51/sysinfo/tree/redox-0.39), the source of the port's backend. | Test executables built. Existing cpu.rs formatting differences remain. |

Reproduce with `cargo test --locked` for sed, diffutils and hostname.
Use `cargo test --locked names` for findutils. The util-linux default
build also needs libsmartcols development headers, absent on the test host.
The focused commands were run with the following selections.

```sh
# util-linux
cargo test --locked --no-default-features --features cal,renice,dmesg,getopt,column,lscpu,flock,whereis,look,logger,last,script
# procps
cargo test --locked --no-default-features --features free,top,w,pgrep,vmstat,killall test_killall
# sysinfo
cargo test --no-run
```

Linux checks do not exercise Redox-only paths. Before considering a
proposal, test on the target, add missing regression coverage, check
Clippy and the project's CI matrix, and compare against the latest
upstream branch. In particular, procps needs a released sysinfo with the
Redox backend for the full process and CPU behavior. The new utilities
and larger diff formats require prior scope agreement with maintainers.

## PCI configuration

The [vendored library](../../sources/base/drivers/pcid/pci_types/)
matches the three patches on v0.10.1. The base workspace selects it
through `[patch.crates-io]`. Run the following in a disposable checkout
after applying the series with `git am`.

```sh
cargo test --all-features
cargo clippy --all-features --all-targets -- -D warnings
RUSTDOCFLAGS=-Dwarnings cargo doc --all-features --no-deps
```

The patched checkout also passed `scripts/redox-cargo.sh check --offline`
with the port toolchain. AArch64 guests booted with virtio disk, GPU
and network via DT on GICv2 and with NVMe and the NIC sharing INTx via
ACPI on GICv3. The device-loss and register-mask cases use simulated
configuration reads. No physical device was detached.

## Target checks and timestamp support

* [filetime](filetime/) targets [alexcrichton/filetime](https://github.com/alexcrichton/filetime)
  0.2.30. Review the path and handle setters together. Twelve Linux tests
  passed. Verify symlink behavior and both timestamps on Redox.
* [filetime 0.2.24](filetime-0.2.24/) is a separate backport for the
  extrautils pin in [jackpot51/filetime](https://github.com/jackpot51/filetime).
  Only patch replay was checked. Do not stack the two versions.

The nine series other than the filetime 0.2.24 backport passed `scripts/redox-cargo.sh check --offline`
from their patched checkouts using the port toolchain and cached dependencies.
Use the feature flags above for procps and util-linux. The latter and
hostname update rustix to 1.1.7 for libc 0.2.192. The procps changes
follow the new character-based RunState and Duration uptime APIs.
Warnings remain, including in sysinfo. Cross-checking does not establish
linkability or runtime behavior.

## Suggested review order

Start with the small fixes that have narrow test cases. Keep unrelated
features separate even where they share a Cargo workspace.

* **diffutils** — Check cmp 003 independently of the diff changes.
  Review side-by-side output 002 before sdiff 004. Check diff3 005
  separately. Changes 006–008 share option parsing and output paths.
  Review the individual flags in 006 before deciding which to keep.
* **sed** — Check record splitting in 001 with embedded newlines and
  missing final delimiters. Check 002 with escaped literals and captures.
* **procps** — Drop 001 if the base lockfile is already consistent.
  Review 002 and the sysinfo backend first. Then trace free 003,
  top 004/006/011 and w 005/007/010. Test vmstat 008 over multiple
  intervals and killall 009 against disposable processes.
* **util-linux** — Pair dmesg 003 and 011 for log backlog review.
  Review getopt, column, flock, logger, look, whereis and script
  individually. Shared manifests and test registrations may need
  adjustments to extract any one utility.
* **hostname and findutils** — Exercise invalid hostnames, missing users
  and groups, and numeric IDs on Redox before treating the ports as ready.

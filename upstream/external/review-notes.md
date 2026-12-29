# Maintainer review notes

Unsent technical notes for the [external queue](README.md). Read the
[eligibility and provenance record](../README.md) before using them.
The patches carry their own commit messages. A human contributor must
write any uutils correspondence. No maintainer has agreed to a proposal.

## RK3399 firmware

[**Trusted Firmware-A**](trusted-firmware-a/) · On a Pinebook Pro we
can inspect the wake enables before SYSTEM_SUSPEND, but the PMU
status and group masks have been cleared by the time Redox regains
control. Would the platform maintainers consider an opt-in trace of
the registers on entry and just before clearing them on resume?
Please review the UART scope switch and the timing of both reads,
especially on systems that share the boot UART.

The disabled build matched the original v2.16.0 BL31 byte for byte
with fixed build metadata. The enabled FIT still fits the original
boot area. These are cross-build checks. No wake event has been
captured using this firmware. See the [reproduction procedure](../../docs/firmware.md#optional-wake-trace).

## PCI devices

[**pci_types**](pci_types/) · We use this crate for PCI enumeration
on AArch64 Redox. A disappearing endpoint can return all ones while
the capability list is being walked. Please review 001 for the
one-dword-per-bit visited set and handling of the reserved pointer
bits. The tests limit reads even through a cycle of null entries.
Patch 003 builds on that test helper and skips an MSI-X header if the
two registers read by the constructor would leave conventional space.

Patch 002 is independent. A 2 GiB window in a 64-bit memory BAR was
reported as `0xffffffff80000000` bytes. Please check the unsigned mask
calculation on both sides of 4 GiB and whether returning `None` for
an unusable BAR is the right fit for the existing API. Six mock tests
and two AArch64 guest boots passed. We have no physical hot-unplug
result. These changes were developed with Codex.

## Timestamp handling

[**filetime**](filetime/) · Can the Redox backend use relibc's
`futimens` and `utimensat` until Rust supports setting times on this
target? The failure affects archive extraction and preserving metadata
during copies. Please check the one-field update against relibc's
`UTIME_OMIT` and verify that setting a symlink's times leaves the target
untouched. The Linux tests do not exercise these paths.

[**filetime 0.2.24**](filetime-0.2.24/) · The extrautils dependency
uses the older fork. This backport opens the link itself with `O_PATH`.
It needs a separate symlink test on that branch. Retire it if the
consumer can move to the newer line.

## Process data

[**sysinfo**](sysinfo/) · The Redox backend needs to distinguish
interrupt counts from CPU time. The six patches also cover process names,
states, virtual memory, user records, load and per-core identification.
Please check a mixed A53/A72 system and a process launched by relative
path. This series targets the Redox fork. A released backend would let
procps consume these fixes without a private dependency.

[**procps**](uutils-procps/) · Review the context parser and sysinfo
dependency before the consumers. Compare top's second batch sample and
vmstat against the same interval of kernel counters. Treat killall as a
separate utility proposal. Test it only on disposable processes.

## Smaller target ports

[**findutils**](uutils-findutils/) · Check name lookup with missing
users and groups and numeric IDs. The target lacks the nix user and
group interfaces used by the existing implementation.

[**hostname**](uutils-hostname/) · Check valid, empty and invalid
hostnames on Redox. Review the dependency update independently for
compatibility with the project's supported Rust versions.

## Command behavior

[**sed**](uutils-sed/) · The record delimiter and replacement case
conversion changes have separate tests. Check unterminated records and
embedded newlines for the first, then capture expansion and literal
escapes for the second.

[**diffutils**](uutils-diffutils/) · Start with cmp's byte limit.
Keep side-by-side layout and sdiff together for review. The diff3
command and format extensions each need a scope decision. Check exit
codes as well as output bytes.

[**util-linux**](uutils-util-linux/) · Review the two dmesg changes
together against the Redox log service. Check lscpu on heterogeneous
cores and last against login records. Each additional utility needs
its own scope decision and focused tests. The existing test run used
the feature subset recorded in the queue.

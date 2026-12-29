# bootloader downstream review

[Downstream only](../README.md). Original changes by Timothy Schmidt with Claude Opus 5.5.
Base `f3d9261b5fc81418c259c5059f46ee7087e86ed8`. [Replay manifest](series.json).

| Diff | Scope | Source commits |
| --- | --- | --- |
| [1](001-uefi-arm64-handoff-console-and-assembly.patch) | UEFI arm64 handoff, console and assembly | 21bb6f6be |
| [2](002-uefi-rk3399-vop-rgb565-xrgb8888-scanout-fixup-esp-kernel-initfs-ov.patch) | uefi: RK3399 VOP RGB565->XRGB8888 scanout fixup; ESP kernel/initfs overrides | 3ab7d0d87 |
| [3](003-boot-menu-continue-with-the-default-mode-after-3-s-without-input.patch) | Boot menu: continue with the default mode after 3 s without input | af398da60 |
| [4](004-append-redox-env-from-the-boot-partition-to-the-boot-environment.patch) | Append redox\env from the boot partition to the boot environment | 53a7433f3 |
| [5](005-a-b-system-slots-boot-the-slot-named-in-redox-slot.patch) | A/B system slots: boot the slot named in redox\slot | 2cefec5df |
| [6](006-pass-the-bootloader-s-stage-times-to-the-kernel-boot-times-ms.patch) | Pass the bootloader's stage times to the kernel (BOOT_TIMES_MS) | e25d9c4bd |
| [7](007-uefi-read-ahead-256-kib-for-consecutive-single-block-reads-boot-re.patch) | uefi: read ahead 256 KiB for consecutive single-block reads; boot read stats | 14fc56b41 |
| [8](008-use-the-read-only-redoxfs-open-path-in-bios-and-uefi.patch) | Use the read-only RedoxFS open path in BIOS and UEFI | 17bfbf5db |
| [9](009-fewer-console-lines-while-loading-1-2-s-of-the-pinebook-pro-boot.patch) | Fewer console lines while loading: ~1.2 s of the Pinebook Pro boot | f13955997 |
| [10](010-slot-record-before-boot.patch) | Require a recorded attempt before a trial boot (Codex) | e1f73ff63 |

### Review note for 10

Please review boot device selection when redox/slot is present.
An ESP write failure used to start the pending trial with its
original retry count. The loader now chooses the default and
keeps the uncharged trial out of automatic fallback. An exhausted
trial can still be chosen explicitly with the boot menu.

Host tests simulate a failed store and roll back after the last
attempt. The normal and live AArch64 UEFI targets built. In QEMU,
the normal EFI loader chose slot B on the second of two NVMe disks
and a one-time menu switch to A preserved the trial state. The
write failure case has yet to be tried on real UEFI firmware.

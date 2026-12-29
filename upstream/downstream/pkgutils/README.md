# pkgutils downstream review

[Downstream only](../README.md). Base `01c99cadb8a86fc1102dc45d77f66d30226f0357` of
[Redox pkgutils](https://gitlab.redox-os.org/redox-os/pkgutils).
[Replay manifest](series.json).

| Diff | Scope | Source commits |
| --- | --- | --- |
| [1](001-size-entry-dictionaries.patch) | Bound LZMA2 allocation per entry (Codex) | 3cf8d46f6 |

### Review note for 1

Each pkgar file is an independent LZMA2 stream with no preset
dictionary. The longest usable back-reference is bounded by the
amount of output so far. Clamp the declared unpacked size between
the decoder minimum and the previous 64 MiB limit before converting
to u32. An unknown size keeps the previous limit. This leaves the
wire format, signature, length and content checks unchanged.

Two decoder tests and the install/update/remove test passed. The
original and patched release builds unpacked the same signed AArch64
libxcb archive on the x86-64 build host. All 2,396 regular files,
50 link destinations, 11 directories and permission bits matched.
One tmpfs run took 33.39 s at 894,352 KiB peak RSS before and 0.10 s
at 11,588 KiB after. These measurements depend on host parallelism.
The AArch64 package manager built and listed all 21 installed packages
in the minimal image under QEMU. No physical-board timing is claimed.

Reproduce with [compare-pkgar.py](../../../scripts/compare-pkgar.py)
after preparing the desktop binary inputs. The benchmark builds the
two readers from the same snapshot and checks the output trees.

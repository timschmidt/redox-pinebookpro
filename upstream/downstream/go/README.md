# go downstream review

[Downstream only](../README.md). Original changes by Timothy Schmidt with Claude Opus 5.5.
Base `cb13d39c731cc7c793c8b23047547b67980115ee`. [Replay manifest](series.json).

| Diff | Scope | Source commits |
| --- | --- | --- |
| [1](001-redox-arm64-target-selection.patch) | redox arm64 target selection | d52f94b16 |
| [2](002-arm64-linker.patch) | arm64 linker | d52f94b16 |
| [3](003-vendored-x-sys-unix.patch) | vendored x/sys/unix | d52f94b16 |
| [4](004-vendored-x-sys-unix-zerrors.patch) | vendored x/sys/unix zerrors | d52f94b16 |
| [5](005-vendored-x-sys-unix-zsyscall.patch) | vendored x/sys/unix zsyscall | d52f94b16 |
| [6](006-vendored-x-sys-unix-ztypes.patch) | vendored x/sys/unix ztypes | d52f94b16 |
| [7](007-redox-arm64-target-selection-zosarch-go.patch) | redox arm64 target selection zosarch.go | d52f94b16 |
| [8](008-executable-lookup.patch) | executable lookup | d52f94b16 |
| [9](009-runtime-startup-tls-and-signals.patch) | runtime startup, TLS and signals | d52f94b16 |
| [10](010-syscall.patch) | syscall | d52f94b16 |
| [11](011-syscall-zerrors.patch) | syscall zerrors | d52f94b16 |
| [12](012-syscall-zsyscall.patch) | syscall zsyscall | d52f94b16 |
| [13](013-syscall-ztypes.patch) | syscall ztypes | d52f94b16 |
| [14](014-redox-entersyscall.patch) | redox-entersyscall | a7c00490d |

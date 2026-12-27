# strace-redox downstream review

[Downstream only](../README.md). Original changes by Timothy Schmidt with Claude Opus 5.5.
Base `empty tree`. [Replay manifest](series.json).

| Diff | Scope | Source commits |
| --- | --- | --- |
| [1](001-strace-for-the-kernel-s-trace-sessions-aarch64-and-others.patch) | strace for the kernel's trace sessions (aarch64 and others) | 700496010 |
| [2](002-upper-half-descriptors-as-n-error-messages-without-os-error-n.patch) | Upper-half descriptors as ^N; error messages without '(os error N)' | ef9752457 |
| [3](003-show-paths-of-openat-data-of-read-and-write-procmgr-mem-pid.patch) | Show paths of openat, data of read and write (procmgr mem/PID) | 7a08a7ba9 |
| [4](004-read-arguments-through-the-trace-handle-which-follows-exec.patch) | Read arguments through the trace handle, which follows exec | 90cb25c74 |

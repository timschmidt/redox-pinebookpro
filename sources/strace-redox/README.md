# strace for Redox

Prints the system calls of a program, or of a running process:

    strace [-o FILE] [-t] COMMAND [ARG...]
    strace [-o FILE] [-t] -p PID

It uses the kernel's trace sessions through procmgr's
`/scheme/proc/trace/PID` (a trace handle of the process's main thread):
writing PtraceFlags selects the stops and resumes a stopped thread, reading
returns PtraceEvents (syscall entry: number and first five arguments; exit:
number and result; thread exit).

Limits: only the main thread is traced, and argument memory (paths,
buffers) is not read. Run as root, the path a successful openat opened is
shown, from procmgr's `fds/PID/N`.

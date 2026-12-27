# gdbserver for Redox (aarch64)

    gdbserver [HOST]:PORT PROGRAM [ARG...]
    gdbserver --attach [HOST]:PORT PID

then, on another machine, `gdb PROGRAM` and `target remote BOARD:PORT`.

It debugs a process's main thread through procmgr's `/scheme/proc/trace/PID`
handles: `trace` (kernel trace session: stops and events; memory is mapped
from the thread's current address space through it), `regs/int`,
`regs/float` and `debug-regs`.

Breakpoints are hardware breakpoints (six on the RK3399's cores) and
watchpoints hardware watchpoints (four, up to 8 aligned bytes each): program
text is a shared mapping of the file, so the server never writes into it.
Stepping uses the CPU's single-step. Ctrl-C in gdb stops the program at its
next system call.

Limits: one thread; no shared library list (symbols of the main program
only); registers written: x0-x30, sp, pc and the condition flags.

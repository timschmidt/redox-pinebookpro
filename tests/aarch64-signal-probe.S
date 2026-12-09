/* Publish a request only after installing distinct x1..x8 sentinels. A helper
 * thread delivers SIGUSR1 while this loop runs without calls or syscalls.
 * Also check NZCV and a stack canary after the real libc signal trampoline.
 * x18 is the runtime's reserved platform register and is not tested here. */
.text
.global probe_signal_registers
.type probe_signal_registers, %function
probe_signal_registers:
    sub sp, sp, #16
    mov x9, #0x7654
    str x9, [sp]
    adrp x12, probe_request
    add x12, x12, :lo12:probe_request
    adrp x13, probe_delivered
    add x13, x13, :lo12:probe_delivered
    mrs x14, cntfrq_el0
    mrs x15, cntvct_el0
    add x14, x15, x14, lsl #2
    mov x1, #0x1234
    mov x2, #0xabcd
    mov x3, #0x2345
    mov x4, #0xbcde
    mov x5, #0x3456
    mov x6, #0xcdef
    mov x7, #0x4567
    mov x8, #0xdef0
    mov x16, #0xa0000000
    msr nzcv, x16
    stlr w0, [x12]
1:
    mrs x10, cntvct_el0
    sub x10, x10, x14
    tbz x10, #63, timeout
    ldar w10, [x13]
    sub w10, w10, w0
    cbnz w10, 1b
    mrs x11, nzcv
    cmp x11, x16
    b.ne bad_flags
    mov x11, #0x1234
    cmp x1, x11
    b.ne bad_register
    mov x11, #0xabcd
    cmp x2, x11
    b.ne bad_register
    mov x11, #0x2345
    cmp x3, x11
    b.ne bad_register
    mov x11, #0xbcde
    cmp x4, x11
    b.ne bad_register
    mov x11, #0x3456
    cmp x5, x11
    b.ne bad_register
    mov x11, #0xcdef
    cmp x6, x11
    b.ne bad_register
    mov x11, #0x4567
    cmp x7, x11
    b.ne bad_register
    mov x11, #0xdef0
    cmp x8, x11
    b.ne bad_register
    ldr x11, [sp]
    cmp x11, x9
    b.ne bad_stack
    mov w0, #0
    b done
bad_register:
    mov w0, #1
    b done
bad_flags:
    mov w0, #2
    b done
bad_stack:
    mov w0, #3
    b done
timeout:
    mov w0, #4
done:
    add sp, sp, #16
    ret
.size probe_signal_registers, .-probe_signal_registers

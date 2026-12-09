/* Run against the real Redox syscall/interrupt return path without libc.
 * BRK 0x600d means 1000 yields and an IRQ-preemptible NZCV loop passed.
 * BRK 0xbad0..4 identifies return value, scratch GPR, preserved GPR,
 * NZCV, or stack corruption. These deliberate traps are diagnostic only.
 */
.text
.global _start
_start:
    sub sp, sp, #32
    mov x20, #0x1234
    str x20, [sp]
    mov x21, #0x5678
    str x21, [sp, #8]
    mov x19, #1000
    mov x22, #0x9876
    mov x23, #0xabcd
    mov x30, #0x4321
yield_loop:
    mov x8, #158
    mov x0, #-1
    mov x1, #-1
    mov x2, #-1
    mov x3, #-1
    mov x4, #-1
    mov x9, #0x5432
    mov x10, #0x7654
    svc #0
    cbnz x0, bad_return
    cmn x1, #1
    b.ne bad_scratch
    cmn x2, #1
    b.ne bad_scratch
    cmn x3, #1
    b.ne bad_scratch
    cmn x4, #1
    b.ne bad_scratch
    cmp x8, #158
    b.ne bad_scratch
    mov x11, #0x5432
    cmp x9, x11
    b.ne bad_scratch
    mov x11, #0x7654
    cmp x10, x11
    b.ne bad_scratch
    mov x11, #0x1234
    cmp x20, x11
    b.ne bad_preserved
    mov x11, #0x5678
    cmp x21, x11
    b.ne bad_preserved
    mov x11, #0x9876
    cmp x22, x11
    b.ne bad_preserved
    mov x11, #0xabcd
    cmp x23, x11
    b.ne bad_preserved
    mov x11, #0x4321
    cmp x30, x11
    b.ne bad_preserved
    ldr x11, [sp]
    cmp x11, x20
    b.ne bad_stack
    ldr x11, [sp, #8]
    cmp x11, x21
    b.ne bad_stack
    sub x19, x19, #1
    cbnz x19, yield_loop

    // Preserve NZCV while timer interrupts and scheduling can occur.
    mov x20, #0xa0000000
    mrs x24, cntfrq_el0
    lsr x24, x24, #3
    mrs x25, cntvct_el0
    add x25, x25, x24
    msr nzcv, x20
flags_loop:
    mrs x26, cntvct_el0
    sub x27, x26, x25
    tbnz x27, #63, flags_loop
    mrs x21, nzcv
    cmp x21, x20
    b.ne bad_flags
    mov x0, #1000
    brk #0x600d
bad_return:
    brk #0xbad0
bad_scratch:
    brk #0xbad1
bad_preserved:
    brk #0xbad2
bad_flags:
    brk #0xbad3
bad_stack:
    brk #0xbad4

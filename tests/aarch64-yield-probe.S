/* Run against the real Redox syscall/interrupt return path without libc.
 * BRK 0x600d means 1000 yields and an IRQ-preemptible NZCV loop passed.
 * BRK 0xbad0..7 identifies return value, scratch GPR, preserved GPR,
 * NZCV, stack, SIMD, FPCR, or FPSR corruption. These traps are diagnostic only.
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
    // Give each half of each SIMD register its own value. This is a
    // syscall boundary, so even caller-saved registers must survive.
    .irp n,0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
        mov x12, #(0x100 + \n)
        mov v\n\().d[0], x12
        mov x12, #(0x200 + \n)
        mov v\n\().d[1], x12
    .endr
    mov x12, #0x400000
    msr fpcr, x12
    mov x12, #0x10
    msr fpsr, x12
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
    .irp n,0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
        mov x12, v\n\().d[0]
        cmp x12, #(0x100 + \n)
        b.ne bad_simd
        mov x12, v\n\().d[1]
        cmp x12, #(0x200 + \n)
        b.ne bad_simd
    .endr
    mrs x12, fpcr
    cmp x12, #0x400000
    b.ne bad_fpcr
    mrs x12, fpsr
    cmp x12, #0x10
    b.ne bad_fpsr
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
bad_simd:
    brk #0xbad5
bad_fpcr:
    brk #0xbad6
bad_fpsr:
    brk #0xbad7

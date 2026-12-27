#ifndef _SETJMP_H
#define _SETJMP_H

#ifdef __aarch64__
/* 22 registers, then for sigsetjmp: the return address (176), the saved
   signal mask (184) and x19 (192). */
typedef unsigned long long jmp_buf[25];
#endif

#ifdef __i386__
typedef unsigned long long jmp_buf[6];
#endif

#ifdef __x86_64__
typedef unsigned long long jmp_buf[16];
#endif

#ifdef __riscv
typedef unsigned long long jmp_buf[26];
#endif

typedef jmp_buf sigjmp_buf;

#ifdef __cplusplus
extern "C" {
#endif

int setjmp(jmp_buf buf);
void longjmp(jmp_buf buf, int value);
int sigsetjmp(jmp_buf buf, int savemask);
void siglongjmp(jmp_buf buf, int value);

/* XSI: like setjmp and longjmp, without the signal mask (which setjmp
   does not save here either). Lua's POSIX build uses them. */
int _setjmp(jmp_buf buf);
void _longjmp(jmp_buf buf, int value);

#ifdef __cplusplus
} // extern "C"
#endif

#endif /* _SETJMP_H */

// A SIGSEGV handler can change where the interrupted code resumes through
// uc_mcontext (as JITs and emulators do), and <ucontext.h> declares it.
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <ucontext.h>

#if defined(__aarch64__)
static volatile sig_atomic_t faults;

static void handler(int sig, siginfo_t *info, void *context) {
    (void)sig;
    (void)info;
    ucontext_t *uc = context;
    faults++;
    // Resume after the faulting 4-byte load.
    uc->uc_mcontext.pc += 4;
}

int main(void) {
    struct sigaction sa;
    memset(&sa, 0, sizeof(sa));
    sa.sa_sigaction = handler;
    sa.sa_flags = SA_SIGINFO;
    if (sigaction(SIGSEGV, &sa, NULL) != 0) {
        perror("sigaction");
        return EXIT_FAILURE;
    }

    volatile int *bad = (int *)8;
    int value = 42;
    __asm__ volatile("ldr %w0, [%1]" : "+r"(value) : "r"(bad) : "memory");

    if (faults != 1 || value != 42) {
        fprintf(stderr, "faults = %d, value = %d\n", (int)faults, value);
        return EXIT_FAILURE;
    }
    return EXIT_SUCCESS;
}
#else
int main(void) {
    // The register names in mcontext_t differ between architectures.
    return EXIT_SUCCESS;
}
#endif

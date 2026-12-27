// fork() preserves the callee-saved FP registers (d8-d15 on aarch64) and
// the rounding mode in the child as in the parent.
#include <fenv.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

#include "test_helpers.h"

#if defined(__aarch64__)
#define SET(r, v) __asm__ volatile("fmov " r ", %0" ::"r"(v))
#define GET(r, v) __asm__ volatile("fmov %0, " r : "=r"(v))
static int check(const char *who) {
    uint64_t v[8];
    GET("d8", v[0]); GET("d9", v[1]); GET("d10", v[2]); GET("d11", v[3]);
    GET("d12", v[4]); GET("d13", v[5]); GET("d14", v[6]); GET("d15", v[7]);
    int bad = 0;
    for (int i = 0; i < 8; i++) {
        if (v[i] != 0x1111111111111111ull * (uint64_t)(i + 1)) {
            printf("%s: d%d = %016llx\n", who, i + 8, (unsigned long long)v[i]);
            bad = 1;
        }
    }
    return bad;
}
#endif

int main(void) {
    int status = 0;
    if (fesetround(FE_DOWNWARD) != 0) {
        puts("fesetround failed");
        return 1;
    }
#if defined(__aarch64__)
    for (int round = 0; round < 50; round++) {
        SET("d8", 0x1111111111111111ull); SET("d9", 0x2222222222222222ull);
        SET("d10", 0x3333333333333333ull); SET("d11", 0x4444444444444444ull);
        SET("d12", 0x5555555555555555ull); SET("d13", 0x6666666666666666ull);
        SET("d14", 0x7777777777777777ull); SET("d15", 0x8888888888888888ull);
        pid_t pid = fork();
        if (pid == 0) {
            int bad = check("child");
            if (fegetround() != FE_DOWNWARD) {
                puts("child: rounding mode lost");
                bad = 1;
            }
            _exit(bad);
        }
        ERROR_IF(fork, pid, == -1);
        if (check("parent")) status = 1;
        int wst;
        pid_t w = waitpid(pid, &wst, 0);
        ERROR_IF(waitpid, w, == -1);
        if (!WIFEXITED(wst) || WEXITSTATUS(wst) != 0) status = 1;
    }
#endif
    puts(status ? "FAIL" : "PASS");
    return status;
}

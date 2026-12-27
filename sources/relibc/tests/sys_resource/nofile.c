// RLIMIT_NOFILE is finite, and getdtablesize() and sysconf(_SC_OPEN_MAX)
// report its soft limit: programs close every possible descriptor up to it.
#include <stdio.h>
#include <stdlib.h>
#include <sys/resource.h>
#include <unistd.h>

int main(void) {
    struct rlimit lim;
    if (getrlimit(RLIMIT_NOFILE, &lim) != 0) {
        perror("getrlimit");
        return EXIT_FAILURE;
    }
    int fails = 0;
    if (lim.rlim_cur == RLIM_INFINITY) {
        puts("soft RLIMIT_NOFILE is unlimited");
        fails++;
    }
    if (lim.rlim_cur > lim.rlim_max) {
        puts("soft RLIMIT_NOFILE above the hard limit");
        fails++;
    }
    if ((rlim_t)getdtablesize() != lim.rlim_cur) {
        printf("getdtablesize %d, soft limit %llu\n", getdtablesize(), (unsigned long long)lim.rlim_cur);
        fails++;
    }
    if ((rlim_t)sysconf(_SC_OPEN_MAX) != lim.rlim_cur) {
        printf("_SC_OPEN_MAX %ld, soft limit %llu\n", sysconf(_SC_OPEN_MAX), (unsigned long long)lim.rlim_cur);
        fails++;
    }
    // Lowering the soft limit is seen by both.
    struct rlimit lower = { 64, lim.rlim_max };
    if (setrlimit(RLIMIT_NOFILE, &lower) != 0) {
        perror("setrlimit");
        fails++;
    } else if (getdtablesize() != 64 || sysconf(_SC_OPEN_MAX) != 64) {
        printf("after setrlimit 64: getdtablesize %d, _SC_OPEN_MAX %ld\n", getdtablesize(), sysconf(_SC_OPEN_MAX));
        fails++;
    }
    if (fails) {
        return EXIT_FAILURE;
    }
    puts("ok");
    return EXIT_SUCCESS;
}

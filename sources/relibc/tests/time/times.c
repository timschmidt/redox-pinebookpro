#include <stdio.h>
#include <sys/times.h>
#include <time.h>
#include <unistd.h>

#include "test_helpers.h"

int main(void) {
    struct tms start, end;
    long hz = sysconf(_SC_CLK_TCK);
    ERROR_IF(sysconf, hz, <= 0);

    clock_t real_start = times(&start);
    ERROR_IF(times, real_start, == (clock_t)-1);

    // Burn about half a second of CPU time.
    clock_t cpu_start = clock();
    volatile unsigned long spin = 0;
    while (clock() - cpu_start < CLOCKS_PER_SEC / 2) {
        spin++;
    }

    clock_t real_end = times(&end);
    ERROR_IF(times, real_end, == (clock_t)-1);

    clock_t cpu = (end.tms_utime + end.tms_stime) - (start.tms_utime + start.tms_stime);
    clock_t real = real_end - real_start;
    printf("hz: %ld, cpu: %ld ticks, real: %ld ticks\n", hz, (long)cpu, (long)real);

    // At least 0.4 s of CPU time, and wall time is at least the CPU time.
    if (cpu < hz * 4 / 10 || real < cpu - hz / 10) {
        fprintf(stderr, "unexpected tick counts\n");
        return 1;
    }

    // A null buffer is allowed by Linux and the BSDs.
    ERROR_IF(times, times(NULL), == (clock_t)-1);
    return 0;
}

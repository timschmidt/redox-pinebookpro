#include <errno.h>
#include <sched.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "test_helpers.h"

int main(void) {
    // POSIX requires at least 32 priorities for the real-time policies.
    int fifo_min = sched_get_priority_min(SCHED_FIFO);
    int fifo_max = sched_get_priority_max(SCHED_FIFO);
    int rr_min = sched_get_priority_min(SCHED_RR);
    int rr_max = sched_get_priority_max(SCHED_RR);
    printf("fifo range ok: %d\n", fifo_min >= 0 && fifo_max - fifo_min >= 31);
    printf("rr range ok: %d\n", rr_min >= 0 && rr_max - rr_min >= 31);
    printf("other: %d..%d\n", sched_get_priority_min(SCHED_OTHER),
           sched_get_priority_max(SCHED_OTHER));

    errno = 0;
    int ret = sched_get_priority_max(12345);
    printf("bad policy: %d %s\n", ret, strerror(errno));

    printf("policy is SCHED_OTHER: %d\n", sched_getscheduler(0) == SCHED_OTHER);

    struct sched_param param = {.sched_priority = 42};
    ret = sched_getparam(0, &param);
    printf("getparam: %d priority %d\n", ret, param.sched_priority);

    param.sched_priority = 0;
    ret = sched_setscheduler(0, SCHED_OTHER, &param);
    printf("set SCHED_OTHER returns old policy: %d\n", ret == SCHED_OTHER);

    ret = sched_setparam(0, &param);
    printf("setparam 0: %d\n", ret);

    errno = 0;
    param.sched_priority = 5;
    ret = sched_setparam(0, &param);
    printf("setparam 5: %d %s\n", ret, strerror(errno));

    errno = 0;
    param.sched_priority = 1000;
    ret = sched_setscheduler(0, SCHED_FIFO, &param);
    printf("fifo 1000: %d %s\n", ret, strerror(errno));

    return EXIT_SUCCESS;
}

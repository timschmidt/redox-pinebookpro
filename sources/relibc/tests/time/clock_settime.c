#define _DEFAULT_SOURCE
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/time.h>
#include <time.h>

int main(void) {
    struct timespec now;
    clock_gettime(CLOCK_REALTIME, &now);

    // The monotonic clock can't be set.
    errno = 0;
    int ret = clock_settime(CLOCK_MONOTONIC, &now);
    printf("monotonic: %d %s\n", ret, strerror(errno));

    // Out of range nanoseconds.
    struct timespec bad = {.tv_sec = now.tv_sec, .tv_nsec = 1000000000};
    errno = 0;
    ret = clock_settime(CLOCK_REALTIME, &bad);
    printf("bad nsec: %d %s\n", ret, strerror(errno));

    // Set the clock to (about) its current value: works for root, EPERM
    // for others. Either way the clock must still be right afterwards.
    clock_gettime(CLOCK_REALTIME, &now);
    errno = 0;
    ret = clock_settime(CLOCK_REALTIME, &now);
    int set_ok = ret == 0 || (ret == -1 && errno == EPERM);
    struct timespec after;
    clock_gettime(CLOCK_REALTIME, &after);
    long long drift = (long long)(after.tv_sec - now.tv_sec);
    printf("realtime: %s, drift ok: %d\n", set_ok ? "ok" : strerror(errno), drift >= 0 && drift <= 1);

    struct timeval tv;
    gettimeofday(&tv, NULL);
    errno = 0;
    ret = settimeofday(&tv, NULL);
    printf("settimeofday: %s\n", (ret == 0 || errno == EPERM) ? "ok" : strerror(errno));


    return EXIT_SUCCESS;
}

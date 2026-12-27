// pthread_attr_setstacksize accepts PTHREAD_STACK_MIN and the sizes that
// programs commonly ask for (Firefox's WebRender asks Rust std for 40 KiB),
// refuses less than PTHREAD_STACK_MIN, and a thread runs on such a stack.
#include <errno.h>
#include <limits.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static void *routine(void *arg) {
    // Use a few KiB of the stack.
    volatile char buf[8192];
    memset((char *)buf, 1, sizeof buf);
    *(int *)arg = buf[100] + buf[8000];
    return NULL;
}

int main(void) {
    static const size_t sizes[] = { PTHREAD_STACK_MIN, 40 * 1024, 64 * 1024, 1024 * 1024 };
    int fails = 0;

    pthread_attr_t attr;
    pthread_attr_init(&attr);
    if (pthread_attr_setstacksize(&attr, PTHREAD_STACK_MIN - 1) != EINVAL) {
        printf("PTHREAD_STACK_MIN - 1 was accepted\n");
        fails++;
    }

    for (size_t i = 0; i < sizeof sizes / sizeof sizes[0]; i++) {
        int status = pthread_attr_setstacksize(&attr, sizes[i]);
        if (status != 0) {
            printf("pthread_attr_setstacksize(%zu): %s\n", sizes[i], strerror(status));
            fails++;
            continue;
        }
        size_t got = 0;
        pthread_attr_getstacksize(&attr, &got);
        if (got != sizes[i]) {
            printf("pthread_attr_getstacksize: %zu, want %zu\n", got, sizes[i]);
            fails++;
        }
        pthread_t t;
        int result = 0;
        status = pthread_create(&t, &attr, routine, &result);
        if (status != 0) {
            printf("pthread_create with %zu: %s\n", sizes[i], strerror(status));
            fails++;
            continue;
        }
        pthread_join(t, NULL);
        if (result != 2) {
            printf("thread with %zu: result %d\n", sizes[i], result);
            fails++;
        }
    }
    pthread_attr_destroy(&attr);

    if (fails) {
        return EXIT_FAILURE;
    }
    puts("ok");
    return EXIT_SUCCESS;
}

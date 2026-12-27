// Thread-local data of a dlopen()ed library, read first from threads
// created after dlopen() (whose DTV is still empty), then from a thread
// created before dlopen(), and then from main.
#include <dlfcn.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>

static int (*tls_get)(void);
static void (*tls_set)(int);

static int ready[2], go[2];

// Started before dlopen(): waits until main has loaded the library.
static void *early_thread_main(void *arg) {
    (void)arg;
    char c;
    if (write(ready[1], "r", 1) != 1) {
        return NULL;
    }
    if (read(go[0], &c, 1) != 1) {
        return NULL;
    }
    int first = tls_get();
    tls_set(6);
    printf("early thread: first %d, after set %d\n", first, tls_get());
    return NULL;
}

static void *thread_main(void *arg) {
    (void)arg;
    int first = tls_get();
    tls_set(5);
    printf("thread: first %d, after set %d\n", first, tls_get());
    return NULL;
}

int main(void) {
    pthread_t early;
    char c;
    if (pipe(ready) != 0 || pipe(go) != 0 ||
        pthread_create(&early, NULL, early_thread_main, NULL) != 0) {
        printf("setup failed\n");
        return EXIT_FAILURE;
    }
    if (read(ready[0], &c, 1) != 1) {
        printf("setup failed\n");
        return EXIT_FAILURE;
    }

    void *handle = dlopen("libtlsthread.so", RTLD_NOW | RTLD_LOCAL);
    if (!handle) {
        printf("dlopen(libtlsthread.so): %s\n", dlerror());
        return EXIT_FAILURE;
    }
    // POSIX allows this conversion; ISO C (-pedantic) does not, hence the cast through void **.
    *(void **)&tls_get = dlsym(handle, "tls_get");
    *(void **)&tls_set = dlsym(handle, "tls_set");
    if (!tls_get || !tls_set) {
        printf("dlsym failed\n");
        return EXIT_FAILURE;
    }

    // The new thread touches the library's TLS before main does.
    for (int i = 0; i < 2; i++) {
        pthread_t t;
        if (pthread_create(&t, NULL, thread_main, NULL) != 0) {
            printf("pthread_create failed\n");
            return EXIT_FAILURE;
        }
        pthread_join(t, NULL);
    }

    if (write(go[1], "g", 1) != 1) {
        printf("write failed\n");
        return EXIT_FAILURE;
    }
    pthread_join(early, NULL);

    printf("main: %d\n", tls_get());
    tls_set(9);
    printf("main: after set %d\n", tls_get());
    return EXIT_SUCCESS;
}

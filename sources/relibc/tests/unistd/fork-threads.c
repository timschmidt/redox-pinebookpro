/* fork() while other threads malloc/free and open/close: the child must
 * be able to malloc and close. Hung children are reported and killed. */
#include <fcntl.h>
#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static volatile int stop;

static void *heap_worker(void *arg) {
    (void)arg;
    while (!stop) {
        void *p[16];
        for (int i = 0; i < 16; i++) { p[i] = malloc(16 + i * 97); memset(p[i], i, 16); }
        for (int i = 0; i < 16; i++) free(p[i]);
    }
    return NULL;
}

static void *fd_worker(void *arg) {
    (void)arg;
    while (!stop) {
        int fd = open("/dev/null", O_RDONLY);
        if (fd >= 0) { int d = dup(fd); if (d >= 0) close(d); close(fd); }
    }
    return NULL;
}

int main(int argc, char **argv) {
    int n = argc > 1 ? atoi(argv[1]) : 100;
    pthread_t t[4];
    pthread_create(&t[0], NULL, heap_worker, NULL);
    pthread_create(&t[1], NULL, heap_worker, NULL);
    pthread_create(&t[2], NULL, fd_worker, NULL);
    pthread_create(&t[3], NULL, fd_worker, NULL);
    int hung = 0, bad = 0;
    for (int i = 0; i < n; i++) {
        pid_t p = fork();
        if (p == 0) {
            char *s = malloc(4096);
            if (!s) _exit(3);
            snprintf(s, 4096, "child %d", i);
            int fd = open("/dev/null", O_WRONLY);
            if (fd < 0) _exit(4);
            if (close(fd) != 0) _exit(5);
            free(s);
            _exit(0);
        }
        if (p < 0) { perror("fork"); bad++; continue; }
        int st = 0, done = 0;
        for (int w = 0; w < 500; w++) {          /* 5 s */
            pid_t r = waitpid(p, &st, WNOHANG);
            if (r == p) { done = 1; break; }
            struct timespec ts = {0, 10000000};
            nanosleep(&ts, NULL);
        }
        if (!done) {
            printf("child %d (pid %d) hung\n", i, (int)p);
            hung++;
            if (p > 0) { kill(p, SIGKILL); waitpid(p, &st, 0); }
        } else if (!WIFEXITED(st) || WEXITSTATUS(st) != 0) {
            printf("child %d status %#x\n", i, st);
            bad++;
        }
    }
    stop = 1;
    for (int i = 0; i < 4; i++) pthread_join(t[i], NULL);
    printf("%s fork-under-malloc %d forks hung=%d bad=%d\n",
           hung || bad ? "FAIL" : "PASS", n, hung, bad);
    return hung || bad;
}

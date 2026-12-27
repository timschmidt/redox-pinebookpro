/* fork() from a thread other than the one that registered the atfork
 * handlers, while other threads hold the C library's locks the child needs
 * before exec:
 * - pthread_atfork() handlers registered by another thread must run;
 * - the epoll level-trigger table (first used by another thread, kept busy
 *   by epoll_wait() on an always-ready level-triggered fd and epoll_ctl()):
 *   the child's dup2() and close() take its lock (Go's forked children);
 * - the working directory (another thread opens relative paths): the
 *   child's chdir();
 * - signals delivered to other threads (sigaction table): the child's
 *   sigaction();
 * - stdout locked by another thread: the child's fflush();
 * - threads starting and ending (thread table) and localtime() on another
 *   thread (time zone): the child's localtime() and exit().
 * Hung children are reported and killed. */
#include <fcntl.h>
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/epoll.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static volatile int stop;
static volatile int prepared, in_parent, in_child;
static int pipefd[2];
static int epfd;
static pthread_t signalled;

static void prepare(void) { prepared++; }
static void parent(void) { in_parent++; }
static void child(void) { in_child++; }

static void *register_worker(void *arg) {
    (void)arg;
    pthread_atfork(prepare, parent, child);
    return NULL;
}

static void *epoll_worker(void *arg) {
    (void)arg;
    struct epoll_event ev = {.events = EPOLLOUT};
    ev.data.fd = pipefd[1];
    /* The first epoll_ctl() of the process: on this thread. */
    if (epoll_ctl(epfd, EPOLL_CTL_ADD, pipefd[1], &ev) != 0) {
        perror("epoll_ctl");
        exit(2);
    }
    while (!stop) {
        struct epoll_event out[4];
        epoll_wait(epfd, out, 4, 0);
        epoll_ctl(epfd, EPOLL_CTL_MOD, pipefd[1], &ev);
    }
    return NULL;
}

static void *open_worker(void *arg) {
    (void)arg;
    while (!stop) {
        int fd = open(".", O_RDONLY);
        if (fd >= 0) close(fd);
    }
    return NULL;
}

static void on_usr1(int sig) { (void)sig; }

static void *stdout_worker(void *arg) {
    (void)arg;
    while (!stop) {
        flockfile(stdout);
        sched_yield();
        funlockfile(stdout);
    }
    return NULL;
}

static void *nothing(void *arg) { return arg; }

static void *thread_worker(void *arg) {
    (void)arg;
    while (!stop) {
        pthread_t t;
        if (pthread_create(&t, NULL, nothing, NULL) == 0) pthread_join(t, NULL);
        time_t now = time(NULL);
        struct tm tm;
        localtime_r(&now, &tm);
    }
    return NULL;
}

static void *signalled_worker(void *arg) {
    (void)arg;
    while (!stop) {
        struct timespec ts = {0, 100000};
        nanosleep(&ts, NULL);
    }
    return NULL;
}

static void *signal_worker(void *arg) {
    (void)arg;
    while (!stop) {
        pthread_kill(signalled, SIGUSR1);
        sched_yield();
    }
    return NULL;
}

int main(int argc, char **argv) {
    int n = argc > 1 ? atoi(argv[1]) : 100;
    if (pipe(pipefd) != 0) { perror("pipe"); return 1; }
    epfd = epoll_create1(EPOLL_CLOEXEC);
    if (epfd < 0) { perror("epoll_create1"); return 1; }
    struct sigaction sa = {0};
    sa.sa_handler = on_usr1;
    sigaction(SIGUSR1, &sa, NULL);

    pthread_t reg;
    pthread_create(&reg, NULL, register_worker, NULL);
    pthread_join(reg, NULL);

    pthread_t t[6];
    pthread_create(&t[0], NULL, epoll_worker, NULL);
    pthread_create(&t[1], NULL, open_worker, NULL);
    pthread_create(&signalled, NULL, signalled_worker, NULL);
    t[2] = signalled;
    pthread_create(&t[3], NULL, signal_worker, NULL);
    pthread_create(&t[4], NULL, stdout_worker, NULL);
    pthread_create(&t[5], NULL, thread_worker, NULL);

    int hung = 0, bad = 0;
    for (int i = 0; i < n; i++) {
        int before = prepared;
        pid_t p = fork();
        if (p == 0) {
            if (in_child != 1) _exit(3);
            if (dup2(pipefd[0], 10) != 10) _exit(4);
            if (close(10) != 0) _exit(5);
            if (chdir("/") != 0) _exit(6);
            struct sigaction dfl = {0};
            dfl.sa_handler = SIG_DFL;
            if (sigaction(SIGUSR1, &dfl, NULL) != 0) _exit(7);
            if (fflush(stdout) != 0) _exit(8);
            time_t now = time(NULL);
            struct tm tm;
            if (!localtime_r(&now, &tm)) _exit(9);
            exit(0);
        }
        if (p < 0) { perror("fork"); bad++; continue; }
        if (prepared != before + 1 || in_parent != i + 1) {
            printf("fork %d: prepare or parent handler did not run\n", i);
            bad++;
        }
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
            kill(p, SIGKILL);
            waitpid(p, &st, 0);
        } else if (!WIFEXITED(st) || WEXITSTATUS(st) != 0) {
            printf("child %d status %#x\n", i, st);
            bad++;
        }
    }
    stop = 1;
    for (int i = 0; i < 6; i++) pthread_join(t[i], NULL);
    printf("%s fork-atfork-threads %d forks hung=%d bad=%d\n",
           hung || bad ? "FAIL" : "PASS", n, hung, bad);
    return hung || bad;
}

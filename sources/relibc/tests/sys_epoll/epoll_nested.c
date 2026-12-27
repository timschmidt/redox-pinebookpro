// An epoll instance registered in another one (wayland-server's poll fd in
// a compositor's event loop, for example) is readable while one of its
// files is ready: also after a wait on the inner instance has taken that
// file's event, as long as the file is still ready (level-triggered).

#include <stdio.h>
#include <stdlib.h>
#include <sys/epoll.h>
#include <sys/socket.h>
#include <unistd.h>

#include "../test_helpers.h"

static int fails;

static void check(const char *what, int got, int want) {
    if (got != want) {
        printf("%s: got %d, want %d\n", what, got, want);
        fails++;
    }
}

int main(void) {
    int sv[2];
    int status = socketpair(AF_UNIX, SOCK_STREAM, 0, sv);
    ERROR_IF(socketpair, status, == -1);

    int inner = epoll_create1(EPOLL_CLOEXEC);
    ERROR_IF(epoll_create1, inner, == -1);
    int outer = epoll_create1(EPOLL_CLOEXEC);
    ERROR_IF(epoll_create1, outer, == -1);

    struct epoll_event ev = { .events = EPOLLIN, .data.u64 = 1 };
    status = epoll_ctl(inner, EPOLL_CTL_ADD, sv[0], &ev);
    ERROR_IF(epoll_ctl, status, == -1);
    ev.data.u64 = 2;
    status = epoll_ctl(outer, EPOLL_CTL_ADD, inner, &ev);
    ERROR_IF(epoll_ctl, status, == -1);

    struct epoll_event out[4];
    check("outer, nothing ready", epoll_wait(outer, out, 4, 100), 0);

    status = write(sv[1], "x", 1);
    ERROR_IF(write, status, != 1);
    int n = epoll_wait(outer, out, 4, 2000);
    check("outer, data written", n, 1);
    check("outer reports the inner instance", n == 1 ? (int)out[0].data.u64 : -1, 2);
    n = epoll_wait(inner, out, 4, 0);
    check("inner reports the socket", n == 1 ? (int)out[0].data.u64 : -1, 1);

    // The data is still unread: both instances are still ready.
    check("outer, data still unread", epoll_wait(outer, out, 4, 100), 1);
    check("inner, data still unread", epoll_wait(inner, out, 4, 0), 1);
    check("outer, data still unread (again)", epoll_wait(outer, out, 4, 100), 1);

    char c;
    status = read(sv[0], &c, 1);
    ERROR_IF(read, status, != 1);
    epoll_wait(inner, out, 4, 0);
    check("outer, data read", epoll_wait(outer, out, 4, 100), 0);

    // Adding an inner instance whose file is ready (and whose event a wait
    // has already taken) to a new outer instance.
    status = write(sv[1], "y", 1);
    ERROR_IF(write, status, != 1);
    check("inner, new data", epoll_wait(inner, out, 4, 1000), 1);
    int outer2 = epoll_create1(EPOLL_CLOEXEC);
    ERROR_IF(epoll_create1, outer2, == -1);
    ev.data.u64 = 3;
    status = epoll_ctl(outer2, EPOLL_CTL_ADD, inner, &ev);
    ERROR_IF(epoll_ctl, status, == -1);
    check("new outer, inner already ready", epoll_wait(outer2, out, 4, 1000), 1);

    if (fails) {
        printf("%d failures\n", fails);
        return EXIT_FAILURE;
    }
    puts("ok");
    return EXIT_SUCCESS;
}

// recvmsg on a Unix stream client that the server has not accepted yet:
// non-blocking -> EAGAIN, blocking -> waits until the server accepts and
// writes (Linux behaviour; udsd answered ENOTCONN, breaking Wayland clients).
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <unistd.h>

static int do_recvmsg(int fd, char *buf, size_t n, int flags) {
    struct iovec iov = { buf, n };
    struct msghdr m; memset(&m, 0, sizeof m);
    m.msg_iov = &iov; m.msg_iovlen = 1;
    return (int)recvmsg(fd, &m, flags);
}

int main(void) {
    const char *path = "unix_recvmsg_preaccept.sock";
    unlink(path);
    struct sockaddr_un a; memset(&a, 0, sizeof a);
    a.sun_family = AF_UNIX; strcpy(a.sun_path, path);
    int srv = socket(AF_UNIX, SOCK_STREAM, 0);
    if (srv < 0 || bind(srv, (void *)&a, sizeof a) || listen(srv, 4)) { perror("server"); return 1; }
    int fails = 0;

    int c = socket(AF_UNIX, SOCK_STREAM, 0);
    if (connect(c, (void *)&a, sizeof a)) { perror("connect"); return 1; }
    char buf[16];
    int r = do_recvmsg(c, buf, sizeof buf, MSG_DONTWAIT);
    if (r == -1 && (errno == EAGAIN || errno == EWOULDBLOCK)) printf("nonblocking pre-accept recvmsg: EAGAIN ok\n");
    else { printf("FAIL nonblocking pre-accept recvmsg: r=%d errno=%d (%s)\n", r, errno, strerror(errno)); fails++; }

    // Early write from the client is delivered to the server after accept.
    if (write(c, "early", 5) != 5) { perror("client write"); fails++; }

    pid_t p = fork();
    if (p == 0) {
        sleep(1);
        int s = accept(srv, NULL, NULL);
        char b[8] = {0};
        int n = read(s, b, 5);
        if (n != 5 || memcmp(b, "early", 5)) { printf("FAIL server got %d '%s'\n", n, b); _exit(2); }
        write(s, "hello", 5);
        close(s);
        _exit(0);
    }
    if (p < 0) { perror("fork"); return 1; }
    r = do_recvmsg(c, buf, sizeof buf, 0);
    if (r == 5 && !memcmp(buf, "hello", 5)) printf("blocking pre-accept recvmsg: waited and got 'hello' ok\n");
    else { printf("FAIL blocking pre-accept recvmsg: r=%d errno=%d (%s)\n", r, errno, strerror(errno)); fails++; }
    int st = 0;
    if (p > 0) waitpid(p, &st, 0);
    if (!WIFEXITED(st) || WEXITSTATUS(st)) { printf("FAIL server child status %d\n", st); fails++; }
    unlink(path);
    printf(fails ? "FAIL (%d)\n" : "PASS\n", fails);
    return fails ? 1 : 0;
}

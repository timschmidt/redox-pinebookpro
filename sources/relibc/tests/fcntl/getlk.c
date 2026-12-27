// F_GETLK reports the lock that blocks the request: its type, range and
// process, or F_UNLCK when nothing would. The locks are held by a child.
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

static int fails;

static void query(int fd, short type, off_t start, off_t len,
                  short want_type, off_t want_start, off_t want_len, pid_t want_pid) {
    struct flock fl = { .l_type = type, .l_whence = SEEK_SET, .l_start = start, .l_len = len };
    if (fcntl(fd, F_GETLK, &fl) == -1) {
        perror("F_GETLK");
        fails++;
        return;
    }
    int ok = fl.l_type == want_type;
    if (ok && want_type != F_UNLCK) {
        ok = fl.l_start == want_start && fl.l_len == want_len && fl.l_pid == want_pid
            && fl.l_whence == SEEK_SET;
    }
    if (!ok) {
        printf("query type %d [%lld, +%lld): got type %d [%lld, +%lld) pid %d, want type %d [%lld, +%lld) pid %d\n",
               type, (long long)start, (long long)len, fl.l_type, (long long)fl.l_start,
               (long long)fl.l_len, (int)fl.l_pid, want_type, (long long)want_start,
               (long long)want_len, (int)want_pid);
        fails++;
    }
}

int main(void) {
    char path[] = "/tmp/getlk.XXXXXX";
    int fd = mkstemp(path);
    if (fd == -1) {
        perror("mkstemp");
        return EXIT_FAILURE;
    }
    int ready[2], done[2];
    if (pipe(ready) || pipe(done)) {
        perror("pipe");
        return EXIT_FAILURE;
    }

    pid_t child = fork();
    if (child == 0) {
        int cfd = open(path, O_RDWR);
        struct flock rd = { .l_type = F_RDLCK, .l_whence = SEEK_SET, .l_start = 100, .l_len = 10 };
        struct flock wr = { .l_type = F_WRLCK, .l_whence = SEEK_SET, .l_start = 200, .l_len = 1 };
        struct flock eof = { .l_type = F_WRLCK, .l_whence = SEEK_SET, .l_start = 1000, .l_len = 0 };
        if (fcntl(cfd, F_SETLK, &rd) || fcntl(cfd, F_SETLK, &wr) || fcntl(cfd, F_SETLK, &eof)) {
            perror("child F_SETLK");
            _exit(1);
        }
        char c = 'x';
        if (write(ready[1], &c, 1) != 1 || read(done[0], &c, 1) != 1) {
            _exit(1);
        }
        _exit(0);
    }
    if (child < 0) {
        perror("fork");
        return EXIT_FAILURE;
    }
    char c;
    if (read(ready[0], &c, 1) != 1) {
        puts("child failed");
        return EXIT_FAILURE;
    }

    // A read lock is blocked only by a write lock.
    query(fd, F_RDLCK, 100, 10, F_UNLCK, 0, 0, 0);
    query(fd, F_WRLCK, 105, 1, F_RDLCK, 100, 10, child);
    query(fd, F_RDLCK, 200, 1, F_WRLCK, 200, 1, child);
    // Ranges next to a lock are free.
    query(fd, F_WRLCK, 110, 90, F_UNLCK, 0, 0, 0);
    query(fd, F_WRLCK, 201, 799, F_UNLCK, 0, 0, 0);
    // A lock to the end of the file has length 0.
    query(fd, F_RDLCK, 5000, 1, F_WRLCK, 1000, 0, child);
    // A whole-file query finds the first blocking lock.
    query(fd, F_WRLCK, 0, 0, F_RDLCK, 100, 10, child);

    // The caller's own locks never block it.
    struct flock own = { .l_type = F_WRLCK, .l_whence = SEEK_SET, .l_start = 50, .l_len = 10 };
    if (fcntl(fd, F_SETLK, &own)) {
        perror("F_SETLK");
        fails++;
    }
    query(fd, F_WRLCK, 50, 10, F_UNLCK, 0, 0, 0);
    query(fd, F_WRLCK, 0, 0, F_RDLCK, 100, 10, child);

    if (write(done[1], &c, 1) != 1) {
        fails++;
    }
    waitpid(child, NULL, 0);
    unlink(path);
    if (fails) {
        return EXIT_FAILURE;
    }
    puts("ok");
    return EXIT_SUCCESS;
}

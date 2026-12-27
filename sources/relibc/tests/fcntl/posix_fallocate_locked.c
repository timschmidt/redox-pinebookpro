// posix_fallocate on a file the process holds record locks on (as SQLite
// does when it extends a database) returns, and leaves no lock behind.
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/file.h>
#include <sys/stat.h>
#include <unistd.h>

static int setlk(int fd, short type, off_t start, off_t len) {
    struct flock fl = { .l_type = type, .l_whence = SEEK_SET, .l_start = start, .l_len = len };
    return fcntl(fd, F_SETLK, &fl);
}

int main(void) {
    char path[] = "/tmp/pfalloclock.XXXXXX";
    int fd = mkstemp(path);
    if (fd == -1) {
        perror("mkstemp");
        return EXIT_FAILURE;
    }
    int status = EXIT_FAILURE;

    // SQLite's SHARED and RESERVED locks.
    if (setlk(fd, F_RDLCK, 0x40000002, 510) || setlk(fd, F_WRLCK, 0x40000001, 1)) {
        perror("F_SETLK");
        goto out;
    }

    // It waited for good: let SIGALRM end the test instead.
    alarm(10);
    int r = posix_fallocate(fd, 0, 65536);
    alarm(0);
    if (r != 0) {
        printf("posix_fallocate: %s\n", strerror(r));
        goto out;
    }
    struct stat st;
    if (fstat(fd, &st) || st.st_size != 65536) {
        printf("size %lld, want 65536\n", (long long)st.st_size);
        goto out;
    }

    // With the record locks gone, nothing may hold the file.
    if (setlk(fd, F_UNLCK, 0, 0)) {
        perror("F_UNLCK");
        goto out;
    }
    int fd2 = open(path, O_RDWR);
    if (flock(fd2, LOCK_EX | LOCK_NB)) {
        printf("flock after posix_fallocate: %s\n", strerror(errno));
        close(fd2);
        goto out;
    }
    close(fd2);

    puts("ok");
    status = EXIT_SUCCESS;
out:
    close(fd);
    unlink(path);
    return status;
}

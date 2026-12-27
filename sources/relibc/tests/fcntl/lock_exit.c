// A process's record locks end with it, also after other calls on the locked
// file descriptor (fstat, F_GETLK and unlocking part of a lock all made the
// lock outlive the process).
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

static int lock_then(const char *path, int how) {
    pid_t child = fork();
    if (child < 0) {
        perror("fork");
        return -1;
    }
    if (child == 0) {
        int fd = open(path, O_RDWR);
        struct flock fl = { .l_type = F_WRLCK, .l_whence = SEEK_SET, .l_start = 0, .l_len = 100 };
        if (fd == -1 || fcntl(fd, F_SETLK, &fl)) {
            perror("child lock");
            _exit(1);
        }
        struct stat st;
        struct flock q = { .l_type = F_WRLCK, .l_whence = SEEK_SET, .l_start = 0, .l_len = 0 };
        struct flock part = { .l_type = F_UNLCK, .l_whence = SEEK_SET, .l_start = 0, .l_len = 10 };
        switch (how) {
            case 1: fstat(fd, &st); break;
            case 2: fcntl(fd, F_GETLK, &q); break;
            case 3: fcntl(fd, F_SETLK, &part); break;
        }
        _exit(0);
    }
    int status;
    if (waitpid(child, &status, 0) != child || !WIFEXITED(status) || WEXITSTATUS(status)) {
        printf("child %d failed\n", how);
        return -1;
    }
    return 0;
}

int main(void) {
    char path[] = "/tmp/lock_exit.XXXXXX";
    int fd = mkstemp(path);
    if (fd == -1) {
        perror("mkstemp");
        return EXIT_FAILURE;
    }
    int fails = 0;
    for (int how = 0; how <= 3; how++) {
        if (lock_then(path, how)) {
            fails++;
            continue;
        }
        struct flock fl = { .l_type = F_WRLCK, .l_whence = SEEK_SET, .l_start = 0, .l_len = 0 };
        if (fcntl(fd, F_SETLK, &fl)) {
            printf("after child %d exited: lock still held\n", how);
            fails++;
        }
        fl.l_type = F_UNLCK;
        fcntl(fd, F_SETLK, &fl);
    }
    unlink(path);
    if (fails) {
        return EXIT_FAILURE;
    }
    puts("ok");
    return EXIT_SUCCESS;
}

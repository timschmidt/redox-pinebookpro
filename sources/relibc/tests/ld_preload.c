// LD_PRELOAD: the program runs itself again with libpreload_getuid.so
// preloaded, whose getuid() takes precedence over libc's.
#define _GNU_SOURCE
#include <libgen.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

int main(int argc, char **argv) {
    (void)argc;
    if (getenv("LD_PRELOAD") == NULL) {
        char dir[4096];
        char lib[4096 + 32];
        strncpy(dir, argv[0], sizeof dir - 1);
        dir[sizeof dir - 1] = 0;
        snprintf(lib, sizeof lib, "%s/libpreload_getuid.so", dirname(dir));
        if (setenv("LD_PRELOAD", lib, 1) != 0) {
            perror("setenv");
            return EXIT_FAILURE;
        }
        execv(argv[0], argv);
        perror("execv");
        return EXIT_FAILURE;
    }
    printf("getuid: %d\n", (int)getuid());
    return EXIT_SUCCESS;
}

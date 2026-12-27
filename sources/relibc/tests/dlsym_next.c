// dlsym(RTLD_NEXT, ...) from the program: the program wraps puts() and
// reaches libc's through RTLD_NEXT, as LD_PRELOAD wrappers do.
#define _GNU_SOURCE
#include <dlfcn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

static int wrapped;

int puts(const char *s) {
    int (*real_puts)(const char *);
    *(void **)&real_puts = dlsym(RTLD_NEXT, "puts");
    if (real_puts == NULL || real_puts == puts) {
        const char msg[] = "dlsym(RTLD_NEXT, puts) failed\n";
        write(1, msg, sizeof msg - 1);
        exit(EXIT_FAILURE);
    }
    wrapped++;
    return real_puts(s);
}

int main(void) {
    puts("through the wrapper");
    printf("wrapped %d\n", wrapped);

    // Nothing defines this after the program.
    if (dlsym(RTLD_NEXT, "dlsym_next_no_such_symbol") != NULL) {
        printf("found a symbol that does not exist\n");
        return EXIT_FAILURE;
    }
    return EXIT_SUCCESS;
}

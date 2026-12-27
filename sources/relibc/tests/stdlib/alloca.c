// alloca() is usable with only <stdlib.h>, as with glibc.
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

int main(void) {
    char *str = alloca(6);
    strcpy(str, "hello");
    puts(str);
    return EXIT_SUCCESS;
}

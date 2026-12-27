//1234 a
#include <stdio.h>
int main() {
        FILE *f = fopen("stdio/fscanf_offby1.c", "r");
        int x;
        fscanf(f, "//%d", &x);
        // Argument evaluation order is unspecified: read the character first,
        // as the expected output does (GCC on x86_64 evaluates right to left).
        int c = fgetc(f);
        long pos = ftell(f);
        printf("%d, %ld, %d\n", x, pos, c);
}

#include <stdio.h>
#include <stdlib.h>
#include <time.h>
#include <wchar.h>

int main(void) {
    time_t ts = 1531808742;
    struct tm *t = gmtime(&ts);
    wchar_t out[64];

    size_t n = wcsftime(out, 64, L"%Y-%m-%d %H:%M:%S %a", t);
    printf("%zu: %ls\n", n, out);

    // Non-ASCII characters survive the round trip (printed as code points
    // so the output does not depend on the locale)
    n = wcsftime(out, 64, L"\u00e4 %B \u20ac", t);
    printf("%zu:", n);
    for (size_t i = 0; i < n; i++) {
        printf(" %x", (unsigned)out[i]);
    }
    printf("\n");

    // Too small: returns 0
    n = wcsftime(out, 5, L"%Y-%m-%d", t);
    printf("%zu\n", n);

    // Exactly fits (10 characters + NUL)
    n = wcsftime(out, 11, L"%Y-%m-%d", t);
    printf("%zu: %ls\n", n, out);

    return EXIT_SUCCESS;
}

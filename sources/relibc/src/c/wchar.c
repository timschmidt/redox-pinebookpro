// relibc's wchar_t is int.
double wcstod(const int *nptr, int **endptr);

long double strtold(const char *nptr, char **endptr);
void *malloc(unsigned long size);
void free(void *ptr);

// strtold on the ASCII prefix (a number is ASCII).
long double wcstold(const int *nptr, int **endptr) {
    unsigned long n = 0;
    while (nptr[n] > 0 && nptr[n] < 128) {
        n++;
    }
    char *buf = malloc(n + 1);
    if (!buf) {
        return (long double)wcstod(nptr, endptr);
    }
    for (unsigned long i = 0; i < n; i++) {
        buf[i] = (char)nptr[i];
    }
    buf[n] = 0;
    char *end;
    long double r = strtold(buf, &end);
    if (endptr) {
        *endptr = (int *)nptr + (end - buf);
    }
    free(buf);
    return r;
}

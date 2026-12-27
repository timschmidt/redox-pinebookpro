#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/auxv.h>
#include <unistd.h>

int main(void) {
    // <sys/auxv.h> provides the AT_* types (through <elf.h>, as on Linux).
    unsigned long pagesz = getauxval(AT_PAGESZ);
    long sc_pagesz = sysconf(_SC_PAGESIZE);
    if (pagesz == 0 || (long)pagesz != sc_pagesz) {
        fprintf(stderr, "getauxval(AT_PAGESZ) = %lu, sysconf(_SC_PAGESIZE) = %ld\n",
                pagesz, sc_pagesz);
        exit(EXIT_FAILURE);
    }

    if (getauxval(AT_PHDR) == 0) {
        fprintf(stderr, "getauxval(AT_PHDR) = 0\n");
        exit(EXIT_FAILURE);
    }

    // A type that is not in the vector: 0 and ENOENT.
    errno = 0;
    unsigned long missing = getauxval(1000);
    if (missing != 0 || errno != ENOENT) {
        fprintf(stderr, "getauxval(1000) = %lu, errno = %d\n", missing, errno);
        exit(EXIT_FAILURE);
    }

#ifdef __aarch64__
    // The AT_HWCAP bits are defined on aarch64.
    unsigned long known = HWCAP_FP | HWCAP_ASIMD | HWCAP_AES | HWCAP_CRC32 | HWCAP_PACG;
    if (known != 0x8000008bUL) {
        fprintf(stderr, "HWCAP_* bits: %#lx\n", known);
        exit(EXIT_FAILURE);
    }

    // Every aarch64 CPU Redox (and Linux) runs on has FP and Advanced SIMD.
    unsigned long hwcap = getauxval(AT_HWCAP);
    if ((hwcap & (HWCAP_FP | HWCAP_ASIMD)) != (HWCAP_FP | HWCAP_ASIMD)) {
        fprintf(stderr, "getauxval(AT_HWCAP) = %#lx\n", hwcap);
        exit(EXIT_FAILURE);
    }
#endif

    return EXIT_SUCCESS;
}

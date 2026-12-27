#define _GNU_SOURCE
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "test_helpers.h"

int main(void) {
    int status = setenv("RELIBC_SECURE_GETENV", "value", 1);
    ERROR_IF(setenv, status, == -1);

    // The test runs with equal real and effective IDs, so secure_getenv
    // behaves like getenv.
    char *value = secure_getenv("RELIBC_SECURE_GETENV");
    printf("set: %s\n", value ? value : "(null)");

    value = secure_getenv("RELIBC_SECURE_GETENV_UNSET");
    printf("unset: %s\n", value ? value : "(null)");

    return EXIT_SUCCESS;
}

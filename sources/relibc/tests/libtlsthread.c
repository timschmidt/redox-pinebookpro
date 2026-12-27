// A dlopen()ed library with thread-local data, reached through TLS
// descriptors (-fpic on AArch64 and x86_64 with -mtls-dialect=gnu2).
#include <threads.h>

thread_local int tls_counter = 21;
thread_local char tls_big[4096] = {1};

int tls_get(void) { return tls_counter + tls_big[0] - 1; }
void tls_set(int v) { tls_counter = v; }

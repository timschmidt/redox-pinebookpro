// Preloaded by ld_preload: overrides libc's getuid().
#include <unistd.h>

uid_t getuid(void) { return 4242; }

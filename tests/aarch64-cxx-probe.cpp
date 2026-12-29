// Cross the executable / shared libstdc++ boundary during unwinding.
// A missing dynamic FDE lookup in libgcc_s aborts at __cxa_throw.
#include <cstdio>
#include <cstring>
#include <stdexcept>

struct Guard {
    bool &released;
    ~Guard() { released = true; }
};

[[gnu::noinline]] static void fail(bool &released) {
    Guard guard{released};
    throw std::runtime_error("redox");
}

int main() {
    bool released = false;
    try {
        fail(released);
    } catch (const std::exception &error) {
        if (!released || std::strcmp(error.what(), "redox") != 0) return 1;
        std::puts("PBP_CXX_OK");
        return 0;
    }
    return 2;
}

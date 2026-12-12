// Test harness for one verified, pure integer function. The driver supplies
// the arity at build time and one inclusive interval per argument on stdin.
// The assembly entry point trusts us to respect its preconditions.
#include <stdint.h>
#include <stdio.h>

extern uint64_t rue_apply(const uint64_t *args);

int main(void) {
    uint64_t bounds[ARITY + 1][2], args[ARITY + 1];
    if (fread(bounds, sizeof(bounds[0]), ARITY, stdin) != ARITY) return 2;
    for (int i = 0; i < ARITY; ++i) {
        if (bounds[i][0] > bounds[i][1]) return 2;
        args[i] = bounds[i][0];
    }
    for (;;) {
        uint64_t value = rue_apply(args);
        if (fwrite(&value, sizeof(value), 1, stdout) != 1) return 2;
        // Last dimension varies fastest. Never increment UINT64_MAX.
        int i = ARITY;
        while (i && args[i - 1] == bounds[i - 1][1]) {
            --i;
            args[i] = bounds[i][0];
        }
        if (!i) return fflush(stdout) == 0 ? 0 : 2;
        ++args[i - 1];
    }
}

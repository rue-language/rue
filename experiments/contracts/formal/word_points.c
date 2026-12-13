// Exercise the native wrapper separately from the proof-carrying word code.
// A rejected call must leave the caller's output alone.
#include <stdint.h>
#include <stdio.h>

extern int rue_checked(const uint64_t *args, size_t len, uint64_t *out);

int main(void) {
    uint64_t args[ARITY + 1];
    const uint64_t untouched = UINT64_C(0xadea1234beef5678);
    int tag;
    while ((tag = getchar()) != EOF) {
        if (fread(args, sizeof(*args), ARITY, stdin) != ARITY) return 2;
        uint64_t out = untouched;
        if (tag == 1) {
            if (rue_checked(args, ARITY, &out) != 0) return 3;
            if (fwrite(&out, sizeof(out), 1, stdout) != 1) return 4;
        } else if (tag == 0) {
            if (rue_checked(args, ARITY, &out) != 1 || out != untouched) return 5;
        } else if (tag == 2) {
            if (rue_checked(args, ARITY + 1, &out) != 1 || out != untouched) return 6;
            if (rue_checked(args, ARITY, NULL) != 1) return 7;
            if (ARITY && (rue_checked(NULL, ARITY, &out) != 1 || out != untouched)) return 8;
        } else {
            return 9;
        }
    }
    return ferror(stdin) || fflush(stdout) ? 2 : 0;
}

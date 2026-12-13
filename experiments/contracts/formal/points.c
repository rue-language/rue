// Private scalar ABI for selected input vectors, including arity zero.
// The caller has checked the function type, domain and every argument.
// Each row starts with one byte so empty vectors have a representation.
#include <stdint.h>
#include <stdio.h>

extern uint64_t rue_apply(const uint64_t *args);

int main(void) {
    uint64_t args[ARITY + 1];
    int tag;
    while ((tag = getchar()) != EOF) {
        if (tag != 1 || fread(args, sizeof(*args), ARITY, stdin) != ARITY) return 2;
        uint64_t result = rue_apply(args);
        if (fwrite(&result, sizeof(result), 1, stdout) != 1) return 2;
    }
    return ferror(stdin) || fflush(stdout) || ferror(stdout) ? 2 : 0;
}

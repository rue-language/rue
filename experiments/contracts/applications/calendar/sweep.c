// Adapt the supplied proof-checked function to the same test ABI as
// compiler exports. A rejected triple is an extra failure, even if its
// expected ordinal is zero.
#include <inttypes.h>
#include <stdio.h>
#include <stdlib.h>

extern int rue_checked(const uint64_t *args, size_t len, uint64_t *out);

uint64_t rue_apply(const uint64_t *args) {
    uint64_t value = UINT64_MAX;
    int status = rue_checked(args, 3, &value);
    if (status != 0) {
        fprintf(stderr, "rue_checked returned %d for (%" PRIu64 ", %" PRIu64 ", %" PRIu64 ")\n",
                status, args[0], args[1], args[2]);
        exit(3);
    }
    return value;
}

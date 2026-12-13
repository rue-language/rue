// A Linux link-time test for the allocation protocol of a single Rue
// buffer. Give each allocation red zones and a recognizable untouched
// pattern. Emit its raw storage in release order for comparison to Lean.
#include <assert.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

extern void *__real_malloc(size_t);
extern void __real_free(void *);
enum { margin = 160 };
static size_t live;

void *__wrap_malloc(size_t size) {
    assert(size <= SIZE_MAX - 2 * margin);
    unsigned char *p = __real_malloc(size + 2 * margin);
    assert(p);
    memset(p, 0xe5, margin);
    memcpy(p, &size, sizeof size);
    memset(p + margin, 0xa5, size);
    memset(p + margin + size, 0x45, margin);
    ++live;
    return p + margin;
}

void __wrap_free(void *ptr) {
    if (!ptr) return;
    assert(live > 0);
    --live;
    unsigned char *p = (unsigned char *)ptr - margin;
    size_t size;
    memcpy(&size, p, sizeof size);
    for (size_t i = sizeof size; i < margin; ++i) assert(p[i] == 0xe5);
    for (size_t i = 0; i < margin; ++i) assert(p[margin + size + i] == 0x45);
    assert(fwrite(ptr, 1, size, stderr) == size);
    __real_free(p);
}

__attribute__((destructor)) static void check_owners(void) {
    assert(live == 0);
}

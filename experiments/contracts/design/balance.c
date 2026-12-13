// Optional GNU ld probe. Count live allocations independently of Rue's drop log.
// Only normal runs in the audit link this probe. A panic aborts without cleanup.
#include <assert.h>
#include <stdlib.h>

void *__real_realloc(void *, size_t);
void __real_free(void *);
static size_t live;
static int watching;
static void balanced(void) { assert(live == 0); }

void *__wrap_realloc(void *ptr, size_t n) {
    if (!watching) {
        assert(atexit(balanced) == 0);
        watching = 1;
    }
    if (!ptr) ++live;
    void *p = __real_realloc(ptr, n);
    assert(p);
    return p;
}

void __wrap_free(void *ptr) {
    if (ptr) {
        assert(live > 0);
        --live;
    }
    __real_free(ptr);
}

// GNU ld --wrap redirects direct malloc/free references from generated code.
// Guard bytes and this bookkeeping are excluded from the payload counts.
#include <assert.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

extern void *__real_malloc(size_t);
extern void __real_free(void *);

enum { GUARD = 32, MAX_LIVE = 64 };
static struct { unsigned char *address; size_t size; } active[MAX_LIVE];
static size_t count, calls, frees, live_bytes, peak, total;

void *__wrap_malloc(size_t size) {
    const char *fail_at = getenv("RUE_BUFFER_FAIL_AT");
    ++calls;
    if (fail_at && strtoul(fail_at, NULL, 10) == calls) return NULL;
    assert(count < MAX_LIVE && size && size <= SIZE_MAX - 2 * GUARD);
    unsigned char *base = __real_malloc(size + 2 * GUARD);
    assert(base);
    memset(base, 0xa5, size + 2 * GUARD);
    active[count].address = base + GUARD;
    active[count++].size = size;
    total += size;
    live_bytes += size;
    if (peak < live_bytes) peak = live_bytes;
    return base + GUARD;
}

void __wrap_free(void *ptr) {
    if (!ptr) return;
    size_t i = 0;
    while (i < count && active[i].address != ptr) ++i;
    assert(i < count);
    unsigned char *base = active[i].address - GUARD;
    size_t size = active[i].size;
    for (size_t j = 0; j < GUARD; ++j) {
        assert(base[j] == 0xa5);
        assert(base[GUARD + size + j] == 0xa5);
    }
    live_bytes -= size;
    ++frees;
    active[i] = active[--count];
    __real_free(base);
}

__attribute__((destructor)) static void report(void) {
    // Process-wide resource failure skips the language's normal returns.
    if (getenv("RUE_BUFFER_FAIL_AT")) return;
    assert(calls == frees && !count && !live_bytes);
    fprintf(stderr, "{\"allocations\":%zu,\"frees\":%zu,\"peak_bytes\":%zu,\"total_bytes\":%zu}\n",
            calls, frees, peak, total);
}

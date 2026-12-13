// Test the private ABI directly. Public exports accept ordinary u64 arguments.
#define _GNU_SOURCE
#include <assert.h>
#include <stdint.h>
#include <sys/mman.h>
#include <unistd.h>

extern uint64_t rue_apply(const uint64_t *);
extern uint64_t inspect(uintptr_t handle);
__asm__(".text\n.globl inspect\ninspect:\n"
        "pushq %rdi\ncall accessor\naddq $8,%rsp\nret\n");

int main(void) {
    long page = sysconf(_SC_PAGESIZE);
    assert(page > 0);
    uint8_t *base = mmap(NULL, 3 * page, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    assert(base != MAP_FAILED);
    uint8_t *first = base + page;
    uint8_t *end = first + page;
    int status = mprotect(first, page, PROT_READ | PROT_WRITE);
    assert(status == 0);

    // Only the middle page is accessible. Put Outer.rest.c at each
    // boundary in turn. Reading any preceding field or widening the
    // packed byte load crosses a guard page in at least one case.
    for (uint64_t n = 0; n < 256; ++n) {
        assert(rue_apply(&n) == n);
        // Packed fields ascend from byte 0. Skip u64, u16 and u32.
        *first = n;
        assert(inspect((uintptr_t)first - 14) == n);
        end[-1] = n;
        assert(inspect((uintptr_t)(end - 1) - 14) == n);
        // Ordinary fields descend from slot 0. Its address is complemented.
        uint64_t *slot = (uint64_t *)end - 1;
        *slot = n;
        assert(inspect(~((uintptr_t)slot + 3 * sizeof(*slot))) == n);
    }
    return munmap(base, 3 * page) != 0;
}

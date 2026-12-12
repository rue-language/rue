#ifndef RUEX_BOOTSTRAP_RUNTIME_H
#define RUEX_BOOTSTRAP_RUNTIME_H

#include <inttypes.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>

typedef uint64_t U;
// Element zero is the highest-address word, as in the native stream ABI.
typedef struct { const U *end; U len; } Slice;
typedef struct { int unused; } Console;

static inline _Noreturn void rue_trap(const char *message) {
    fflush(stdout);
    fputs(message, stderr);
    exit(101);
}

static inline U at(Slice slice, U index) {
    if (index >= slice.len) rue_trap("error: index out of bounds\n");
    return *(slice.end - index);
}

static inline U add(U a, U b) {
    if (a > UINT64_MAX - b) rue_trap("error: integer overflow\n");
    return a + b;
}

static inline U sub(U a, U b) {
    if (a < b) rue_trap("error: integer overflow\n");
    return a - b;
}

static inline U mul(U a, U b) {
    if (b != 0 && a > UINT64_MAX / b) rue_trap("error: integer overflow\n");
    return a * b;
}

static inline U divide(U a, U b) {
    if (b == 0) rue_trap("error: division by zero\n");
    return a / b;
}

static inline U rem(U a, U b) {
    if (b == 0) rue_trap("error: division by zero\n");
    return a % b;
}

static inline void put(Console out, U byte) {
    (void)out;
    if (byte > UINT8_MAX) rue_trap("error: integer overflow\n");
    fputc((int)byte, stdout);
}

static inline void text(Console out, const char *value) {
    (void)out;
    fputs(value, stdout);
}

static inline void number(Console out, U value) {
    (void)out;
    printf("%" PRIu64 "\n", value);
    fflush(stdout);
}

static inline int display(U value) {
    number((Console){0}, value);
    return 0;
}

#endif

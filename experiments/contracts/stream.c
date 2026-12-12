// Bridge stdin bytes to the native backend's descending u64 slice layout.
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>

extern uint64_t rue_stream(const uint64_t *first, uint64_t length);

// Limit input to 16 MiB, which expands to at most 128 MiB of words.
enum { CHUNK_SIZE = 8192, INPUT_LIMIT = 16 * 1024 * 1024 };

static int read_input(uint64_t **words, size_t *length) {
    unsigned char chunk[CHUNK_SIZE];
    size_t capacity = 0;
    size_t count;
    while ((count = fread(chunk, 1, sizeof chunk, stdin)) != 0) {
        if (count > INPUT_LIMIT - *length) {
            fputs("error: stdin exceeds 16 MiB\n", stderr);
            return 0;
        }
        if (*length + count > capacity) {
            // Each read adds at most one chunk, so doubling is enough.
            capacity = capacity ? capacity * 2 : CHUNK_SIZE;
            uint64_t *grown = realloc(*words, capacity * sizeof *grown);
            if (!grown) {
                fputs("error: cannot allocate stdin buffer\n", stderr);
                return 0;
            }
            *words = grown;
        }
        for (size_t i = 0; i < count; ++i) {
            (*words)[*length + i] = chunk[i];
        }
        *length += count;
    }
    if (ferror(stdin)) {
        fputs("error: cannot read stdin\n", stderr);
        return 0;
    }
    return 1;
}

int main(void) {
    uint64_t *words = NULL;
    size_t length = 0;
    if (!read_input(&words, &length)) {
        free(words);
        return 1;
    }

    // Reverse the words in place so element zero is at the highest address.
    for (size_t i = 0; i < length / 2; ++i) {
        const size_t other = length - 1 - i;
        const uint64_t saved = words[i];
        words[i] = words[other];
        words[other] = saved;
    }

    const uint64_t *first = length ? words + (length - 1) : NULL;
    const uint64_t status = rue_stream(first, (uint64_t)length);
    free(words);
    if (fflush(stdout) != 0 || ferror(stdout)) {
        fputs("error: cannot write stdout\n", stderr);
        return 1;
    }
    return status <= 255 ? (int)status : 1;
}

// One process per checked stream program. Stdin holds length-prefixed
// cases. The program writes ordinary binary data to a seekable stdout.
// A separate channel records (raw result, cumulative byte offset) for
// each call, so no byte sequence can be mistaken for a separator.
#include <stdint.h>
#include <stdio.h>
#include <sys/resource.h>

extern uint64_t rue_stream(const uint64_t *first, uint64_t length);

int main(void) {
    struct rlimit limit = {MAX_TRANSCRIPT, MAX_TRANSCRIPT};
    if (setrlimit(RLIMIT_FSIZE, &limit) != 0) return 1;

    uint64_t words[MAX_LENGTH];
    long previous = 0;
    int length;
    while ((length = getchar()) != EOF) {
        if (length > MAX_LENGTH) return 1;
        for (int i = length; i > 0; --i) {
            int byte = getchar();
            if (byte == EOF) return 1;
            words[i - 1] = (uint64_t)byte;
        }
        const uint64_t *first = length ? words + (length - 1) : NULL;
        uint64_t result = rue_stream(first, (uint64_t)length);
        if (fflush(stdout) != 0 || ferror(stdout)) return 1;
        long end = ftell(stdout);
        if (end < previous || end - previous > MAX_OUTPUT) return 1;
        uint64_t frame[] = {result, (uint64_t)end};
        if (fwrite(frame, sizeof frame, 1, stderr) != 1) return 1;
        previous = end;
    }
    return ferror(stdin) || fflush(stderr) != 0;
}

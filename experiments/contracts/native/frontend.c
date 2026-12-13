// File and argv adapter only. All language processing runs in rue_stream.
// Words descend in memory. A non-byte first word selects a command and is
// followed by the length and bytes of the optional export name.
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

extern uint64_t rue_stream(const uint64_t *first, uint64_t length);
enum { LIMIT = 16 * 1024 * 1024 };

int main(int argc, char **argv) {
    static const char *modes[] = {"asm", "check", "contracts", "specs", "export", "instances",
                                  "obj", "export-obj", "core", "plan", "call-core", "call-plan", "flow", "data", "layout", "scan-plan"};
    const size_t count = sizeof modes / sizeof modes[0];
    size_t mode = 0;
    if (argc != 1) {
        if (argc != 3 && argc != 4) goto usage;
        while (mode < count && strcmp(argv[1], modes[mode])) ++mode;
        if (mode == count || ((mode == 4 || mode == 15 || (mode >= 7 && mode <= 11)) != (argc == 4))) goto usage;
    }
    FILE *file = argc == 1 ? stdin : fopen(argv[2], "rb");
    if (!file) { perror("open"); return 2; }
    size_t name = argc == 4 ? strlen(argv[3]) : 0;
    if (name > LIMIT) return 2;
    unsigned char *bytes = malloc(LIMIT + 1);
    if (!bytes) return 2;
    size_t n = fread(bytes, 1, LIMIT + 1, file);
    if (n > LIMIT || ferror(file) || fclose(file)) {
        fputs("cannot read source within 16 MiB\n", stderr);
        free(bytes);
        return 2;
    }
    size_t len = n + name + 2;
    uint64_t *words = malloc(len * sizeof(*words));
    if (!words) { free(bytes); return 2; }
    uint64_t *cursor = words + len;
    *--cursor = 256 + mode;
    *--cursor = name;
    for (size_t i = 0; i < name; ++i) *--cursor = (unsigned char)argv[3][i];
    for (size_t i = 0; i < n; ++i) *--cursor = bytes[i];
    free(bytes);
    uint64_t result = rue_stream(words + len - 1, len);
    free(words);
    if (fflush(stdout) || ferror(stdout)) return 2;
    return result <= 255 ? (int)result : 2;
usage:
    fputs("usage: ruec [check|asm|obj|contracts|specs|instances|flow|data|layout FILE] or ruec (export|export-obj|core|plan|call-core|call-plan|scan-plan) FILE NAME\n", stderr);
    return 2;
}

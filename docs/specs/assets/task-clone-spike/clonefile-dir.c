// Clone a whole directory tree with one clonefile(2) call (macOS, APFS).
// Build: clang -O2 -o clonefile-dir clonefile-dir.c
// Usage: clonefile-dir SRC DST   (DST must not exist)
#include <stdio.h>
#include <sys/clonefile.h>

int main(int argc, char **argv) {
    if (argc != 3) {
        fprintf(stderr, "usage: %s SRC DST\n", argv[0]);
        return 2;
    }
    if (clonefile(argv[1], argv[2], CLONE_NOFOLLOW) != 0) {
        perror("clonefile");
        return 1;
    }
    return 0;
}

/* Limen's mixed-ABI provider adapter, not a modification of glibc or FEX.
 *
 * ARM64 glibc ldconfig tags x86-64 libraries as ARM64. pressure-vessel then
 * removes the native SONAME directory from LD_LIBRARY_PATH, trusting this
 * cache. Correct the tags using each actual ELF header after ldconfig runs.
 * Keep the stock tool as ldconfig.real: pressure-vessel imports that sibling
 * along with ldconfig. See steam-runtime-tools !1075 and the n17c report.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <getopt.h>
#include <limits.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>

static uint32_t u32(const unsigned char *p) {
    return (uint32_t)p[0] | (uint32_t)p[1] << 8 | (uint32_t)p[2] << 16 | (uint32_t)p[3] << 24;
}

static int error(const char *message) {
    fprintf(stderr, "limen-linux-games-ldconfig: %s: %s\n", message, strerror(errno));
    return 1;
}

static int correct_cache(const char *path) {
    int fd = open(path, O_RDWR | O_CLOEXEC | O_NOFOLLOW);
    if (fd < 0) return error(path);
    struct stat st;
    if (fstat(fd, &st) || !S_ISREG(st.st_mode) || st.st_size < 48 || st.st_size > 64 * 1024 * 1024) {
        close(fd);
        errno = EINVAL;
        return error("invalid cache size/type");
    }
    size_t size = (size_t)st.st_size;
    unsigned char *cache = malloc(size);
    if (!cache) { close(fd); return error("allocate cache"); }
    int result = 1;
    if (pread(fd, cache, size, 0) != (ssize_t)size) goto done;
    uint32_t count = u32(cache + 20);
    if (memcmp(cache, "glibc-ld.so.cache1.1", 20) || count > (size - 48) / 24) {
        errno = EINVAL;
        goto done;
    }
    for (uint32_t i = 0; i < count; i++) {
        unsigned char *entry = cache + 48 + i * 24;
        uint32_t name = u32(entry + 8);
        if (name < 48 + count * 24 || name >= size || !memchr(cache + name, 0, size - name)) {
            errno = EINVAL;
            goto done;
        }
        if (u32(entry) != 0xa03) continue;
        unsigned char elf[20];
        int lib = open((const char *)cache + name, O_RDONLY | O_CLOEXEC);
        /* ldconfig can retain an unavailable entry; don't invent its ABI. */
        if (lib < 0) continue;
        ssize_t length = read(lib, elf, sizeof(elf));
        close(lib);
        if (length == sizeof(elf) && !memcmp(elf, "\177ELF\002\001", 6)
            && elf[18] == 62 && elf[19] == 0) {
            entry[0] = 3;
            entry[1] = 3;
            entry[2] = entry[3] = 0;
        }
    }
    if (pwrite(fd, cache, size, 0) != (ssize_t)size || fsync(fd)) goto done;
    result = 0;
done:
    if (result) error("correct cache");
    free(cache);
    close(fd);
    return result;
}

int main(int argc, char **argv) {
    static const struct option options[] = {
        {"format", required_argument, NULL, 'c'}, {"cache", required_argument, NULL, 'C'},
        {"conf", required_argument, NULL, 'f'}, {"root", required_argument, NULL, 'r'},
        {"ignore-aux-cache", no_argument, NULL, 'i'}, {"print-cache", no_argument, NULL, 'p'},
        {"verbose", no_argument, NULL, 'v'}, {"version", no_argument, NULL, 'V'},
        {"help", no_argument, NULL, '?'}, {"usage", no_argument, NULL, '?'}, {NULL, 0, NULL, 0}
    };
    const char *cache = "/etc/ld.so.cache", *root = NULL;
    int modify = 1, option;
    opterr = 0;
    while ((option = getopt_long(argc, argv, "c:C:f:inr:vlNXpV?", options, NULL)) != -1) {
        if (option == 'C') cache = optarg;
        if (option == 'r') root = optarg;
        if (option == 'p' || option == 'V' || option == '?' || option == 'N' || option == 'n') modify = 0;
    }
    char real[PATH_MAX];
    ssize_t length = readlink("/proc/self/exe", real, sizeof(real) - 6);
    if (length < 0) {
        if (!realpath(argv[0], real)) return error("locate ldconfig.real");
        length = (ssize_t)strlen(real);
    }
    if ((size_t)length > sizeof(real) - 6) { errno = ENAMETOOLONG; return error("ldconfig.real"); }
    memcpy(real + length, ".real", 6);
    char **args = calloc((size_t)argc + 2, sizeof(*args));
    if (!args) return error("allocate arguments");
    memcpy(args, argv, (size_t)argc * sizeof(*args));
    args[0] = real;
    /* New format has a fixed endian-independent layout; never parse compat. */
    if (modify) args[argc] = "--format=new";
    pid_t child = fork();
    if (child < 0) { free(args); return error("fork ldconfig.real"); }
    if (!child) { execv(real, args); _exit(127); }
    free(args);
    int status;
    while (waitpid(child, &status, 0) < 0) if (errno != EINTR) return error("wait ldconfig.real");
    if (!WIFEXITED(status)) return 1;
    if (WEXITSTATUS(status) || !modify) return WEXITSTATUS(status);
    /* Resolve absolute cache entries and symlinks within ldconfig's root. */
    if (root && (chroot(root) || chdir("/"))) return error("enter cache root");
    return correct_cache(cache);
}

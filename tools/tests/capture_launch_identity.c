/* CPU-only launch-control binding, including portable executable identities. */
#define _POSIX_C_SOURCE 200809L
#ifdef __APPLE__
#define _DARWIN_C_SOURCE
#endif
#include "msc_capture_launch.h"
#include <assert.h>

int main(void)
{
    const char *session = "capture-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const char *portable = "exe-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    assert(!setenv("LIMEN_MSC_CAPTURE_SESSION", session, 1));
    assert(!setenv("LIMEN_FOSSILIZE_CAPTURE_LANE", "kosmickrisp", 1));
    assert(!setenv("LIMEN_FOSSILIZE_CAPTURE_MODE", "application", 1));
    assert(!setenv("LIMEN_FOSSILIZE_CAPTURE_APPLICATION", "*", 1));
    assert(!unsetenv("LIMEN_FOSSILIZE_CAPTURE_PID"));
    const char *valid[] = { "1", "4294967295", portable };
    for (unsigned i = 0; i < sizeof(valid) / sizeof(valid[0]); ++i) {
        assert(!setenv("LIMEN_FOSSILIZE_CAPTURE_APPID", valid[i], 1));
        assert(limen_capture_selected("app.exe"));
        assert(limen_capture_selected(NULL));
        assert(!setenv("LIMEN_FOSSILIZE_CAPTURE_APPLICATION", "app.exe", 1));
        assert(limen_capture_selected("app.exe"));
        assert(!limen_capture_selected(NULL));
        assert(!limen_capture_selected("other.exe"));
        assert(!setenv("LIMEN_FOSSILIZE_CAPTURE_APPLICATION", "*", 1));
    }
    const char *invalid[] = { "", "0", "042", "4294967296", "../app.exe",
        "exe-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
        "exe-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "exe-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/" };
    for (unsigned i = 0; i < sizeof(invalid) / sizeof(invalid[0]); ++i) {
        assert(!setenv("LIMEN_FOSSILIZE_CAPTURE_APPID", invalid[i], 1));
        assert(!limen_capture_selected("app.exe"));
    }
    char root[] = "/tmp/limen-capture-identity-XXXXXX";
    assert(mkdtemp(root));
    assert(!setenv("LIMEN_FOSSILIZE_CAPTURE_DIR", root, 1));
    assert(!setenv("LIMEN_FOSSILIZE_CAPTURE_APPID", portable, 1));
    char path[256], control[256];
    assert(snprintf(path, sizeof(path), "%s/launch.control", root) < (int)sizeof(path));
    int size = snprintf(control, sizeof(control), "limen-capture-v1\n%s\n%s\nkosmickrisp\n8\n536870912\n", session, portable);
    assert(size > 0 && size < (int)sizeof(control));
    int fd = open(path, O_CREAT | O_EXCL | O_WRONLY, 0600);
    assert(fd >= 0 && write(fd, control, (size_t)size) == size && !close(fd));
    fd = limen_capture_launch_open();
    assert(fd >= 0 && !close(fd));
    /* A valid identity cannot borrow another app's private launch control. */
    assert(!setenv("LIMEN_FOSSILIZE_CAPTURE_APPID", "230410", 1));
    assert(limen_capture_launch_open() == -1);
    assert(!unlink(path) && !rmdir(root));
    puts("capture identities: Steam bounds, portable identity and control binding pass; no GPU");
    return 0;
}

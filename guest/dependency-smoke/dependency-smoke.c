#include <windows.h>
#include <stdio.h>
#include <string.h>

/* Loader/API checks, not graphics or performance measurements. MinGW's
 * static CRT keeps this probe independent of the runtime it is checking. */
int main(int argc, char **argv)
{
    if (argc != 2) return 2;
    const char *name = !strcmp(argv[1], "vcrun2022") ? "vcruntime140.dll" :
                       !strcmp(argv[1], "d3dx9") ? "d3dx9_43.dll" :
                       !strcmp(argv[1], "physx") ? (sizeof(void *) == 8 ? "PhysXLoader64.dll" : "PhysXLoader.dll") : NULL;
    if (!name) return 2;
    HMODULE module = LoadLibraryA(name);
    if (!module && !strcmp(argv[1], "physx")) {
        char path[512];
        snprintf(path, sizeof(path), "C:\\Program Files (x86)\\NVIDIA Corporation\\PhysX\\Common\\%s", name);
        module = LoadLibraryA(path);
    }
    if (!module) {
        printf("DEPENDENCY_PROBE:abi=%u:module=%s:load-error=%lu\n", (unsigned)(8 * sizeof(void *)), name, GetLastError());
        return 1;
    }
    char path[1024];
    if (!GetModuleFileNameA(module, path, sizeof(path))) return 1;
    printf("DEPENDENCY_PROBE:abi=%u:module=%s:path=%s\n", (unsigned)(8 * sizeof(void *)), name, path);
    if (!strcmp(argv[1], "vcrun2022")) {
        typedef void *(__cdecl *copy_fn)(void *, const void *, size_t);
        copy_fn copy;
        FARPROC address = GetProcAddress(module, "memcpy");
        memcpy(&copy, &address, sizeof(copy));
        char result[8] = {0};
        if (!copy || copy(result, "runtime", 8) != result || strcmp(result, "runtime")) return 1;
    } else if (!strcmp(argv[1], "d3dx9")) {
        typedef BOOL (WINAPI *version_fn)(UINT, UINT);
        version_fn check;
        FARPROC address = GetProcAddress(module, "D3DXCheckVersion");
        memcpy(&check, &address, sizeof(check));
        if (!check || !check(32, 43)) return 1;
    } else {
        if (!GetProcAddress(module, "NxCreatePhysicsSDK")) return 1;
    }
    printf("DEPENDENCY_PROBE:api=pass\n");
    FreeLibrary(module);
    return 0;
}

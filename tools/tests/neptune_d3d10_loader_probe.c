#define WIN32_LEAN_AND_MEAN
#include <windows.h>

#include <stdio.h>

static void module_path(HMODULE module, const char *name)
{
    char path[MAX_PATH];
    DWORD len = GetModuleFileNameA(module, path, sizeof(path));
    if (!len || len >= sizeof(path))
        printf("D3D10_PROBE_MODULE:%s:path-unavailable:error=%lu\n",
               name, (unsigned long)GetLastError());
    else
        printf("D3D10_PROBE_MODULE:%s:%s\n", name, path);
}

int main(void)
{
    HMODULE dxgi = LoadLibraryA("dxgi.dll");
    if (!dxgi) {
        printf("D3D10_PROBE_DXGI_LOAD_FAIL:error=%lu\n", (unsigned long)GetLastError());
        return 2;
    }
    module_path(dxgi, "dxgi.dll");

    FARPROC factory = GetProcAddress(dxgi, "CreateDXGIFactory");
    FARPROC private_create = GetProcAddress(dxgi, "DXGID3D10CreateDevice");
    printf("D3D10_PROBE_DXGI_EXPORT:CreateDXGIFactory=%d DXGID3D10CreateDevice=%d error=%lu\n",
           factory != NULL, private_create != NULL, (unsigned long)GetLastError());

    HMODULE d3d11 = LoadLibraryA("d3d11.dll");
    if (d3d11) {
        module_path(d3d11, "d3d11.dll");
        printf("D3D10_PROBE_D3D11_CREATE=%d\n",
               GetProcAddress(d3d11, "D3D11CreateDevice") != NULL);
    } else {
        printf("D3D10_PROBE_D3D11_LOAD_FAIL:error=%lu\n", (unsigned long)GetLastError());
    }

    SetLastError(0);
    HMODULE core = LoadLibraryA("d3d10core.dll");
    if (core) {
        module_path(core, "d3d10core.dll");
        printf("D3D10_PROBE_CORE_LOAD_OK:create=%d\n",
               GetProcAddress(core, "D3D10CoreCreateDevice") != NULL);
    } else {
        printf("D3D10_PROBE_CORE_LOAD_FAIL:error=%lu\n", (unsigned long)GetLastError());
    }

    SetLastError(0);
    HMODULE d3d10 = LoadLibraryA("d3d10.dll");
    if (d3d10) {
        module_path(d3d10, "d3d10.dll");
        printf("D3D10_PROBE_API_LOAD_OK:create=%d\n",
               GetProcAddress(d3d10, "D3D10CreateDevice") != NULL);
    } else {
        printf("D3D10_PROBE_API_LOAD_FAIL:error=%lu\n", (unsigned long)GetLastError());
    }

    printf("LIMEN_D3D10_LOADER_PROBE_DONE\n");
    return private_create ? 0 : 3;
}

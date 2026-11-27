/* Diagnose native CLR binding/startup without the managed EXE's error dialog.
 * GUIDs and ICorRuntimeHost's public vtable order are in Wine's mscoree.idl.
 * This is a diagnostic host, not a replacement CLR or a game launcher. */
#define COBJMACROS
#include <windows.h>
#include <objbase.h>
#include <stdio.h>

static const GUID clsid_host = {0xcb2f6723,0xab3a,0x11d2,{0x9c,0x40,0x00,0xc0,0x4f,0xa3,0x0a,0x3e}};
static const GUID iid_host = {0xcb2f6722,0xab3a,0x11d2,{0x9c,0x40,0x00,0xc0,0x4f,0xa3,0x0a,0x3e}};
typedef HRESULT (WINAPI *bind_fn)(LPCWSTR,LPCWSTR,DWORD,REFCLSID,REFIID,void **);
typedef HRESULT (WINAPI *start_fn)(IUnknown *);

int main(void)
{
    HMODULE module;
    IUnknown *host = NULL;
    bind_fn bind;
    HRESULT status;
    SYSTEM_INFO info, native;
    GetSystemInfo(&info);
    GetNativeSystemInfo(&native);
    printf("CLR_HOST:system=%u native=%u SSE2=%d NX=%d\n", info.wProcessorArchitecture,
           native.wProcessorArchitecture, IsProcessorFeaturePresent(PF_XMMI64_INSTRUCTIONS_AVAILABLE),
           IsProcessorFeaturePresent(PF_NX_ENABLED));
    module = LoadLibraryW(L"mscoree.dll");
    if (!module) { printf("CLR_HOST:load-error=%lu\n", GetLastError()); return 1; }
    bind = (bind_fn)(void *)GetProcAddress(module, "CorBindToRuntimeEx");
    if (!bind) { printf("CLR_HOST:bind-export-error=%lu\n", GetLastError()); return 1; }
    status = bind(L"v4.0.30319", L"wks", 0, &clsid_host, &iid_host, (void **)&host);
    printf("CLR_HOST:bind=%08lx\n", (unsigned long)status);
    if (FAILED(status)) return 1;
    /* IUnknown's three methods, then seven ICorRuntimeHost methods precede Start. */
    status = ((start_fn)((void **)host->lpVtbl)[10])(host);
    printf("CLR_HOST:start=%08lx\n", (unsigned long)status);
    IUnknown_Release(host);
    return FAILED(status) ? 1 : 0;
}

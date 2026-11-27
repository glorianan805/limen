#define COBJMACROS
#define WIN32_LEAN_AND_MEAN

#include <d3d9.h>
#include <inttypes.h>
#include <stdint.h>
#include <stdio.h>
#include <windows.h>

enum {
    TEST_WIDTH = 64,
    TEST_HEIGHT = 64,
};

static int failed(const char *operation, HRESULT result)
{
    if (SUCCEEDED(result))
        return 0;

    fprintf(stderr, "%s failed: HRESULT 0x%08" PRIx32 "\n",
            operation, (uint32_t)result);
    return 1;
}

int main(void)
{
    IDirect3D9 *d3d = NULL;
    IDirect3DDevice9 *device = NULL;
    IDirect3DSurface9 *target = NULL;
    IDirect3DSurface9 *readback = NULL;
    D3DPRESENT_PARAMETERS present = {0};
    D3DLOCKED_RECT locked = {0};
    HWND window = NULL;
    uint64_t hash = UINT64_C(14695981039346656037);
    HRESULT result;
    unsigned x;
    unsigned y;
    int status = 1;

    window = CreateWindowExA(0, "STATIC", "Limen D3D9 Smoke",
                             WS_OVERLAPPED, 0, 0, 1, 1, NULL, NULL,
                             GetModuleHandleA(NULL), NULL);
    if (!window) {
        fprintf(stderr, "CreateWindowExA failed: %lu\n", GetLastError());
        goto out;
    }

    d3d = Direct3DCreate9(D3D_SDK_VERSION);
    if (!d3d) {
        fprintf(stderr, "Direct3DCreate9 failed\n");
        goto out;
    }

    present.Windowed = TRUE;
    present.SwapEffect = D3DSWAPEFFECT_DISCARD;
    present.BackBufferFormat = D3DFMT_UNKNOWN;
    present.hDeviceWindow = window;
    result = IDirect3D9_CreateDevice(
        d3d, D3DADAPTER_DEFAULT, D3DDEVTYPE_HAL, window,
        D3DCREATE_HARDWARE_VERTEXPROCESSING | D3DCREATE_FPU_PRESERVE,
        &present, &device);
    if (failed("CreateDevice", result))
        goto out;

    result = IDirect3DDevice9_CreateRenderTarget(
        device, TEST_WIDTH, TEST_HEIGHT, D3DFMT_A8R8G8B8,
        D3DMULTISAMPLE_NONE, 0, FALSE, &target, NULL);
    if (failed("CreateRenderTarget", result))
        goto out;

    result = IDirect3DDevice9_CreateOffscreenPlainSurface(
        device, TEST_WIDTH, TEST_HEIGHT, D3DFMT_A8R8G8B8,
        D3DPOOL_SYSTEMMEM, &readback, NULL);
    if (failed("CreateOffscreenPlainSurface", result))
        goto out;

    result = IDirect3DDevice9_SetRenderTarget(device, 0, target);
    if (failed("SetRenderTarget", result))
        goto out;

    result = IDirect3DDevice9_Clear(device, 0, NULL, D3DCLEAR_TARGET,
                                    D3DCOLOR_ARGB(255, 255, 0, 255), 1.0f, 0);
    if (failed("Clear", result))
        goto out;

    result = IDirect3DDevice9_GetRenderTargetData(device, target, readback);
    if (failed("GetRenderTargetData", result))
        goto out;

    result = IDirect3DSurface9_LockRect(readback, &locked, NULL, D3DLOCK_READONLY);
    if (failed("LockRect", result))
        goto out;

    for (y = 0; y < TEST_HEIGHT; ++y) {
        const uint8_t *row = (const uint8_t *)locked.pBits + y * locked.Pitch;
        for (x = 0; x < TEST_WIDTH; ++x) {
            const uint8_t *pixel = row + x * 4;
            unsigned channel;

            if (pixel[0] != 0xff || pixel[1] != 0x00 ||
                pixel[2] != 0xff || pixel[3] != 0xff) {
                fprintf(stderr,
                        "pixel mismatch at %u,%u: %02x %02x %02x %02x\n",
                        x, y, pixel[0], pixel[1], pixel[2], pixel[3]);
                IDirect3DSurface9_UnlockRect(readback);
                goto out;
            }

            for (channel = 0; channel < 4; ++channel) {
                hash ^= pixel[channel];
                hash *= UINT64_C(1099511628211);
            }
        }
    }
    IDirect3DSurface9_UnlockRect(readback);

    printf("d3d9-smoke pixels=%u hash=%016" PRIx64 "\n",
           TEST_WIDTH * TEST_HEIGHT, hash);
    status = hash == UINT64_C(0x08e6fc36af9ca325) ? 0 : 1;

out:
    if (readback)
        IDirect3DSurface9_Release(readback);
    if (target)
        IDirect3DSurface9_Release(target);
    if (device)
        IDirect3DDevice9_Release(device);
    if (d3d)
        IDirect3D9_Release(d3d);
    if (window)
        DestroyWindow(window);
    return status;
}

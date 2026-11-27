#define COBJMACROS
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <d3d9.h>
#include <stdint.h>
#include <stdio.h>
#include "legacy_probe.h"

typedef struct {
    float x, y, z, rhw;
    float u, v;
} Vertex;

#define LEGACY_FVF (D3DFVF_XYZRHW | D3DFVF_TEX1)

static unsigned key_count;
static unsigned resize_count;
static unsigned width = 640;
static unsigned height = 360;
static int resize_pending;

static LRESULT CALLBACK window_proc(HWND window, UINT message,
                                    WPARAM wparam, LPARAM lparam)
{
    switch (message) {
    case WM_KEYDOWN:
        if (wparam == VK_SPACE)
            ++key_count;
        return 0;
    case WM_SIZE:
        if (LOWORD(lparam) && HIWORD(lparam)) {
            width = LOWORD(lparam);
            height = HIWORD(lparam);
            resize_pending = 1;
            ++resize_count;
        }
        return 0;
    case WM_CLOSE:
        DestroyWindow(window);
        return 0;
    case WM_DESTROY:
        PostQuitMessage(0);
        return 0;
    default:
        return DefWindowProcA(window, message, wparam, lparam);
    }
}

static int check_hr(const char *name, HRESULT hr)
{
    if (SUCCEEDED(hr))
        return 1;
    fprintf(stderr, "LIMEN_LEGACY_FAILED:d3d9:%s:0x%08lx\n",
            name, (unsigned long)hr);
    return 0;
}

static void fill_quad(Vertex vertices[4], unsigned w, unsigned h)
{
    vertices[0] = (Vertex){-0.5f, -0.5f, 0.5f, 1.0f, 0.0f, 0.0f};
    vertices[1] = (Vertex){(float)w - 0.5f, -0.5f, 0.5f, 1.0f, 1.0f, 0.0f};
    vertices[2] = (Vertex){-0.5f, (float)h - 0.5f, 0.5f, 1.0f, 0.0f, 1.0f};
    vertices[3] = (Vertex){(float)w - 0.5f, (float)h - 0.5f, 0.5f, 1.0f, 1.0f, 1.0f};
}

static int create_green_texture(IDirect3DDevice9 *device, IDirect3DTexture9 **texture)
{
    D3DLOCKED_RECT locked;
    unsigned y;
    if (!check_hr("CreateTexture", IDirect3DDevice9_CreateTexture(
            device, 2, 2, 1, 0, D3DFMT_A8R8G8B8, D3DPOOL_MANAGED, texture, NULL)))
        return 0;
    if (!check_hr("TextureLockRect",
                  IDirect3DTexture9_LockRect(*texture, 0, &locked, NULL, 0)))
        return 0;
    for (y = 0; y < 2; ++y) {
        uint32_t *row = (uint32_t *)((uint8_t *)locked.pBits + y * locked.Pitch);
        row[0] = 0xff00ff00u;
        row[1] = 0xff00ff00u;
    }
    IDirect3DTexture9_UnlockRect(*texture, 0);
    return 1;
}

static int draw_textured_quad(IDirect3DDevice9 *device, IDirect3DTexture9 *texture,
                              unsigned w, unsigned h)
{
    Vertex vertices[4];
    fill_quad(vertices, w, h);
    if (!check_hr("SetFVF", IDirect3DDevice9_SetFVF(device, LEGACY_FVF)) ||
        !check_hr("SetTexture", IDirect3DDevice9_SetTexture(
            device, 0, (IDirect3DBaseTexture9 *)texture)) ||
        !check_hr("SetColorOp", IDirect3DDevice9_SetTextureStageState(
            device, 0, D3DTSS_COLOROP, D3DTOP_SELECTARG1)) ||
        !check_hr("SetColorArg", IDirect3DDevice9_SetTextureStageState(
            device, 0, D3DTSS_COLORARG1, D3DTA_TEXTURE)) ||
        !check_hr("SetAlphaOp", IDirect3DDevice9_SetTextureStageState(
            device, 0, D3DTSS_ALPHAOP, D3DTOP_SELECTARG1)) ||
        !check_hr("SetAlphaArg", IDirect3DDevice9_SetTextureStageState(
            device, 0, D3DTSS_ALPHAARG1, D3DTA_TEXTURE)) ||
        !check_hr("DrawPrimitiveUP", IDirect3DDevice9_DrawPrimitiveUP(
            device, D3DPT_TRIANGLESTRIP, 2, vertices, sizeof(vertices[0]))))
        return 0;
    return 1;
}

static int verify_triangle_texture(IDirect3DDevice9 *device,
                                   IDirect3DTexture9 **texture_out)
{
    IDirect3DSurface9 *original = NULL;
    IDirect3DSurface9 *target = NULL;
    IDirect3DSurface9 *readback = NULL;
    IDirect3DTexture9 *texture = NULL;
    D3DLOCKED_RECT locked;
    D3DVIEWPORT9 viewport = {0, 0, 64, 64, 0.0f, 1.0f};
    uint32_t pixel = 0;
    int ok = 0;

    if (!create_green_texture(device, &texture) ||
        !check_hr("GetRenderTarget", IDirect3DDevice9_GetRenderTarget(device, 0, &original)) ||
        !check_hr("CreateRenderTarget", IDirect3DDevice9_CreateRenderTarget(
            device, 64, 64, D3DFMT_A8R8G8B8, D3DMULTISAMPLE_NONE, 0,
            FALSE, &target, NULL)) ||
        !check_hr("CreateOffscreenPlainSurface", IDirect3DDevice9_CreateOffscreenPlainSurface(
            device, 64, 64, D3DFMT_A8R8G8B8, D3DPOOL_SYSTEMMEM, &readback, NULL)) ||
        !check_hr("SetRenderTarget", IDirect3DDevice9_SetRenderTarget(device, 0, target)) ||
        !check_hr("SetViewport", IDirect3DDevice9_SetViewport(device, &viewport)) ||
        !check_hr("Clear", IDirect3DDevice9_Clear(device, 0, NULL, D3DCLEAR_TARGET,
                                                   0xff000000u, 1.0f, 0)) ||
        !check_hr("BeginScene", IDirect3DDevice9_BeginScene(device)))
        goto out;
    if (!draw_textured_quad(device, texture, 64, 64)) {
        IDirect3DDevice9_EndScene(device);
        goto out;
    }
    if (!check_hr("EndScene", IDirect3DDevice9_EndScene(device)) ||
        !check_hr("GetRenderTargetData", IDirect3DDevice9_GetRenderTargetData(
            device, target, readback)) ||
        !check_hr("ReadbackLockRect", IDirect3DSurface9_LockRect(
            readback, &locked, NULL, D3DLOCK_READONLY)))
        goto out;

    pixel = *(const uint32_t *)((const uint8_t *)locked.pBits + 32 * locked.Pitch + 32 * 4);
    IDirect3DSurface9_UnlockRect(readback);
    if ((pixel & 0x00ffffffu) != 0x0000ff00u) {
        fprintf(stderr, "LIMEN_LEGACY_FAILED:d3d9:texture-readback:0x%08lx\n",
                (unsigned long)pixel);
        goto out;
    }
    printf("LIMEN_D3D9_TEXTURE_READBACK_OK:pixel=0x%08lx\n",
           (unsigned long)pixel);
    ok = 1;
out:
    if (original)
        IDirect3DDevice9_SetRenderTarget(device, 0, original);
    if (readback)
        IDirect3DSurface9_Release(readback);
    if (target)
        IDirect3DSurface9_Release(target);
    if (original)
        IDirect3DSurface9_Release(original);
    if (!ok && texture) {
        IDirect3DTexture9_Release(texture);
        texture = NULL;
    }
    *texture_out = texture;
    return ok;
}

int main(void)
{
    WNDCLASSA cls = {0};
    HWND window = NULL;
    IDirect3D9 *d3d = NULL;
    IDirect3DDevice9 *device = NULL;
    IDirect3DTexture9 *texture = NULL;
    D3DPRESENT_PARAMETERS present = {0};
    D3DVIEWPORT9 viewport;
    unsigned frames = 0;
    unsigned start_keys, start_resizes;
    int status = 1;

    setvbuf(stdout, NULL, _IONBF, 0);
    if (!limen_probe_runtime("main", "d3d9.dll"))
        return 2;
    if (sizeof(void *) == 8 && !limen_spawn_i386_helper())
        return 3;

    cls.lpfnWndProc = window_proc;
    cls.hInstance = GetModuleHandleA(NULL);
    cls.lpszClassName = "LimenLegacyD3D9";
    cls.hCursor = LoadCursor(NULL, IDC_ARROW);
    if (!RegisterClassA(&cls) && GetLastError() != ERROR_CLASS_ALREADY_EXISTS)
        return 4;
    window = CreateWindowA(cls.lpszClassName, "Limen D3D9 legacy qualification",
                           WS_OVERLAPPEDWINDOW | WS_VISIBLE, 50, 50, 640, 360,
                           NULL, NULL, cls.hInstance, NULL);
    if (!window)
        return 5;
    ShowWindow(window, SW_SHOW);
    SetForegroundWindow(window);

    d3d = Direct3DCreate9(D3D_SDK_VERSION);
    if (!d3d) {
        fputs("LIMEN_LEGACY_FAILED:d3d9:Direct3DCreate9\n", stderr);
        goto out;
    }
    present.Windowed = TRUE;
    present.SwapEffect = D3DSWAPEFFECT_DISCARD;
    present.BackBufferFormat = D3DFMT_UNKNOWN;
    present.BackBufferWidth = width;
    present.BackBufferHeight = height;
    present.PresentationInterval = D3DPRESENT_INTERVAL_ONE;
    puts("LIMEN_D3D9_CREATE_DEVICE_BEGIN");
    if (!check_hr("CreateDevice", IDirect3D9_CreateDevice(
            d3d, D3DADAPTER_DEFAULT, D3DDEVTYPE_HAL, window,
            D3DCREATE_SOFTWARE_VERTEXPROCESSING, &present, &device)))
        goto out;
    if (!verify_triangle_texture(device, &texture))
        goto out;

    resize_pending = 1;
    start_keys = key_count;
    start_resizes = resize_count;
    while (frames < 180) {
        MSG message;
        while (PeekMessageA(&message, NULL, 0, 0, PM_REMOVE)) {
            TranslateMessage(&message);
            DispatchMessageA(&message);
        }
        if (resize_pending) {
            present.BackBufferWidth = width;
            present.BackBufferHeight = height;
            if (!check_hr("Reset", IDirect3DDevice9_Reset(device, &present)))
                goto out;
            resize_pending = 0;
        }
        viewport = (D3DVIEWPORT9){0, 0, width, height, 0.0f, 1.0f};
        if (!check_hr("SetViewport(main)", IDirect3DDevice9_SetViewport(device, &viewport)) ||
            !check_hr("Clear(main)", IDirect3DDevice9_Clear(
                device, 0, NULL, D3DCLEAR_TARGET, 0xff101020u, 1.0f, 0)) ||
            !check_hr("BeginScene(main)", IDirect3DDevice9_BeginScene(device)))
            goto out;
        if (!draw_textured_quad(device, texture, width, height)) {
            IDirect3DDevice9_EndScene(device);
            goto out;
        }
        if (!check_hr("EndScene(main)", IDirect3DDevice9_EndScene(device)) ||
            !check_hr("Present", IDirect3DDevice9_Present(
                device, NULL, NULL, NULL, NULL)))
            goto out;
        ++frames;
        if (frames == 30) {
            INPUT input[2] = {{0}, {0}};
            input[0].type = INPUT_KEYBOARD;
            input[0].ki.wVk = VK_SPACE;
            input[1] = input[0];
            input[1].ki.dwFlags = KEYEVENTF_KEYUP;
            if (SendInput(2, input, sizeof(INPUT)) != 2)
                goto out;
        }
        if (frames == 60)
            SetWindowPos(window, NULL, 0, 0, 800, 500, SWP_NOMOVE | SWP_NOZORDER);
        Sleep(8);
    }

    if (key_count <= start_keys || resize_count <= start_resizes) {
        fprintf(stderr, "LIMEN_LEGACY_FAILED:d3d9:events:keys=%u resizes=%u\n",
                key_count, resize_count);
        goto out;
    }
    printf("LIMEN_D3D9_WINDOW_OK:frames=%u keys=%u resizes=%u arch=%s texture=green\n",
           frames, key_count, resize_count, limen_process_arch());
    status = 0;
out:
    if (texture)
        IDirect3DTexture9_Release(texture);
    if (device)
        IDirect3DDevice9_Release(device);
    if (d3d)
        IDirect3D9_Release(d3d);
    if (window)
        DestroyWindow(window);
    return status;
}

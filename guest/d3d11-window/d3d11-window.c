/* A real Win32 window/swapchain test. --self-test automates input and resize.
 * Keep that path free of copies/readbacks, which can hide deferred-clear bugs.
 * --copy-self-test, --wait-self-test, and --readback-self-test are diagnostics.
 * This is not a game benchmark and is not a substitute for physical input tests.
 */
#define COBJMACROS
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <d3d11.h>
#include <dxgi.h>
#include <inttypes.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

static unsigned keys;
static unsigned resizes;
static unsigned width = 640;
static unsigned height = 360;
static int running = 1;
static int resize_pending;
static int host_test;
static int host_validation_active;
static unsigned host_resize_events;
static unsigned host_size1_width;
static unsigned host_size1_height;
static unsigned host_size2_width;
static unsigned host_size2_height;
static unsigned host_resize_toggle;
static unsigned host_mouse_moves;
static unsigned host_mouse_down;
static unsigned host_mouse_up;

enum { BENCHMARK_FRAMES = 600 };
static uint64_t frame_times_ns[BENCHMARK_FRAMES];
static uint64_t render_times_ns[BENCHMARK_FRAMES];
static uint64_t present_times_ns[BENCHMARK_FRAMES];

static uint64_t ticks_to_ns(LONGLONG ticks, LONGLONG frequency)
{
    return (uint64_t)(ticks / frequency) * UINT64_C(1000000000) +
           (uint64_t)(ticks % frequency) * UINT64_C(1000000000) /
               (uint64_t)frequency;
}

static LRESULT CALLBACK window_proc(HWND window, UINT message, WPARAM wparam, LPARAM lparam)
{
    switch (message) {
    case WM_MOUSEMOVE:
        if (host_test) {
            ++host_mouse_moves;
            if (host_mouse_moves == 1)
                printf("LIMEN_WINDOW_MOUSE:move x=%d y=%d\n", (short)LOWORD(lparam), (short)HIWORD(lparam));
        }
        return 0;
    case WM_LBUTTONDOWN:
    case WM_LBUTTONUP:
        if (host_test) {
            if (message == WM_LBUTTONDOWN)
                ++host_mouse_down;
            else
                ++host_mouse_up;
            printf("LIMEN_WINDOW_MOUSE:button=%s x=%d y=%d\n",
                   message == WM_LBUTTONDOWN ? "down" : "up",
                   (short)LOWORD(lparam), (short)HIWORD(lparam));
        }
        return 0;
    case WM_CLOSE:
        running = 0;
        return 0;
    case WM_KEYDOWN:
        printf("LIMEN_WINDOW_KEY:message=WM_KEYDOWN key=%u scan=%u repeat=%u ctrl=%d alt=%d shift=%d keys_before=%u\n",
               (unsigned)wparam, (unsigned)((lparam >> 16) & 255), (unsigned)(lparam & 65535),
               GetKeyState(VK_CONTROL) < 0, GetKeyState(VK_MENU) < 0, GetKeyState(VK_SHIFT) < 0, keys);
        if (wparam == VK_ESCAPE)
            running = 0;
        else if (wparam == VK_SPACE)
            ++keys;
        else if (host_test && wparam == 'R') {
            if ((host_resize_toggle++ & 1u) == 0)
                SetWindowPos(window, NULL, 0, 0, 800, 500, SWP_NOMOVE | SWP_NOZORDER);
            else
                SetWindowPos(window, NULL, 0, 0, 960, 540, SWP_NOMOVE | SWP_NOZORDER);
        }
        return 0;
    case WM_SYSKEYDOWN:
    case WM_SYSKEYUP:
        printf("LIMEN_WINDOW_KEY:message=WM_SYSKEY%s key=%u alt=%d\n",
               message == WM_SYSKEYDOWN ? "DOWN" : "UP", (unsigned)wparam, GetKeyState(VK_MENU) < 0);
        return DefWindowProcA(window, message, wparam, lparam);
    case WM_KEYUP:
        printf("LIMEN_WINDOW_KEY:message=WM_KEYUP key=%u keys=%u\n", (unsigned)wparam, keys);
        return 0;
    case WM_SIZE:
        if (LOWORD(lparam) && HIWORD(lparam)) {
            width = LOWORD(lparam);
            height = HIWORD(lparam);
            resize_pending = 1;
            ++resizes;
            if (host_validation_active) {
                if (host_resize_events == 0) {
                    host_size1_width = width;
                    host_size1_height = height;
                } else if (width != host_size1_width || height != host_size1_height) {
                    host_size2_width = width;
                    host_size2_height = height;
                }
                ++host_resize_events;
            }
        }
        return 0;
    default:
        return DefWindowProcA(window, message, wparam, lparam);
    }
}

static int check(const char *call, HRESULT result)
{
    if (SUCCEEDED(result))
        return 1;
    fprintf(stderr, "LIMEN_WINDOW_FAILED:%s:0x%08lx\n", call, (unsigned long)result);
    return 0;
}

int main(int argc, char **argv)
{
    WNDCLASSA cls = {0};
    DXGI_SWAP_CHAIN_DESC desc = {0};
    D3D_FEATURE_LEVEL feature;
    ID3D11Device *device = NULL;
    ID3D11DeviceContext *context = NULL;
    IDXGISwapChain *swapchain = NULL;
    ID3D11Texture2D *buffer = NULL;
    ID3D11Texture2D *staging = NULL;
    ID3D11Query *completion = NULL;
    ID3D11RenderTargetView *view = NULL;
    HWND window;
    unsigned frames = 0;
    int status = 1;
    int readback = argc == 2 && !strcmp(argv[1], "--readback-self-test");
    int copy_only = argc == 2 && !strcmp(argv[1], "--copy-self-test");
    int wait_only = argc == 2 && !strcmp(argv[1], "--wait-self-test");
    int automatic = readback || copy_only || wait_only ||
                    (argc == 2 && !strcmp(argv[1], "--self-test"));
    int benchmark = argc == 2 && !strcmp(argv[1], "--benchmark");
    unsigned frame_limit = benchmark ? BENCHMARK_FRAMES : 180;
    host_test = argc == 2 && !strcmp(argv[1], "--host-test");
    unsigned start_keys;
    unsigned start_resizes;
    LARGE_INTEGER frequency = {0};
    setvbuf(stdout, NULL, _IONBF, 0);
    printf("LIMEN_WINDOW_PROCESS:bits=%u host_test=%d\n", (unsigned)(sizeof(void *) * 8), host_test);
    if (benchmark && (!QueryPerformanceFrequency(&frequency) || frequency.QuadPart <= 0)) {
        fputs("LIMEN_WINDOW_FAILED:QueryPerformanceFrequency\n", stderr);
        return 1;
    }
    cls.lpfnWndProc = window_proc;
    cls.hInstance = GetModuleHandleA(NULL);
    cls.lpszClassName = "LimenD3D11Window";
    cls.hCursor = LoadCursor(NULL, IDC_ARROW);
    if (!RegisterClassA(&cls))
        return 1;
    window = CreateWindowA(cls.lpszClassName, "Limen D3D11: Space changes color, Esc exits",
                           WS_OVERLAPPEDWINDOW | WS_VISIBLE, 50, 50, 640, 360,
                           NULL, NULL, cls.hInstance, NULL);
    if (!window)
        return 1;
    ShowWindow(window, SW_SHOW);
    SetForegroundWindow(window);
    desc.BufferDesc.Width = width;
    desc.BufferDesc.Height = height;
    desc.BufferDesc.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
    desc.SampleDesc.Count = 1;
    desc.BufferUsage = DXGI_USAGE_RENDER_TARGET_OUTPUT;
    desc.BufferCount = 2;
    desc.OutputWindow = window;
    desc.Windowed = TRUE;
    desc.SwapEffect = DXGI_SWAP_EFFECT_DISCARD;
    puts("LIMEN_WINDOW_CREATE_DEVICE_BEGIN");
    fflush(stdout);
    if (!check("D3D11CreateDeviceAndSwapChain", D3D11CreateDeviceAndSwapChain(
        NULL, D3D_DRIVER_TYPE_HARDWARE, NULL, 0, NULL, 0, D3D11_SDK_VERSION,
        &desc, &swapchain, &device, &feature, &context)))
        goto out;
    start_keys = keys;
    start_resizes = resizes;
    host_validation_active = host_test;
    if (wait_only) {
        D3D11_QUERY_DESC query_desc = {D3D11_QUERY_EVENT, 0};
        if (!check("CreateQuery", ID3D11Device_CreateQuery(device, &query_desc, &completion)))
            goto out;
    }
    resize_pending = 1;
    unsigned logged_keys = UINT32_MAX;
    while (running && (!(automatic || benchmark) || frames < frame_limit)) {
        MSG msg;
        unsigned color_keys = keys;
        FLOAT color[4] = {keys % 2 ? 0.0f : 1.0f, keys % 2 ? 1.0f : 0.0f, 1.0f, 1.0f};
        LARGE_INTEGER frame_start = {0};
        LARGE_INTEGER render_end = {0};
        LARGE_INTEGER present_end = {0};
        while (PeekMessageA(&msg, NULL, 0, 0, PM_REMOVE)) {
            TranslateMessage(&msg);
            DispatchMessageA(&msg);
        }
        if (resize_pending) {
            ID3D11DeviceContext_OMSetRenderTargets(context, 0, NULL, NULL);
            if (view) { ID3D11RenderTargetView_Release(view); view = NULL; }
            if (buffer) { ID3D11Texture2D_Release(buffer); buffer = NULL; }
            if (staging) { ID3D11Texture2D_Release(staging); staging = NULL; }
            if (!check("ResizeBuffers", IDXGISwapChain_ResizeBuffers(swapchain, 2, width, height,
                                                                    DXGI_FORMAT_UNKNOWN, 0)))
                goto out;
            if (!check("GetBuffer", IDXGISwapChain_GetBuffer(swapchain, 0, &IID_ID3D11Texture2D, (void **)&buffer)))
                goto out;
            if (!check("CreateRenderTargetView", ID3D11Device_CreateRenderTargetView(device,
                (ID3D11Resource *)buffer, NULL, &view)))
                goto out;
            if (readback || copy_only) {
                D3D11_TEXTURE2D_DESC staging_desc;
                ID3D11Texture2D_GetDesc(buffer, &staging_desc);
                staging_desc.Usage = D3D11_USAGE_STAGING;
                staging_desc.BindFlags = 0;
                staging_desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ;
                staging_desc.MiscFlags = 0;
                if (!check("CreateTexture2D(staging)", ID3D11Device_CreateTexture2D(
                    device, &staging_desc, NULL, &staging)))
                    goto out;
            }
            resize_pending = 0;
        }
        if (benchmark)
            QueryPerformanceCounter(&frame_start);
        ID3D11DeviceContext_ClearRenderTargetView(context, view, color);
        if (readback || copy_only) {
            D3D11_MAPPED_SUBRESOURCE mapped;
            const uint8_t *pixel;
            ID3D11DeviceContext_CopyResource(context, (ID3D11Resource *)staging,
                                              (ID3D11Resource *)buffer);
            if (readback) {
                if (!check("Map(swapchain readback)", ID3D11DeviceContext_Map(
                    context, (ID3D11Resource *)staging, 0, D3D11_MAP_READ, 0, &mapped)))
                    goto out;
                pixel = mapped.pData;
                if (pixel[0] != (uint8_t)(color[0] * 255.0f) ||
                    pixel[1] != (uint8_t)(color[1] * 255.0f) ||
                    pixel[2] != (uint8_t)(color[2] * 255.0f) || pixel[3] != 255) {
                    fprintf(stderr,
                        "LIMEN_WINDOW_FAILED:readback:frame=%u rgba=%u,%u,%u,%u\n",
                        frames, pixel[0], pixel[1], pixel[2], pixel[3]);
                    ID3D11DeviceContext_Unmap(context, (ID3D11Resource *)staging, 0);
                    goto out;
                }
                ID3D11DeviceContext_Unmap(context, (ID3D11Resource *)staging, 0);
            }
        }
        if (wait_only) {
            HRESULT query_result;
            DWORD wait_start = GetTickCount();
            ID3D11DeviceContext_End(context, (ID3D11Asynchronous *)completion);
            ID3D11DeviceContext_Flush(context);
            do {
                query_result = ID3D11DeviceContext_GetData(context,
                    (ID3D11Asynchronous *)completion, NULL, 0, 0);
                if (GetTickCount() - wait_start > 5000) {
                    fputs("LIMEN_WINDOW_FAILED:query-timeout\n", stderr);
                    goto out;
                }
                if (query_result == S_FALSE) Sleep(1);
            } while (query_result == S_FALSE);
            if (!check("GetData(completion)", query_result)) goto out;
        }
        if (benchmark) {
            ID3D11DeviceContext_Flush(context);
            QueryPerformanceCounter(&render_end);
        }
        if (!check("Present", IDXGISwapChain_Present(swapchain, 1, 0)))
            goto out;
        if (host_test && logged_keys != color_keys) {
            printf("LIMEN_WINDOW_PRESENT:frame=%u keys=%u rgba=%.0f,%.0f,%.0f,%.0f\n",
                   frames, color_keys, color[0] * 255, color[1] * 255, color[2] * 255, color[3] * 255);
            logged_keys = color_keys;
        }
        if (benchmark) {
            QueryPerformanceCounter(&present_end);
            render_times_ns[frames] = ticks_to_ns(
                render_end.QuadPart - frame_start.QuadPart, frequency.QuadPart);
            present_times_ns[frames] = ticks_to_ns(
                present_end.QuadPart - render_end.QuadPart, frequency.QuadPart);
            frame_times_ns[frames] = ticks_to_ns(
                present_end.QuadPart - frame_start.QuadPart, frequency.QuadPart);
        }
        ++frames;
        if (automatic && frames == 30) {
            INPUT events[2] = {{0}, {0}};
            events[0].type = INPUT_KEYBOARD;
            events[0].ki.wVk = VK_SPACE;
            events[1] = events[0];
            events[1].ki.dwFlags = KEYEVENTF_KEYUP;
            if (SendInput(2, events, sizeof(INPUT)) != 2)
                goto out;
        }
        if (automatic && frames == 60)
            SetWindowPos(window, NULL, 0, 0, 800, 500, SWP_NOMOVE | SWP_NOZORDER);
        if (!benchmark)
            Sleep(10);
    }
    if (automatic && (frames != 180 || keys <= start_keys || resizes <= start_resizes)) {
        fprintf(stderr, "LIMEN_WINDOW_FAILED:events:frames=%u keys=%u resizes=%u\n", frames, keys, resizes);
        goto out;
    }
    if (host_test && (frames < 180 || keys <= start_keys || !host_mouse_moves ||
                      !host_mouse_down || !host_mouse_up || host_resize_events < 2 ||
                      !host_size2_width || !host_size2_height ||
                      (host_size1_width == host_size2_width && host_size1_height == host_size2_height))) {
        fprintf(stderr,
                "LIMEN_WINDOW_FAILED:host-events:frames=%u keys=%u resizes=%u host_resizes=%u size1=%ux%u size2=%ux%u\n",
                frames, keys, resizes, host_resize_events, host_size1_width, host_size1_height,
                host_size2_width, host_size2_height);
        goto out;
    }
    if (benchmark) {
        unsigned frame;
        printf("LIMEN_WINDOW_BENCHMARK_BEGIN frames=%u width=%u height=%u feature=0x%04x\n",
               frames, width, height, (unsigned)feature);
        for (frame = 0; frame < frames; ++frame)
            printf("LIMEN_FRAME index=%u frame_ns=%" PRIu64
                   " render_ns=%" PRIu64 " present_ns=%" PRIu64 "\n",
                   frame, frame_times_ns[frame], render_times_ns[frame],
                   present_times_ns[frame]);
        printf("LIMEN_WINDOW_BENCHMARK_OK:frames=%u feature=0x%04x\n",
               frames, (unsigned)feature);
    } else {
        printf("LIMEN_WINDOW_OK:frames=%u keys=%u resizes=%u feature=0x%04x\n",
               frames, keys, resizes, (unsigned)feature);
        if (host_test)
            printf("LIMEN_WINDOW_HOST_INPUT_OK:frames=%u keys=%u host_resizes=%u size1=%ux%u size2=%ux%u mouse_moves=%u mouse_down=%u mouse_up=%u\n",
                   frames, keys, host_resize_events, host_size1_width, host_size1_height,
                   host_size2_width, host_size2_height, host_mouse_moves, host_mouse_down, host_mouse_up);
    }
    status = 0;
out:
    if (context) ID3D11DeviceContext_ClearState(context);
    if (view) ID3D11RenderTargetView_Release(view);
    if (staging) ID3D11Texture2D_Release(staging);
    if (completion) ID3D11Query_Release(completion);
    if (buffer) ID3D11Texture2D_Release(buffer);
    if (swapchain) IDXGISwapChain_Release(swapchain);
    if (context) ID3D11DeviceContext_Release(context);
    if (device) ID3D11Device_Release(device);
    DestroyWindow(window);
    return status;
}

/* Interactive diagnostic, not a game qualification. Send real key press/release
 * pairs while moving the pointer. Never use PostMessage as an input stimulus.
 * Usage: directinput-graphics.exe d3d11|d3d12 mouse|no-mouse [seconds] [virtual-desktop]
 * The optional mouse-only SendInput stressor exercises Wine's absolute virtual
 * desktop raw-input path. Keyboard stimuli must still come from outside Windows.
 * Both buffered DirectInput and immediate state are sampled on the window thread.
 * Clear-only presentation intentionally has no staging/readback operation.
 */
#define COBJMACROS
#define WIDL_C_INLINE_WRAPPERS
#define DIRECTINPUT_VERSION 0x0800
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <dinput.h>
#include <d3d11.h>
#include <d3d12.h>
#include <dxgi1_4.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define CHECK(call) do { HRESULT hr_ = (call); if (FAILED(hr_)) { \
    fprintf(stderr, "%s failed: %08lx\n", #call, (unsigned long)hr_); exit(1); } } while (0)
static unsigned wm_down, wm_up, di_down, di_up, state_down, mouse_events;
static LRESULT CALLBACK window_proc(HWND w, UINT m, WPARAM p, LPARAM l)
{
    if (m == WM_KEYDOWN || m == WM_KEYUP) {
        if (m == WM_KEYDOWN) ++wm_down; else ++wm_up;
        printf("WM:%lu:%s:vk=%lu:foreground=%d\n", GetTickCount(),
            m == WM_KEYDOWN ? "down" : "up", (unsigned long)p, GetForegroundWindow() == w);
    }
    if (m == WM_ACTIVATEAPP) printf("ACTIVATE:%lu:%lu\n", GetTickCount(), (unsigned long)p);
    return DefWindowProcA(w, m, p, l);
}

static IDirectInputDevice8A *input_device(IDirectInput8A *di, HWND w, int mouse)
{
    IDirectInputDevice8A *d = NULL;
    CHECK(IDirectInput8_CreateDevice(di, mouse ? &GUID_SysMouse : &GUID_SysKeyboard, &d, NULL));
    CHECK(IDirectInputDevice8_SetDataFormat(d, mouse ? &c_dfDIMouse2 : &c_dfDIKeyboard));
    CHECK(IDirectInputDevice8_SetCooperativeLevel(d, w, DISCL_FOREGROUND | DISCL_NONEXCLUSIVE));
    DIPROPDWORD prop = {{sizeof(prop), sizeof(prop.diph), 0, DIPH_DEVICE}, 256};
    CHECK(IDirectInputDevice8_SetProperty(d, DIPROP_BUFFERSIZE, &prop.diph));
    CHECK(IDirectInputDevice8_Acquire(d));
    return d;
}

static void sample(IDirectInputDevice8A *d, int mouse, BYTE previous[256])
{
    DIDEVICEOBJECTDATA events[64]; DWORD count = 64;
    HRESULT hr = IDirectInputDevice8_GetDeviceData(d, sizeof(events[0]), events, &count, 0);
    if (hr == DIERR_INPUTLOST || hr == DIERR_NOTACQUIRED) {
        HRESULT acquire = IDirectInputDevice8_Acquire(d);
        printf("REACQUIRE:%lu:mouse=%d:hr=%08lx\n", GetTickCount(), mouse, (unsigned long)acquire);
        return;
    }
    CHECK(hr);
    if (hr == DI_BUFFEROVERFLOW) { fprintf(stderr, "input buffer overflow\n"); exit(1); }
    for (DWORD i = 0; i < count; ++i) {
        if (mouse) ++mouse_events;
        else if (events[i].dwData & 0x80) ++di_down; else ++di_up;
        printf("DI:%lu:mouse=%d:offset=%lu:data=%ld:sequence=%lu\n", events[i].dwTimeStamp,
            mouse, events[i].dwOfs, (long)events[i].dwData, events[i].dwSequence);
    }
    if (!mouse) {
        BYTE keys[256]; CHECK(IDirectInputDevice8_GetDeviceState(d, sizeof(keys), keys));
        for (unsigned i = 0; i < 256; ++i) {
            if ((keys[i] & 0x80) && !(previous[i] & 0x80)) {
                ++state_down; printf("STATE:%lu:down:scan=%u\n", GetTickCount(), i);
            }
        }
        memcpy(previous, keys, 256);
    }
}

int main(int argc, char **argv)
{
    if (argc < 3 || argc > 5 || (argc == 5 && strcmp(argv[4], "virtual-desktop")) ||
        (strcmp(argv[1], "d3d11") && strcmp(argv[1], "d3d12")) ||
        (strcmp(argv[2], "mouse") && strcmp(argv[2], "no-mouse"))) return 2;
    int d12 = !strcmp(argv[1], "d3d12"), mouse = !strcmp(argv[2], "mouse");
    unsigned seconds = argc >= 4 ? (unsigned)atoi(argv[3]) : 30;
    int virtual_mouse = argc == 5;
    if (virtual_mouse && !mouse) return 2;
    if (seconds < 5 || seconds > 300) return 2;
    setvbuf(stdout, NULL, _IONBF, 0);
    HINSTANCE instance = GetModuleHandleA(NULL);
    WNDCLASSA cls = {.lpfnWndProc=window_proc, .hInstance=instance, .lpszClassName="LimenDIProbe"};
    if (!RegisterClassA(&cls)) return 1;
    char title[128]; snprintf(title, sizeof(title), "Limen DirectInput %s %s", argv[1], argv[2]);
    HWND w = CreateWindowA(cls.lpszClassName, title, WS_OVERLAPPEDWINDOW,
        80, 80, 640, 400, NULL, NULL, instance, NULL);
    if (!w) return 1;
    ShowWindow(w, SW_SHOW); SetForegroundWindow(w); SetFocus(w);
    IDXGIFactory4 *factory = NULL; IDXGISwapChain1 *swap = NULL; IDXGISwapChain3 *swap3 = NULL;
    ID3D11Device *device11 = NULL; ID3D11DeviceContext *context = NULL;
    ID3D11RenderTargetView *view11[2] = {0};
    ID3D12Device *device12 = NULL; ID3D12CommandQueue *queue = NULL;
    ID3D12CommandAllocator *allocator = NULL; ID3D12GraphicsCommandList *list = NULL;
    ID3D12DescriptorHeap *heap = NULL; ID3D12Resource *buffers[2] = {0}; ID3D12Fence *fence = NULL;
    HANDLE event = NULL; UINT stride = 0; UINT64 serial = 0;
    IUnknown *producer;
    if (d12) {
        CHECK(D3D12CreateDevice(NULL, D3D_FEATURE_LEVEL_11_0, &IID_ID3D12Device, (void **)&device12));
        const D3D_FEATURE_LEVEL requested[] = {
            D3D_FEATURE_LEVEL_12_1, D3D_FEATURE_LEVEL_12_0,
            D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0,
        };
        D3D12_FEATURE_DATA_FEATURE_LEVELS levels = {
            sizeof(requested) / sizeof(requested[0]), requested, 0,
        };
        CHECK(ID3D12Device_CheckFeatureSupport(device12, D3D12_FEATURE_FEATURE_LEVELS,
            &levels, sizeof(levels)));
        printf("FEATURE_LEVEL:max=%04x\n", (unsigned)levels.MaxSupportedFeatureLevel);
        D3D12_COMMAND_QUEUE_DESC q = {.Type=D3D12_COMMAND_LIST_TYPE_DIRECT};
        CHECK(ID3D12Device_CreateCommandQueue(device12, &q, &IID_ID3D12CommandQueue, (void **)&queue));
        CHECK(ID3D12Device_CreateCommandAllocator(device12, D3D12_COMMAND_LIST_TYPE_DIRECT,
            &IID_ID3D12CommandAllocator, (void **)&allocator));
        CHECK(ID3D12Device_CreateCommandList(device12, 0, D3D12_COMMAND_LIST_TYPE_DIRECT, allocator,
            NULL, &IID_ID3D12GraphicsCommandList, (void **)&list));
        CHECK(ID3D12GraphicsCommandList_Close(list));
        D3D12_DESCRIPTOR_HEAP_DESC h = {.Type=D3D12_DESCRIPTOR_HEAP_TYPE_RTV, .NumDescriptors=2};
        CHECK(ID3D12Device_CreateDescriptorHeap(device12, &h, &IID_ID3D12DescriptorHeap, (void **)&heap));
        stride = ID3D12Device_GetDescriptorHandleIncrementSize(device12, h.Type);
        CHECK(ID3D12Device_CreateFence(device12, 0, D3D12_FENCE_FLAG_NONE, &IID_ID3D12Fence, (void **)&fence));
        event = CreateEventA(NULL, FALSE, FALSE, NULL); if (!event) return 1;
        producer = (IUnknown *)queue;
    } else {
        CHECK(D3D11CreateDevice(NULL, D3D_DRIVER_TYPE_HARDWARE, NULL, 0, NULL, 0,
            D3D11_SDK_VERSION, &device11, NULL, &context));
        producer = (IUnknown *)device11;
    }
    CHECK(CreateDXGIFactory2(0, &IID_IDXGIFactory4, (void **)&factory));
    DXGI_SWAP_CHAIN_DESC1 desc = {.Width=600,.Height=340,.Format=DXGI_FORMAT_R8G8B8A8_UNORM,
        .SampleDesc={1,0},.BufferUsage=DXGI_USAGE_RENDER_TARGET_OUTPUT,.BufferCount=2,
        .SwapEffect=DXGI_SWAP_EFFECT_FLIP_DISCARD};
    CHECK(IDXGIFactory4_CreateSwapChainForHwnd(factory, producer, w, &desc, NULL, NULL, &swap));
    CHECK(IDXGISwapChain1_QueryInterface(swap, &IID_IDXGISwapChain3, (void **)&swap3));
    D3D12_CPU_DESCRIPTOR_HANDLE handles[2] = {{0},{0}};
    for (unsigned i = 0; i < 2; ++i) {
        if (d12) {
            CHECK(IDXGISwapChain1_GetBuffer(swap, i, &IID_ID3D12Resource, (void **)&buffers[i]));
            handles[i] = ID3D12DescriptorHeap_GetCPUDescriptorHandleForHeapStart(heap);
            handles[i].ptr += i * stride;
            ID3D12Device_CreateRenderTargetView(device12, buffers[i], NULL, handles[i]);
        } else if (!i) {
            ID3D11Texture2D *t = NULL;
            CHECK(IDXGISwapChain1_GetBuffer(swap, i, &IID_ID3D11Texture2D, (void **)&t));
            CHECK(ID3D11Device_CreateRenderTargetView(device11, (ID3D11Resource *)t, NULL, &view11[i]));
            ID3D11Texture2D_Release(t);
        }
    }
    IDirectInput8A *di = NULL;
    CHECK(DirectInput8Create(instance, DIRECTINPUT_VERSION, &IID_IDirectInput8A, (void **)&di, NULL));
    IDirectInputDevice8A *keyboard = input_device(di, w, 0);
    IDirectInputDevice8A *pointer = mouse ? input_device(di, w, 1) : NULL;
    BYTE previous[256] = {0}; unsigned frames = 0;
    DWORD start = GetTickCount();
    printf("READY:api=%s:mouse=%d:seconds=%u:virtual_mouse=%d:pid=%lu:thread=%lu\n", argv[1], mouse, seconds, virtual_mouse,
        GetCurrentProcessId(), GetCurrentThreadId());
    while (GetTickCount() - start < seconds * 1000) {
        MSG msg; while (PeekMessageA(&msg, NULL, 0, 0, PM_REMOVE)) { TranslateMessage(&msg); DispatchMessageA(&msg); }
        if (virtual_mouse && !(frames % 4)) {
            POINT pt = {280 + (LONG)(frames % 40), 170}; ClientToScreen(w, &pt);
            INPUT input = {.type=INPUT_MOUSE};
            input.mi.dx = MulDiv(pt.x - GetSystemMetrics(SM_XVIRTUALSCREEN), 65535,
                GetSystemMetrics(SM_CXVIRTUALSCREEN) - 1);
            input.mi.dy = MulDiv(pt.y - GetSystemMetrics(SM_YVIRTUALSCREEN), 65535,
                GetSystemMetrics(SM_CYVIRTUALSCREEN) - 1);
            input.mi.dwFlags = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK;
            if (SendInput(1, &input, sizeof(input)) != 1) return 1;
        }
        sample(keyboard, 0, previous); if (pointer) sample(pointer, 1, previous);
        UINT i = d12 ? IDXGISwapChain3_GetCurrentBackBufferIndex(swap3) : 0;
        float color[4] = {0.05f, wm_down ? 0.5f : 0.12f, di_down ? 0.7f : 0.15f, 1};
        if (d12) {
            CHECK(ID3D12CommandAllocator_Reset(allocator));
            CHECK(ID3D12GraphicsCommandList_Reset(list, allocator, NULL));
            D3D12_RESOURCE_BARRIER b = {.Type=D3D12_RESOURCE_BARRIER_TYPE_TRANSITION};
            b.Transition.pResource=buffers[i]; b.Transition.Subresource=D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES;
            b.Transition.StateBefore=D3D12_RESOURCE_STATE_PRESENT; b.Transition.StateAfter=D3D12_RESOURCE_STATE_RENDER_TARGET;
            ID3D12GraphicsCommandList_ResourceBarrier(list, 1, &b);
            ID3D12GraphicsCommandList_ClearRenderTargetView(list, handles[i], color, 0, NULL);
            b.Transition.StateBefore=D3D12_RESOURCE_STATE_RENDER_TARGET; b.Transition.StateAfter=D3D12_RESOURCE_STATE_PRESENT;
            ID3D12GraphicsCommandList_ResourceBarrier(list, 1, &b);
            CHECK(ID3D12GraphicsCommandList_Close(list));
            ID3D12CommandList *commands[] = {(ID3D12CommandList *)list};
            ID3D12CommandQueue_ExecuteCommandLists(queue, 1, commands);
        } else ID3D11DeviceContext_ClearRenderTargetView(context, view11[i], color);
        CHECK(IDXGISwapChain1_Present(swap, 1, 0)); ++frames;
        if (d12) {
            CHECK(ID3D12CommandQueue_Signal(queue, fence, ++serial));
            CHECK(ID3D12Fence_SetEventOnCompletion(fence, serial, event));
            if (WaitForSingleObject(event, 5000) != WAIT_OBJECT_0) return 1;
        }
        Sleep(8);
    }
    printf("RESULT:api=%s:mouse=%d:frames=%u:wm_down=%u:wm_up=%u:di_down=%u:di_up=%u:state_down=%u:mouse_events=%u\n",
        argv[1], mouse, frames, wm_down, wm_up, di_down, di_up, state_down, mouse_events);
    IDirectInputDevice8_Unacquire(keyboard); IDirectInputDevice8_Release(keyboard);
    if (pointer) { IDirectInputDevice8_Unacquire(pointer); IDirectInputDevice8_Release(pointer); }
    IDirectInput8_Release(di);
    /* Process teardown owns graphics objects; input is explicitly unacquired. */
    DestroyWindow(w);
    /* Mouse acquisition is checked above. Absolute injected motion can reach
     * Wine's raw hook with zero relative deltas; that isn't keyboard failure. */
    return wm_down && wm_up && di_down && di_up && state_down ? 0 : 3;
}

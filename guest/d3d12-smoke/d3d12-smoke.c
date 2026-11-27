#define COBJMACROS
#define WIDL_C_INLINE_WRAPPERS
#define WIN32_LEAN_AND_MEAN

#include <d3d12.h>
#include <dxgi1_4.h>
#include <inttypes.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <windows.h>

enum {
    BUFFER_SIZE = 4096,
};

static int failed(const char *operation, HRESULT result)
{
    if (SUCCEEDED(result))
        return 0;

    fprintf(stderr, "%s failed: HRESULT 0x%08" PRIx32 "\n",
            operation, (uint32_t)result);
    return 1;
}

static void release_unknown(IUnknown **object)
{
    if (*object) {
        IUnknown_Release(*object);
        *object = NULL;
    }
}

#include "present-window.h"

static LRESULT CALLBACK smoke_window_proc(HWND window, UINT message,
                                          WPARAM wparam, LPARAM lparam)
{
    return DefWindowProcW(window, message, wparam, lparam);
}

static HRESULT create_buffer(ID3D12Device *device, D3D12_HEAP_TYPE heap_type,
                             D3D12_RESOURCE_STATES initial_state,
                             ID3D12Resource **resource)
{
    D3D12_HEAP_PROPERTIES heap = {
        .Type = heap_type,
        .CPUPageProperty = D3D12_CPU_PAGE_PROPERTY_UNKNOWN,
        .MemoryPoolPreference = D3D12_MEMORY_POOL_UNKNOWN,
        .CreationNodeMask = 1,
        .VisibleNodeMask = 1,
    };
    D3D12_RESOURCE_DESC desc = {
        .Dimension = D3D12_RESOURCE_DIMENSION_BUFFER,
        .Alignment = 0,
        .Width = BUFFER_SIZE,
        .Height = 1,
        .DepthOrArraySize = 1,
        .MipLevels = 1,
        .Format = DXGI_FORMAT_UNKNOWN,
        .SampleDesc = { .Count = 1, .Quality = 0 },
        .Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        .Flags = D3D12_RESOURCE_FLAG_NONE,
    };

    return ID3D12Device_CreateCommittedResource(
        device, &heap, D3D12_HEAP_FLAG_NONE, &desc, initial_state, NULL,
        &IID_ID3D12Resource, (void **)resource);
}

static unsigned query_feature_level(ID3D12Device *device)
{
    static const D3D_FEATURE_LEVEL requested[] = {
        (D3D_FEATURE_LEVEL)0xc200,
        (D3D_FEATURE_LEVEL)0xc100,
        (D3D_FEATURE_LEVEL)0xc000,
        (D3D_FEATURE_LEVEL)0xb100,
        (D3D_FEATURE_LEVEL)0xb000,
    };
    D3D12_FEATURE_DATA_FEATURE_LEVELS levels = {
        .NumFeatureLevels = sizeof(requested) / sizeof(requested[0]),
        .pFeatureLevelsRequested = requested,
        .MaxSupportedFeatureLevel = 0,
    };

    if (FAILED(ID3D12Device_CheckFeatureSupport(
            device, D3D12_FEATURE_FEATURE_LEVELS, &levels, sizeof(levels))))
        return 0;
    return (unsigned)levels.MaxSupportedFeatureLevel;
}

static unsigned query_shader_model(ID3D12Device *device)
{
    static const unsigned requested[] = {
        0x68, 0x67, 0x66, 0x65, 0x64, 0x63, 0x62, 0x61, 0x60, 0x51,
    };
    unsigned index;

    for (index = 0; index < sizeof(requested) / sizeof(requested[0]); ++index) {
        D3D12_FEATURE_DATA_SHADER_MODEL model = {
            .HighestShaderModel = (D3D_SHADER_MODEL)requested[index],
        };
        if (SUCCEEDED(ID3D12Device_CheckFeatureSupport(
                device, D3D12_FEATURE_SHADER_MODEL, &model, sizeof(model))))
            return (unsigned)model.HighestShaderModel;
    }
    return 0;
}

int main(int argc, char **argv)
{
    if (argc == 2 && !strcmp(argv[1], "--window-check")) return present_window();
    ID3D12Device *device = NULL;
    ID3D12CommandQueue *queue = NULL;
    ID3D12CommandAllocator *allocator = NULL;
    ID3D12GraphicsCommandList *list = NULL;
    ID3D12Resource *upload = NULL;
    ID3D12Resource *gpu = NULL;
    ID3D12Resource *readback = NULL;
    ID3D12Fence *fence = NULL;
    IDXGIFactory4 *factory = NULL;
    IDXGISwapChain1 *swapchain = NULL;
    HANDLE fence_event = NULL;
    HINSTANCE instance = GetModuleHandleW(NULL);
    HWND window = NULL;
    const wchar_t window_class_name[] = L"LimenD3D12SmokeWindow";
    WNDCLASSW window_class = {
        .lpfnWndProc = smoke_window_proc,
        .hInstance = instance,
        .lpszClassName = window_class_name,
    };
    ATOM window_class_atom = 0;
    D3D12_COMMAND_QUEUE_DESC queue_desc = {
        .Type = D3D12_COMMAND_LIST_TYPE_DIRECT,
        .Priority = D3D12_COMMAND_QUEUE_PRIORITY_NORMAL,
        .Flags = D3D12_COMMAND_QUEUE_FLAG_NONE,
        .NodeMask = 0,
    };
    D3D12_RANGE no_read = {0, 0};
    D3D12_RANGE full_read = {0, BUFFER_SIZE};
    D3D12_RANGE full_write = {0, BUFFER_SIZE};
    D3D12_RESOURCE_BARRIER barrier = {
        .Type = D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        .Flags = D3D12_RESOURCE_BARRIER_FLAG_NONE,
    };
    DXGI_SWAP_CHAIN_DESC1 swapchain_desc = {
        .Width = 64,
        .Height = 64,
        .Format = DXGI_FORMAT_R8G8B8A8_UNORM,
        .Stereo = FALSE,
        .SampleDesc = { .Count = 1, .Quality = 0 },
        .BufferUsage = DXGI_USAGE_RENDER_TARGET_OUTPUT,
        .BufferCount = 2,
        .Scaling = DXGI_SCALING_STRETCH,
        .SwapEffect = DXGI_SWAP_EFFECT_FLIP_DISCARD,
        .AlphaMode = DXGI_ALPHA_MODE_IGNORE,
        .Flags = 0,
    };
    ID3D12CommandList *command_lists[1];
    uint8_t *mapped = NULL;
    uint64_t hash = UINT64_C(14695981039346656037);
    HRESULT result;
    unsigned feature_level;
    unsigned shader_model;
    unsigned i;
    int status = 1;

    result = D3D12CreateDevice(NULL, (D3D_FEATURE_LEVEL)0xb000,
                               &IID_ID3D12Device, (void **)&device);
    if (failed("D3D12CreateDevice", result))
        goto out;

    feature_level = query_feature_level(device);
    shader_model = query_shader_model(device);
    if (feature_level < 0xb000) {
        fprintf(stderr, "D3D12 feature-level query returned 0x%04x\n",
                feature_level);
        goto out;
    }
    if (shader_model < 0x51) {
        fprintf(stderr, "D3D12 shader-model query returned 0x%02x\n",
                shader_model);
        goto out;
    }

    result = ID3D12Device_CreateCommandQueue(
        device, &queue_desc, &IID_ID3D12CommandQueue, (void **)&queue);
    if (failed("CreateCommandQueue", result))
        goto out;

    window_class_atom = RegisterClassW(&window_class);
    if (!window_class_atom && GetLastError() != ERROR_CLASS_ALREADY_EXISTS) {
        fprintf(stderr, "RegisterClassW failed: %lu\n", GetLastError());
        goto out;
    }
    window = CreateWindowExW(
        0, window_class_name, L"Limen D3D12 present smoke",
        WS_OVERLAPPEDWINDOW, CW_USEDEFAULT, CW_USEDEFAULT, 128, 128,
        NULL, NULL, instance, NULL);
    if (!window) {
        fprintf(stderr, "CreateWindowExW failed: %lu\n", GetLastError());
        goto out;
    }
    ShowWindow(window, SW_SHOWNOACTIVATE);
    UpdateWindow(window);

    result = CreateDXGIFactory2(0, &IID_IDXGIFactory4, (void **)&factory);
    if (failed("CreateDXGIFactory2", result))
        goto out;
    result = IDXGIFactory4_CreateSwapChainForHwnd(
        factory, (IUnknown *)queue, window, &swapchain_desc, NULL, NULL,
        &swapchain);
    if (failed("CreateSwapChainForHwnd", result))
        goto out;
    result = IDXGISwapChain1_Present(swapchain, 0, 0);
    if (failed("Present", result))
        goto out;

    result = ID3D12Device_CreateCommandAllocator(
        device, D3D12_COMMAND_LIST_TYPE_DIRECT, &IID_ID3D12CommandAllocator,
        (void **)&allocator);
    if (failed("CreateCommandAllocator", result))
        goto out;

    result = ID3D12Device_CreateCommandList(
        device, 0, D3D12_COMMAND_LIST_TYPE_DIRECT, allocator, NULL,
        &IID_ID3D12GraphicsCommandList, (void **)&list);
    if (failed("CreateCommandList", result))
        goto out;

    result = create_buffer(device, D3D12_HEAP_TYPE_UPLOAD,
                           D3D12_RESOURCE_STATE_GENERIC_READ, &upload);
    if (failed("CreateCommittedResource(upload)", result))
        goto out;
    result = create_buffer(device, D3D12_HEAP_TYPE_DEFAULT,
                           D3D12_RESOURCE_STATE_COPY_DEST, &gpu);
    if (failed("CreateCommittedResource(default)", result))
        goto out;
    result = create_buffer(device, D3D12_HEAP_TYPE_READBACK,
                           D3D12_RESOURCE_STATE_COPY_DEST, &readback);
    if (failed("CreateCommittedResource(readback)", result))
        goto out;

    result = ID3D12Resource_Map(upload, 0, &no_read, (void **)&mapped);
    if (failed("Map(upload)", result))
        goto out;
    for (i = 0; i < BUFFER_SIZE; ++i)
        mapped[i] = (uint8_t)((i * 17u + 29u) & 0xffu);
    ID3D12Resource_Unmap(upload, 0, &full_write);
    mapped = NULL;

    ID3D12GraphicsCommandList_CopyBufferRegion(
        list, gpu, 0, upload, 0, BUFFER_SIZE);
    barrier.Transition.pResource = gpu;
    barrier.Transition.Subresource = D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES;
    barrier.Transition.StateBefore = D3D12_RESOURCE_STATE_COPY_DEST;
    barrier.Transition.StateAfter = D3D12_RESOURCE_STATE_COPY_SOURCE;
    ID3D12GraphicsCommandList_ResourceBarrier(list, 1, &barrier);
    ID3D12GraphicsCommandList_CopyBufferRegion(
        list, readback, 0, gpu, 0, BUFFER_SIZE);
    result = ID3D12GraphicsCommandList_Close(list);
    if (failed("Close(command-list)", result))
        goto out;

    command_lists[0] = (ID3D12CommandList *)list;
    ID3D12CommandQueue_ExecuteCommandLists(queue, 1, command_lists);

    result = ID3D12Device_CreateFence(
        device, 0, D3D12_FENCE_FLAG_NONE, &IID_ID3D12Fence, (void **)&fence);
    if (failed("CreateFence", result))
        goto out;
    result = ID3D12CommandQueue_Signal(queue, fence, 1);
    if (failed("Signal(fence)", result))
        goto out;
    if (ID3D12Fence_GetCompletedValue(fence) < 1) {
        fence_event = CreateEventW(NULL, FALSE, FALSE, NULL);
        if (!fence_event) {
            fprintf(stderr, "CreateEventW failed: %lu\n", GetLastError());
            goto out;
        }
        result = ID3D12Fence_SetEventOnCompletion(fence, 1, fence_event);
        if (failed("SetEventOnCompletion", result))
            goto out;
        if (WaitForSingleObject(fence_event, 10000) != WAIT_OBJECT_0) {
            fprintf(stderr, "D3D12 fence did not retire within 10 seconds\n");
            goto out;
        }
    }

    result = ID3D12Resource_Map(readback, 0, &full_read, (void **)&mapped);
    if (failed("Map(readback)", result))
        goto out;
    for (i = 0; i < BUFFER_SIZE; ++i) {
        const uint8_t expected = (uint8_t)((i * 17u + 29u) & 0xffu);
        if (mapped[i] != expected) {
            fprintf(stderr, "byte mismatch at %u: %02x != %02x\n",
                    i, mapped[i], expected);
            ID3D12Resource_Unmap(readback, 0, NULL);
            mapped = NULL;
            goto out;
        }
        hash ^= mapped[i];
        hash *= UINT64_C(1099511628211);
    }
    ID3D12Resource_Unmap(readback, 0, NULL);
    mapped = NULL;

    printf("d3d12-smoke feature-level=0x%04x shader-model=0x%02x "
           "present=ok bytes=%u hash=%016" PRIx64 "\n",
           feature_level, shader_model, BUFFER_SIZE, hash);
    status = hash == UINT64_C(0x406208e429e24325) ? 0 : 1;

out:
    if (mapped && readback)
        ID3D12Resource_Unmap(readback, 0, NULL);
    if (fence_event)
        CloseHandle(fence_event);
    release_unknown((IUnknown **)&swapchain);
    release_unknown((IUnknown **)&factory);
    if (window)
        DestroyWindow(window);
    if (window_class_atom)
        UnregisterClassW(window_class_name, instance);
    release_unknown((IUnknown **)&fence);
    release_unknown((IUnknown **)&readback);
    release_unknown((IUnknown **)&gpu);
    release_unknown((IUnknown **)&upload);
    release_unknown((IUnknown **)&list);
    release_unknown((IUnknown **)&allocator);
    release_unknown((IUnknown **)&queue);
    release_unknown((IUnknown **)&device);
    return status;
}

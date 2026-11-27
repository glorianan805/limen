/* Sustained DXVK/Xwayland flip load with real pixel work. No input, readback,
 * frame-rate report or benchmark. Each gap is a correctness diagnostic. */
#define COBJMACROS
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <d3d11.h>
#include <d3dcompiler.h>
#include <dxgi.h>
#include <inttypes.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static int running = 1;
static LRESULT CALLBACK window_proc(HWND window, UINT message, WPARAM w, LPARAM l)
{
    if (message == WM_CLOSE) { running = 0; return 0; }
    return DefWindowProcA(window, message, w, l);
}

static void check(HRESULT result, const char *operation)
{
    if (FAILED(result)) {
        fprintf(stderr, "FRAME_EVENTS_FAILED:%s:0x%08" PRIx32 "\n", operation, (uint32_t)result);
        exit(1);
    }
}
#define CHECK(call) check((call), #call)
#define RELEASE(object) do { if (object) IUnknown_Release((IUnknown *)(object)); } while (0)

static ID3DBlob *compile(const char *source, const char *entry, const char *target)
{
    ID3DBlob *code = NULL, *errors = NULL;
    HRESULT result = D3DCompile(source, strlen(source), "frame-events", NULL, NULL,
                               entry, target, D3DCOMPILE_OPTIMIZATION_LEVEL3, 0, &code, &errors);
    if (errors) {
        fwrite(ID3D10Blob_GetBufferPointer(errors), 1, ID3D10Blob_GetBufferSize(errors), stderr);
        RELEASE(errors);
    }
    check(result, "D3DCompile");
    return code;
}

int main(int argc, char **argv)
{
    unsigned seconds = 300, iterations = 32, sync = 1;
    for (int i = 1; i < argc; i += 2) {
        if (i + 1 == argc) return 2;
        char *end = NULL;
        unsigned long value = strtoul(argv[i + 1], &end, 10);
        if (!end || *end) return 2;
        if (!strcmp(argv[i], "--seconds") && value >= 10 && value <= 1800) seconds = (unsigned)value;
        else if (!strcmp(argv[i], "--iterations") && value >= 1 && value <= 128) iterations = (unsigned)value;
        else if (!strcmp(argv[i], "--sync") && value <= 1) sync = (unsigned)value;
        else return 2;
    }
    setvbuf(stdout, NULL, _IONBF, 0);
    WNDCLASSA klass = {.lpfnWndProc = window_proc, .hInstance = GetModuleHandleA(NULL),
                      .lpszClassName = "LimenFrameEvents"};
    if (!RegisterClassA(&klass)) return 1;
    RECT rect = {0, 0, 960, 540};
    AdjustWindowRect(&rect, WS_OVERLAPPEDWINDOW, FALSE);
    HWND window = CreateWindowA(klass.lpszClassName, "Limen frame events", WS_OVERLAPPEDWINDOW,
                                CW_USEDEFAULT, CW_USEDEFAULT, rect.right - rect.left,
                                rect.bottom - rect.top, NULL, NULL, klass.hInstance, NULL);
    if (!window) return 1;
    DXGI_SWAP_CHAIN_DESC desc = {
        .BufferDesc = {.Width = 960, .Height = 540, .Format = DXGI_FORMAT_R8G8B8A8_UNORM},
        .SampleDesc = {.Count = 1}, .BufferUsage = DXGI_USAGE_RENDER_TARGET_OUTPUT,
        .BufferCount = 2, .OutputWindow = window, .Windowed = TRUE,
        .SwapEffect = DXGI_SWAP_EFFECT_FLIP_DISCARD,
    };
    ID3D11Device *device = NULL;
    ID3D11DeviceContext *context = NULL;
    IDXGISwapChain *swapchain = NULL;
    D3D_FEATURE_LEVEL level;
    CHECK(D3D11CreateDeviceAndSwapChain(NULL, D3D_DRIVER_TYPE_HARDWARE, NULL, 0,
        NULL, 0, D3D11_SDK_VERSION, &desc, &swapchain, &device, &level, &context));
    ID3D11Texture2D *backbuffer = NULL;
    ID3D11RenderTargetView *rtv = NULL;
    CHECK(IDXGISwapChain_GetBuffer(swapchain, 0, &IID_ID3D11Texture2D, (void **)&backbuffer));
    CHECK(ID3D11Device_CreateRenderTargetView(device, (ID3D11Resource *)backbuffer, NULL, &rtv));
    char shader[4096];
    snprintf(shader, sizeof(shader),
        "cbuffer Phase : register(b0) { float phase; float width; float height; float padding; };"
        "float4 vs(uint id:SV_VertexID):SV_Position {"
        "float2 p=float2((id<<1)&2,id&2);return float4(p*float2(2,-2)+float2(-1,1),0,1); }"
        "float4 ps(float4 p:SV_Position):SV_Target {"
        "float2 z=(p.xy/float2(width,height)-0.5)*2;"
        "float2 c=float2(sin(phase)*0.7,cos(phase)*0.5);"
        "[loop] for(uint i=0;i<%u;++i) { z=sin(float2(z.x*z.x-z.y*z.y,2*z.x*z.y)+c); }"
        "return float4(z*0.5+0.5,0.3+0.2*sin(phase),1); }", iterations);
    ID3DBlob *vs_code = compile(shader, "vs", "vs_5_0");
    ID3DBlob *ps_code = compile(shader, "ps", "ps_5_0");
    ID3D11VertexShader *vs = NULL;
    ID3D11PixelShader *ps = NULL;
    CHECK(ID3D11Device_CreateVertexShader(device, ID3D10Blob_GetBufferPointer(vs_code),
        ID3D10Blob_GetBufferSize(vs_code), NULL, &vs));
    CHECK(ID3D11Device_CreatePixelShader(device, ID3D10Blob_GetBufferPointer(ps_code),
        ID3D10Blob_GetBufferSize(ps_code), NULL, &ps));
    D3D11_BUFFER_DESC buffer_desc = {.ByteWidth = 16, .Usage = D3D11_USAGE_DEFAULT,
                                    .BindFlags = D3D11_BIND_CONSTANT_BUFFER};
    ID3D11Buffer *constants = NULL;
    CHECK(ID3D11Device_CreateBuffer(device, &buffer_desc, NULL, &constants));
    ID3D11DeviceContext_VSSetShader(context, vs, NULL, 0);
    ID3D11DeviceContext_PSSetShader(context, ps, NULL, 0);
    ID3D11DeviceContext_PSSetConstantBuffers(context, 0, 1, &constants);
    ID3D11DeviceContext_IASetPrimitiveTopology(context, D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
    D3D11_VIEWPORT viewport = {.Width = 960, .Height = 540, .MaxDepth = 1};
    ID3D11DeviceContext_RSSetViewports(context, 1, &viewport);
    ShowWindow(window, SW_SHOWNOACTIVATE);
    LARGE_INTEGER frequency, start, previous, now;
    QueryPerformanceFrequency(&frequency);
    QueryPerformanceCounter(&start);
    previous = start;
    uint64_t frame = 0, gaps = 0;
    printf("FRAME_EVENTS_START:qpc=%lld:frequency=%lld:seconds=%u:iterations=%u:sync=%u\n",
           start.QuadPart, frequency.QuadPart, seconds, iterations, sync);
    while (running) {
        MSG message;
        while (PeekMessageA(&message, NULL, 0, 0, PM_REMOVE)) {
            TranslateMessage(&message); DispatchMessageA(&message);
        }
        QueryPerformanceCounter(&now);
        double elapsed = (double)(now.QuadPart - start.QuadPart) / (double)frequency.QuadPart;
        if (elapsed >= seconds) break;
        RECT client;
        GetClientRect(window, &client);
        if (client.right > 0 && client.bottom > 0 &&
            (viewport.Width != (float)client.right || viewport.Height != (float)client.bottom)) {
            ID3D11DeviceContext_OMSetRenderTargets(context, 0, NULL, NULL);
            RELEASE(rtv); rtv = NULL;
            RELEASE(backbuffer); backbuffer = NULL;
            CHECK(IDXGISwapChain_ResizeBuffers(swapchain, 0, (UINT)client.right, (UINT)client.bottom,
                                               DXGI_FORMAT_UNKNOWN, 0));
            CHECK(IDXGISwapChain_GetBuffer(swapchain, 0, &IID_ID3D11Texture2D, (void **)&backbuffer));
            CHECK(ID3D11Device_CreateRenderTargetView(device, (ID3D11Resource *)backbuffer, NULL, &rtv));
            viewport.Width = (float)client.right;
            viewport.Height = (float)client.bottom;
            ID3D11DeviceContext_RSSetViewports(context, 1, &viewport);
            printf("FRAME_EVENTS_RESIZE:%ldx%ld\n", client.right, client.bottom);
        }
        float phase[4] = {(float)elapsed, viewport.Width, viewport.Height, 0};
        ID3D11DeviceContext_UpdateSubresource(context, (ID3D11Resource *)constants, 0, NULL, phase, 0, 0);
        ID3D11DeviceContext_OMSetRenderTargets(context, 1, &rtv, NULL);
        ID3D11DeviceContext_Draw(context, 3, 0);
        CHECK(IDXGISwapChain_Present(swapchain, sync, 0));
        QueryPerformanceCounter(&now);
        uint64_t gap_us = (uint64_t)(now.QuadPart - previous.QuadPart) * 1000000 / (uint64_t)frequency.QuadPart;
        if (gap_us > 100000) { ++gaps; }
        printf("FRAME_EVENTS_PRESENT:frame=%" PRIu64 ":qpc=%lld:gap_us=%" PRIu64 "\n", frame++, now.QuadPart, gap_us);
        previous = now;
    }
    printf("FRAME_EVENTS_COMPLETE:frames=%" PRIu64 ":gaps_over_100ms=%" PRIu64 "\n", frame, gaps);
    ID3D11DeviceContext_ClearState(context);
    RELEASE(constants); RELEASE(ps); RELEASE(vs); RELEASE(ps_code); RELEASE(vs_code);
    RELEASE(rtv); RELEASE(backbuffer); RELEASE(swapchain); RELEASE(context); RELEASE(device);
    DestroyWindow(window);
    return 0;
}

/* D3D9 arm of frame-events: GPU work and immediate Present, without input,
 * readback or FPS reporting. Compositor fullscreen is supplied by labwc. */
#define COBJMACROS
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <d3d9.h>
#include <d3dcompiler.h>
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
typedef struct { float x, y, z, rhw, u, v; } Vertex;

int main(int argc, char **argv)
{
    unsigned seconds = 300, sync = 0;
    for (int i = 1; i < argc; i += 2) {
        if (i + 1 == argc) return 2;
        char *end = NULL;
        unsigned long value = strtoul(argv[i + 1], &end, 10);
        if (!end || *end) return 2;
        if (!strcmp(argv[i], "--seconds") && value >= 10 && value <= 1800) seconds = (unsigned)value;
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
    IDirect3D9 *d3d = Direct3DCreate9(D3D_SDK_VERSION);
    if (!d3d) return 1;
    D3DPRESENT_PARAMETERS parameters = {
        .BackBufferWidth = 960, .BackBufferHeight = 540,
        .BackBufferFormat = D3DFMT_X8R8G8B8, .BackBufferCount = 2,
        .SwapEffect = D3DSWAPEFFECT_DISCARD, .hDeviceWindow = window,
        .Windowed = TRUE,
        .PresentationInterval = sync ? D3DPRESENT_INTERVAL_ONE : D3DPRESENT_INTERVAL_IMMEDIATE,
    };
    IDirect3DDevice9 *device = NULL;
    CHECK(IDirect3D9_CreateDevice(d3d, D3DADAPTER_DEFAULT, D3DDEVTYPE_HAL, window,
        D3DCREATE_HARDWARE_VERTEXPROCESSING | D3DCREATE_FPU_PRESERVE, &parameters, &device));
    char shader[4096] =
        "float4 phase:register(c0);"
        "float4 ps(float2 uv:TEXCOORD0):COLOR0 {"
        "float2 z=(uv-0.5)*2;float2 c=float2(sin(phase.x)*0.7,cos(phase.x)*0.5);";
    // Wine's bundled ps_3_0 compiler cannot lower HLSL loops. Supply the same
    // fixed work explicitly; don't change the tested translator/runtime.
    for (unsigned i = 0; i < 16; ++i)
        strcat(shader, "z=sin(float2(z.x*z.x-z.y*z.y,2*z.x*z.y)+c);");
    strcat(shader, "return float4(z*0.5+0.5,0.3+0.2*sin(phase.x),1); }");
    ID3DBlob *code = NULL, *errors = NULL;
    HRESULT compiled = D3DCompile(shader, strlen(shader), "frame-events-d3d9", NULL, NULL,
        "ps", "ps_3_0", D3DCOMPILE_OPTIMIZATION_LEVEL3, 0, &code, &errors);
    if (errors) {
        fwrite(ID3D10Blob_GetBufferPointer(errors), 1, ID3D10Blob_GetBufferSize(errors), stderr);
        ID3D10Blob_Release(errors);
    }
    CHECK(compiled);
    IDirect3DPixelShader9 *pixel = NULL;
    CHECK(IDirect3DDevice9_CreatePixelShader(device, ID3D10Blob_GetBufferPointer(code), &pixel));
    ID3D10Blob_Release(code);
    ShowWindow(window, SW_SHOWNOACTIVATE);
    LARGE_INTEGER frequency, start, previous, now;
    QueryPerformanceFrequency(&frequency);
    QueryPerformanceCounter(&start);
    previous = start;
    uint64_t frame = 0, gaps = 0;
    printf("FRAME_EVENTS_START:qpc=%lld:frequency=%lld:seconds=%u:api=d3d9:sync=%u\n",
           start.QuadPart, frequency.QuadPart, seconds, sync);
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
            (parameters.BackBufferWidth != (UINT)client.right || parameters.BackBufferHeight != (UINT)client.bottom)) {
            parameters.BackBufferWidth = (UINT)client.right;
            parameters.BackBufferHeight = (UINT)client.bottom;
            CHECK(IDirect3DDevice9_Reset(device, &parameters));
            printf("FRAME_EVENTS_RESIZE:%ldx%ld\n", client.right, client.bottom);
        }
        float w = (float)parameters.BackBufferWidth, h = (float)parameters.BackBufferHeight;
        Vertex vertices[] = {{-.5f,-.5f,0,1,0,0}, {w-.5f,-.5f,0,1,1,0},
                             {-.5f,h-.5f,0,1,0,1}, {w-.5f,h-.5f,0,1,1,1}};
        float phase[4] = {(float)elapsed, 0, 0, 0};
        CHECK(IDirect3DDevice9_SetFVF(device, D3DFVF_XYZRHW | D3DFVF_TEX1));
        CHECK(IDirect3DDevice9_SetRenderState(device, D3DRS_CULLMODE, D3DCULL_NONE));
        CHECK(IDirect3DDevice9_SetPixelShader(device, pixel));
        CHECK(IDirect3DDevice9_SetPixelShaderConstantF(device, 0, phase, 1));
        CHECK(IDirect3DDevice9_BeginScene(device));
        CHECK(IDirect3DDevice9_DrawPrimitiveUP(device, D3DPT_TRIANGLESTRIP, 2, vertices, sizeof(Vertex)));
        CHECK(IDirect3DDevice9_EndScene(device));
        CHECK(IDirect3DDevice9_Present(device, NULL, NULL, NULL, NULL));
        QueryPerformanceCounter(&now);
        uint64_t gap_us = (uint64_t)(now.QuadPart - previous.QuadPart) * 1000000 / (uint64_t)frequency.QuadPart;
        if (gap_us > 100000) ++gaps;
        printf("FRAME_EVENTS_PRESENT:frame=%" PRIu64 ":qpc=%lld:gap_us=%" PRIu64 "\n",
               frame++, now.QuadPart, gap_us);
        previous = now;
    }
    printf("FRAME_EVENTS_COMPLETE:frames=%" PRIu64 ":gaps_over_100ms=%" PRIu64 "\n", frame, gaps);
    IDirect3DPixelShader9_Release(pixel);
    IDirect3DDevice9_Release(device);
    IDirect3D9_Release(d3d);
    DestroyWindow(window);
    return 0;
}

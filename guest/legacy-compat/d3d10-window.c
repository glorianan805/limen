#define COBJMACROS
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <d3d10.h>
#include <dxgi.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include "legacy_probe.h"

typedef struct {
    float x, y;
    float u, v;
} Vertex;

typedef struct {
    ID3D10VertexShader *vs;
    ID3D10PixelShader *ps;
    ID3D10InputLayout *layout;
    ID3D10Buffer *vertices;
    ID3D10Texture2D *texture;
    ID3D10ShaderResourceView *srv;
    ID3D10SamplerState *sampler;
} Pipeline;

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
    fprintf(stderr, "LIMEN_LEGACY_FAILED:d3d10:%s:0x%08lx\n",
            name, (unsigned long)hr);
    return 0;
}

static int compile_shader(const char *source, const char *profile, ID3D10Blob **blob)
{
    ID3D10Blob *errors = NULL;
    HRESULT hr = D3D10CompileShader(source, strlen(source), "limen-legacy",
                                    NULL, NULL, "main", profile,
                                    D3D10_SHADER_ENABLE_STRICTNESS, blob, &errors);
    if (FAILED(hr)) {
        if (errors) {
            fprintf(stderr, "LIMEN_LEGACY_FAILED:d3d10:shader:%s:%.*s\n",
                    profile, (int)ID3D10Blob_GetBufferSize(errors),
                    (const char *)ID3D10Blob_GetBufferPointer(errors));
            ID3D10Blob_Release(errors);
        }
        return check_hr("D3D10CompileShader", hr);
    }
    if (errors)
        ID3D10Blob_Release(errors);
    return 1;
}

static int create_pipeline(ID3D10Device *device, Pipeline *pipeline)
{
    static const char vs_source[] =
        "struct I { float2 pos:POSITION; float2 uv:TEXCOORD0; };"
        "struct O { float4 pos:SV_Position; float2 uv:TEXCOORD0; };"
        "O main(I i) { O o; o.pos=float4(i.pos,0,1); o.uv=i.uv; return o; }";
    static const char ps_source[] =
        "Texture2D tex:register(t0); SamplerState samp:register(s0);"
        "float4 main(float4 pos:SV_Position,float2 uv:TEXCOORD0):SV_Target"
        "{ return tex.Sample(samp,uv); }";
    static const Vertex vertices[4] = {
        {-1.0f,  1.0f, 0.0f, 0.0f},
        { 1.0f,  1.0f, 1.0f, 0.0f},
        {-1.0f, -1.0f, 0.0f, 1.0f},
        { 1.0f, -1.0f, 1.0f, 1.0f},
    };
    static const uint32_t pixels[4] = {
        0xff00ff00u, 0xff00ff00u, 0xff00ff00u, 0xff00ff00u
    };
    ID3D10Blob *vs_blob = NULL;
    ID3D10Blob *ps_blob = NULL;
    D3D10_INPUT_ELEMENT_DESC elements[2] = {
        {"POSITION", 0, DXGI_FORMAT_R32G32_FLOAT, 0, 0,
         D3D10_INPUT_PER_VERTEX_DATA, 0},
        {"TEXCOORD", 0, DXGI_FORMAT_R32G32_FLOAT, 0, 8,
         D3D10_INPUT_PER_VERTEX_DATA, 0},
    };
    D3D10_BUFFER_DESC buffer_desc = {
        sizeof(vertices), D3D10_USAGE_DEFAULT, D3D10_BIND_VERTEX_BUFFER, 0, 0
    };
    D3D10_SUBRESOURCE_DATA vertex_data = {vertices, 0, 0};
    D3D10_TEXTURE2D_DESC texture_desc = {0};
    D3D10_SUBRESOURCE_DATA texture_data = {pixels, 2 * sizeof(uint32_t), 0};
    D3D10_SAMPLER_DESC sampler_desc = {0};
    int ok = 0;

    if (!compile_shader(vs_source, "vs_4_0", &vs_blob) ||
        !compile_shader(ps_source, "ps_4_0", &ps_blob))
        goto out;
    if (!check_hr("CreateVertexShader", ID3D10Device_CreateVertexShader(
            device, ID3D10Blob_GetBufferPointer(vs_blob),
            ID3D10Blob_GetBufferSize(vs_blob), &pipeline->vs)) ||
        !check_hr("CreatePixelShader", ID3D10Device_CreatePixelShader(
            device, ID3D10Blob_GetBufferPointer(ps_blob),
            ID3D10Blob_GetBufferSize(ps_blob), &pipeline->ps)) ||
        !check_hr("CreateInputLayout", ID3D10Device_CreateInputLayout(
            device, elements, 2, ID3D10Blob_GetBufferPointer(vs_blob),
            ID3D10Blob_GetBufferSize(vs_blob), &pipeline->layout)) ||
        !check_hr("CreateBuffer", ID3D10Device_CreateBuffer(
            device, &buffer_desc, &vertex_data, &pipeline->vertices)))
        goto out;

    texture_desc.Width = 2;
    texture_desc.Height = 2;
    texture_desc.MipLevels = 1;
    texture_desc.ArraySize = 1;
    texture_desc.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
    texture_desc.SampleDesc.Count = 1;
    texture_desc.Usage = D3D10_USAGE_DEFAULT;
    texture_desc.BindFlags = D3D10_BIND_SHADER_RESOURCE;
    if (!check_hr("CreateTexture2D", ID3D10Device_CreateTexture2D(
            device, &texture_desc, &texture_data, &pipeline->texture)) ||
        !check_hr("CreateShaderResourceView", ID3D10Device_CreateShaderResourceView(
            device, (ID3D10Resource *)pipeline->texture, NULL, &pipeline->srv)))
        goto out;

    sampler_desc.Filter = D3D10_FILTER_MIN_MAG_MIP_POINT;
    sampler_desc.AddressU = D3D10_TEXTURE_ADDRESS_CLAMP;
    sampler_desc.AddressV = D3D10_TEXTURE_ADDRESS_CLAMP;
    sampler_desc.AddressW = D3D10_TEXTURE_ADDRESS_CLAMP;
    sampler_desc.ComparisonFunc = D3D10_COMPARISON_NEVER;
    sampler_desc.MinLOD = 0.0f;
    sampler_desc.MaxLOD = D3D10_FLOAT32_MAX;
    if (!check_hr("CreateSamplerState", ID3D10Device_CreateSamplerState(
            device, &sampler_desc, &pipeline->sampler)))
        goto out;
    ok = 1;
out:
    if (vs_blob)
        ID3D10Blob_Release(vs_blob);
    if (ps_blob)
        ID3D10Blob_Release(ps_blob);
    return ok;
}

typedef struct {
    float position[4];
} StreamOutputVertex;

static int verify_stream_output(ID3D10Device *device, Pipeline *pipeline)
{
    static const char gs_source[] =
        "struct O { float4 pos:SV_Position; float2 uv:TEXCOORD0; };"
        "[maxvertexcount(1)]"
        "void main(point O input[1], inout PointStream<O> output)"
        "{ output.Append(input[0]); }";
    static const D3D10_SO_DECLARATION_ENTRY declaration[] = {
        {"SV_Position", 0, 0, 4, 0},
    };
    static const StreamOutputVertex expected[] = {
        {{-1.0f,  1.0f, 0.0f, 1.0f}},
        {{ 1.0f,  1.0f, 0.0f, 1.0f}},
        {{-1.0f, -1.0f, 0.0f, 1.0f}},
        {{ 1.0f, -1.0f, 0.0f, 1.0f}},
    };
    D3D10_BUFFER_DESC buffer_desc = {0};
    ID3D10Blob *gs_blob = NULL;
    ID3D10GeometryShader *gs = NULL;
    ID3D10Buffer *output = NULL;
    ID3D10Buffer *staging = NULL;
    void *mapped = NULL;
    UINT stride = sizeof(Vertex);
    UINT input_offset = 0;
    UINT output_offset = 0;
    int ok = 0;

    if (!compile_shader(gs_source, "gs_4_0", &gs_blob))
        goto out;
    if (!check_hr("CreateGeometryShaderWithStreamOutput",
                  ID3D10Device_CreateGeometryShaderWithStreamOutput(
                      device, ID3D10Blob_GetBufferPointer(gs_blob),
                      ID3D10Blob_GetBufferSize(gs_blob), declaration,
                      sizeof(declaration) / sizeof(declaration[0]),
                      sizeof(StreamOutputVertex), &gs)))
        goto out;

    buffer_desc.ByteWidth = sizeof(expected);
    buffer_desc.Usage = D3D10_USAGE_DEFAULT;
    buffer_desc.BindFlags = D3D10_BIND_STREAM_OUTPUT;
    if (!check_hr("CreateStreamOutputBuffer", ID3D10Device_CreateBuffer(
            device, &buffer_desc, NULL, &output)))
        goto out;

    buffer_desc.Usage = D3D10_USAGE_STAGING;
    buffer_desc.BindFlags = 0;
    buffer_desc.CPUAccessFlags = D3D10_CPU_ACCESS_READ;
    if (!check_hr("CreateStreamOutputStagingBuffer", ID3D10Device_CreateBuffer(
            device, &buffer_desc, NULL, &staging)))
        goto out;

    ID3D10Device_IASetInputLayout(device, pipeline->layout);
    ID3D10Device_IASetVertexBuffers(device, 0, 1, &pipeline->vertices,
                                    &stride, &input_offset);
    ID3D10Device_IASetPrimitiveTopology(device, D3D10_PRIMITIVE_TOPOLOGY_POINTLIST);
    ID3D10Device_VSSetShader(device, pipeline->vs);
    ID3D10Device_GSSetShader(device, gs);
    ID3D10Device_PSSetShader(device, NULL);
    ID3D10Device_OMSetRenderTargets(device, 0, NULL, NULL);
    ID3D10Device_SOSetTargets(device, 1, &output, &output_offset);
    ID3D10Device_Draw(device, sizeof(expected) / sizeof(expected[0]), 0);
    ID3D10Device_SOSetTargets(device, 0, NULL, NULL);

    ID3D10Device_CopyResource(device, (ID3D10Resource *)staging,
                              (ID3D10Resource *)output);
    if (!check_hr("MapStreamOutput", ID3D10Buffer_Map(
            staging, D3D10_MAP_READ, 0, &mapped)))
        goto out;
    if (memcmp(mapped, expected, sizeof(expected)) != 0) {
        const StreamOutputVertex *actual = mapped;
        fprintf(stderr,
                "LIMEN_LEGACY_FAILED:d3d10:stream-output:"
                "first=(%.3f,%.3f,%.3f,%.3f)\n",
                actual[0].position[0], actual[0].position[1],
                actual[0].position[2], actual[0].position[3]);
        ID3D10Buffer_Unmap(staging);
        mapped = NULL;
        goto out;
    }
    ID3D10Buffer_Unmap(staging);
    mapped = NULL;
    puts("LIMEN_D3D10_STREAM_OUTPUT_OK:vertices=4 stride=16");
    ok = 1;

out:
    if (mapped)
        ID3D10Buffer_Unmap(staging);
    ID3D10Device_SOSetTargets(device, 0, NULL, NULL);
    ID3D10Device_GSSetShader(device, NULL);
    if (staging)
        ID3D10Buffer_Release(staging);
    if (output)
        ID3D10Buffer_Release(output);
    if (gs)
        ID3D10GeometryShader_Release(gs);
    if (gs_blob)
        ID3D10Blob_Release(gs_blob);
    return ok;
}

static void bind_pipeline(ID3D10Device *device, Pipeline *pipeline)
{
    UINT stride = sizeof(Vertex);
    UINT offset = 0;
    ID3D10Device_IASetInputLayout(device, pipeline->layout);
    ID3D10Device_IASetVertexBuffers(device, 0, 1, &pipeline->vertices, &stride, &offset);
    ID3D10Device_IASetPrimitiveTopology(device, D3D10_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
    ID3D10Device_VSSetShader(device, pipeline->vs);
    ID3D10Device_PSSetShader(device, pipeline->ps);
    ID3D10Device_PSSetShaderResources(device, 0, 1, &pipeline->srv);
    ID3D10Device_PSSetSamplers(device, 0, 1, &pipeline->sampler);
}

static int verify_triangle_texture(ID3D10Device *device, Pipeline *pipeline)
{
    ID3D10Texture2D *target = NULL;
    ID3D10Texture2D *staging = NULL;
    ID3D10RenderTargetView *view = NULL;
    D3D10_TEXTURE2D_DESC desc = {0};
    D3D10_MAPPED_TEXTURE2D mapped;
    D3D10_VIEWPORT viewport = {0, 0, 64, 64, 0.0f, 1.0f};
    const float black[4] = {0, 0, 0, 1};
    uint32_t pixel;
    int ok = 0;

    desc.Width = 64;
    desc.Height = 64;
    desc.MipLevels = 1;
    desc.ArraySize = 1;
    desc.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
    desc.SampleDesc.Count = 1;
    desc.Usage = D3D10_USAGE_DEFAULT;
    desc.BindFlags = D3D10_BIND_RENDER_TARGET;
    if (!check_hr("CreateRenderTexture", ID3D10Device_CreateTexture2D(
            device, &desc, NULL, &target)) ||
        !check_hr("CreateRenderTargetView", ID3D10Device_CreateRenderTargetView(
            device, (ID3D10Resource *)target, NULL, &view)))
        goto out;

    desc.Usage = D3D10_USAGE_STAGING;
    desc.BindFlags = 0;
    desc.CPUAccessFlags = D3D10_CPU_ACCESS_READ;
    if (!check_hr("CreateStagingTexture", ID3D10Device_CreateTexture2D(
            device, &desc, NULL, &staging)))
        goto out;

    ID3D10Device_OMSetRenderTargets(device, 1, &view, NULL);
    ID3D10Device_RSSetViewports(device, 1, &viewport);
    ID3D10Device_ClearRenderTargetView(device, view, black);
    bind_pipeline(device, pipeline);
    ID3D10Device_Draw(device, 4, 0);
    ID3D10Device_CopyResource(device, (ID3D10Resource *)staging,
                              (ID3D10Resource *)target);
    if (!check_hr("Map", ID3D10Texture2D_Map(staging, 0, D3D10_MAP_READ, 0, &mapped)))
        goto out;
    pixel = *(const uint32_t *)((const uint8_t *)mapped.pData + 32 * mapped.RowPitch + 32 * 4);
    ID3D10Texture2D_Unmap(staging, 0);
    if ((pixel & 0x00ffffffu) != 0x0000ff00u) {
        fprintf(stderr, "LIMEN_LEGACY_FAILED:d3d10:texture-readback:0x%08lx\n",
                (unsigned long)pixel);
        goto out;
    }
    printf("LIMEN_D3D10_TEXTURE_READBACK_OK:pixel=0x%08lx\n",
           (unsigned long)pixel);
    ok = 1;
out:
    ID3D10Device_OMSetRenderTargets(device, 0, NULL, NULL);
    if (view)
        ID3D10RenderTargetView_Release(view);
    if (staging)
        ID3D10Texture2D_Release(staging);
    if (target)
        ID3D10Texture2D_Release(target);
    return ok;
}

static ID3D10RenderTargetView *swapchain_view(ID3D10Device *device,
                                              IDXGISwapChain *swapchain)
{
    ID3D10Texture2D *buffer = NULL;
    ID3D10RenderTargetView *view = NULL;
    if (!check_hr("GetBuffer", IDXGISwapChain_GetBuffer(
            swapchain, 0, &IID_ID3D10Texture2D, (void **)&buffer)))
        return NULL;
    if (!check_hr("CreateSwapchainRTV", ID3D10Device_CreateRenderTargetView(
            device, (ID3D10Resource *)buffer, NULL, &view))) {
        ID3D10Texture2D_Release(buffer);
        return NULL;
    }
    ID3D10Texture2D_Release(buffer);
    return view;
}

static void release_pipeline(Pipeline *pipeline)
{
    if (pipeline->sampler) ID3D10SamplerState_Release(pipeline->sampler);
    if (pipeline->srv) ID3D10ShaderResourceView_Release(pipeline->srv);
    if (pipeline->texture) ID3D10Texture2D_Release(pipeline->texture);
    if (pipeline->vertices) ID3D10Buffer_Release(pipeline->vertices);
    if (pipeline->layout) ID3D10InputLayout_Release(pipeline->layout);
    if (pipeline->ps) ID3D10PixelShader_Release(pipeline->ps);
    if (pipeline->vs) ID3D10VertexShader_Release(pipeline->vs);
}

int main(int argc, char **argv)
{
    WNDCLASSA cls = {0};
    HWND window = NULL;
    IDXGISwapChain *swapchain = NULL;
    ID3D10Device *device = NULL;
    ID3D10RenderTargetView *view = NULL;
    DXGI_SWAP_CHAIN_DESC swap_desc = {0};
    Pipeline pipeline = {0};
    unsigned frames = 0;
    unsigned start_keys, start_resizes;
    int stream_output_only = argc == 2 && !strcmp(argv[1], "--stream-output-only");
    int status = 1;

    setvbuf(stdout, NULL, _IONBF, 0);
    if (argc > 1 && !stream_output_only) {
        fprintf(stderr, "LIMEN_LEGACY_FAILED:d3d10:unsupported-arguments\n");
        return 3;
    }
    if (!limen_probe_runtime("main", "d3d10.dll") ||
        !limen_probe_system_dll("d3d10core.dll") ||
        !limen_probe_system_dll("dxgi.dll"))
        return 2;

    cls.lpfnWndProc = window_proc;
    cls.hInstance = GetModuleHandleA(NULL);
    cls.lpszClassName = "LimenLegacyD3D10";
    cls.hCursor = LoadCursor(NULL, IDC_ARROW);
    if (!RegisterClassA(&cls) && GetLastError() != ERROR_CLASS_ALREADY_EXISTS)
        return 4;
    window = CreateWindowA(cls.lpszClassName, "Limen D3D10 legacy qualification",
                           WS_OVERLAPPEDWINDOW | WS_VISIBLE, 50, 50, 640, 360,
                           NULL, NULL, cls.hInstance, NULL);
    if (!window)
        return 5;
    ShowWindow(window, SW_SHOW);
    SetForegroundWindow(window);

    swap_desc.BufferDesc.Width = width;
    swap_desc.BufferDesc.Height = height;
    swap_desc.BufferDesc.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
    swap_desc.SampleDesc.Count = 1;
    swap_desc.BufferUsage = DXGI_USAGE_RENDER_TARGET_OUTPUT;
    swap_desc.BufferCount = 2;
    swap_desc.OutputWindow = window;
    swap_desc.Windowed = TRUE;
    swap_desc.SwapEffect = DXGI_SWAP_EFFECT_DISCARD;
    puts("LIMEN_D3D10_CREATE_DEVICE_BEGIN");
    if (!check_hr("D3D10CreateDeviceAndSwapChain", D3D10CreateDeviceAndSwapChain(
            NULL, D3D10_DRIVER_TYPE_HARDWARE, NULL, 0, D3D10_SDK_VERSION,
            &swap_desc, &swapchain, &device)))
        goto out;
    if (!create_pipeline(device, &pipeline) ||
        !verify_stream_output(device, &pipeline))
        goto out;
    if (stream_output_only) {
        puts("LIMEN_D3D10_STREAM_OUTPUT_ONLY_OK");
        status = 0;
        goto out;
    }
    if (!verify_triangle_texture(device, &pipeline))
        goto out;

    view = swapchain_view(device, swapchain);
    if (!view)
        goto out;
    resize_pending = 0;
    start_keys = key_count;
    start_resizes = resize_count;
    while (frames < 180) {
        MSG message;
        D3D10_VIEWPORT viewport;
        const float clear[4] = {0.05f, 0.05f, 0.1f, 1.0f};
        while (PeekMessageA(&message, NULL, 0, 0, PM_REMOVE)) {
            TranslateMessage(&message);
            DispatchMessageA(&message);
        }
        if (resize_pending) {
            ID3D10Device_OMSetRenderTargets(device, 0, NULL, NULL);
            ID3D10RenderTargetView_Release(view);
            view = NULL;
            if (!check_hr("ResizeBuffers", IDXGISwapChain_ResizeBuffers(
                    swapchain, 0, width, height, DXGI_FORMAT_UNKNOWN, 0)))
                goto out;
            view = swapchain_view(device, swapchain);
            if (!view)
                goto out;
            resize_pending = 0;
        }
        viewport.TopLeftX = 0;
        viewport.TopLeftY = 0;
        viewport.Width = width;
        viewport.Height = height;
        viewport.MinDepth = 0.0f;
        viewport.MaxDepth = 1.0f;
        ID3D10Device_OMSetRenderTargets(device, 1, &view, NULL);
        ID3D10Device_RSSetViewports(device, 1, &viewport);
        ID3D10Device_ClearRenderTargetView(device, view, clear);
        bind_pipeline(device, &pipeline);
        ID3D10Device_Draw(device, 4, 0);
        if (!check_hr("Present", IDXGISwapChain_Present(swapchain, 1, 0)))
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
        fprintf(stderr, "LIMEN_LEGACY_FAILED:d3d10:events:keys=%u resizes=%u\n",
                key_count, resize_count);
        goto out;
    }
    printf("LIMEN_D3D10_WINDOW_OK:frames=%u keys=%u resizes=%u arch=%s texture=green\n",
           frames, key_count, resize_count, limen_process_arch());
    status = 0;
out:
    if (view)
        ID3D10RenderTargetView_Release(view);
    if (device)
        ID3D10Device_ClearState(device);
    release_pipeline(&pipeline);
    if (swapchain)
        IDXGISwapChain_Release(swapchain);
    if (device)
        ID3D10Device_Release(device);
    if (window)
        DestroyWindow(window);
    return status;
}

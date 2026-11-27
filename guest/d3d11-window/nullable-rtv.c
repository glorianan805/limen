/* Neptune regression: an empty OM slot must return NULL, not a fake view. */
#define COBJMACROS
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <d3d11.h>
#include <stdio.h>

int main(void)
{
    HWND window = CreateWindowExA(0, "STATIC", "Nullable RTV regression",
        WS_OVERLAPPEDWINDOW | WS_VISIBLE, 0, 0, 640, 360, NULL, NULL, NULL, NULL);
    DXGI_SWAP_CHAIN_DESC desc = {0};
    desc.BufferDesc.Width = 640;
    desc.BufferDesc.Height = 360;
    desc.BufferDesc.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
    desc.SampleDesc.Count = 1;
    desc.BufferUsage = DXGI_USAGE_RENDER_TARGET_OUTPUT;
    desc.BufferCount = 2;
    desc.OutputWindow = window;
    desc.Windowed = TRUE;
    desc.SwapEffect = DXGI_SWAP_EFFECT_DISCARD;
    ID3D11Device *device = NULL;
    ID3D11DeviceContext *context = NULL;
    IDXGISwapChain *swapchain = NULL;
    ID3D11Texture2D *texture = NULL;
    ID3D11RenderTargetView *view = NULL;
    HRESULT hr = D3D11CreateDeviceAndSwapChain(NULL, D3D_DRIVER_TYPE_HARDWARE,
        NULL, 0, NULL, 0, D3D11_SDK_VERSION, &desc, &swapchain, &device,
        NULL, &context);
    if (FAILED(hr)) return 2;
    hr = IDXGISwapChain_GetBuffer(swapchain, 0, &IID_ID3D11Texture2D, (void **)&texture);
    if (FAILED(hr)) return 2;
    hr = ID3D11Device_CreateRenderTargetView(device, (ID3D11Resource *)texture, NULL, &view);
    if (FAILED(hr)) return 2;

    unsigned failures = 0;
    ID3D11DeviceContext_OMSetRenderTargets(context, 1, &view, NULL);
    ID3D11RenderTargetView *outputs[8] = {0};
    ID3D11DepthStencilView *depth = NULL;
    ID3D11DeviceContext_OMGetRenderTargets(context, 8, outputs, &depth);
    for (unsigned i = 0; i < 8; i++) {
        const int expected = i == 0;
        const int actual = outputs[i] != NULL;
        printf("LIMEN_NULLABLE_RTV:bound slot=%u expected=%d actual=%d\n", i, expected, actual);
        failures += expected != actual;
        if (outputs[i]) ID3D11RenderTargetView_Release(outputs[i]);
    }
    printf("LIMEN_NULLABLE_RTV:depth expected=0 actual=%d\n", depth != NULL);
    failures += depth != NULL;
    if (depth) ID3D11DepthStencilView_Release(depth);
    ID3D11DeviceContext_OMSetRenderTargets(context, 0, NULL, NULL);
    ID3D11DeviceContext_OMGetRenderTargets(context, 8, outputs, NULL);
    for (unsigned i = 0; i < 8; i++) {
        printf("LIMEN_NULLABLE_RTV:empty slot=%u expected=0 actual=%d\n", i, outputs[i] != NULL);
        failures += outputs[i] != NULL;
        if (outputs[i]) ID3D11RenderTargetView_Release(outputs[i]);
    }
    ID3D11DeviceContext_OMGetRenderTargets(context, 0, NULL, NULL);
    printf("LIMEN_NULLABLE_RTV:failures=%u\n", failures);
    fflush(stdout);
    const FLOAT color[4] = {0.1f, 0.3f, 0.8f, 1.0f};
    for (unsigned frame = 0; frame < 300; frame++) {
        MSG msg;
        while (PeekMessageA(&msg, NULL, 0, 0, PM_REMOVE)) DispatchMessageA(&msg);
        ID3D11DeviceContext_ClearRenderTargetView(context, view, color);
        IDXGISwapChain_Present(swapchain, 0, 0);
        Sleep(16);
    }
    ID3D11RenderTargetView_Release(view);
    ID3D11Texture2D_Release(texture);
    IDXGISwapChain_Release(swapchain);
    ID3D11DeviceContext_Release(context);
    ID3D11Device_Release(device);
    DestroyWindow(window);
    return failures != 0;
}

/* Offscreen diagnostic: D3D11 KEEP bindings survive Neptune serialization. */
#define COBJMACROS
#include <d3d11.h>
#include <stdint.h>
#include <stdio.h>

int main(int argc, char **argv)
{
    FILE *result = argc > 1 ? fopen(argv[1], "w") : stdout;
    if (!result) return 1;
    ID3D11Device *device = NULL;
    ID3D11DeviceContext *context = NULL;
    ID3D11Texture2D *texture = NULL, *staging = NULL;
    ID3D11RenderTargetView *view = NULL, *observed = NULL;
    HRESULT hr = D3D11CreateDevice(NULL, D3D_DRIVER_TYPE_HARDWARE, NULL, 0,
                                 NULL, 0, D3D11_SDK_VERSION, &device, NULL, &context);
    if (FAILED(hr)) { fprintf(result, "FAIL device=%08lx\n", (unsigned long)hr); return 2; }
    D3D11_TEXTURE2D_DESC desc = {0};
    desc.Width = desc.Height = 64;
    desc.MipLevels = desc.ArraySize = 1;
    desc.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
    desc.SampleDesc.Count = 1;
    desc.BindFlags = D3D11_BIND_RENDER_TARGET;
    hr = ID3D11Device_CreateTexture2D(device, &desc, NULL, &texture);
    if (FAILED(hr)) return 3;
    hr = ID3D11Device_CreateRenderTargetView(device, (ID3D11Resource *)texture, NULL, &view);
    if (FAILED(hr)) return 4;
    const float green[4] = {0, 1, 0, 1};
    for (unsigned i = 0; i < 64; ++i) {
        ID3D11DeviceContext_OMSetRenderTargets(context, 1, &view, NULL);
        ID3D11DeviceContext_OMSetRenderTargetsAndUnorderedAccessViews(
            context, D3D11_KEEP_RENDER_TARGETS_AND_DEPTH_STENCIL, NULL, NULL, 0, 0, NULL, NULL);
        ID3D11DeviceContext_OMGetRenderTargets(context, 1, &observed, NULL);
        if (!observed) { fprintf(result, "FAIL KEEP RTV iteration=%u\n", i); return 5; }
        ID3D11DeviceContext_ClearRenderTargetView(context, observed, green);
        ID3D11RenderTargetView_Release(observed);
        observed = NULL;
        ID3D11DeviceContext_OMSetRenderTargetsAndUnorderedAccessViews(
            context, 0, NULL, NULL, 0, D3D11_KEEP_UNORDERED_ACCESS_VIEWS, NULL, NULL);
        ID3D11DeviceContext_OMGetRenderTargets(context, 1, &observed, NULL);
        if (observed) { fprintf(result, "FAIL unbind RTV iteration=%u\n", i); return 6; }
    }
    desc.BindFlags = 0;
    desc.Usage = D3D11_USAGE_STAGING;
    desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ;
    hr = ID3D11Device_CreateTexture2D(device, &desc, NULL, &staging);
    if (FAILED(hr)) return 7;
    ID3D11DeviceContext_CopyResource(context, (ID3D11Resource *)staging, (ID3D11Resource *)texture);
    D3D11_MAPPED_SUBRESOURCE mapped = {0};
    hr = ID3D11DeviceContext_Map(context, (ID3D11Resource *)staging, 0, D3D11_MAP_READ, 0, &mapped);
    if (FAILED(hr)) return 8;
    for (unsigned y = 0; y < 64; ++y) {
        const uint32_t *row = (const uint32_t *)((const char *)mapped.pData + y * mapped.RowPitch);
        for (unsigned x = 0; x < 64; ++x)
            if (row[x] != UINT32_C(0xff00ff00)) { fprintf(result, "FAIL pixel=%u,%u\n", x, y); return 9; }
    }
    ID3D11DeviceContext_Unmap(context, (ID3D11Resource *)staging, 0);
    ID3D11DeviceContext_ClearState(context);
    ID3D11Texture2D_Release(staging);
    ID3D11RenderTargetView_Release(view);
    ID3D11Texture2D_Release(texture);
    ID3D11DeviceContext_Release(context);
    ID3D11Device_Release(device);
    fprintf(result, "PASS KEEP pairs=64 checked_green_pixels=4096\n");
    if (result != stdout) fclose(result);
    return 0;
}

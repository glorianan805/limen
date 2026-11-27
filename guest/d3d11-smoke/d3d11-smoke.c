#define COBJMACROS
#define WIN32_LEAN_AND_MEAN

#include <d3d11.h>
#include <inttypes.h>
#include <stdint.h>
#include <stdio.h>

enum {
    TEST_WIDTH = 64,
    TEST_HEIGHT = 64,
};

static void release_unknown(IUnknown **object)
{
    if (*object) {
        IUnknown_Release(*object);
        *object = NULL;
    }
}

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
    ID3D11Device *device = NULL;
    ID3D11DeviceContext *context = NULL;
    ID3D11Texture2D *target = NULL;
    ID3D11Texture2D *staging = NULL;
    ID3D11RenderTargetView *view = NULL;
    D3D_FEATURE_LEVEL feature_level = 0;
    D3D11_TEXTURE2D_DESC target_desc = {
        .Width = TEST_WIDTH,
        .Height = TEST_HEIGHT,
        .MipLevels = 1,
        .ArraySize = 1,
        .Format = DXGI_FORMAT_R8G8B8A8_UNORM,
        .SampleDesc = { .Count = 1, .Quality = 0 },
        .Usage = D3D11_USAGE_DEFAULT,
        .BindFlags = D3D11_BIND_RENDER_TARGET,
    };
    D3D11_TEXTURE2D_DESC staging_desc = target_desc;
    D3D11_MAPPED_SUBRESOURCE mapped = {0};
    const FLOAT clear[4] = {1.0f, 0.0f, 1.0f, 1.0f};
    uint64_t hash = UINT64_C(14695981039346656037);
    HRESULT result;
    unsigned x;
    unsigned y;
    int status = 1;

    result = D3D11CreateDevice(NULL, D3D_DRIVER_TYPE_HARDWARE, NULL, 0,
                               NULL, 0, D3D11_SDK_VERSION, &device,
                               &feature_level, &context);
    if (failed("D3D11CreateDevice", result))
        goto out;

    result = ID3D11Device_CreateTexture2D(device, &target_desc, NULL, &target);
    if (failed("CreateTexture2D(target)", result))
        goto out;

    result = ID3D11Device_CreateRenderTargetView(device,
                                                  (ID3D11Resource *)target,
                                                  NULL, &view);
    if (failed("CreateRenderTargetView", result))
        goto out;

    staging_desc.Usage = D3D11_USAGE_STAGING;
    staging_desc.BindFlags = 0;
    staging_desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ;
    result = ID3D11Device_CreateTexture2D(device, &staging_desc, NULL, &staging);
    if (failed("CreateTexture2D(staging)", result))
        goto out;

    ID3D11DeviceContext_ClearRenderTargetView(context, view, clear);
    ID3D11DeviceContext_CopyResource(context, (ID3D11Resource *)staging,
                                    (ID3D11Resource *)target);
    result = ID3D11DeviceContext_Map(context, (ID3D11Resource *)staging, 0,
                                     D3D11_MAP_READ, 0, &mapped);
    if (failed("Map(staging)", result))
        goto out;

    for (y = 0; y < TEST_HEIGHT; ++y) {
        const uint8_t *row = (const uint8_t *)mapped.pData + y * mapped.RowPitch;
        for (x = 0; x < TEST_WIDTH; ++x) {
            const uint8_t *pixel = row + x * 4;
            unsigned channel;

            if (pixel[0] != 0xff || pixel[1] != 0x00 ||
                pixel[2] != 0xff || pixel[3] != 0xff) {
                fprintf(stderr,
                        "pixel mismatch at %u,%u: %02x %02x %02x %02x\n",
                        x, y, pixel[0], pixel[1], pixel[2], pixel[3]);
                ID3D11DeviceContext_Unmap(context,
                                          (ID3D11Resource *)staging, 0);
                goto out;
            }

            for (channel = 0; channel < 4; ++channel) {
                hash ^= pixel[channel];
                hash *= UINT64_C(1099511628211);
            }
        }
    }
    ID3D11DeviceContext_Unmap(context, (ID3D11Resource *)staging, 0);
    ID3D11DeviceContext_Flush(context);

    printf("d3d11-smoke feature-level=0x%04x pixels=%u hash=%016" PRIx64 "\n",
           (unsigned)feature_level, TEST_WIDTH * TEST_HEIGHT, hash);
    status = hash == UINT64_C(0x08e6fc36af9ca325) ? 0 : 1;

out:
    if (context)
        ID3D11DeviceContext_ClearState(context);
    release_unknown((IUnknown **)&view);
    release_unknown((IUnknown **)&staging);
    release_unknown((IUnknown **)&target);
    release_unknown((IUnknown **)&context);
    release_unknown((IUnknown **)&device);
    return status;
}

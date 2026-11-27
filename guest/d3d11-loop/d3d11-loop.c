#define COBJMACROS
#define WIN32_LEAN_AND_MEAN

#include <d3d11.h>
#include <inttypes.h>
#include <stdint.h>
#include <stdio.h>
#include <windows.h>

enum {
    TEST_WIDTH = 640,
    TEST_HEIGHT = 360,
    TEST_FRAMES = 600,
    TARGET_FPS = 60,
};

static uint64_t frame_times_ns[TEST_FRAMES];
static uint64_t render_times_ns[TEST_FRAMES];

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

static uint64_t ticks_to_ns(LONGLONG ticks, LONGLONG frequency)
{
    return (uint64_t)(ticks / frequency) * UINT64_C(1000000000) +
           (uint64_t)(ticks % frequency) * UINT64_C(1000000000) /
               (uint64_t)frequency;
}

static void hash_byte(uint64_t *hash, uint8_t value)
{
    *hash ^= value;
    *hash *= UINT64_C(1099511628211);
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
    LARGE_INTEGER frequency;
    LARGE_INTEGER loop_start;
    LARGE_INTEGER frame_start;
    LARGE_INTEGER render_end;
    LARGE_INTEGER frame_end;
    uint64_t observed_hash = UINT64_C(14695981039346656037);
    uint64_t expected_hash = UINT64_C(14695981039346656037);
    HRESULT result;
    unsigned frame;
    int status = 1;

    setvbuf(stdout, NULL, _IONBF, 0);
    if (!QueryPerformanceFrequency(&frequency) || frequency.QuadPart <= 0) {
        fputs("QueryPerformanceFrequency failed\n", stderr);
        goto out;
    }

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

    QueryPerformanceCounter(&loop_start);
    for (frame = 0; frame < TEST_FRAMES; ++frame) {
        const uint8_t expected[4] = {
            frame % 2 ? 0x00 : 0xff,
            frame % 2 ? 0xff : 0x00,
            0xff,
            0xff,
        };
        const FLOAT clear[4] = {
            frame % 2 ? 0.0f : 1.0f,
            frame % 2 ? 1.0f : 0.0f,
            1.0f,
            1.0f,
        };
        unsigned samples = frame % TARGET_FPS == 0 ? TEST_WIDTH * TEST_HEIGHT : 1;
        unsigned sample;
        LONGLONG deadline;

        QueryPerformanceCounter(&frame_start);
        ID3D11DeviceContext_ClearRenderTargetView(context, view, clear);
        ID3D11DeviceContext_CopyResource(context, (ID3D11Resource *)staging,
                                        (ID3D11Resource *)target);
        result = ID3D11DeviceContext_Map(context, (ID3D11Resource *)staging, 0,
                                         D3D11_MAP_READ, 0, &mapped);
        if (failed("Map(staging)", result))
            goto out;

        for (sample = 0; sample < samples; ++sample) {
            unsigned x = sample % TEST_WIDTH;
            unsigned y = sample / TEST_WIDTH;
            const uint8_t *pixel =
                (const uint8_t *)mapped.pData + y * mapped.RowPitch + x * 4;
            unsigned channel;
            for (channel = 0; channel < 4; ++channel) {
                if (pixel[channel] != expected[channel]) {
                    fprintf(stderr,
                            "frame %u pixel mismatch at %u,%u channel %u: %02x != %02x\n",
                            frame, x, y, channel, pixel[channel], expected[channel]);
                    ID3D11DeviceContext_Unmap(context,
                                              (ID3D11Resource *)staging, 0);
                    goto out;
                }
                hash_byte(&observed_hash, pixel[channel]);
                hash_byte(&expected_hash, expected[channel]);
            }
        }
        ID3D11DeviceContext_Unmap(context, (ID3D11Resource *)staging, 0);
        ID3D11DeviceContext_Flush(context);
        QueryPerformanceCounter(&render_end);
        render_times_ns[frame] =
            ticks_to_ns(render_end.QuadPart - frame_start.QuadPart,
                        frequency.QuadPart);

        deadline = loop_start.QuadPart +
                   ((LONGLONG)(frame + 1) * frequency.QuadPart) / TARGET_FPS;
        do {
            QueryPerformanceCounter(&frame_end);
            if (deadline - frame_end.QuadPart > frequency.QuadPart / 500)
                Sleep(1);
            else
                SwitchToThread();
        } while (frame_end.QuadPart < deadline);
        frame_times_ns[frame] =
            ticks_to_ns(frame_end.QuadPart - frame_start.QuadPart,
                        frequency.QuadPart);
    }

    if (observed_hash != expected_hash) {
        fprintf(stderr, "aggregate hash mismatch: %016" PRIx64 " != %016" PRIx64 "\n",
                observed_hash, expected_hash);
        goto out;
    }

    printf("LIMEN_D3D11_LOOP_BEGIN frames=%u width=%u height=%u target_fps=%u feature_level=0x%04x\n",
           TEST_FRAMES, TEST_WIDTH, TEST_HEIGHT, TARGET_FPS,
           (unsigned)feature_level);
    for (frame = 0; frame < TEST_FRAMES; ++frame)
        printf("LIMEN_FRAME index=%u frame_ns=%" PRIu64 " render_ns=%" PRIu64 "\n",
               frame, frame_times_ns[frame], render_times_ns[frame]);
    printf("LIMEN_D3D11_LOOP_OK hash=%016" PRIx64 "\n", observed_hash);
    status = 0;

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

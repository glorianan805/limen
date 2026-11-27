/* Offscreen diagnostic: real query completion, reuse, and COM teardown. */
#define COBJMACROS
#define INITGUID
#include <d3d11.h>
#include <d3d11_4.h>
#include <stdint.h>
#include <stdio.h>

int main(int argc, char **argv)
{
    FILE *out = argc > 1 ? fopen(argv[1], "w") : stdout;
    if (!out) return 1;
    ID3D11Device *device = NULL;
    ID3D11DeviceContext *context = NULL;
    HRESULT hr = D3D11CreateDevice(NULL, D3D_DRIVER_TYPE_HARDWARE, NULL, 0,
                                 NULL, 0, D3D11_SDK_VERSION, &device, NULL, &context);
    if (FAILED(hr)) { fprintf(out, "FAIL device=%08lx\n", (unsigned long)hr); return 2; }
    ID3D11Device5 *device5 = NULL;
    hr = ID3D11Device_QueryInterface(device, &IID_ID3D11Device5, (void **)&device5);
    if (FAILED(hr)) return 5;
    for (unsigned i = 0; i < 64; i++) {
        ID3D11Fence *fence = NULL;
        hr = ID3D11Device5_CreateFence(device5, 0, D3D11_FENCE_FLAG_NONE,
                                     &IID_ID3D11Fence, (void **)&fence);
        if (FAILED(hr) || !fence) { fprintf(out, "FAIL fence=%08lx\n", (unsigned long)hr); return 6; }
        if (ID3D11Fence_Release(fence) != 0) return 7;
    }
    ID3D11Device5_Release(device5);
    for (unsigned i = 0; i < 4096; i++) {
        D3D11_QUERY_DESC desc = { i & 1 ? D3D11_QUERY_OCCLUSION : D3D11_QUERY_EVENT, 0 };
        ID3D11Query *query = NULL;
        hr = ID3D11Device_CreateQuery(device, &desc, &query);
        if (FAILED(hr) || !query) return 3;
        for (unsigned reuse = 0; reuse < 2; reuse++) {
            if (desc.Query == D3D11_QUERY_OCCLUSION)
                ID3D11DeviceContext_Begin(context, (ID3D11Asynchronous *)query);
            ID3D11DeviceContext_End(context, (ID3D11Asynchronous *)query);
            ID3D11DeviceContext_Flush(context);
            ULONGLONG deadline = GetTickCount64() + 5000;
            UINT64 result = UINT64_MAX;
            do {
                hr = ID3D11DeviceContext_GetData(context, (ID3D11Asynchronous *)query,
                    &result, desc.Query == D3D11_QUERY_EVENT ? sizeof(BOOL) : sizeof(result),
                    D3D11_ASYNC_GETDATA_DONOTFLUSH);
                if (hr != S_FALSE) break;
                Sleep(1);
            } while (GetTickCount64() < deadline);
            if (hr != S_OK || (desc.Query == D3D11_QUERY_EVENT ? !(BOOL)result : result != 0)) {
                fprintf(out, "FAIL query=%u type=%u reuse=%u hr=%08lx result=%llu\n",
                        i, desc.Query, reuse, (unsigned long)hr, (unsigned long long)result);
                fflush(out); return 4;
            }
        }
        if (ID3D11Query_Release(query) != 0) return 8;
        if (i == 2047 || i == 4095) {
            fprintf(out, "PHASE queries=%u\n", i + 1);
            fflush(out);
            Sleep(2000);
        }
    }
    ID3D11DeviceContext_Release(context);
    ID3D11Device_Release(device);
    fprintf(out, "PASS 64 fence creates/releases; 4096 query creates/releases; 8192 feedback-only completions; EVENT and OCCLUSION reused twice\n");
    if (out != stdout) fclose(out);
    return 0;
}

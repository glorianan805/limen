/* Offscreen VKD3D-Proton feature gate; no feature-level override. */
#define COBJMACROS
#define INITGUID
#include <stdio.h>
#include <string.h>
#include "vkd3d_windows.h"
#include "vkd3d_d3d12.h"

int main(int argc, char **argv)
{
    const int baseline = argc == 2 && strcmp(argv[1], "baseline") == 0;
    if (argc > 2 || (argc == 2 && !baseline))
        return 2;
    const D3D_FEATURE_LEVEL level = baseline ? D3D_FEATURE_LEVEL_11_1 : D3D_FEATURE_LEVEL_12_0;
    ID3D12Device *device = NULL;
    HRESULT hr = D3D12CreateDevice(NULL, level,
            &IID_ID3D12Device, (void **)&device);
    printf("D3D12CreateDevice(FL%s)=0x%08x\n", baseline ? "11_1" : "12_0", (unsigned int)hr);
    if (FAILED(hr))
        return 1;
    D3D12_FEATURE_DATA_D3D12_OPTIONS options = {0};
    hr = ID3D12Device_CheckFeatureSupport(device, D3D12_FEATURE_D3D12_OPTIONS,
            &options, sizeof(options));
    printf("D3D12_OPTIONS=0x%08x tiled_resources_tier=%u\n",
            (unsigned int)hr, options.TiledResourcesTier);
    ID3D12Device_Release(device);
    return FAILED(hr) || (baseline
            ? options.TiledResourcesTier != D3D12_TILED_RESOURCES_TIER_1
            : options.TiledResourcesTier < D3D12_TILED_RESOURCES_TIER_2);
}

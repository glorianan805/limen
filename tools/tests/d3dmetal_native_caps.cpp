/* SPDX-License-Identifier: MIT
 * Local host capability probe for ADR 0011. Build against the pinned
 * d3dmetal-native headers/bridge; never linked into a shipping executable.
 * Query results and device creation are diagnostics, not feature conformance.
 */
#include <cstdio>
#include <cstdint>
#include <sys/sysctl.h>
#include <d3d11.h>
#include <d3d12.h>
#include "d3dmetal_native.h"

/* The bridge's vendored Wine header names OPTIONS6/7 but omits their data
 * structs. These fixed-width layouts follow Microsoft's d3d12 definitions.
 */
struct Options6 {
    int32_t additional_rates;
    int32_t per_primitive_with_viewport_index;
    uint32_t variable_rate_tier;
    uint32_t tile_size;
    int32_t background_processing;
};
struct Options7 { uint32_t mesh_shader_tier; uint32_t sampler_feedback_tier; };
static_assert(sizeof(Options6) == 20 && sizeof(Options7) == 8);

int main()
{
    int translated = 0;
    size_t translated_size = sizeof(translated);
    int translated_query = sysctlbyname("sysctl.proc_translated", &translated,
        &translated_size, nullptr, 0);
    std::printf("HOST:rosetta-query=%d:translated=%d\n", translated_query, translated);
    if (dmn_init(nullptr) != DMN_SUCCESS) {
        std::fprintf(stderr, "D3DMETAL_CAPS:init-failed\n");
        return 1;
    }
    const D3D_FEATURE_LEVEL levels[] = {
        D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
        D3D_FEATURE_LEVEL_12_0, D3D_FEATURE_LEVEL_12_1,
        static_cast<D3D_FEATURE_LEVEL>(0xc200)
    };
    bool d11 = false, d12 = false;
    for (auto level : levels) {
        ID3D11Device *device = nullptr;
        D3D_FEATURE_LEVEL actual{};
        HRESULT hr = D3D11CreateDevice(nullptr, D3D_DRIVER_TYPE_HARDWARE,
            nullptr, 0, &level, 1, D3D11_SDK_VERSION, &device, &actual, nullptr);
        std::printf("D3D11:create:requested=0x%x:hr=0x%08x:actual=0x%x\n",
            level, static_cast<unsigned>(hr), actual);
        if (SUCCEEDED(hr) && device) { d11 = true; device->Release(); }
    }
    for (auto level : levels) {
        ID3D12Device *device = nullptr;
        HRESULT hr = D3D12CreateDevice(nullptr, level, __uuidof(ID3D12Device),
            reinterpret_cast<void **>(&device));
        std::printf("D3D12:create:requested=0x%x:hr=0x%08x\n",
            level, static_cast<unsigned>(hr));
        if (FAILED(hr) || !device) continue;
        d12 = true;
        D3D12_FEATURE_DATA_FEATURE_LEVELS supported{};
        supported.NumFeatureLevels = sizeof(levels) / sizeof(levels[0]);
        supported.pFeatureLevelsRequested = levels;
        hr = device->CheckFeatureSupport(D3D12_FEATURE_FEATURE_LEVELS,
            &supported, sizeof(supported));
        std::printf("D3D12:levels:hr=0x%08x:max=0x%x\n",
            static_cast<unsigned>(hr), supported.MaxSupportedFeatureLevel);
        D3D12_FEATURE_DATA_SHADER_MODEL shader_model{};
        shader_model.HighestShaderModel = static_cast<D3D_SHADER_MODEL>(0x65);
        hr = device->CheckFeatureSupport(D3D12_FEATURE_SHADER_MODEL,
            &shader_model, sizeof(shader_model));
        std::printf("D3D12:shader-model:hr=0x%08x:max=0x%x\n",
            static_cast<unsigned>(hr), shader_model.HighestShaderModel);
        D3D12_FEATURE_DATA_D3D12_OPTIONS opts{};
        hr = device->CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS, &opts, sizeof(opts));
        std::printf("D3D12:options:hr=0x%08x:binding=%u:tiled=%u:rov=%d:conservative=%u\n",
            static_cast<unsigned>(hr), opts.ResourceBindingTier, opts.TiledResourcesTier,
            opts.ROVsSupported, opts.ConservativeRasterizationTier);
        D3D12_FEATURE_DATA_D3D12_OPTIONS5 opts5{};
        hr = device->CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS5, &opts5, sizeof(opts5));
        std::printf("D3D12:options5:hr=0x%08x:raytracing=%u\n",
            static_cast<unsigned>(hr), opts5.RaytracingTier);
        Options6 opts6{};
        hr = device->CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS6, &opts6, sizeof(opts6));
        std::printf("D3D12:options6:hr=0x%08x:vrs=%u:tile=%u\n",
            static_cast<unsigned>(hr), opts6.variable_rate_tier, opts6.tile_size);
        Options7 opts7{};
        hr = device->CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS7, &opts7, sizeof(opts7));
        std::printf("D3D12:options7:hr=0x%08x:mesh=%u:sampler_feedback=%u\n",
            static_cast<unsigned>(hr), opts7.mesh_shader_tier, opts7.sampler_feedback_tier);
        device->Release();
    }
    ID3D12Device *invalid_device = nullptr;
    HRESULT invalid_hr = D3D12CreateDevice(nullptr,
        static_cast<D3D_FEATURE_LEVEL>(0xffff), __uuidof(ID3D12Device),
        reinterpret_cast<void **>(&invalid_device));
    const bool invalid_accepted = SUCCEEDED(invalid_hr);
    std::printf("D3D12:negative-control:requested=0xffff:hr=0x%08x:unexpected-accept=%d\n",
        static_cast<unsigned>(invalid_hr), invalid_accepted);
    if (invalid_device) invalid_device->Release();
    return d11 && d12 && !invalid_accepted ? 0 : 1;
}

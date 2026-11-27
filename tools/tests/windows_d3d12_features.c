/* Reproducible CheckFeatureSupport answers; no renderer override or feature spoof. */
#define COBJMACROS
#include <windows.h>
#include <d3d12.h>
#include <stdio.h>
#include <string.h>

static void query(FILE *out, ID3D12Device *device, D3D12_FEATURE feature,
                  const char *name, void *data, UINT size)
{
    HRESULT hr = ID3D12Device_CheckFeatureSupport(device, feature, data, size);
    fprintf(out, "%s feature=%u size=%u hr=%08lx words=", name, feature, size, (unsigned long)hr);
    for (UINT i = 0; i < size / sizeof(UINT); i++) {
        UINT word;
        memcpy(&word, (const char *)data + i * sizeof(UINT), sizeof(word));
        fprintf(out, "%s%08x", i ? "," : "", word);
    }
    fputc('\n', out);
}

int wmain(int argc, wchar_t **argv)
{
    if (argc != 2) return 2;
    FILE *out = _wfopen(argv[1], L"w");
    if (!out) return 3;
    ID3D12Device *device = NULL;
    HRESULT hr = D3D12CreateDevice(NULL, D3D_FEATURE_LEVEL_11_0, &IID_ID3D12Device, (void **)&device);
    fprintf(out, "CreateDevice11_0 hr=%08lx\n", (unsigned long)hr);
    if (FAILED(hr)) { fclose(out); return 4; }
#define OPTIONS(N) do { D3D12_FEATURE_DATA_D3D12_OPTIONS##N value = {0}; \
    query(out, device, D3D12_FEATURE_D3D12_OPTIONS##N, "OPTIONS" #N, &value, sizeof(value)); } while (0)
    OPTIONS(); OPTIONS(1); OPTIONS(2); OPTIONS(3); OPTIONS(4); OPTIONS(5); OPTIONS(6);
    OPTIONS(7); OPTIONS(8); OPTIONS(9); OPTIONS(10); OPTIONS(11); OPTIONS(12);
    OPTIONS(13); OPTIONS(14); OPTIONS(15); OPTIONS(16); OPTIONS(17); OPTIONS(18);
    /* The pinned SDK headers stop at OPTIONS18. These fixed UINT-only wire
     * layouts come from vkd3d-proton 212991fc2c26 include/vkd3d_d3d12.idl,
     * matching Microsoft's public DirectX-Headers ABI. Don't silently omit
     * newer queries just because this cross compiler has older headers. */
    UINT options19[10] = {0}, options20[2] = {0}, options21[4] = {0}, tight[1] = {0};
    query(out, device, (D3D12_FEATURE)48, "OPTIONS19", options19, sizeof(options19));
    query(out, device, (D3D12_FEATURE)49, "OPTIONS20", options20, sizeof(options20));
    query(out, device, (D3D12_FEATURE)53, "OPTIONS21", options21, sizeof(options21));
    query(out, device, (D3D12_FEATURE)54, "TIGHT_ALIGNMENT", tight, sizeof(tight));
    D3D_FEATURE_LEVEL levels[] = {D3D_FEATURE_LEVEL_12_2, D3D_FEATURE_LEVEL_12_1,
        D3D_FEATURE_LEVEL_12_0, D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0};
    D3D12_FEATURE_DATA_FEATURE_LEVELS fl = {5, levels, 0};
    hr = ID3D12Device_CheckFeatureSupport(device, D3D12_FEATURE_FEATURE_LEVELS, &fl, sizeof(fl));
    fprintf(out, "FEATURE_LEVELS hr=%08lx maximum=%04x\n", (unsigned long)hr, fl.MaxSupportedFeatureLevel);
    D3D12_FEATURE_DATA_SHADER_MODEL sm = {(D3D_SHADER_MODEL)0x68};
    query(out, device, D3D12_FEATURE_SHADER_MODEL, "SHADER_MODEL", &sm, sizeof(sm));
    D3D12_FEATURE_DATA_ROOT_SIGNATURE root = {(D3D_ROOT_SIGNATURE_VERSION)3};
    query(out, device, D3D12_FEATURE_ROOT_SIGNATURE, "ROOT_SIGNATURE", &root, sizeof(root));
    for (UINT format = 1; format <= 191; format++) {
        D3D12_FEATURE_DATA_FORMAT_SUPPORT fs = {(DXGI_FORMAT)format, 0, 0};
        query(out, device, D3D12_FEATURE_FORMAT_SUPPORT, "FORMAT", &fs, sizeof(fs));
    }
    ID3D12Device_Release(device);
    fclose(out);
    return 0;
}

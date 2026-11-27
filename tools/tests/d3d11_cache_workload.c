/* Offscreen pipeline-cache workload: 32 distinct DXVK graphics pipelines.
 * Readback checks shader results, not displayed frames or presentation speed.
 */
#define COBJMACROS
#define WIN32_LEAN_AND_MEAN
#include <d3d11.h>
#include <d3dcompiler.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define CHECK(call) do { HRESULT checked_hr=(call); if (FAILED(checked_hr)) { fprintf(stderr,"%s:0x%08lx\n",#call,(unsigned long)checked_hr); exit(1); } } while(0)

static ID3DBlob *compile(const char *source, const char *profile)
{
    ID3DBlob *code=NULL, *errors=NULL;
    HRESULT hr=D3DCompile(source,strlen(source),"limen-cache",NULL,NULL,"main",profile,0,0,&code,&errors);
    if (errors) {
        fprintf(stderr,"%s\n",(const char *)ID3D10Blob_GetBufferPointer(errors));
        ID3D10Blob_Release(errors);
    }
    CHECK(hr);
    return code;
}

int main(void)
{
    ID3D11Device *device=NULL;
    ID3D11DeviceContext *context=NULL;
    D3D_FEATURE_LEVEL level;
    CHECK(D3D11CreateDevice(NULL,D3D_DRIVER_TYPE_HARDWARE,NULL,0,NULL,0,D3D11_SDK_VERSION,&device,&level,&context));
    ID3DBlob *vs_code=compile("float4 main(uint id:SV_VertexID):SV_Position {float2 p[3]={float2(-1,-1),float2(-1,3),float2(3,-1)};return float4(p[id],0,1);}","vs_5_0");
    ID3D11VertexShader *vs=NULL;
    CHECK(ID3D11Device_CreateVertexShader(device,ID3D10Blob_GetBufferPointer(vs_code),ID3D10Blob_GetBufferSize(vs_code),NULL,&vs));
    ID3D10Blob_Release(vs_code);
    ID3D11DeviceContext_VSSetShader(context,vs,NULL,0);
    ID3D11DeviceContext_IASetPrimitiveTopology(context,D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
    D3D11_VIEWPORT viewport={0,0,4,4,0,1};
    ID3D11DeviceContext_RSSetViewports(context,1,&viewport);
    D3D11_RASTERIZER_DESC raster_desc={.FillMode=D3D11_FILL_SOLID,.CullMode=D3D11_CULL_NONE,.DepthClipEnable=TRUE};
    ID3D11RasterizerState *raster=NULL;
    CHECK(ID3D11Device_CreateRasterizerState(device,&raster_desc,&raster));
    ID3D11DeviceContext_RSSetState(context,raster);
    D3D11_TEXTURE2D_DESC desc={.Width=4,.Height=4,.MipLevels=1,.ArraySize=1,.Format=DXGI_FORMAT_R32_UINT,
        .SampleDesc={1,0},.Usage=D3D11_USAGE_DEFAULT,.BindFlags=D3D11_BIND_RENDER_TARGET};
    ID3D11Texture2D *target=NULL,*staging=NULL;
    CHECK(ID3D11Device_CreateTexture2D(device,&desc,NULL,&target));
    ID3D11RenderTargetView *view=NULL;
    CHECK(ID3D11Device_CreateRenderTargetView(device,(ID3D11Resource *)target,NULL,&view));
    ID3D11DeviceContext_OMSetRenderTargets(context,1,&view,NULL);
    desc.Usage=D3D11_USAGE_STAGING; desc.BindFlags=0; desc.CPUAccessFlags=D3D11_CPU_ACCESS_READ;
    CHECK(ID3D11Device_CreateTexture2D(device,&desc,NULL,&staging));
    for (unsigned i=0;i<32;i++) {
        char source[128];
        snprintf(source,sizeof(source),"uint main():SV_Target {return %uu;}",1000+i);
        ID3DBlob *code=compile(source,"ps_5_0");
        ID3D11PixelShader *ps=NULL;
        CHECK(ID3D11Device_CreatePixelShader(device,ID3D10Blob_GetBufferPointer(code),ID3D10Blob_GetBufferSize(code),NULL,&ps));
        ID3D10Blob_Release(code);
        ID3D11DeviceContext_PSSetShader(context,ps,NULL,0);
        ID3D11DeviceContext_Draw(context,3,0);
        ID3D11DeviceContext_CopyResource(context,(ID3D11Resource *)staging,(ID3D11Resource *)target);
        D3D11_MAPPED_SUBRESOURCE mapped={0};
        CHECK(ID3D11DeviceContext_Map(context,(ID3D11Resource *)staging,0,D3D11_MAP_READ,0,&mapped));
        for (unsigned y=0;y<4;y++) for (unsigned x=0;x<4;x++) {
            uint32_t value=*(uint32_t *)((char *)mapped.pData+y*mapped.RowPitch+x*4);
            if (value!=1000+i) {
                fprintf(stderr,"D3D11_CACHE_BAD_PIXEL:pipeline=%u:x=%u:y=%u:actual=%u\n",i,x,y,value); exit(1);
            }
        }
        ID3D11DeviceContext_Unmap(context,(ID3D11Resource *)staging,0);
        ID3D11PixelShader_Release(ps);
    }
    ID3D11DeviceContext_ClearState(context); ID3D11DeviceContext_Flush(context);
    ID3D11RenderTargetView_Release(view); ID3D11Texture2D_Release(target); ID3D11Texture2D_Release(staging);
    ID3D11RasterizerState_Release(raster); ID3D11VertexShader_Release(vs);
    ID3D11DeviceContext_Release(context); ID3D11Device_Release(device);
    puts("D3D11_CACHE_WORKLOAD_PASS:pipelines=32:verified-pixels=512");
    return 0;
}

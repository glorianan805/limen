/* Offscreen D3D11 compute readback. Delayed and immediate first dispatches.
 * This is a shader-output control, not displayed-frame or gameplay evidence. */
#define COBJMACROS
#define WIN32_LEAN_AND_MEAN
#include <d3d11.h>
#include <d3dcompiler.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#define CHECK(call) do { HRESULT hr_=(call); if(FAILED(hr_)){fprintf(stderr,"%s:0x%08lx\n",#call,(unsigned long)hr_);exit(1);} } while(0)
int main(void) {
    ID3D11Device *device=NULL; ID3D11DeviceContext *context=NULL;
    CHECK(D3D11CreateDevice(NULL,D3D_DRIVER_TYPE_HARDWARE,NULL,0,NULL,0,D3D11_SDK_VERSION,&device,NULL,&context));
    D3D11_BUFFER_DESC desc={.ByteWidth=256,.Usage=D3D11_USAGE_DEFAULT,
        .BindFlags=D3D11_BIND_UNORDERED_ACCESS};
    ID3D11Buffer *buffer=NULL,*staging=NULL;
    CHECK(ID3D11Device_CreateBuffer(device,&desc,NULL,&buffer));
    desc.Usage=D3D11_USAGE_STAGING;desc.BindFlags=0;desc.CPUAccessFlags=D3D11_CPU_ACCESS_READ;
    CHECK(ID3D11Device_CreateBuffer(device,&desc,NULL,&staging));
    D3D11_UNORDERED_ACCESS_VIEW_DESC view_desc={.Format=DXGI_FORMAT_R32_UINT,
        .ViewDimension=D3D11_UAV_DIMENSION_BUFFER,.Buffer={.NumElements=64}};
    ID3D11UnorderedAccessView *view=NULL;
    CHECK(ID3D11Device_CreateUnorderedAccessView(device,(ID3D11Resource*)buffer,&view_desc,&view));
    ID3D11DeviceContext_CSSetUnorderedAccessViews(context,0,1,&view,NULL);
    for(unsigned pass=0;pass<2;pass++) {
        char source[256];snprintf(source,sizeof(source),
            "RWBuffer<uint> dst:register(u0); [numthreads(8,1,1)] void main(uint3 id:SV_DispatchThreadID){dst[id.x]=id.x*7+%uu;}",17+pass);
        ID3DBlob *code=NULL,*errors=NULL;
        HRESULT hr=D3DCompile(source,strlen(source),"limen-compute-at-load",NULL,NULL,"main","cs_5_0",0,0,&code,&errors);
        if(errors){fprintf(stderr,"%s",(char*)ID3D10Blob_GetBufferPointer(errors));ID3D10Blob_Release(errors);} CHECK(hr);
        ID3D11ComputeShader *shader=NULL;
        CHECK(ID3D11Device_CreateComputeShader(device,ID3D10Blob_GetBufferPointer(code),ID3D10Blob_GetBufferSize(code),NULL,&shader));
        ID3D10Blob_Release(code);
        if(!pass)Sleep(1500);
        ID3D11DeviceContext_CSSetShader(context,shader,NULL,0);
        ID3D11DeviceContext_Dispatch(context,8,1,1);
        ID3D11DeviceContext_CopyResource(context,(ID3D11Resource*)staging,(ID3D11Resource*)buffer);
        D3D11_MAPPED_SUBRESOURCE mapped={0};
        CHECK(ID3D11DeviceContext_Map(context,(ID3D11Resource*)staging,0,D3D11_MAP_READ,0,&mapped));
        for(unsigned i=0;i<64;i++)if(((uint32_t*)mapped.pData)[i]!=i*7+17+pass){fprintf(stderr,"BAD pass=%u index=%u\n",pass,i);return 2;}
        ID3D11DeviceContext_Unmap(context,(ID3D11Resource*)staging,0);
        ID3D11ComputeShader_Release(shader);
    }
    ID3D11DeviceContext_ClearState(context);ID3D11DeviceContext_Flush(context);
    ID3D11UnorderedAccessView_Release(view);ID3D11Buffer_Release(staging);ID3D11Buffer_Release(buffer);
    ID3D11DeviceContext_Release(context);ID3D11Device_Release(device);
    puts("D3D11_COMPUTE_AT_LOAD_PASS:delayed=64:immediate=64");return 0;
}

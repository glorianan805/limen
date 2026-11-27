/* Offscreen Metal consumer of a descriptor exported by real gfxstream workers.
 * Source storage is mapped once and wrapped, never copied by the CPU or GPU.
 * The final render-target readback is verification only. No AppKit/window. */
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <gfxstream/virtio-gpu-gfxstream-renderer-unstable.h>
#include <sys/mman.h>
#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>

int main(int argc, char **argv) {
    @autoreleasepool {
        if (argc != 3) return 2;
        struct stream_renderer_image_layout layout = {0};
        FILE *metadata = fopen(argv[2], "rb");
        if (!metadata) return 3;
        size_t count = fread(&layout, 1, sizeof(layout), metadata);
        fclose(metadata);
        if (count != sizeof(layout) || layout.version != 1 || (layout.format != 37 && layout.format != 44) ||
            layout.tiling != 1 || layout.bind_offset || !layout.allocation_size) return 4;
        if (layout.struct_size != sizeof(layout) || !layout.width || !layout.height ||
            layout.offset >= layout.allocation_size || layout.row_pitch < (uint64_t)layout.width * 4 ||
            layout.row_pitch > (layout.allocation_size - layout.offset) / layout.height) return 4;
        void *mapping = mmap(NULL, layout.allocation_size, PROT_READ | PROT_WRITE,
                             MAP_SHARED, atoi(argv[1]), 0);
        if (mapping == MAP_FAILED) return 5;
        id<MTLDevice> device = MTLCreateSystemDefaultDevice();
        id<MTLBuffer> storage = [device newBufferWithBytesNoCopy:mapping
            length:layout.allocation_size options:MTLResourceStorageModeShared deallocator:nil];
        if (!storage) return 6;
        MTLTextureDescriptor *descriptor = [MTLTextureDescriptor
            texture2DDescriptorWithPixelFormat:layout.format == 44 ? MTLPixelFormatBGRA8Unorm : MTLPixelFormatRGBA8Unorm
            width:layout.width height:layout.height mipmapped:NO];
        descriptor.storageMode = MTLStorageModeShared;
        descriptor.usage = MTLTextureUsageShaderRead;
        id<MTLTexture> source = [storage newTextureWithDescriptor:descriptor
            offset:layout.offset bytesPerRow:layout.row_pitch];
        if (!source) return 7;
        NSError *error = nil;
        NSString *shader = @"#include <metal_stdlib>\nusing namespace metal;\n"
            "vertex float4 v(uint i [[vertex_id]]) { float2 p[3] = {float2(-1,-1),float2(3,-1),float2(-1,3)}; return float4(p[i],0,1); }\n"
            "fragment float4 f(float4 p [[position]], texture2d<float> t [[texture(0)]]) { return t.read(uint2(p.xy)); }\n";
        id<MTLLibrary> library = [device newLibraryWithSource:shader options:nil error:&error];
        if (!library) { fprintf(stderr, "%s\n", error.description.UTF8String); return 8; }
        MTLRenderPipelineDescriptor *pipeline = [MTLRenderPipelineDescriptor new];
        pipeline.vertexFunction = [library newFunctionWithName:@"v"];
        pipeline.fragmentFunction = [library newFunctionWithName:@"f"];
        pipeline.colorAttachments[0].pixelFormat = MTLPixelFormatRGBA8Unorm;
        id<MTLRenderPipelineState> state = [device newRenderPipelineStateWithDescriptor:pipeline error:&error];
        if (!state) return 9;
        descriptor.storageMode = MTLStorageModePrivate;
        descriptor.pixelFormat = MTLPixelFormatRGBA8Unorm;
        descriptor.usage = MTLTextureUsageRenderTarget;
        id<MTLTexture> destination = [device newTextureWithDescriptor:descriptor];
        NSUInteger pitch = (layout.width * 4 + 255) & ~255u;
        id<MTLBuffer> readback = [device newBufferWithLength:pitch * layout.height
            options:MTLResourceStorageModeShared];
        id<MTLCommandQueue> queue = [device newCommandQueue];
        id<MTLCommandBuffer> command = [queue commandBuffer];
        MTLRenderPassDescriptor *pass = [MTLRenderPassDescriptor renderPassDescriptor];
        pass.colorAttachments[0].texture = destination;
        pass.colorAttachments[0].loadAction = MTLLoadActionClear;
        pass.colorAttachments[0].storeAction = MTLStoreActionStore;
        id<MTLRenderCommandEncoder> render = [command renderCommandEncoderWithDescriptor:pass];
        [render setRenderPipelineState:state];
        [render setFragmentTexture:source atIndex:0];
        [render drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
        [render endEncoding];
        id<MTLBlitCommandEncoder> blit = [command blitCommandEncoder];
        [blit copyFromTexture:destination sourceSlice:0 sourceLevel:0 sourceOrigin:MTLOriginMake(0,0,0)
            sourceSize:MTLSizeMake(layout.width,layout.height,1) toBuffer:readback destinationOffset:0
            destinationBytesPerRow:pitch destinationBytesPerImage:pitch * layout.height];
        [blit endEncoding];
        [command commit];
        [command waitUntilCompleted]; /* verification, not an import dependency */
        if (command.status != MTLCommandBufferStatusCompleted) return 10;
        const unsigned char *pixels = readback.contents;
        for (unsigned y = 0; y < layout.height; ++y) {
            for (unsigned x = 0; x < layout.width; ++x) {
                const unsigned char *pixel = pixels + y * pitch + x * 4;
                if (pixel[0] != 255 || pixel[1] || pixel[2] || pixel[3] != 255) {
                    fprintf(stderr, "Metal mismatch x=%u y=%u rgba=%u,%u,%u,%u pitch=%llu offset=%llu\n",
                        x, y, pixel[0], pixel[1], pixel[2], pixel[3],
                        (unsigned long long)layout.row_pitch, (unsigned long long)layout.offset);
                    return 11;
                }
            }
        }
        printf("Metal SHM source, zero source copies: %ux%u exact pixels\n", layout.width, layout.height);
        [source release];
        [storage release];
        munmap(mapping, layout.allocation_size);
        return 0;
    }
}

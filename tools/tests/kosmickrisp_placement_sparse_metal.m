#import <Foundation/Foundation.h>
#import <Metal/Metal.h>

static NSUInteger
sparse_page_bytes(MTLSparsePageSize page_size)
{
    switch (page_size) {
    case MTLSparsePageSize16:
        return 16 * 1024;
    case MTLSparsePageSize64:
        return 64 * 1024;
    case MTLSparsePageSize256:
        return 256 * 1024;
    default:
        return 0;
    }
}

static BOOL
all_bytes_equal(const uint8_t *bytes, NSUInteger length, uint8_t value)
{
    for (NSUInteger i = 0; i < length; ++i) {
        if (bytes[i] != value)
            return NO;
    }

    return YES;
}

static BOOL
run_page_size(id<MTLDevice> device, MTLSparsePageSize page_size)
{
    const NSUInteger page_bytes = sparse_page_bytes(page_size);
    if (!page_bytes)
        return NO;

    MTLHeapDescriptor *heap_desc = [MTLHeapDescriptor new];
    heap_desc.type = MTLHeapTypePlacement;
    heap_desc.storageMode = MTLStorageModePrivate;
    /*
     * VkDeviceMemory is allocated before the driver knows which sparse page
     * size a future bind may use. Prove one placement heap declared compatible
     * through Metal's largest page size can back every supported sparse page.
     */
    heap_desc.size = (256 * 1024) * 2;
    heap_desc.maxCompatiblePlacementSparsePageSize = MTLSparsePageSize256;

    id<MTLHeap> heap = [device newHeapWithDescriptor:heap_desc];
    if (!heap) {
        printf("page_size=%lu heap_create=unsupported\n", (unsigned long)page_bytes);
        return NO;
    }

    const NSUInteger virtual_pages = 4;
    id<MTLBuffer> sparse =
        [device newBufferWithLength:page_bytes * virtual_pages
                            options:MTLResourceStorageModePrivate
            placementSparsePageSize:page_size];
    if (!sparse) {
        printf("page_size=%lu sparse_buffer_create=unsupported\n",
               (unsigned long)page_bytes);
        return NO;
    }

    NSError *queue_error = nil;
    MTL4CommandQueueDescriptor *queue_desc = [MTL4CommandQueueDescriptor new];
    queue_desc.label = @"Limen placement-sparse prototype";
    id<MTL4CommandQueue> sparse_queue =
        [device newMTL4CommandQueueWithDescriptor:queue_desc error:&queue_error];
    if (!sparse_queue) {
        fprintf(stderr, "MTL4 command queue creation failed: %s\n",
                queue_error.localizedDescription.UTF8String ?: "unknown error");
        return NO;
    }

    id<MTLEvent> event = [device newEvent];
    id<MTLCommandQueue> access_queue = [device newCommandQueue];
    id<MTLBuffer> readback =
        [device newBufferWithLength:page_bytes options:MTLResourceStorageModeShared];
    if (!event || !access_queue || !readback) {
        fprintf(stderr, "failed to create synchronization/readback objects\n");
        return NO;
    }

    /*
     * Keep sparse mapping on the Metal 4 queue and sparse accesses on a second
     * queue. Each mapping update is followed by an MTL4CommandQueue event
     * signal; each access command buffer waits for that exact value. Waiting
     * for each access to complete before the next remap also prevents changing
     * a mapping while the prior physical tile is still in use.
     */
    MTL4UpdateSparseBufferMappingOperation map_op = {
        .mode = MTLSparseTextureMappingModeMap,
        .bufferRange = NSMakeRange(1, 1),
        .heapOffset = 0,
    };
    MTL4UpdateSparseBufferMappingOperation unmap_op = {
        .mode = MTLSparseTextureMappingModeUnmap,
        .bufferRange = NSMakeRange(1, 1),
        .heapOffset = 0,
    };

    [sparse_queue updateBufferMappings:sparse
                                  heap:heap
                            operations:&map_op
                                 count:1];
    [sparse_queue signalEvent:event value:1];

    memset(readback.contents, 0, page_bytes);
    id<MTLCommandBuffer> tile0_write = [access_queue commandBuffer];
    [tile0_write encodeWaitForEvent:event value:1];
    id<MTLBlitCommandEncoder> tile0_blit = [tile0_write blitCommandEncoder];
    [tile0_blit fillBuffer:sparse
                     range:NSMakeRange(page_bytes, page_bytes)
                     value:0x5a];
    [tile0_blit copyFromBuffer:sparse
                  sourceOffset:page_bytes
                      toBuffer:readback
             destinationOffset:0
                          size:page_bytes];
    [tile0_blit endEncoding];
    [tile0_write commit];
    [tile0_write waitUntilCompleted];
    const BOOL tile0_write_ok =
        tile0_write.status == MTLCommandBufferStatusCompleted &&
        !tile0_write.error &&
        all_bytes_equal((const uint8_t *)readback.contents, page_bytes, 0x5a);

    [sparse_queue updateBufferMappings:sparse
                                  heap:nil
                            operations:&unmap_op
                                 count:1];
    map_op.heapOffset = 1;
    [sparse_queue updateBufferMappings:sparse
                                  heap:heap
                            operations:&map_op
                                 count:1];
    [sparse_queue signalEvent:event value:2];

    memset(readback.contents, 0, page_bytes);
    id<MTLCommandBuffer> tile1_write = [access_queue commandBuffer];
    [tile1_write encodeWaitForEvent:event value:2];
    id<MTLBlitCommandEncoder> tile1_blit = [tile1_write blitCommandEncoder];
    [tile1_blit fillBuffer:sparse
                     range:NSMakeRange(page_bytes, page_bytes)
                     value:0xa5];
    [tile1_blit copyFromBuffer:sparse
                  sourceOffset:page_bytes
                      toBuffer:readback
             destinationOffset:0
                          size:page_bytes];
    [tile1_blit endEncoding];
    [tile1_write commit];
    [tile1_write waitUntilCompleted];
    const BOOL tile1_write_ok =
        tile1_write.status == MTLCommandBufferStatusCompleted &&
        !tile1_write.error &&
        all_bytes_equal((const uint8_t *)readback.contents, page_bytes, 0xa5);

    [sparse_queue updateBufferMappings:sparse
                                  heap:nil
                            operations:&unmap_op
                                 count:1];
    map_op.heapOffset = 0;
    [sparse_queue updateBufferMappings:sparse
                                  heap:heap
                            operations:&map_op
                                 count:1];
    [sparse_queue signalEvent:event value:3];

    memset(readback.contents, 0, page_bytes);
    id<MTLCommandBuffer> tile0_restore = [access_queue commandBuffer];
    [tile0_restore encodeWaitForEvent:event value:3];
    id<MTLBlitCommandEncoder> restore_blit = [tile0_restore blitCommandEncoder];
    [restore_blit copyFromBuffer:sparse
                    sourceOffset:page_bytes
                        toBuffer:readback
               destinationOffset:0
                            size:page_bytes];
    [restore_blit endEncoding];
    [tile0_restore commit];
    [tile0_restore waitUntilCompleted];
    const BOOL tile0_restore_ok =
        tile0_restore.status == MTLCommandBufferStatusCompleted &&
        !tile0_restore.error &&
        all_bytes_equal((const uint8_t *)readback.contents, page_bytes, 0x5a);

    [sparse_queue updateBufferMappings:sparse
                                  heap:nil
                            operations:&unmap_op
                                 count:1];
    [sparse_queue signalEvent:event value:4];

    id<MTLCommandBuffer> cleanup_wait = [access_queue commandBuffer];
    [cleanup_wait encodeWaitForEvent:event value:4];
    [cleanup_wait commit];
    [cleanup_wait waitUntilCompleted];
    const BOOL cleanup_ok =
        cleanup_wait.status == MTLCommandBufferStatusCompleted &&
        !cleanup_wait.error;

    printf("page_size=%lu tile0_write=%s tile1_write=%s tile0_restore=%s cleanup=%s\n",
           (unsigned long)page_bytes,
           tile0_write_ok ? "PASS" : "FAIL",
           tile1_write_ok ? "PASS" : "FAIL",
           tile0_restore_ok ? "PASS" : "FAIL",
           cleanup_ok ? "PASS" : "FAIL");

    return tile0_write_ok && tile1_write_ok && tile0_restore_ok && cleanup_ok;
}

static BOOL
run_texture_page_size(id<MTLDevice> device, MTLSparsePageSize page_size)
{
    const NSUInteger page_bytes =
        [device sparseTileSizeInBytesForSparsePageSize:page_size];
    const MTLSize tile_size =
        [device sparseTileSizeWithTextureType:MTLTextureType2D
                                  pixelFormat:MTLPixelFormatRGBA8Unorm
                                  sampleCount:1
                               sparsePageSize:page_size];
    if (!page_bytes || !tile_size.width || !tile_size.height)
        return NO;

    MTLHeapDescriptor *heap_desc = [MTLHeapDescriptor new];
    heap_desc.type = MTLHeapTypePlacement;
    heap_desc.storageMode = MTLStorageModePrivate;
    /*
     * VkDeviceMemory is allocated before the driver knows which sparse page
     * size a future bind may use. Prove one placement heap declared compatible
     * through Metal's largest page size can back every supported sparse page.
     */
    heap_desc.size = (256 * 1024) * 2;
    heap_desc.maxCompatiblePlacementSparsePageSize = MTLSparsePageSize256;
    id<MTLHeap> heap = [device newHeapWithDescriptor:heap_desc];
    if (!heap) {
        printf("texture_page_size=%lu heap_create=unsupported\n",
               (unsigned long)page_bytes);
        return NO;
    }

    MTLTextureDescriptor *texture_desc =
        [MTLTextureDescriptor
            texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA8Unorm
                                         width:tile_size.width * 2
                                        height:tile_size.height * 2
                                     mipmapped:NO];
    texture_desc.storageMode = MTLStorageModePrivate;
    texture_desc.usage = MTLTextureUsageShaderRead | MTLTextureUsageShaderWrite;
    texture_desc.placementSparsePageSize = page_size;
    id<MTLTexture> sparse = [device newTextureWithDescriptor:texture_desc];
    if (!sparse || sparse.sparseTextureTier == MTLTextureSparseTierNone) {
        printf("texture_page_size=%lu sparse_texture_create=unsupported\n",
               (unsigned long)page_bytes);
        return NO;
    }

    NSError *queue_error = nil;
    MTL4CommandQueueDescriptor *queue_desc = [MTL4CommandQueueDescriptor new];
    queue_desc.label = @"Limen placement-sparse texture prototype";
    id<MTL4CommandQueue> sparse_queue =
        [device newMTL4CommandQueueWithDescriptor:queue_desc error:&queue_error];
    if (!sparse_queue) {
        fprintf(stderr, "texture MTL4 command queue creation failed: %s\n",
                queue_error.localizedDescription.UTF8String ?: "unknown error");
        return NO;
    }

    const NSUInteger bytes_per_row = tile_size.width * 4;
    const NSUInteger data_bytes = bytes_per_row * tile_size.height;
    id<MTLBuffer> source =
        [device newBufferWithLength:data_bytes options:MTLResourceStorageModeShared];
    id<MTLBuffer> readback =
        [device newBufferWithLength:data_bytes options:MTLResourceStorageModeShared];
    id<MTLEvent> event = [device newEvent];
    id<MTLCommandQueue> access_queue = [device newCommandQueue];
    if (!source || !readback || !event || !access_queue) {
        fprintf(stderr, "failed to create texture synchronization/data objects\n");
        return NO;
    }

    MTL4UpdateSparseTextureMappingOperation map_op = {
        .mode = MTLSparseTextureMappingModeMap,
        .textureRegion = MTLRegionMake3D(0, 0, 0, 1, 1, 1),
        .textureLevel = 0,
        .textureSlice = 0,
        .heapOffset = 0,
    };
    MTL4UpdateSparseTextureMappingOperation unmap_op = {
        .mode = MTLSparseTextureMappingModeUnmap,
        .textureRegion = MTLRegionMake3D(0, 0, 0, 1, 1, 1),
        .textureLevel = 0,
        .textureSlice = 0,
        .heapOffset = 0,
    };
    const MTLSize copy_size =
        MTLSizeMake(tile_size.width, tile_size.height, 1);
    const MTLOrigin copy_origin = MTLOriginMake(0, 0, 0);

    [sparse_queue updateTextureMappings:sparse
                                   heap:heap
                             operations:&map_op
                                  count:1];
    [sparse_queue signalEvent:event value:1];

    memset(source.contents, 0x3c, data_bytes);
    memset(readback.contents, 0, data_bytes);
    id<MTLCommandBuffer> tile0_write = [access_queue commandBuffer];
    [tile0_write encodeWaitForEvent:event value:1];
    id<MTLBlitCommandEncoder> tile0_blit = [tile0_write blitCommandEncoder];
    [tile0_blit copyFromBuffer:source
                  sourceOffset:0
             sourceBytesPerRow:bytes_per_row
           sourceBytesPerImage:data_bytes
                    sourceSize:copy_size
                     toTexture:sparse
              destinationSlice:0
              destinationLevel:0
             destinationOrigin:copy_origin];
    [tile0_blit copyFromTexture:sparse
                   sourceSlice:0
                   sourceLevel:0
                  sourceOrigin:copy_origin
                    sourceSize:copy_size
                      toBuffer:readback
             destinationOffset:0
        destinationBytesPerRow:bytes_per_row
      destinationBytesPerImage:data_bytes];
    [tile0_blit endEncoding];
    [tile0_write commit];
    [tile0_write waitUntilCompleted];
    const BOOL tile0_write_ok =
        tile0_write.status == MTLCommandBufferStatusCompleted &&
        !tile0_write.error &&
        all_bytes_equal((const uint8_t *)readback.contents, data_bytes, 0x3c);

    [sparse_queue updateTextureMappings:sparse
                                   heap:nil
                             operations:&unmap_op
                                  count:1];
    map_op.heapOffset = 1;
    [sparse_queue updateTextureMappings:sparse
                                   heap:heap
                             operations:&map_op
                                  count:1];
    [sparse_queue signalEvent:event value:2];

    memset(source.contents, 0xc3, data_bytes);
    memset(readback.contents, 0, data_bytes);
    id<MTLCommandBuffer> tile1_write = [access_queue commandBuffer];
    [tile1_write encodeWaitForEvent:event value:2];
    id<MTLBlitCommandEncoder> tile1_blit = [tile1_write blitCommandEncoder];
    [tile1_blit copyFromBuffer:source
                  sourceOffset:0
             sourceBytesPerRow:bytes_per_row
           sourceBytesPerImage:data_bytes
                    sourceSize:copy_size
                     toTexture:sparse
              destinationSlice:0
              destinationLevel:0
             destinationOrigin:copy_origin];
    [tile1_blit copyFromTexture:sparse
                   sourceSlice:0
                   sourceLevel:0
                  sourceOrigin:copy_origin
                    sourceSize:copy_size
                      toBuffer:readback
             destinationOffset:0
        destinationBytesPerRow:bytes_per_row
      destinationBytesPerImage:data_bytes];
    [tile1_blit endEncoding];
    [tile1_write commit];
    [tile1_write waitUntilCompleted];
    const BOOL tile1_write_ok =
        tile1_write.status == MTLCommandBufferStatusCompleted &&
        !tile1_write.error &&
        all_bytes_equal((const uint8_t *)readback.contents, data_bytes, 0xc3);

    [sparse_queue updateTextureMappings:sparse
                                   heap:nil
                             operations:&unmap_op
                                  count:1];
    map_op.heapOffset = 0;
    [sparse_queue updateTextureMappings:sparse
                                   heap:heap
                             operations:&map_op
                                  count:1];
    [sparse_queue signalEvent:event value:3];

    memset(readback.contents, 0, data_bytes);
    id<MTLCommandBuffer> tile0_restore = [access_queue commandBuffer];
    [tile0_restore encodeWaitForEvent:event value:3];
    id<MTLBlitCommandEncoder> restore_blit = [tile0_restore blitCommandEncoder];
    [restore_blit copyFromTexture:sparse
                     sourceSlice:0
                     sourceLevel:0
                    sourceOrigin:copy_origin
                      sourceSize:copy_size
                        toBuffer:readback
               destinationOffset:0
          destinationBytesPerRow:bytes_per_row
        destinationBytesPerImage:data_bytes];
    [restore_blit endEncoding];
    [tile0_restore commit];
    [tile0_restore waitUntilCompleted];
    const BOOL tile0_restore_ok =
        tile0_restore.status == MTLCommandBufferStatusCompleted &&
        !tile0_restore.error &&
        all_bytes_equal((const uint8_t *)readback.contents, data_bytes, 0x3c);

    [sparse_queue updateTextureMappings:sparse
                                   heap:nil
                             operations:&unmap_op
                                  count:1];
    [sparse_queue signalEvent:event value:4];
    id<MTLCommandBuffer> cleanup_wait = [access_queue commandBuffer];
    [cleanup_wait encodeWaitForEvent:event value:4];
    [cleanup_wait commit];
    [cleanup_wait waitUntilCompleted];
    const BOOL cleanup_ok =
        cleanup_wait.status == MTLCommandBufferStatusCompleted &&
        !cleanup_wait.error;

    printf("texture_page_size=%lu tile=%lux%lu tier=%ld "
           "tile0_write=%s tile1_write=%s tile0_restore=%s cleanup=%s\n",
           (unsigned long)page_bytes,
           (unsigned long)tile_size.width,
           (unsigned long)tile_size.height,
           (long)sparse.sparseTextureTier,
           tile0_write_ok ? "PASS" : "FAIL",
           tile1_write_ok ? "PASS" : "FAIL",
           tile0_restore_ok ? "PASS" : "FAIL",
           cleanup_ok ? "PASS" : "FAIL");

    return tile0_write_ok && tile1_write_ok && tile0_restore_ok && cleanup_ok;
}

int
main(void)
{
    @autoreleasepool {
        if (@available(macOS 26.4, *)) {
            id<MTLDevice> device = MTLCreateSystemDefaultDevice();
            if (!device) {
                fprintf(stderr, "no Metal device\n");
                return 2;
            }

            printf("device=%s\n", device.name.UTF8String);
            printf("registry_id=%llu\n", device.registryID);
            printf("supports_placement_sparse=%s\n",
                   device.supportsPlacementSparse ? "yes" : "no");

            if (!device.supportsPlacementSparse)
                return 77;

            const MTLSparsePageSize page_sizes[] = {
                MTLSparsePageSize16,
                MTLSparsePageSize64,
                MTLSparsePageSize256,
            };

            NSUInteger buffer_passed = 0;
            NSUInteger texture_passed = 0;
            const NSUInteger tested =
                sizeof(page_sizes) / sizeof(page_sizes[0]);
            for (NSUInteger i = 0; i < tested; ++i) {
                if (run_page_size(device, page_sizes[i]))
                    ++buffer_passed;
                if (run_texture_page_size(device, page_sizes[i]))
                    ++texture_passed;
            }

            printf("placement_sparse_buffer tested=%lu passed=%lu failed=%lu\n",
                   (unsigned long)tested,
                   (unsigned long)buffer_passed,
                   (unsigned long)(tested - buffer_passed));
            printf("placement_sparse_texture2d tested=%lu passed=%lu failed=%lu\n",
                   (unsigned long)tested,
                   (unsigned long)texture_passed,
                   (unsigned long)(tested - texture_passed));
            return buffer_passed == tested && texture_passed == tested ? 0 : 1;
        }

        fputs("placement sparse requires macOS 26.4 or newer\n", stderr);
        return 77;
    }
}

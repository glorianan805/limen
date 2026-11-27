#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#import <objc/runtime.h>
#include <unistd.h>
#include <CommonCrypto/CommonDigest.h>
#include <dlfcn.h>

static NSMutableDictionary *records, *owners, *pipelines, *libraries, *states;
static NSMutableSet *installed;
static uint64_t sequence;
static NSString *shader_directory;
static BOOL capturing;
static NSString *trace_directory;
static id<MTLDevice> trace_device;
static uint64_t library_count;
static id<MTLBuffer> checkpoints;
static id<MTLResidencySet> checkpoint_residency;
static uint64_t dispatch_number;
static NSMutableDictionary *dispatches;
static NSMutableSet *resident_queues;
static NSString *skip_render_shader;
static NSUInteger checkpoint_before(id<MTL4ComputeCommandEncoder> enc, NSString *description) {
    if (!checkpoints) return NSNotFound;
    NSUInteger index;
    @synchronized(records) {
        index=dispatch_number++;
        if (index >= 65536) abort();
        dispatches[[@(index) stringValue]]=description;
    }
    [enc barrierAfterEncoderStages:MTLStageDispatch|MTLStageBlit beforeEncoderStages:MTLStageBlit visibilityOptions:MTL4VisibilityOptionDevice];
    [enc fillBuffer:checkpoints range:NSMakeRange(index*4,4) value:1];
    [enc barrierAfterEncoderStages:MTLStageBlit beforeEncoderStages:MTLStageDispatch visibilityOptions:MTL4VisibilityOptionDevice];
    return index;
}
static void checkpoint_after(id<MTL4ComputeCommandEncoder> enc, NSUInteger index) {
    if(index==NSNotFound) return;
    [enc barrierAfterEncoderStages:MTLStageDispatch beforeEncoderStages:MTLStageBlit visibilityOptions:MTL4VisibilityOptionDevice];
    [enc fillBuffer:checkpoints range:NSMakeRange(index*4,4) value:2];
    [enc barrierAfterEncoderStages:MTLStageBlit beforeEncoderStages:MTLStageDispatch|MTLStageBlit visibilityOptions:MTL4VisibilityOptionDevice];
}
static void maybe_capture(void) {
    NSString *latch=[trace_directory stringByAppendingPathComponent:@"capture-next-game"];
    if (library_count >= 50 && !capturing && [[NSFileManager defaultManager] removeItemAtPath:latch error:nil]) {
        MTLCaptureDescriptor *desc=[MTLCaptureDescriptor new];
        desc.captureObject=trace_device; desc.destination=MTLCaptureDestinationGPUTraceDocument;
        desc.outputURL=[NSURL fileURLWithPath:[trace_directory stringByAppendingPathComponent:[NSString stringWithFormat:@"worker-%d.gputrace",getpid()]]];
        NSError *error=nil;
        capturing=[[MTLCaptureManager sharedCaptureManager] startCaptureWithDescriptor:desc error:&error];
        fprintf(stderr,"METAL_TRACE pid=%d capture-started=%d error=%s\n",getpid(),capturing,error.description.UTF8String);
    }
}
static NSValue *key(id object) { return [NSValue valueWithPointer:(__bridge void *)object]; }
static void event(NSString *line) {
    fprintf(stderr, "METAL_TRACE pid=%d %s\n", getpid(), line.UTF8String);
}
static void append(id encoder, NSString *line) {
    @synchronized(records) {
        NSMutableArray *ops = records[owners[key(encoder)]];
        if (ops) [ops addObject:line];
    }
}
static IMP install(Class cls, NSString *name, id block) {
    SEL sel = NSSelectorFromString(name);
    Method method = class_getInstanceMethod(cls, sel);
    if (!method) return NULL;
    IMP original = method_getImplementation(method);
    class_addMethod(cls, sel, original, method_getTypeEncoding(method));
    class_replaceMethod(cls, sel, imp_implementationWithBlock(block), method_getTypeEncoding(method));
    return original;
}
static void hook_encoder(id enc, id cb, BOOL compute) {
    @synchronized(records) {
        owners[key(enc)] = key(cb);
        Class cls = object_getClass(enc);
        NSString *tag = [NSString stringWithFormat:@"encoder:%@", NSStringFromClass(cls)];
        if ([installed containsObject:tag]) return;
        [installed addObject:tag];
        __block IMP set;
        NSString *method = compute ? @"setComputePipelineState:" : @"setRenderPipelineState:";
        SEL selector = NSSelectorFromString(method);
        set = install(cls, method, ^(id self, id state) {
            @synchronized(records) { pipelines[key(self)] = [NSString stringWithFormat:@"%p %@ %@", state, [state label], states[key(state)] ?: @""]; }
            append(self, [NSString stringWithFormat:@"pipeline %@", pipelines[key(self)]]);
            ((void (*)(id,SEL,id))set)(self, selector, state);
        });
        if (compute) {
            __block IMP dispatch;
            dispatch = install(cls, @"dispatchThreads:threadsPerThreadgroup:", ^(id self, MTLSize size, MTLSize group) {
                NSString *description=[NSString stringWithFormat:@"dispatch %lux%lux%lu group=%lux%lux%lu pso=%@", size.width,size.height,size.depth,group.width,group.height,group.depth,pipelines[key(self)]];
                append(self,description);
                NSUInteger index=checkpoint_before(self,description);
                ((void (*)(id,SEL,MTLSize,MTLSize))dispatch)(self, @selector(dispatchThreads:threadsPerThreadgroup:), size, group);
                checkpoint_after(self,index);
            });
            __block IMP indirect;
            indirect = install(cls, @"dispatchThreadgroupsWithIndirectBuffer:threadsPerThreadgroup:", ^(id self, uint64_t address, MTLSize group) {
                NSString *description=[NSString stringWithFormat:@"dispatch-indirect addr=%llx group=%lux%lux%lu pso=%@",(unsigned long long)address,group.width,group.height,group.depth,pipelines[key(self)]];
                append(self,description);
                NSUInteger index=checkpoint_before(self,description);
                ((void (*)(id,SEL,uint64_t,MTLSize))indirect)(self,NSSelectorFromString(@"dispatchThreadgroupsWithIndirectBuffer:threadsPerThreadgroup:"),address,group);
                checkpoint_after(self,index);
            });
        } else {
            __block IMP draw;
            draw=install(cls,@"drawPrimitives:vertexStart:vertexCount:instanceCount:baseInstance:",^(id self,NSUInteger type,NSUInteger start,NSUInteger count,NSUInteger instances,NSUInteger base) {
                NSString *pso=pipelines[key(self)];
                BOOL skip=skip_render_shader.length && [pso containsString:skip_render_shader];
                append(self,[NSString stringWithFormat:@"draw type=%lu start=%lu count=%lu instances=%lu base=%lu skip=%d pso=%@",type,start,count,instances,base,skip,pso]);
                if(!skip) ((void (*)(id,SEL,NSUInteger,NSUInteger,NSUInteger,NSUInteger,NSUInteger))draw)(self,NSSelectorFromString(@"drawPrimitives:vertexStart:vertexCount:instanceCount:baseInstance:"),type,start,count,instances,base);
            });
            __block IMP indexed;
            indexed=install(cls,@"drawIndexedPrimitives:indexCount:indexType:indexBuffer:indexBufferLength:instanceCount:baseVertex:baseInstance:",^(id self,NSUInteger type,NSUInteger count,NSUInteger indexType,uint64_t address,NSUInteger length,NSUInteger instances,NSInteger baseVertex,NSUInteger base) {
                NSString *pso=pipelines[key(self)];
                BOOL skip=skip_render_shader.length && [pso containsString:skip_render_shader];
                append(self,[NSString stringWithFormat:@"draw-indexed type=%lu count=%lu instances=%lu skip=%d pso=%@",type,count,instances,skip,pso]);
                if(!skip) ((void (*)(id,SEL,NSUInteger,NSUInteger,NSUInteger,uint64_t,NSUInteger,NSUInteger,NSInteger,NSUInteger))indexed)(self,NSSelectorFromString(@"drawIndexedPrimitives:indexCount:indexType:indexBuffer:indexBufferLength:instanceCount:baseVertex:baseInstance:"),type,count,indexType,address,length,instances,baseVertex,base);
            });
        }
    }
}
static void hook_buffer(id cb) {
    @synchronized(records) {
        Class cls = object_getClass(cb);
        NSString *tag = [NSString stringWithFormat:@"buffer:%@", NSStringFromClass(cls)];
        if ([installed containsObject:tag]) return;
        [installed addObject:tag];
        __block IMP begin;
        begin = install(cls,@"beginCommandBufferWithAllocator:",^(id self,id allocator) {
            @synchronized(records) { records[key(self)] = [NSMutableArray array]; }
            ((void (*)(id,SEL,id))begin)(self,@selector(beginCommandBufferWithAllocator:),allocator);
        });
        __block IMP compute;
        compute = install(cls,@"computeCommandEncoder",^id(id self) {
            id enc = ((id (*)(id,SEL))compute)(self,@selector(computeCommandEncoder));
            hook_encoder(enc,self,YES); append(enc,@"compute-encoder"); return enc;
        });
        __block IMP render;
        render = install(cls,@"renderCommandEncoderWithDescriptor:",^id(id self,id desc) {
            id enc = ((id (*)(id,SEL,id))render)(self,@selector(renderCommandEncoderWithDescriptor:),desc);
            hook_encoder(enc,self,NO); append(enc,[NSString stringWithFormat:@"render-encoder %@",desc]); return enc;
        });
    }
}
static void hook_queue(id queue) {
    @synchronized(records) {
        Class cls=object_getClass(queue);
        NSString *tag=[NSString stringWithFormat:@"queue:%@",NSStringFromClass(cls)];
        if ([installed containsObject:tag]) return;
        [installed addObject:tag];
        __block IMP commit;
        commit=install(cls,@"commit:count:options:",^(id self,id *buffers,NSUInteger count,MTL4CommitOptions *options) {
            uint64_t serial;
            NSMutableArray *snapshot=[NSMutableArray array];
            @synchronized(records) {
                if(checkpoints && ![resident_queues containsObject:key(self)]) {
                    [(id<MTL4CommandQueue>)self addResidencySet:checkpoint_residency];
                    [resident_queues addObject:key(self)];
                }
                serial=++sequence;
                for(NSUInteger i=0;i<count;i++) [snapshot addObject:@{ @"buffer":[NSString stringWithFormat:@"%p",buffers[i]], @"label":[buffers[i] label] ?: @"", @"ops":[[records[key(buffers[i])] copy] autorelease] ?: @[] }];
            }
            NSData *json=[NSJSONSerialization dataWithJSONObject:snapshot options:0 error:nil];
            event([NSString stringWithFormat:@"commit=%llu queue=%p %@",(unsigned long long)serial,self,[[[NSString alloc] initWithData:json encoding:NSUTF8StringEncoding] autorelease]]);
            [options addFeedbackHandler:^(id<MTL4CommitFeedback> feedback) {
                event([NSString stringWithFormat:@"complete=%llu queue=%p start=%.9f end=%.9f error=%@ info=%@",(unsigned long long)serial,self,feedback.GPUStartTime,feedback.GPUEndTime,feedback.error,feedback.error.userInfo]);
                if (feedback.error && capturing) {
                    [[MTLCaptureManager sharedCaptureManager] stopCapture];
                    capturing=NO; event(@"capture-stopped-after-error");
                }
                if (feedback.error && checkpoints) {
                    @synchronized(records) {
                        unsigned char *bytes=checkpoints.contents;
                        for(uint64_t i=0;i<dispatch_number;i++) {
                            if(bytes[i*4]!=2 && (bytes[i*4] || (i && bytes[(i-1)*4]==2))) event([NSString stringWithFormat:@"checkpoint=%llu state=%d %@",(unsigned long long)i,bytes[i*4],dispatches[[@(i) stringValue]]]);
                        }
                        NSData *data=[NSData dataWithBytes:bytes length:dispatch_number*4];
                        [data writeToFile:[trace_directory stringByAppendingPathComponent:[NSString stringWithFormat:@"checkpoints-%d.bin",getpid()]] atomically:YES];
                        NSData *mapping=[NSJSONSerialization dataWithJSONObject:dispatches options:NSJSONWritingFragmentsAllowed error:nil];
                        [mapping writeToFile:[trace_directory stringByAppendingPathComponent:[NSString stringWithFormat:@"checkpoints-%d.json",getpid()]] atomically:YES];
                    }
                }
            }];
            ((void (*)(id,SEL,id*,NSUInteger,id))commit)(self,@selector(commit:count:options:),buffers,count,options);
        });
    }
}
static NSString *function_name(MTL4FunctionDescriptor *function) {
    if ([function isKindOfClass:[MTL4LibraryFunctionDescriptor class]]) {
        MTL4LibraryFunctionDescriptor *desc=(id)function;
        return [NSString stringWithFormat:@"%@:%@",libraries[key(desc.library)] ?: @"unknown-library",desc.name];
    }
    return function.description ?: @"none";
}
static void hook_compiler(id compiler) {
    Class cls=object_getClass(compiler);
    __block IMP library;
    library=install(cls,@"newLibraryWithDescriptor:error:",^id(id self,MTL4LibraryDescriptor *desc,NSError **error) {
        @synchronized(records) { library_count++; maybe_capture(); }
        NSData *data=[desc.source dataUsingEncoding:NSUTF8StringEncoding];
        unsigned char digest[CC_SHA256_DIGEST_LENGTH]; CC_SHA256(data.bytes,(CC_LONG)data.length,digest);
        NSMutableString *sha=[NSMutableString string]; for(unsigned i=0;i<sizeof(digest);i++) [sha appendFormat:@"%02x",digest[i]];
        [data writeToFile:[shader_directory stringByAppendingPathComponent:[sha stringByAppendingString:@".metal"]] atomically:YES];
        if ([sha isEqualToString:@"3f45dd290a459865c02089a5d87013d3fa546340d1da9b3e46479470ab6ad374"] && [[NSFileManager defaultManager] fileExistsAtPath:[trace_directory stringByAppendingPathComponent:@"bound-cluster-loop"]]) {
            desc.source=[desc.source stringByReplacingOccurrencesOfString:@"no_crash < 18446744073709551615" withString:@"no_crash < 32"];
            [desc.source writeToFile:[shader_directory stringByAppendingPathComponent:[sha stringByAppendingString:@".bound32.metal"]] atomically:YES encoding:NSUTF8StringEncoding error:nil];
            event([NSString stringWithFormat:@"diagnostic-bound-loop source=%@ iterations=32",sha]);
        }
        id lib=((id (*)(id,SEL,id,NSError**))library)(self,@selector(newLibraryWithDescriptor:error:),desc,error);
        @synchronized(records) { if(lib) libraries[key(lib)]=sha; }
        return lib;
    });
    __block IMP compute;
    compute=install(cls,@"newComputePipelineStateWithDescriptor:compilerTaskOptions:error:",^id(id self,MTL4ComputePipelineDescriptor *desc,id options,NSError **error) {
        id pso=((id (*)(id,SEL,id,id,NSError**))compute)(self,@selector(newComputePipelineStateWithDescriptor:compilerTaskOptions:error:),desc,options,error);
        @synchronized(records) { if(pso) states[key(pso)]=function_name(desc.computeFunctionDescriptor); }
        return pso;
    });
    __block IMP render;
    render=install(cls,@"newRenderPipelineStateWithDescriptor:compilerTaskOptions:error:",^id(id self,MTL4RenderPipelineDescriptor *desc,id options,NSError **error) {
        id pso=((id (*)(id,SEL,id,id,NSError**))render)(self,@selector(newRenderPipelineStateWithDescriptor:compilerTaskOptions:error:),desc,options,error);
        @synchronized(records) { if(pso) states[key(pso)]=[NSString stringWithFormat:@"vertex=%@ fragment=%@",function_name(desc.vertexFunctionDescriptor),function_name(desc.fragmentFunctionDescriptor)]; }
        return pso;
    });
}
__attribute__((constructor)) static void setup(void) {
    @autoreleasepool {
        records=[NSMutableDictionary new]; owners=[NSMutableDictionary new]; pipelines=[NSMutableDictionary new]; libraries=[NSMutableDictionary new]; states=[NSMutableDictionary new]; installed=[NSMutableSet new];
        Dl_info location; dladdr((void *)setup,&location);
        NSString *directory=[[NSString stringWithUTF8String:location.dli_fname] stringByDeletingLastPathComponent];
        trace_directory=[directory retain];
        skip_render_shader=[[[NSString stringWithContentsOfFile:[directory stringByAppendingPathComponent:@"skip-render-shader"] encoding:NSUTF8StringEncoding error:nil] stringByTrimmingCharactersInSet:NSCharacterSet.whitespaceAndNewlineCharacterSet] retain];
        setenv("MTL_CAPTURE_ENABLED","1",1);
        if ([[NSFileManager defaultManager] fileExistsAtPath:[directory stringByAppendingPathComponent:@"disable-metal-cache"]]) setenv("LIMEN_KK_METAL_CACHE_DIR","0",1);
        if ([[NSFileManager defaultManager] fileExistsAtPath:[directory stringByAppendingPathComponent:@"shader-validation"]]) setenv("MTL_SHADER_VALIDATION","1",1);
        id<MTLDevice> device=MTLCreateSystemDefaultDevice();
        trace_device=device;
        if (!device) return;
        if ([[NSFileManager defaultManager] fileExistsAtPath:[directory stringByAppendingPathComponent:@"gpu-checkpoints"]]) {
            checkpoints=[device newBufferWithLength:65536*4 options:MTLResourceStorageModeShared];
            memset(checkpoints.contents,0,65536*4);
            MTLResidencySetDescriptor *desc=[MTLResidencySetDescriptor new];
            checkpoint_residency=[device newResidencySetWithDescriptor:desc error:nil];
            [checkpoint_residency addAllocation:checkpoints]; [checkpoint_residency commit];
            dispatches=[NSMutableDictionary new]; resident_queues=[NSMutableSet new];
        }
        if ([[NSProcessInfo.processInfo.arguments componentsJoinedByString:@" "] containsString:@"Outskirts"]) {
            library_count=50; maybe_capture();
        }
        shader_directory=[[directory stringByAppendingPathComponent:@"shaders"] retain];
        [[NSFileManager defaultManager] createDirectoryAtPath:shader_directory withIntermediateDirectories:YES attributes:nil error:nil];
        NSString *latch=[directory stringByAppendingPathComponent:@"capture-next-worker"];
        if ([[NSFileManager defaultManager] removeItemAtPath:latch error:nil]) {
            MTLCaptureDescriptor *desc=[MTLCaptureDescriptor new];
            desc.captureObject=device; desc.destination=MTLCaptureDestinationGPUTraceDocument;
            desc.outputURL=[NSURL fileURLWithPath:[directory stringByAppendingPathComponent:[NSString stringWithFormat:@"worker-%d.gputrace",getpid()]]];
            NSError *error=nil;
            capturing=[[MTLCaptureManager sharedCaptureManager] startCaptureWithDescriptor:desc error:&error];
            event([NSString stringWithFormat:@"capture-started=%d error=%@",capturing,error]);
        }
        hook_buffer([device newCommandBuffer]);
        hook_queue([device newMTL4CommandQueue]);
        hook_compiler([device newCompilerWithDescriptor:[MTL4CompilerDescriptor new] error:nil]);
        event(@"installed");
    }
}

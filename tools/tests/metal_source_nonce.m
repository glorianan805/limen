// Diagnostic only: perturb Metal source identity in matched throughput runs.
// Opaque OS/backend caches are not purged or proven cold. Never bundle this library.
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#import <objc/runtime.h>
#include <CommonCrypto/CommonDigest.h>
#include <ctype.h>
#include <stdio.h>
#include <stdlib.h>

static const char *tag;
static id (*original)(id, SEL, MTL4LibraryDescriptor *, NSError **);

static id cold_library(id self, SEL selector, MTL4LibraryDescriptor *descriptor,
                       NSError **error) {
    if (descriptor.source) {
        NSData *source = [descriptor.source dataUsingEncoding:NSUTF8StringEncoding];
        unsigned char hash[CC_SHA256_DIGEST_LENGTH];
        if (source.length > UINT32_MAX) abort();
        CC_SHA256(source.bytes, (CC_LONG)source.length, hash);
        char key[CC_SHA256_DIGEST_LENGTH * 2 + 1];
        for (unsigned i = 0; i < sizeof(hash); i++)
            snprintf(key + i * 2, 3, "%02x", hash[i]);
        descriptor.source = [NSString stringWithFormat:
            @"constant uint limen_cold_%s_%s = 1u;\n%@", tag, key, descriptor.source];
    }
    return original(self, selector, descriptor, error);
}

__attribute__((constructor)) static void install(void) {
    tag = getenv("LIMEN_TEST_COLD_SOURCE_TAG");
    if (!tag || !*tag) return;
    for (const unsigned char *p = (const unsigned char *)tag; *p; p++)
        if (!isalnum(*p) && *p != '_') abort();
    @autoreleasepool {
        id<MTLDevice> device = MTLCreateSystemDefaultDevice();
        id<MTL4Compiler> compiler = [device newCompilerWithDescriptor:
            [MTL4CompilerDescriptor new] error:NULL];
        Method method = class_getInstanceMethod(object_getClass(compiler),
            @selector(newLibraryWithDescriptor:error:));
        if (!method) abort();
        original = (void *)method_getImplementation(method);
        method_setImplementation(method, (IMP)cold_library);
        fprintf(stderr, "LIMEN_TEST_COLD_SOURCE:tag=%s:class=%s\n", tag,
                class_getName(object_getClass(compiler)));
    }
}

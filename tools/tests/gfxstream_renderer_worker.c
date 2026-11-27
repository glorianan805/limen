/* The process-proxy gate uses the same renderer API as Limen's virtio GPU. */
#include <virglrenderer.h>
#include <stdio.h>
#include <stdint.h>
#include <stdatomic.h>
#include <unistd.h>

static atomic_int signaled;
static atomic_int receiver_signaled;
static void retire(void *cookie, uint32_t ctx, uint32_t ring, uint64_t fence) {
    (void)cookie;
    printf("context-fence=%u:%llu:%llu\n", ctx, (unsigned long long)ring, (unsigned long long)fence);
    if (ctx == 7 && ring == 1 && fence == 123) atomic_store(&signaled, 1);
    if (ctx == 8 && ring == 1 && fence == 124) atomic_store(&receiver_signaled, 1);
}
int main(void) {
    struct virgl_renderer_callbacks cb = {.version = 4, .write_context_fence = retire};
    int flags = VIRGL_RENDERER_NO_VIRGL | VIRGL_RENDERER_RENDER_SERVER |
                VIRGL_RENDERER_THREAD_SYNC | VIRGL_RENDERER_ASYNC_FENCE_CB |
                VIRGL_RENDERER_USE_EXTERNAL_BLOB | (1 << 16);
    int result = virgl_renderer_init(NULL, flags, &cb);
    printf("init=%d\n", result);
    if (result) return 1;
    uint32_t version = 0, size = 0;
    virgl_renderer_get_cap_set(3, &version, &size);
    printf("capset=3 version=%u size=%u\n", version, size);
    if (size != 112) return 2;
    result = virgl_renderer_context_create_with_flags(7, 3, 9, "limen-api");
    printf("context=%d\n", result);
    if (result) return 3;
    struct virgl_renderer_resource_create_blob_args args = {
        .res_handle = 11, .ctx_id = 7, .blob_mem = 2, .blob_flags = 1,
        .blob_id = 0, .size = 1064960,
    };
    result = virgl_renderer_resource_create_blob(&args);
    printf("ring-blob=%d\n", result);
    if (result) return 4;
    void *address = NULL;
    uint64_t length = 0;
    result = virgl_renderer_resource_map(11, &address, &length);
    printf("map=%d length=%llu\n", result, (unsigned long long)length);
    if (result || !address || length != args.size) return 5;
    ((unsigned char *)address)[length - 1] = 42;
    uint32_t asg_create[] = {0x1001, 11};
    result = virgl_renderer_submit_cmd(asg_create, 7, 2);
    printf("asg-create=%d\n", result);
    if (result) return 6;
    uint32_t color_create[] = {0xa003, 2, 1, 2 | (1u << 22), 16, 16, 1, 1, 0, 0, 0, 0, 27, 0};
    result = virgl_renderer_submit_cmd(color_create, 7, sizeof(color_create) / 4);
    printf("color-command=%d\n", result);
    if (result) return 7;
    struct virgl_renderer_resource_create_blob_args color = {
        .res_handle = 12, .ctx_id = 7, .blob_mem = 2, .blob_flags = 6,
        .blob_id = 27, .size = 16384,
    };
    result = virgl_renderer_resource_create_blob(&color);
    printf("color-blob=%d\n", result);
    if (result) return 8;
    result = virgl_renderer_context_create_with_flags(8, 3, 8, "receiver");
    printf("receiver-context=%d\n", result);
    if (result) return 11;
    virgl_renderer_ctx_attach_resource(8, 12);
    result = virgl_renderer_context_create_fence(8, 0, 1, 124);
    printf("receiver-fence=%d\n", result);
    if (result) return 12;
    for (int i = 0; i < 2000 && !atomic_load(&receiver_signaled); i++) usleep(1000);
    if (!atomic_load(&receiver_signaled)) return 13;
    printf("receiver-worker=alive-after-import\n");
    virgl_renderer_ctx_detach_resource(8, 12);
    virgl_renderer_context_destroy(8);
    virgl_renderer_resource_unref(12);
    uint32_t buffer_create[] = {0xa003, 0, 64, 1u << 22, 3686400, 1, 1, 1, 0, 0, 0, 0, 28, 0};
    result = virgl_renderer_submit_cmd(buffer_create, 7, sizeof(buffer_create) / 4);
    printf("buffer-command=%d\n", result);
    if (result) return 9;
    struct virgl_renderer_resource_create_blob_args buffer = {
        .res_handle = 13, .ctx_id = 7, .blob_mem = 2, .blob_flags = 6,
        .blob_id = 28, .size = 3686400,
    };
    result = virgl_renderer_resource_create_blob(&buffer);
    printf("buffer-blob=%d\n", result);
    if (result) return 10;
    virgl_renderer_resource_unref(13);
    result = virgl_renderer_context_create_fence(7, 0, 1, 123);
    printf("fence=%d\n", result);
    for (int i = 0; i < 2000 && !atomic_load(&signaled); i++) usleep(1000);
    virgl_renderer_resource_unmap(11);
    virgl_renderer_resource_unref(11);
    virgl_renderer_context_destroy(7);
    virgl_renderer_cleanup(NULL);
    printf("teardown=complete fence-complete=%d\n", atomic_load(&signaled));
    return result || !atomic_load(&signaled);
}

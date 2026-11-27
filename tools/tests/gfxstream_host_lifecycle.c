/* Native host API gate; this does not qualify guest rendering or presentation. */
#include <gfxstream/virtio-gpu-gfxstream-renderer.h>
#include <gfxstream/virtio-gpu-gfxstream-renderer-unstable.h>
#include <inttypes.h>
#include <fcntl.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

static atomic_int completed;
static void fence(void *cookie, struct stream_renderer_fence *value) {
    (void)cookie;
    printf("fence=%" PRIu64 " context=%u ring=%u\n", value->fence_id, value->ctx_id, value->ring_idx);
    completed = value->fence_id == 123;
}

/* The source FD belongs to the caller on both success and failure. */
static int check_receiver_blob(int fd, uint64_t size) {
    if (stream_renderer_context_create(8, 8, "receiver", 3)) return 1;
    struct stream_renderer_create_blob args = {
        .blob_mem = STREAM_BLOB_MEM_GUEST,
        .blob_flags = STREAM_BLOB_FLAG_CREATE_GUEST_HANDLE,
        .blob_id = 111,
        .size = size,
    };
    struct stream_renderer_handle handle = {fd, STREAM_HANDLE_TYPE_MEM_SHM};
    int result = stream_renderer_create_blob(8, 111, &args, NULL, 0, &handle);
    printf("receiver-blob=%d\n", result);
    if (result || fcntl(fd, F_GETFD) < 0) return 1;

    args.blob_id = 112;
    args.size = size + 16384;
    result = stream_renderer_create_blob(8, 112, &args, NULL, 0, &handle);
    printf("receiver-oversized=%d\n", result);
    if (!result || fcntl(fd, F_GETFD) < 0) return 1;

    args.blob_id = 111;
    args.size = size;
    result = stream_renderer_create_blob(8, 113, &args, NULL, 0, &handle);
    printf("receiver-duplicate=%d\n", result);
    if (!result) return 1;
    stream_renderer_resource_unref(111);
    result = stream_renderer_create_blob(8, 114, &args, NULL, 0, &handle);
    printf("receiver-reuse-after-unref=%d\n", result);
    if (result) return 1;
    stream_renderer_resource_unref(114);
    stream_renderer_context_destroy(8);
    return fcntl(fd, F_GETFD) < 0;
}
int main(int argc, char **argv) {
    struct stream_renderer_param params[] = {
        {STREAM_RENDERER_PARAM_USER_DATA, 0},
        {STREAM_RENDERER_PARAM_RENDERER_FLAGS,
         STREAM_RENDERER_FLAGS_USE_VK_BIT | STREAM_RENDERER_FLAGS_USE_SURFACELESS_BIT |
         STREAM_RENDERER_FLAGS_USE_EXTERNAL_BLOB | STREAM_RENDERER_FLAGS_USE_SYSTEM_BLOB},
        {STREAM_RENDERER_PARAM_FENCE_CALLBACK, (uintptr_t)fence},
    };
    int result = stream_renderer_init(params, sizeof(params) / sizeof(params[0]));
    printf("init=%d\n", result);
    if (result) return 1;
    uint32_t version = 0, size = 0;
    stream_renderer_get_cap_set(3, &version, &size);
    printf("capset=3 version=%u size=%u\n", version, size);
    if (!size || size > 65536) return 2;
    void *caps = calloc(1, size);
    stream_renderer_fill_caps(3, version, caps);
    if (argc == 2 || (argc == 3 && !strcmp(argv[2], "--color-export"))) {
        FILE *output = fopen(argv[1], "wb");
        if (!output || fwrite(caps, 1, size, output) != size || fclose(output)) return 2;
    } else if (argc != 1) return 2;
    for (uint32_t i = 0; i + 4 <= size; i += 4) {
        uint32_t word;
        memcpy(&word, (char *)caps + i, 4);
        printf("cap[%u]=0x%08x\n", i, word);
    }
    free(caps);
    result = stream_renderer_context_create(7, 9, "limen-api", 3);
    printf("context=%d\n", result);
    if (result) return 3;
    struct stream_renderer_create_blob blob = {STREAM_BLOB_MEM_HOST3D, STREAM_BLOB_FLAG_USE_MAPPABLE, 0, 1048576};
    result = stream_renderer_create_blob(7, 11, &blob, NULL, 0, NULL);
    printf("ring-blob=%d\n", result);
    if (result) return 4;
    struct stream_renderer_handle handle = {-1, 0};
    result = stream_renderer_export_blob(11, &handle);
    printf("export=%d type=%u\n", result, handle.handle_type);
    if (result) return 6;
    if (handle.handle_type != STREAM_HANDLE_TYPE_MEM_SHM) return 5;
    void *mapping = mmap(NULL, (size_t)blob.size, PROT_READ | PROT_WRITE, MAP_SHARED,
                         (int)handle.os_handle, 0);
    if (mapping == MAP_FAILED) { perror("mmap ring"); return 5; }
    memset(mapping, 0, (size_t)blob.size);
    printf("shared-map=success length=%" PRIu64 "\n", blob.size);
    if (check_receiver_blob((int)handle.os_handle, blob.size)) return 9;
    munmap(mapping, (size_t)blob.size);
    close((int)handle.os_handle);
    struct stream_renderer_fence f = {STREAM_RENDERER_FLAG_FENCE, 123, 0, 0};
    result = stream_renderer_create_fence(&f);
    printf("create-fence=%d\n", result);
    for (int i = 0; i < 1000 && !completed; i++) usleep(1000);
    stream_renderer_resource_unref(11);
    int color_result = 0;
    if (argc == 3) {
        struct stream_renderer_resource_create_args image = {
            .handle = 12, .target = 2, .format = 1, .bind = 2,
            .width = 16, .height = 16, .depth = 1, .array_size = 1,
        };
        color_result = stream_renderer_resource_create(&image, NULL, 0);
        printf("color-create=%d\n", color_result);
        if (!color_result) {
            struct stream_renderer_handle color_handle = {-1, 0};
            color_result = stream_renderer_export_blob(12, &color_handle);
            printf("color-export=%d type=%u\n", color_result, color_handle.handle_type);
            if (!color_result) {
                struct stat storage;
                int fd = (int)color_handle.os_handle;
                if (color_handle.handle_type != STREAM_HANDLE_TYPE_MEM_SHM ||
                    fstat(fd, &storage) || storage.st_size < 1024) return 7;
                unsigned char *bytes = mmap(NULL, (size_t)storage.st_size,
                                            PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
                if (bytes == MAP_FAILED) return 7;
                bytes[0] = 0x37;
                stream_renderer_resource_unref(12);
                pid_t child = fork();
                if (!child) {
                    munmap(bytes, (size_t)storage.st_size);
                    unsigned char *consumer = mmap(NULL, (size_t)storage.st_size,
                                                    PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
                    if (consumer == MAP_FAILED || consumer[0] != 0x37) _exit(8);
                    consumer[1] = 0xa9;
                    _exit(0);
                }
                int status = 0;
                if (child < 0 || waitpid(child, &status, 0) != child ||
                    !WIFEXITED(status) || WEXITSTATUS(status) || bytes[1] != 0xa9) return 8;
                printf("color-cross-process=shared-pages-after-resource-unref\n");
                munmap(bytes, (size_t)storage.st_size);
                close(fd);
            } else {
                stream_renderer_resource_unref(12);
            }
        }
    }
    stream_renderer_context_destroy(7);
    stream_renderer_teardown();
    printf("teardown=complete fence-complete=%d\n", completed);
    return result || !completed || color_result;
}

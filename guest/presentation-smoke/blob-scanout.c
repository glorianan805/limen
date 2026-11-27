#include <errno.h>
#include <fcntl.h>
#include <inttypes.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <unistd.h>

#include <drm.h>
#include <drm_fourcc.h>
#include <virtgpu_drm.h>
#include <xf86drm.h>
#include <xf86drmMode.h>

enum {
    WIDTH = 1280,
    HEIGHT = 720,
    BYTES_PER_PIXEL = 4,
};

static void die(const char *operation) {
    fprintf(stderr, "%s: %s\n", operation, strerror(errno));
    exit(EXIT_FAILURE);
}

static uint64_t fnv64(const uint8_t *bytes, size_t length) {
    uint64_t hash = UINT64_C(0xcbf29ce484222325);
    for (size_t index = 0; index < length; ++index) {
        hash ^= bytes[index];
        hash *= UINT64_C(0x100000001b3);
    }
    return hash;
}

static void fill_pattern(uint8_t *pixels, uint32_t stride) {
    for (uint32_t y = 0; y < HEIGHT; ++y) {
        uint8_t *row = pixels + (size_t)y * stride;
        for (uint32_t x = 0; x < WIDTH; ++x) {
            const int left = x < WIDTH / 2;
            const int top = y < HEIGHT / 2;
            row[x * 4 + 0] = (uint8_t)(left ? 0x20 : 0xe0); /* blue */
            row[x * 4 + 1] = (uint8_t)(top ? 0xc0 : 0x30);  /* green */
            row[x * 4 + 2] = (uint8_t)((x ^ y) & 0xff);     /* red */
            row[x * 4 + 3] = 0xff;
        }
    }
}

static drmModeConnector *connected_connector(int fd, drmModeRes *resources) {
    for (int index = 0; index < resources->count_connectors; ++index) {
        drmModeConnector *connector =
            drmModeGetConnector(fd, resources->connectors[index]);
        if (connector != NULL && connector->connection == DRM_MODE_CONNECTED &&
            connector->count_modes > 0) {
            return connector;
        }
        drmModeFreeConnector(connector);
    }
    return NULL;
}

static uint32_t choose_crtc(int fd, drmModeRes *resources,
                            drmModeConnector *connector) {
    if (connector->encoder_id != 0) {
        drmModeEncoder *encoder = drmModeGetEncoder(fd, connector->encoder_id);
        if (encoder != NULL) {
            const uint32_t crtc_id = encoder->crtc_id;
            drmModeFreeEncoder(encoder);
            if (crtc_id != 0) {
                return crtc_id;
            }
        }
    }
    return resources->count_crtcs > 0 ? resources->crtcs[0] : 0;
}

int main(void) {
    const char *device = "/dev/dri/card0";
    const int fd = open(device, O_RDWR | O_CLOEXEC);
    if (fd < 0) {
        die("open card0");
    }

    struct drm_virtgpu_context_set_param context_parameter = {
        .param = VIRTGPU_CONTEXT_PARAM_CAPSET_ID,
        .value = VIRTGPU_DRM_CAPSET_VENUS,
    };
    struct drm_virtgpu_context_init context = {
        .num_params = 1,
        .ctx_set_params = (uintptr_t)&context_parameter,
    };
    if (drmIoctl(fd, DRM_IOCTL_VIRTGPU_CONTEXT_INIT, &context) != 0) {
        die("DRM_IOCTL_VIRTGPU_CONTEXT_INIT");
    }

    drmModeRes *resources = drmModeGetResources(fd);
    if (resources == NULL) {
        die("drmModeGetResources");
    }
    drmModeConnector *connector = connected_connector(fd, resources);
    if (connector == NULL) {
        fprintf(stderr, "no connected DRM connector\n");
        return EXIT_FAILURE;
    }
    const uint32_t crtc_id = choose_crtc(fd, resources, connector);
    if (crtc_id == 0) {
        fprintf(stderr, "no usable DRM CRTC\n");
        return EXIT_FAILURE;
    }

    const uint32_t stride = WIDTH * BYTES_PER_PIXEL;
    const uint64_t byte_length = (uint64_t)stride * HEIGHT;
    struct drm_virtgpu_resource_create_blob blob = {
        .blob_mem = VIRTGPU_BLOB_MEM_GUEST,
        .blob_flags = VIRTGPU_BLOB_FLAG_USE_SHAREABLE,
        .size = byte_length,
    };
    if (drmIoctl(fd, DRM_IOCTL_VIRTGPU_RESOURCE_CREATE_BLOB, &blob) != 0) {
        die("DRM_IOCTL_VIRTGPU_RESOURCE_CREATE_BLOB");
    }

    struct drm_mode_map_dumb map = {.handle = blob.bo_handle};
    if (drmIoctl(fd, DRM_IOCTL_MODE_MAP_DUMB, &map) != 0) {
        die("DRM_IOCTL_MODE_MAP_DUMB");
    }
    uint8_t *pixels = mmap(NULL, (size_t)byte_length, PROT_READ | PROT_WRITE,
                           MAP_SHARED, fd, (off_t)map.offset);
    if (pixels == MAP_FAILED) {
        die("mmap blob");
    }
    fill_pattern(pixels, stride);

    uint32_t framebuffer = 0;
    const uint32_t handles[4] = {blob.bo_handle, 0, 0, 0};
    const uint32_t pitches[4] = {stride, 0, 0, 0};
    const uint32_t offsets[4] = {0, 0, 0, 0};
    if (drmModeAddFB2(fd, WIDTH, HEIGHT, DRM_FORMAT_XRGB8888, handles, pitches,
                      offsets, &framebuffer, 0) != 0) {
        die("drmModeAddFB2");
    }

    drmModeModeInfo mode = connector->modes[0];
    if (mode.hdisplay != WIDTH || mode.vdisplay != HEIGHT) {
        fprintf(stderr, "unexpected DRM mode: %ux%u\n", mode.hdisplay,
                mode.vdisplay);
        return EXIT_FAILURE;
    }
    uint32_t connector_id = connector->connector_id;
    if (drmModeSetCrtc(fd, crtc_id, framebuffer, 0, 0, &connector_id, 1,
                       &mode) != 0) {
        die("drmModeSetCrtc");
    }
    if (drmModeDirtyFB(fd, framebuffer, NULL, 0) != 0 && errno != ENOSYS) {
        die("drmModeDirtyFB");
    }

    sleep(2);
    printf("LIMEN_PRESENTATION_PIXELS_OK:fnv64=%016" PRIx64 "\n",
           fnv64(pixels, (size_t)byte_length));
    printf("LIMEN_PRESENTATION_OK\n");
    fflush(stdout);

    drmModeRmFB(fd, framebuffer);
    munmap(pixels, (size_t)byte_length);
    struct drm_gem_close close_blob = {.handle = blob.bo_handle};
    (void)drmIoctl(fd, DRM_IOCTL_GEM_CLOSE, &close_blob);
    drmModeFreeConnector(connector);
    drmModeFreeResources(resources);
    close(fd);
    return EXIT_SUCCESS;
}

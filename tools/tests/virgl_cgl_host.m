/* Host capability control; guest versions and visible frames need separate tests. */
#include <virglrenderer.h>
#include <virgl_hw.h>
#include <epoxy/gl.h>
#include <Foundation/Foundation.h>
#include <Metal/Metal.h>
#include <stdio.h>
#include <stdlib.h>
static void fence(void *cookie, uint32_t value) { (void)cookie; (void)value; }
static GLuint shader(GLenum type, const char *text)
{
    GLuint object = glCreateShader(type);
    glShaderSource(object, 1, &text, NULL);
    glCompileShader(object);
    GLint compiled = 0;
    glGetShaderiv(object, GL_COMPILE_STATUS, &compiled);
    if (!compiled) exit(8);
    return object;
}
int main(int argc, char **argv)
{
    struct virgl_renderer_callbacks callbacks = {.version = 4, .write_fence = fence};
    int cookie = 0;
    int result = virgl_renderer_init(&cookie, VIRGL_RENDERER_NATIVE_SHARE_TEXTURE, &callbacks);
    printf("renderer-init=%d\n", result);
    if (result) return 1;
    printf("GL=%s GLSL=%s renderer=%s\n", glGetString(GL_VERSION),
           glGetString(GL_SHADING_LANGUAGE_VERSION), glGetString(GL_RENDERER));
    uint32_t version = 0, size = 0;
    virgl_renderer_get_cap_set(2, &version, &size);
    printf("capset=2 version=%u size=%u\n", version, size);
    if (!size || size > 65536) return 2;
    void *caps = calloc(1, size);
    if (!caps) return 2;
    virgl_renderer_fill_caps(2, version, caps);
    union virgl_caps *virgl = caps;
    GLint tcs_components = 0, tes_components = 0;
    glGetIntegerv(GL_MAX_TESS_CONTROL_TOTAL_OUTPUT_COMPONENTS, &tcs_components);
    glGetIntegerv(GL_MAX_TESS_EVALUATION_OUTPUT_COMPONENTS, &tes_components);
    printf("tessellation outputs: capset tcs=%u tes=%u host components tcs=%d tes=%d\n",
        virgl->v2.max_tcs_outputs, virgl->v2.max_tes_outputs, tcs_components, tes_components);
    if (!virgl->v2.max_tcs_outputs || !virgl->v2.max_tes_outputs ||
        virgl->v2.max_tcs_outputs != (unsigned)tcs_components/4 ||
        virgl->v2.max_tes_outputs != (unsigned)tes_components/4) return 9;
    if (argc == 2) {
        FILE *output = fopen(argv[1], "wb");
        if (!output || fwrite(caps, 1, size, output) != size || fclose(output)) return 2;
    } else if (argc != 1) return 2;
    free(caps);
    for (unsigned pass = 0; pass < 2; pass++) {
        struct virgl_renderer_resource_create_args args = {
            .handle = pass + 1, .target = 2,
            .format = pass ? VIRGL_FORMAT_R8G8B8A8_UNORM : VIRGL_FORMAT_B8G8R8A8_UNORM,
            .bind = VIRGL_BIND_RENDER_TARGET | VIRGL_BIND_SAMPLER_VIEW | VIRGL_BIND_SCANOUT,
            .width = 16, .height = 16, .depth = 1, .array_size = 1,
        };
        result = virgl_renderer_resource_create(&args, NULL, 0);
        printf("scanout-create=%d format=%u\n", result, args.format);
        if (result) return 3;
        struct virgl_renderer_resource_info info = {0};
        if (virgl_renderer_resource_get_info(args.handle, &info)) return 3;
        GLuint fbo;
        glGenFramebuffers(1, &fbo);
        glBindFramebuffer(GL_FRAMEBUFFER, fbo);
        glFramebufferTexture2D(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0,
                               GL_TEXTURE_RECTANGLE, info.tex_id, 0);
        if (glCheckFramebufferStatus(GL_FRAMEBUFFER) != GL_FRAMEBUFFER_COMPLETE) return 4;
        glClearColor(0.25f, 0.5f, 0.75f, 1.0f);
        glClear(GL_COLOR_BUFFER_BIT);
        /* A clear-only test misses an incomplete rectangle sampler. Sample the
         * actual IOSurface into a regular render target before checking export. */
        GLuint target, vao;
        glGenTextures(1, &target);
        glBindTexture(GL_TEXTURE_2D, target);
        glTexImage2D(GL_TEXTURE_2D, 0, GL_RGBA8, 16, 16, 0, GL_RGBA, GL_UNSIGNED_BYTE, NULL);
        glFramebufferTexture2D(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, target, 0);
        GLuint vertex = shader(GL_VERTEX_SHADER,
            "#version 410 core\nvoid main(){vec2 p=vec2((gl_VertexID<<1)&2,gl_VertexID&2);gl_Position=vec4(p*2.-1.,0.,1.);}");
        GLuint fragment = shader(GL_FRAGMENT_SHADER,
            "#version 410 core\nuniform sampler2DRect source;out vec4 color;void main(){color=texture(source,gl_FragCoord.xy);}");
        GLuint program = glCreateProgram();
        glAttachShader(program, vertex); glAttachShader(program, fragment); glLinkProgram(program);
        GLint linked = 0; glGetProgramiv(program, GL_LINK_STATUS, &linked);
        if (!linked) return 8;
        glGenVertexArrays(1, &vao); glBindVertexArray(vao); glUseProgram(program);
        glActiveTexture(GL_TEXTURE0); glBindTexture(GL_TEXTURE_RECTANGLE, info.tex_id);
        glUniform1i(glGetUniformLocation(program, "source"), 0);
        glViewport(0, 0, 16, 16); glDrawArrays(GL_TRIANGLES, 0, 3);
        unsigned char sample[4] = {0};
        glReadPixels(8, 8, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, sample);
        if (abs((int)sample[0]-64)>1 || abs((int)sample[1]-128)>1 ||
            abs((int)sample[2]-191)>1 || sample[3]!=255 || glGetError()) {
            printf("rectangle sampling failed: %u,%u,%u,%u\n",sample[0],sample[1],sample[2],sample[3]);
            return 8;
        }
        glUseProgram(0); glDeleteProgram(program); glDeleteShader(vertex); glDeleteShader(fragment);
        glDeleteVertexArrays(1, &vao); glDeleteTextures(1, &target);
        glFramebufferTexture2D(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_RECTANGLE, info.tex_id, 0);
        printf("rectangle sampling=pass format=%u\n", args.format);
        GLsync done = glFenceSync(GL_SYNC_GPU_COMMANDS_COMPLETE, 0);
        GLenum wait = glClientWaitSync(done, GL_SYNC_FLUSH_COMMANDS_BIT, 1000000000);
        glDeleteSync(done);
        if (wait != GL_ALREADY_SIGNALED && wait != GL_CONDITION_SATISFIED) return 5;
        virgl_renderer_native_handle handle = NULL;
        int type = virgl_renderer_create_handle_for_scanout(args.handle, 16, 16,
                                                           args.format, 0, 64, 0, &handle);
        if (type != VIRGL_NATIVE_HANDLE_METAL_TEXTURE || !handle) return 6;
        unsigned char bytes[16 * 16 * 4] = {0};
        id<MTLTexture> texture = (id<MTLTexture>)handle;
        [texture getBytes:bytes bytesPerRow:64 fromRegion:MTLRegionMake2D(0, 0, 16, 16) mipmapLevel:0];
        const unsigned char expected[4] = {191, 128, 64, 255};
        for (unsigned pixel = 0; pixel < 256; pixel++)
            for (unsigned channel = 0; channel < 4; channel++)
                if (abs((int)bytes[pixel*4+channel] - expected[channel]) > 1) {
                    printf("pixel mismatch %u:%u got=%u expected=%u\n",pixel,channel,bytes[pixel*4+channel],expected[channel]);
                    return 7;
                }
        printf("clear/readback diagnostic=pass format=%u native=IOSurface/Metal no glFinish\n",args.format);
        virgl_renderer_release_handle_for_scanout(type, handle);
        glDeleteFramebuffers(1, &fbo);
        virgl_renderer_resource_unref(args.handle);
    }
    virgl_renderer_cleanup(NULL);
    printf("teardown=complete\n");
    return 0;
}

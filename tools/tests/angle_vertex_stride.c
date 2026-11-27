/* Regression for ANGLE 59adc1910597788676022adb154728a01227dd8e.
 * Exercise one interleaved record, then two, then one again under Metal validation.
 * Also cover the 200-byte stride / 184-byte offset seen in KSl's host crash.
 */
#include <EGL/egl.h>
#include <EGL/eglext.h>
#include <GLES3/gl3.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define CHECK(x) do { if (!(x)) { fprintf(stderr, "failed: %s (EGL=%x GL=%x)\n", #x, eglGetError(), glGetError()); exit(1); } } while (0)

static GLuint shader(GLenum type, const char *source)
{
    GLuint id = glCreateShader(type);
    glShaderSource(id, 1, &source, NULL);
    glCompileShader(id);
    GLint ok;
    glGetShaderiv(id, GL_COMPILE_STATUS, &ok);
    if (!ok) {
        char log[4096];
        glGetShaderInfoLog(id, sizeof(log), NULL, log);
        fprintf(stderr, "%s\n", log);
        exit(1);
    }
    return id;
}

static void pixel(int x, int r, int g, int b)
{
    GLubyte p[4];
    glReadPixels(x, 32, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, p);
    CHECK(glGetError() == GL_NO_ERROR);
    CHECK(p[0] == r && p[1] == g && p[2] == b && p[3] == 255);
}

static void layout(int stride, int offset, int instanced)
{
    glVertexAttribPointer(0, 4, GL_FLOAT, GL_FALSE, stride, NULL);
    glVertexAttribPointer(1, 4, GL_FLOAT, GL_FALSE, stride, (void *)(uintptr_t)offset);
    glVertexAttribDivisor(0, instanced);
    glVertexAttribDivisor(1, instanced);
}

static void draw(const float *data, size_t bytes, int count, int instanced)
{
    glBufferData(GL_ARRAY_BUFFER, bytes, data, GL_STATIC_DRAW);
    glClear(GL_COLOR_BUFFER_BIT);
    if (instanced)
        glDrawArraysInstanced(GL_POINTS, 0, 1, count);
    else
        glDrawArrays(GL_POINTS, 0, count);
    glFinish();
    CHECK(glGetError() == GL_NO_ERROR);
}

int main(void)
{
    PFNEGLGETPLATFORMDISPLAYEXTPROC get_display =
        (PFNEGLGETPLATFORMDISPLAYEXTPROC)eglGetProcAddress("eglGetPlatformDisplayEXT");
    CHECK(get_display);
    const EGLint display_attrs[] = {EGL_PLATFORM_ANGLE_TYPE_ANGLE, EGL_PLATFORM_ANGLE_TYPE_METAL_ANGLE, EGL_NONE};
    EGLDisplay display = get_display(EGL_PLATFORM_ANGLE_ANGLE, NULL, display_attrs);
    CHECK(eglInitialize(display, NULL, NULL));
    CHECK(eglBindAPI(EGL_OPENGL_ES_API));
    const EGLint config_attrs[] = {EGL_SURFACE_TYPE, EGL_PBUFFER_BIT, EGL_RENDERABLE_TYPE, EGL_OPENGL_ES3_BIT,
        EGL_RED_SIZE, 8, EGL_GREEN_SIZE, 8, EGL_BLUE_SIZE, 8, EGL_ALPHA_SIZE, 8, EGL_NONE};
    EGLConfig config;
    EGLint count;
    CHECK(eglChooseConfig(display, config_attrs, &config, 1, &count) && count == 1);
    const EGLint surface_attrs[] = {EGL_WIDTH, 64, EGL_HEIGHT, 64, EGL_NONE};
    EGLSurface surface = eglCreatePbufferSurface(display, config, surface_attrs);
    const EGLint context_attrs[] = {EGL_CONTEXT_CLIENT_VERSION, 3, EGL_NONE};
    EGLContext context = eglCreateContext(display, config, EGL_NO_CONTEXT, context_attrs);
    CHECK(eglMakeCurrent(display, surface, surface, context));
    printf("renderer: %s\n", glGetString(GL_RENDERER));
    fflush(stdout);
    GLuint program = glCreateProgram();
    glAttachShader(program, shader(GL_VERTEX_SHADER, "#version 300 es\nlayout(location=0) in vec4 pos; layout(location=1) in vec4 col; out vec4 color; void main(){gl_Position=pos; gl_PointSize=8.; color=col;}"));
    glAttachShader(program, shader(GL_FRAGMENT_SHADER, "#version 300 es\nprecision mediump float; in vec4 color; out vec4 frag; void main(){frag=color;}"));
    glLinkProgram(program);
    GLint linked;
    glGetProgramiv(program, GL_LINK_STATUS, &linked);
    CHECK(linked);
    glUseProgram(program);
    GLuint buffer;
    glGenBuffers(1, &buffer);
    glBindBuffer(GL_ARRAY_BUFFER, buffer);
    glEnableVertexAttribArray(0);
    glEnableVertexAttribArray(1);
    glViewport(0, 0, 64, 64);
    const float one[] = {0,0,0,1, 1,0,1,1};
    const float two[] = {-.5f,0,0,1, 1,0,0,1, .5f,0,0,1, 0,0,1,1};
    const float green[] = {0,0,0,1, 0,1,0,1};
    for (int instanced = 0; instanced < 2; instanced++) {
        layout(32, 16, instanced);
        draw(one, sizeof(one), 1, instanced);
        pixel(32, 255, 0, 255);
        draw(two, sizeof(two), 2, instanced);
        pixel(16, 255, 0, 0);
        pixel(48, 0, 0, 255);
        draw(green, sizeof(green), 1, instanced);
        pixel(32, 0, 255, 0);
        float padded[50] = {0};
        memcpy(padded, one, 4 * sizeof(float));
        memcpy(padded + 46, one + 4, 4 * sizeof(float));
        layout(200, 184, instanced);
        draw(padded, sizeof(padded), 1, instanced);
        pixel(32, 255, 0, 255);
    }
    CHECK(eglMakeCurrent(display, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT));
    CHECK(eglDestroyContext(display, context));
    CHECK(eglDestroySurface(display, surface));
    CHECK(eglTerminate(display));
    puts("PASS: single/multiple interleaved vertices and instances, including KSl 200/184 layout");
    return 0;
}

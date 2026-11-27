/* SPDX-License-Identifier: MIT
 * Native Linux GL regression for the MSC negative-one-to-one clipping bug.
 * No game assets, FEX, textures, blending or depth attachment are required.
 * Build: cc zink_depth_clip_control.c -o depth-clip -lGL -lX11
 * Run with the selected GL/Vulkan environment and an X11 display.
 * Assisted-by: LLM
 */
#define GL_GLEXT_PROTOTYPES
#include <GL/gl.h>
#include <GL/glext.h>
#include <GL/glx.h>
#include <math.h>
#include <stdio.h>
#include <stdlib.h>

static GLuint
compile(GLenum stage, const char *source)
{
   GLuint shader = glCreateShader(stage);
   glShaderSource(shader, 1, &source, NULL);
   glCompileShader(shader);
   GLint success;
   glGetShaderiv(shader, GL_COMPILE_STATUS, &success);
   if (!success) {
      char log[4096];
      glGetShaderInfoLog(shader, sizeof(log), NULL, log);
      fprintf(stderr, "%s\n", log);
      exit(2);
   }
   return shader;
}

int
main(int argc, char **argv)
{
   Display *display = XOpenDisplay(NULL);
   if (!display) {
      fprintf(stderr, "XOpenDisplay failed\n");
      return 2;
   }
   int attributes[] = {GLX_RGBA, GLX_DOUBLEBUFFER, GLX_RED_SIZE, 8,
                       GLX_GREEN_SIZE, 8, GLX_BLUE_SIZE, 8, None};
   XVisualInfo *visual = glXChooseVisual(display, DefaultScreen(display), attributes);
   if (!visual) {
      fprintf(stderr, "No RGBA GLX visual\n");
      return 2;
   }
   Colormap colormap = XCreateColormap(display, RootWindow(display, visual->screen),
                                     visual->visual, AllocNone);
   XSetWindowAttributes window_attributes = {.colormap = colormap};
   Window window = XCreateWindow(display, RootWindow(display, visual->screen),
                                0, 0, 32, 32, 0, visual->depth, InputOutput,
                                visual->visual, CWColormap, &window_attributes);
   GLXContext context = glXCreateContext(display, visual, NULL, True);
   if (!context || !glXMakeCurrent(display, window, context)) {
      fprintf(stderr, "GLX context failed\n");
      return 2;
   }
   printf("renderer=%s\nversion=%s\n", glGetString(GL_RENDERER), glGetString(GL_VERSION));
   PFNGLCLIPCONTROLPROC clip_control = (PFNGLCLIPCONTROLPROC)
      glXGetProcAddressARB((const GLubyte *)"glClipControl");
   if (!clip_control) {
      fprintf(stderr, "glClipControl unavailable\n");
      return 2;
   }
   const char *vertex =
      "#version 130\n"
      "in vec2 position; uniform vec2 zw;"
      "void main(){gl_Position=vec4(position,zw);}";
   const char *fragment =
      "#version 130\n"
      "void main(){gl_FragColor=vec4(1.,0.,0.,1.);}";
   if (argc > 1 && argv[1][0] == 's')
      vertex = "#version 130\nin vec2 position; uniform vec2 zw;"
               "void main(){gl_Position.xy=position; gl_Position.z=zw.x;"
               "gl_Position.w=zw.y;}";
   if (argc > 1 && argv[1][0] == 'b')
      vertex = "#version 130\nuniform vec2 zw;"
               "void main(){vec2 p=gl_VertexID==0?vec2(-2,-2):"
               "gl_VertexID==1?vec2(2,-2):vec2(0,2); gl_Position=vec4(p,zw);}";
   GLuint program = glCreateProgram();
   glAttachShader(program, compile(GL_VERTEX_SHADER, vertex));
   glAttachShader(program, compile(GL_FRAGMENT_SHADER, fragment));
   glBindAttribLocation(program, 0, "position");
   glLinkProgram(program);
   GLint linked;
   glGetProgramiv(program, GL_LINK_STATUS, &linked);
   if (!linked) {
      fprintf(stderr, "Program link failed\n");
      return 2;
   }
   glUseProgram(program);
   GLint zw = glGetUniformLocation(program, "zw");
   const float vertices[] = {-2, -2, 2, -2, 0, 2};
   GLuint buffer;
   glGenBuffers(1, &buffer);
   glBindBuffer(GL_ARRAY_BUFFER, buffer);
   glBufferData(GL_ARRAY_BUFFER, sizeof(vertices), vertices, GL_STATIC_DRAW);
   glEnableVertexAttribArray(0);
   glVertexAttribPointer(0, 2, GL_FLOAT, GL_FALSE, 0, NULL);
   glViewport(0, 0, 32, 32);
   glDisable(GL_BLEND);
   glDisable(GL_DEPTH_TEST);
   glDisable(GL_STENCIL_TEST);
   glClearColor(0, 0, 0, 1);
   unsigned failures = 0, checks = 0;
   /* Reverse and repeat the conventions on the same context/program. The
    * coefficient must belong to each draw, not shader compilation or binding.
    * w=2 also catches an incorrect conversion using a constant 1 instead of w.
    */
   const GLenum modes[] = {GL_NEGATIVE_ONE_TO_ONE, GL_ZERO_TO_ONE,
                          GL_NEGATIVE_ONE_TO_ONE, GL_ZERO_TO_ONE};
   const float ndc[] = {-1.01f, -1, -.5f, 0, .5f, 1, 1.01f};
   for (unsigned pass = 0; pass < sizeof(modes) / sizeof(modes[0]); pass++) {
      clip_control(GL_LOWER_LEFT, modes[pass]);
      for (unsigned scale = 1; scale <= 2; scale++) {
         for (unsigned i = 0; i < sizeof(ndc) / sizeof(ndc[0]); i++) {
            glUniform2f(zw, ndc[i] * scale, scale);
            glClear(GL_COLOR_BUFFER_BIT);
            glDrawArrays(GL_TRIANGLES, 0, 3);
            unsigned char pixel[4] = {0};
            glReadPixels(16, 16, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, pixel);
            GLenum error = glGetError();
            int expected = ndc[i] <= 1 &&
               ndc[i] >= (modes[pass] == GL_ZERO_TO_ONE ? 0 : -1);
            int correct = pixel[0] == (expected ? 255 : 0) &&
                          pixel[1] == 0 && pixel[2] == 0 && error == GL_NO_ERROR;
            printf("pass=%u convention=%s z/w=%.2f w=%u expected=%s "
                   "pixel=%u,%u,%u,%u error=0x%x %s\n", pass,
                   modes[pass] == GL_ZERO_TO_ONE ? "zero-to-one" : "negative-one-to-one",
                   ndc[i], scale, expected ? "red" : "black",
                   pixel[0], pixel[1], pixel[2], pixel[3], error,
                   correct ? "PASS" : "FAIL");
            checks++;
            failures += !correct;
         }
      }
   }
   printf("checks=%u failures=%u\n", checks, failures);
   glDeleteBuffers(1, &buffer);
   glDeleteProgram(program);
   glXMakeCurrent(display, None, NULL);
   glXDestroyContext(display, context);
   XDestroyWindow(display, window);
   XFreeColormap(display, colormap);
   XFree(visual);
   XCloseDisplay(display);
   return failures ? 1 : 0;
}

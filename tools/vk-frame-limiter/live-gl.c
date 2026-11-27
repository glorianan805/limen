/* SPDX-License-Identifier: MIT OR Apache-2.0
 * Visible, uncapped GLX control for live Zink qualification. Not shipped.
 * Stop normally with the window close button or after 30 monotonic seconds.
 * Count delivered frames with LIMEN_DISPLAY_REPORT, not this loop counter. */
#define _POSIX_C_SOURCE 200809L
#include <GL/gl.h>
#include <GL/glx.h>
#include <X11/Xlib.h>
#include <stdio.h>
#include <time.h>

static double now(void)
{
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return (double)t.tv_sec + (double)t.tv_nsec / 1e9;
}
int main(void)
{
    Display *display = XOpenDisplay(NULL);
    if (!display) return 1;
    int attributes[] = { GLX_RGBA, GLX_DOUBLEBUFFER, GLX_RED_SIZE, 8,
                         GLX_GREEN_SIZE, 8, GLX_BLUE_SIZE, 8, None };
    XVisualInfo *visual = glXChooseVisual(display, DefaultScreen(display), attributes);
    if (!visual) return 2;
    XSetWindowAttributes a = { .colormap = XCreateColormap(display, DefaultRootWindow(display),
                                                         visual->visual, AllocNone),
                              .event_mask = StructureNotifyMask };
    Window window = XCreateWindow(display, DefaultRootWindow(display), 0, 0, 640, 360, 0,
                                   visual->depth, InputOutput, visual->visual,
                                   CWColormap | CWEventMask, &a);
    XStoreName(display, window, "Limen Zink frame limiter test");
    XClassHint klass = { .res_name = "limen_frame_limit_gl", .res_class = "limen_frame_limit_gl" };
    XSetClassHint(display, window, &klass);
    Atom close = XInternAtom(display, "WM_DELETE_WINDOW", False);
    XSetWMProtocols(display, window, &close, 1);
    GLXContext context = glXCreateContext(display, visual, NULL, True);
    if (!context || !glXMakeCurrent(display, window, context)) return 3;
    XMapWindow(display, window);
    typedef void (*swap_interval)(Display *, GLXDrawable, int);
    swap_interval interval = (swap_interval)glXGetProcAddressARB((const GLubyte *)"glXSwapIntervalEXT");
    if (interval) interval(display, window, 0);
    printf("LIMEN_LIMIT_TEST:api=gl:vendor=%s:renderer=%s:version=%s\n",
           glGetString(GL_VENDOR), glGetString(GL_RENDERER), glGetString(GL_VERSION));
    fflush(stdout);
    unsigned long frames = 0;
    double start = now();
    int running = 1;
    while (running && now() - start < 30) {
        while (XPending(display)) {
            XEvent event;
            XNextEvent(display, &event);
            if (event.type == ClientMessage && (Atom)event.xclient.data.l[0] == close) running = 0;
            if (event.type == ConfigureNotify) glViewport(0, 0, event.xconfigure.width, event.xconfigure.height);
        }
        glClearColor(0.08f, 0.12f, 0.2f, 1);
        glClear(GL_COLOR_BUFFER_BIT);
        glBegin(GL_TRIANGLES);
        glColor3f(1, 0.2f, 0.1f); glVertex2f(-0.7f, -0.6f);
        glColor3f(0.1f, 1, 0.3f); glVertex2f(0.7f, -0.6f);
        glColor3f(0.1f, 0.3f, 1); glVertex2f(0, 0.7f);
        glEnd();
        glXSwapBuffers(display, window);
        ++frames;
    }
    GLenum error = glGetError();
    printf("LIMEN_LIMIT_TEST:api=gl:frames=%lu:seconds=%.3f:error=%u\n", frames, now() - start, error);
    glXMakeCurrent(display, None, NULL);
    glXDestroyContext(display, context);
    XDestroyWindow(display, window);
    XFreeColormap(display, a.colormap);
    XFree(visual);
    XCloseDisplay(display);
    return error == GL_NO_ERROR ? 0 : 4;
}

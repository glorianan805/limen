#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <GL/gl.h>
#include <stdio.h>

static unsigned keys, resizes;
static LRESULT CALLBACK window_proc(HWND window, UINT message, WPARAM wparam, LPARAM lparam)
{
    if (message == WM_KEYDOWN && wparam == VK_SPACE) { ++keys; return 0; }
    if (message == WM_SIZE) ++resizes;
    if (message == WM_DESTROY) PostQuitMessage(0);
    return DefWindowProcA(window, message, wparam, lparam);
}

int main(void)
{
    HINSTANCE instance=GetModuleHandleA(NULL);
    WNDCLASSA cls={.style=CS_OWNDC, .lpfnWndProc=window_proc, .hInstance=instance,
                  .lpszClassName="LimenOpenGLWindow"};
    HWND window=NULL;
    HDC dc=NULL;
    HGLRC context=NULL;
    int status=1;
    PIXELFORMATDESCRIPTOR format={.nSize=sizeof(format), .nVersion=1,
        .dwFlags=PFD_DRAW_TO_WINDOW|PFD_SUPPORT_OPENGL|PFD_DOUBLEBUFFER,
        .iPixelType=PFD_TYPE_RGBA, .cColorBits=32, .iLayerType=PFD_MAIN_PLANE};
    setvbuf(stdout,NULL,_IONBF,0);
    if (!RegisterClassA(&cls)) goto done;
    window=CreateWindowA(cls.lpszClassName,"Limen OpenGL qualification",WS_OVERLAPPEDWINDOW,
                        CW_USEDEFAULT,CW_USEDEFAULT,640,400,NULL,NULL,instance,NULL);
    if (!window || !(dc=GetDC(window))) goto done;
    int pixel=ChoosePixelFormat(dc,&format);
    if (!pixel || !SetPixelFormat(dc,pixel,&format) || !(context=wglCreateContext(dc)) || !wglMakeCurrent(dc,context)) goto done;
    printf("LIMEN_GL_IDENTITY:vendor=%s renderer=%s version=%s\n",glGetString(GL_VENDOR),glGetString(GL_RENDERER),glGetString(GL_VERSION));
    /* Context setup belongs to Wine. Report its errors separately from the
     * clear and swap that this workload actually tests. */
    GLenum error;
    while ((error=glGetError())!=GL_NO_ERROR)
        printf("LIMEN_GL_CONTEXT_ERROR:0x%x\n",error);
    ShowWindow(window,SW_SHOW);
    unsigned initial_keys=keys, initial_resizes=resizes;
    for (unsigned frame=0;frame<180;++frame) {
        MSG message;
        RECT rect;
        while (PeekMessageA(&message,NULL,0,0,PM_REMOVE)) {
            if (message.message==WM_QUIT) goto done;
            TranslateMessage(&message); DispatchMessageA(&message);
        }
        GetClientRect(window,&rect);
        glViewport(0,0,rect.right,rect.bottom);
        glClearColor(0.1f,keys>initial_keys?0.8f:0.2f,0.3f,1.0f);
        glClear(GL_COLOR_BUFFER_BIT);
        if ((error=glGetError())!=GL_NO_ERROR) {
            printf("LIMEN_GL_CLEAR_FAILED:0x%x\n",error); goto done;
        }
        if (!SwapBuffers(dc)) {
            printf("LIMEN_GL_SWAP_FAILED:%lu\n",GetLastError()); goto done;
        }
        if (frame==30) {
            INPUT input[2]={{0},{0}};
            input[0].type=INPUT_KEYBOARD;input[0].ki.wVk=VK_SPACE;
            input[1]=input[0];input[1].ki.dwFlags=KEYEVENTF_KEYUP;
            if (SendInput(2,input,sizeof(INPUT))!=2) goto done;
        }
        if (frame==60) SetWindowPos(window,NULL,0,0,800,500,SWP_NOMOVE|SWP_NOZORDER);
        Sleep(16);
    }
    if (keys<=initial_keys || resizes<=initial_resizes) goto done;
    printf("LIMEN_OPENGL_WINDOW_OK:frames=180 keys=%u resizes=%u clear-only=1\n",keys,resizes);
    status=0;
done:
    if (context) { wglMakeCurrent(NULL,NULL);wglDeleteContext(context); }
    if (dc && window) ReleaseDC(window,dc);
    if (window) DestroyWindow(window);
    UnregisterClassA(cls.lpszClassName,instance);
    return status;
}

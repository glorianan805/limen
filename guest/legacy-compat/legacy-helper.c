#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <stdio.h>
#include <string.h>
#include "legacy_probe.h"

static LRESULT CALLBACK helper_window_proc(HWND window, UINT message,
                                           WPARAM wparam, LPARAM lparam)
{
    (void)wparam;
    (void)lparam;
    if (message == WM_CLOSE) {
        DestroyWindow(window);
        return 0;
    }
    if (message == WM_DESTROY) {
        PostQuitMessage(0);
        return 0;
    }
    return DefWindowProcA(window, message, wparam, lparam);
}

int main(int argc, char **argv)
{
    WNDCLASSA cls = {0};
    HWND window;
    MSG message;
    DWORD start;

    setvbuf(stdout, NULL, _IONBF, 0);
    if (argc != 2 || strcmp(argv[1], "--installer-helper")) {
        fprintf(stderr, "LIMEN_LEGACY_FAILED:helper-arguments\n");
        return 2;
    }
    if (sizeof(void *) != 4) {
        fprintf(stderr, "LIMEN_LEGACY_FAILED:helper-not-pe32\n");
        return 3;
    }
    if (!limen_probe_runtime("helper", NULL))
        return 4;

    cls.lpfnWndProc = helper_window_proc;
    cls.hInstance = GetModuleHandleA(NULL);
    cls.lpszClassName = "LimenLegacyI386Helper";
    cls.hCursor = LoadCursor(NULL, IDC_ARROW);
    if (!RegisterClassA(&cls) && GetLastError() != ERROR_CLASS_ALREADY_EXISTS) {
        fprintf(stderr, "LIMEN_LEGACY_FAILED:helper-RegisterClass:error=%lu\n",
                (unsigned long)GetLastError());
        return 5;
    }
    window = CreateWindowA(cls.lpszClassName, "Limen 32-bit helper",
                           WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                           100, 100, 360, 180, NULL, NULL, cls.hInstance, NULL);
    if (!window) {
        fprintf(stderr, "LIMEN_LEGACY_FAILED:helper-CreateWindow:error=%lu\n",
                (unsigned long)GetLastError());
        return 6;
    }
    ShowWindow(window, SW_SHOW);
    UpdateWindow(window);
    puts("LIMEN_HELPER_WINDOW_OK:arch=x86");

    start = GetTickCount();
    while (GetTickCount() - start < 250) {
        while (PeekMessageA(&message, NULL, 0, 0, PM_REMOVE)) {
            TranslateMessage(&message);
            DispatchMessageA(&message);
        }
        Sleep(5);
    }
    DestroyWindow(window);
    puts("LIMEN_LEGACY_HELPER_OK:arch=x86");
    return 0;
}

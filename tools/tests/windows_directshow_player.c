/* Original local clips only; run in a disposable prefix. */
#define COBJMACROS
#include <windows.h>
#include <dshow.h>
#include <stdio.h>

int wmain(int argc, WCHAR **argv)
{
    IGraphBuilder *graph = NULL;
    IMediaControl *control = NULL;
    IMediaEvent *event = NULL;
    IVideoWindow *window = NULL;
    IBasicVideo *video = NULL;
    HRESULT hr;
    long code = 0;
    FILE *report;
    if (argc != 4 || !(report = _wfopen(argv[2], L"w"))) return 2;
    setvbuf(report, NULL, _IONBF, 0);
    CoInitializeEx(NULL, COINIT_APARTMENTTHREADED);
    hr = CoCreateInstance(&CLSID_FilterGraph, NULL, CLSCTX_INPROC_SERVER, &IID_IGraphBuilder, (void **)&graph);
    if (FAILED(hr)) goto done;
    fprintf(report, "MEDIA_STAGE render-file\n");
    hr = IGraphBuilder_RenderFile(graph, argv[1], NULL);
    if (FAILED(hr)) goto done;
    /* S_FALSE/VFW_S_PARTIAL_RENDER isn't full audio+video playback. */
    if (hr != S_OK) { hr = E_FAIL; goto done; }
    if (!wcscmp(argv[3], L"video"))
    {
        long width = 0, height = 0;
        hr = IGraphBuilder_QueryInterface(graph, &IID_IBasicVideo, (void **)&video);
        if (FAILED(hr)) goto done;
        hr = IBasicVideo_GetVideoSize(video, &width, &height);
        fprintf(report, "MEDIA_SIZE width=%ld height=%ld\n", width, height);
        if (FAILED(hr) || width != 128 || height != 96) { hr = E_FAIL; goto done; }
    }
    hr = IGraphBuilder_QueryInterface(graph, &IID_IMediaControl, (void **)&control);
    if (FAILED(hr)) goto done;
    hr = IGraphBuilder_QueryInterface(graph, &IID_IMediaEvent, (void **)&event);
    if (FAILED(hr)) goto done;
    if (SUCCEEDED(IGraphBuilder_QueryInterface(graph, &IID_IVideoWindow, (void **)&window)))
    {
        IVideoWindow_put_Caption(window, L"Limen DirectShow media check");
        IVideoWindow_SetWindowPosition(window, 60, 60, 512, 384);
    }
    fprintf(report, "MEDIA_STAGE run\n");
    hr = IMediaControl_Run(control);
    if (FAILED(hr)) goto done;
    /* Pump the STA while the renderers run; a timeout is a failure. */
    {
        DWORD start = GetTickCount();
        while (GetTickCount() - start < 15000)
        {
            MSG message;
            while (PeekMessageW(&message, NULL, 0, 0, PM_REMOVE))
            { TranslateMessage(&message); DispatchMessageW(&message); }
            hr = IMediaEvent_WaitForCompletion(event, 20, &code);
            if (hr == S_OK) break;
        }
    }
    if (hr != S_OK || code != EC_COMPLETE) hr = E_FAIL;
done:
    fprintf(report, "MEDIA_RESULT hr=%08lx event=%ld\n", (unsigned long)hr, code);
    if (control) IMediaControl_Stop(control);
    if (window) { IVideoWindow_put_Visible(window, OAFALSE); IVideoWindow_Release(window); }
    if (video) IBasicVideo_Release(video);
    if (event) IMediaEvent_Release(event);
    if (control) IMediaControl_Release(control);
    if (graph) IGraphBuilder_Release(graph);
    CoUninitialize();
    fclose(report);
    return FAILED(hr);
}

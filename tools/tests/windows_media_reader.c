/* Synthetic media regression: decode through Windows Media Foundation.
 * Run only in a disposable guest prefix, never against player content. */
#define COBJMACROS
#include <windows.h>
#include <mfapi.h>
#include <mfidl.h>
#include <mfreadwrite.h>
#include <mmsystem.h>
#include <stdio.h>

static void pump(void)
{
    MSG message;
    while (PeekMessageW(&message, NULL, 0, 0, PM_REMOVE))
    { TranslateMessage(&message); DispatchMessageW(&message); }
}

static BYTE clamp(int value) { return value < 0 ? 0 : value > 255 ? 255 : value; }

static BOOL show_nv12(HWND window, const BYTE *data, DWORD size)
{
    BYTE pixels[128 * 96 * 4];
    BITMAPINFO bitmap = {0};
    HDC dc;
    int result;
    if (size != 128 * 96 * 3 / 2) return FALSE;
    for (unsigned y = 0; y < 96; ++y)
        for (unsigned x = 0; x < 128; ++x)
        {
            unsigned p = (y * 128 + x) * 4, uv = 128 * 96 + y / 2 * 128 + (x & ~1u);
            int luma = data[y * 128 + x] - 16, u = data[uv] - 128, v = data[uv + 1] - 128;
            pixels[p] = clamp((298 * luma + 516 * u + 128) >> 8);
            pixels[p + 1] = clamp((298 * luma - 100 * u - 208 * v + 128) >> 8);
            pixels[p + 2] = clamp((298 * luma + 409 * v + 128) >> 8);
            pixels[p + 3] = 255;
        }
    bitmap.bmiHeader.biSize = sizeof(BITMAPINFOHEADER);
    bitmap.bmiHeader.biWidth = 128;
    bitmap.bmiHeader.biHeight = -96;
    bitmap.bmiHeader.biPlanes = 1;
    bitmap.bmiHeader.biBitCount = 32;
    dc = GetDC(window);
    result = StretchDIBits(dc, 0, 0, 512, 384, 0, 0, 128, 96, pixels, &bitmap, DIB_RGB_COLORS, SRCCOPY);
    ReleaseDC(window, dc);
    return result > 0;
}

int wmain(int argc, WCHAR **argv)
{
    IMFSourceReader *reader = NULL;
    IMFMediaType *type = NULL;
    IMFSample *sample = NULL;
    HRESULT hr;
    DWORD stream, flags;
    LONGLONG time;
    unsigned samples = 0;
    unsigned long long bytes = 0;
    LONGLONG first_time = -1, last_time = -1, duration = 0;
    DWORD first_hash = 0;
    BOOL changed = FALSE, eos = FALSE, nonzero = FALSE;
    BOOL display = argc == 5 && !wcscmp(argv[4], L"--display");
    HWND window = NULL;
    HWAVEOUT output = NULL;
    ULONGLONG start = 0;
    int audio;
    FILE *report = stdout;
    if (argc != 3 && argc != 4 && !display) return 2;
    if (wcscmp(argv[2], L"audio") && wcscmp(argv[2], L"video")) return 2;
    if (argc >= 4 && !(report = _wfopen(argv[3], L"w"))) return 2;
    setvbuf(report, NULL, _IONBF, 0);
    audio = !wcscmp(argv[2], L"audio");
    stream = audio ? MF_SOURCE_READER_FIRST_AUDIO_STREAM : MF_SOURCE_READER_FIRST_VIDEO_STREAM;
    CoInitializeEx(NULL, COINIT_MULTITHREADED);
    hr = MFStartup(MF_VERSION, MFSTARTUP_FULL);
    if (FAILED(hr)) goto done;
    if (display && audio)
    {
        WAVEFORMATEX wave = {WAVE_FORMAT_PCM, 1, 44100, 88200, 2, 16, 0};
        if (waveOutOpen(&output, WAVE_MAPPER, &wave, 0, 0, CALLBACK_NULL)) { hr = E_FAIL; goto done; }
    }
    if (display && !audio)
    {
        WNDCLASSW cls = {0};
        cls.lpfnWndProc = DefWindowProcW;
        cls.lpszClassName = L"LimenMFControl";
        cls.hInstance = GetModuleHandleW(NULL);
        RegisterClassW(&cls);
        window = CreateWindowW(cls.lpszClassName, L"Limen Media Foundation media check",
                WS_OVERLAPPEDWINDOW, 60, 60, 540, 430, NULL, NULL, cls.hInstance, NULL);
        if (!window) { hr = E_FAIL; goto done; }
        ShowWindow(window, SW_SHOWNOACTIVATE);
        UpdateWindow(window);
    }
    fprintf(report, "MEDIA_STAGE source-open\n");
    hr = MFCreateSourceReaderFromURL(argv[1], NULL, &reader);
    if (FAILED(hr)) goto done;
    fprintf(report, "MEDIA_STAGE stream-selection\n");
    hr = IMFSourceReader_SetStreamSelection(reader, MF_SOURCE_READER_ALL_STREAMS, FALSE);
    if (FAILED(hr)) goto done;
    hr = IMFSourceReader_SetStreamSelection(reader, stream, TRUE);
    if (FAILED(hr)) goto done;
    hr = MFCreateMediaType(&type);
    if (FAILED(hr)) goto done;
    IMFMediaType_SetGUID(type, &MF_MT_MAJOR_TYPE, audio ? &MFMediaType_Audio : &MFMediaType_Video);
    IMFMediaType_SetGUID(type, &MF_MT_SUBTYPE, audio ? &MFAudioFormat_PCM : &MFVideoFormat_NV12);
    if (audio)
    {
        IMFMediaType_SetUINT32(type, &MF_MT_AUDIO_NUM_CHANNELS, 1);
        IMFMediaType_SetUINT32(type, &MF_MT_AUDIO_SAMPLES_PER_SECOND, 44100);
        IMFMediaType_SetUINT32(type, &MF_MT_AUDIO_BITS_PER_SAMPLE, 16);
        IMFMediaType_SetUINT32(type, &MF_MT_AUDIO_BLOCK_ALIGNMENT, 2);
        IMFMediaType_SetUINT32(type, &MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 88200);
    }
    fprintf(report, "MEDIA_STAGE output-type\n");
    hr = IMFSourceReader_SetCurrentMediaType(reader, stream, NULL, type);
    if (FAILED(hr)) goto done;
    if (!audio)
    {
        IMFMediaType *current = NULL;
        UINT64 dimensions = 0;
        hr = IMFSourceReader_GetCurrentMediaType(reader, stream, &current);
        if (FAILED(hr)) goto done;
        hr = IMFMediaType_GetUINT64(current, &MF_MT_FRAME_SIZE, &dimensions);
        IMFMediaType_Release(current);
        fprintf(report, "MEDIA_SIZE width=%u height=%u\n", (unsigned)(dimensions >> 32), (unsigned)dimensions);
        /* All synthetic controls are 128x96. Reject a substituted movie. */
        if (FAILED(hr) || dimensions != (((UINT64)128 << 32) | 96)) { hr = E_FAIL; goto done; }
    }
    fprintf(report, "MEDIA_STAGE read-samples\n");
    for (unsigned i = 0; i < 1000; ++i)
    {
        hr = IMFSourceReader_ReadSample(reader, stream, 0, NULL, &flags, &time, &sample);
        if (FAILED(hr)) break;
        if (sample)
        {
            IMFMediaBuffer *buffer = NULL;
            BYTE *data;
            DWORD length, hash = 2166136261u;
            ++samples;
            if (first_time < 0) first_time = time;
            last_time = time;
            IMFSample_GetSampleDuration(sample, &duration);
            hr = IMFSample_ConvertToContiguousBuffer(sample, &buffer);
            if (SUCCEEDED(hr)) hr = IMFMediaBuffer_Lock(buffer, &data, NULL, &length);
            if (SUCCEEDED(hr))
            {
                for (DWORD j = 0; j < length; ++j)
                { hash = (hash ^ data[j]) * 16777619u; nonzero |= data[j] != 0; }
                bytes += length;
                if (samples == 1) first_hash = hash;
                changed |= first_hash != hash;
                if (display && !audio)
                {
                    if (!start) start = GetTickCount64();
                    while (GetTickCount64() - start < (ULONGLONG)((time - first_time) / 10000))
                    { pump(); Sleep(1); }
                    if (!show_nv12(window, data, length)) hr = E_FAIL;
                }
                if (display && audio)
                {
                    WAVEHDR header = {0};
                    ULONGLONG deadline = GetTickCount64() + 5000;
                    header.lpData = (char *)data;
                    header.dwBufferLength = length;
                    if (waveOutPrepareHeader(output, &header, sizeof(header))
                            || waveOutWrite(output, &header, sizeof(header))) hr = E_FAIL;
                    else
                    {
                        while (!(header.dwFlags & WHDR_DONE) && GetTickCount64() < deadline)
                        { pump(); Sleep(1); }
                        if (!(header.dwFlags & WHDR_DONE)) { waveOutReset(output); hr = E_FAIL; }
                    }
                    waveOutUnprepareHeader(output, &header, sizeof(header));
                }
                IMFMediaBuffer_Unlock(buffer);
            }
            if (buffer) IMFMediaBuffer_Release(buffer);
            IMFSample_Release(sample); sample = NULL;
            if (FAILED(hr)) break;
        }
        if (flags & MF_SOURCE_READERF_ENDOFSTREAM) { eos = TRUE; break; }
        if (flags & MF_SOURCE_READERF_ERROR) { hr = E_FAIL; break; }
    }
done:
    if (window)
    {
        ULONGLONG deadline = GetTickCount64() + 1500;
        while (GetTickCount64() < deadline) { pump(); Sleep(10); }
        DestroyWindow(window);
    }
    if (output) waveOutClose(output);
    fprintf(report, "MEDIA_CONTENT bytes=%llu first=%lld last=%lld duration=%lld changed=%d nonzero=%d eos=%d\n",
            bytes, first_time, last_time, duration, changed, nonzero, eos);
    fprintf(report, "MEDIA_RESULT kind=%s hr=%08lx samples=%u\n", audio ? "audio" : "video", (unsigned long)hr, samples);
    if (report != stdout) fclose(report);
    if (type) IMFMediaType_Release(type);
    if (reader) IMFSourceReader_Release(reader);
    MFShutdown();
    CoUninitialize();
    return FAILED(hr) || !samples || !bytes || !nonzero || !eos || (!audio && !changed);
}

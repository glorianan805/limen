/* Joint SourceReader/GDI/WaveOut control using original two-second fixtures.
 * Built with the pinned Proton SDK and run during assembly and live QA.
 * Video follows waveOut's consumed-sample clock, not a second wall clock. */
#define wmain mono_control_main
#include "windows_media_reader.c"
#undef wmain

struct picture { BYTE *data; DWORD size; LONGLONG time, duration; };

static HRESULT configure(IMFSourceReader *reader, DWORD stream, BOOL audio)
{
    IMFMediaType *type = NULL;
    HRESULT hr = MFCreateMediaType(&type);
    if (FAILED(hr)) return hr;
    IMFMediaType_SetGUID(type, &MF_MT_MAJOR_TYPE, audio ? &MFMediaType_Audio : &MFMediaType_Video);
    IMFMediaType_SetGUID(type, &MF_MT_SUBTYPE, audio ? &MFAudioFormat_PCM : &MFVideoFormat_NV12);
    if (audio) {
        IMFMediaType_SetUINT32(type, &MF_MT_AUDIO_NUM_CHANNELS, 1);
        IMFMediaType_SetUINT32(type, &MF_MT_AUDIO_SAMPLES_PER_SECOND, 44100);
        IMFMediaType_SetUINT32(type, &MF_MT_AUDIO_BITS_PER_SAMPLE, 16);
        IMFMediaType_SetUINT32(type, &MF_MT_AUDIO_BLOCK_ALIGNMENT, 2);
        IMFMediaType_SetUINT32(type, &MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 88200);
    }
    hr = IMFSourceReader_SetCurrentMediaType(reader, stream, NULL, type);
    if (SUCCEEDED(hr)) hr = IMFSourceReader_SetStreamSelection(reader, stream, TRUE);
    IMFMediaType_Release(type);
    return hr;
}

static BOOL consumed(HWAVEOUT output, LONGLONG *time)
{
    MMTIME position = {0}; position.wType = TIME_SAMPLES;
    if (waveOutGetPosition(output, &position, sizeof(position))) return FALSE;
    if (position.wType == TIME_SAMPLES) *time = (LONGLONG)position.u.sample * 10000000 / 44100;
    else if (position.wType == TIME_BYTES) *time = (LONGLONG)position.u.cb * 10000000 / 88200;
    else if (position.wType == TIME_MS) *time = (LONGLONG)position.u.ms * 10000;
    else return FALSE;
    return TRUE;
}

int wmain(int argc, WCHAR **argv)
{
    if (argc != 3) return 2;
    FILE *report = _wfopen(argv[2], L"w");
    if (!report) return 2;
    setvbuf(report, NULL, _IONBF, 0);
    IMFSourceReader *reader = NULL;
    HRESULT hr = E_FAIL;
    DWORD audio_stream = ~0u, video_stream = ~0u, audio_size = 0;
    BOOL audio_eos = FALSE, video_eos = FALSE, audio_nonzero = FALSE, changed = FALSE, wave_done = FALSE;
    BYTE *audio = HeapAlloc(GetProcessHeap(), 0, 1024 * 1024);
    struct picture pictures[128] = {{0}};
    unsigned count = 0;
    DWORD first_hash = 0;
    LONGLONG audio_first = 0, source_skew = 0, clock_late = 0;
    HWND window = NULL; HWAVEOUT output = NULL; WAVEHDR header = {0}; BOOL prepared = FALSE;
    CoInitializeEx(NULL, COINIT_MULTITHREADED);
    if (!audio) goto done;
    hr = MFStartup(MF_VERSION, MFSTARTUP_FULL);
    if (FAILED(hr)) goto done;
    hr = MFCreateSourceReaderFromURL(argv[1], NULL, &reader);
    if (FAILED(hr)) goto done;
    for (DWORD i = 0; i < 8; i++) {
        IMFMediaType *type = NULL; GUID major;
        if (FAILED(IMFSourceReader_GetNativeMediaType(reader, i, 0, &type))) break;
        if (SUCCEEDED(IMFMediaType_GetGUID(type, &MF_MT_MAJOR_TYPE, &major))) {
            if (IsEqualGUID(&major, &MFMediaType_Audio)) audio_stream = i;
            if (IsEqualGUID(&major, &MFMediaType_Video)) video_stream = i;
        }
        IMFMediaType_Release(type);
    }
    hr = E_FAIL;
    if (audio_stream == ~0u || video_stream == ~0u) goto done;
    hr = IMFSourceReader_SetStreamSelection(reader, MF_SOURCE_READER_ALL_STREAMS, FALSE);
    if (SUCCEEDED(hr)) hr = configure(reader, audio_stream, TRUE);
    if (SUCCEEDED(hr)) hr = configure(reader, video_stream, FALSE);
    if (FAILED(hr)) goto done;
    /* Read both selected streams, including independent EOS, through one MF
     * source reader. Prefetch these tiny clips before measuring presentation. */
    for (unsigned n = 0; n < 1000 && !(audio_eos && video_eos); n++) {
        IMFSample *sample = NULL; DWORD stream = 0, flags = 0; LONGLONG time = 0;
        hr = IMFSourceReader_ReadSample(reader, MF_SOURCE_READER_ANY_STREAM, 0, &stream, &flags, &time, &sample);
        if (FAILED(hr)) break;
        if (sample) {
            IMFMediaBuffer *buffer = NULL; BYTE *data = NULL; DWORD size = 0;
            hr = IMFSample_ConvertToContiguousBuffer(sample, &buffer);
            if (SUCCEEDED(hr)) hr = IMFMediaBuffer_Lock(buffer, &data, NULL, &size);
            if (SUCCEEDED(hr)) {
                if (stream == audio_stream && size <= 1024 * 1024 - audio_size) {
                    if (!audio_size) audio_first = time;
                    memcpy(audio + audio_size, data, size); audio_size += size;
                    for (DWORD k = 0; k < size; k++) audio_nonzero |= data[k] != 0;
                } else if (stream == video_stream && count < 128 && size == 128 * 96 * 3 / 2) {
                    BYTE *copy = HeapAlloc(GetProcessHeap(), 0, size);
                    if (!copy) hr = E_OUTOFMEMORY;
                    else {
                        DWORD hash = 2166136261u;
                        memcpy(copy, data, size);
                        for (DWORD k = 0; k < size; k++) hash = (hash ^ data[k]) * 16777619u;
                        if (!count) first_hash = hash; else changed |= hash != first_hash;
                        pictures[count].data = copy; pictures[count].size = size; pictures[count].time = time;
                        IMFSample_GetSampleDuration(sample, &pictures[count].duration); count++;
                    }
                } else hr = E_FAIL;
                IMFMediaBuffer_Unlock(buffer);
            }
            if (buffer) IMFMediaBuffer_Release(buffer);
            IMFSample_Release(sample);
            if (FAILED(hr)) break;
        }
        if (flags & MF_SOURCE_READERF_ERROR) { hr = E_FAIL; break; }
        if (flags & MF_SOURCE_READERF_ENDOFSTREAM) {
            if (stream == audio_stream) audio_eos = TRUE;
            if (stream == video_stream) video_eos = TRUE;
            IMFSourceReader_SetStreamSelection(reader, stream, FALSE);
        }
    }
    if (FAILED(hr) || !audio_eos || !video_eos || count < 45 || count > 55 ||
        !changed || !audio_nonzero || audio_size < 132300 || audio_size > 220500) { hr = E_FAIL; goto done; }
    source_skew = pictures[count - 1].time + pictures[count - 1].duration - audio_first - (LONGLONG)audio_size * 10000000 / 88200;
    if (source_skew < -2500000 || source_skew > 2500000) { hr = E_FAIL; goto done; }
    WNDCLASSW cls = {0}; cls.lpfnWndProc = DefWindowProcW; cls.lpszClassName = L"LimenMFAVControl";
    cls.hInstance = GetModuleHandleW(NULL); RegisterClassW(&cls);
    window = CreateWindowW(cls.lpszClassName, L"Limen Media Foundation A/V check", WS_OVERLAPPEDWINDOW,
        60, 60, 540, 430, NULL, NULL, cls.hInstance, NULL);
    if (!window) { hr = E_FAIL; goto done; }
    ShowWindow(window, SW_SHOWNOACTIVATE); UpdateWindow(window);
    WAVEFORMATEX wave = {WAVE_FORMAT_PCM, 1, 44100, 88200, 2, 16, 0};
    if (waveOutOpen(&output, WAVE_MAPPER, &wave, 0, 0, CALLBACK_NULL)) { hr = E_FAIL; goto done; }
    header.lpData = (char *)audio; header.dwBufferLength = audio_size;
    if (waveOutPrepareHeader(output, &header, sizeof(header))) { hr = E_FAIL; goto done; }
    prepared = TRUE;
    if (waveOutWrite(output, &header, sizeof(header))) { hr = E_FAIL; goto done; }
    ULONGLONG deadline = GetTickCount64() + 6000;
    for (unsigned i = 0; i < count; i++) {
        LONGLONG clock = 0;
        while (GetTickCount64() < deadline) {
            if (!consumed(output, &clock)) { hr = E_FAIL; break; }
            if (audio_first + clock >= pictures[i].time) break;
            pump(); Sleep(1);
        }
        if (FAILED(hr) || GetTickCount64() >= deadline || !show_nv12(window, pictures[i].data, pictures[i].size)) { hr = E_FAIL; break; }
        LONGLONG late = audio_first + clock - pictures[i].time;
        if (late > clock_late) clock_late = late;
        pump();
    }
    while (!(header.dwFlags & WHDR_DONE) && GetTickCount64() < deadline) { pump(); Sleep(1); }
    wave_done = !!(header.dwFlags & WHDR_DONE);
    if (!wave_done || clock_late > 2500000) hr = E_FAIL;
done:
    if (output) { if (!wave_done) waveOutReset(output); if (prepared) waveOutUnprepareHeader(output, &header, sizeof(header)); waveOutClose(output); }
    if (window) { ULONGLONG until = GetTickCount64() + 1500; while (GetTickCount64() < until) { pump(); Sleep(10); } DestroyWindow(window); }
    fprintf(report, "MF_AV_RESULT hr=%08lx video_frames=%u audio_bytes=%lu audio_eos=%d video_eos=%d source_end_skew_ms=%.3f clock_late_ms=%.3f wave_done=%d passed=%d\n",
        (unsigned long)hr, count, (unsigned long)audio_size, audio_eos, video_eos, source_skew / 10000.0,
        clock_late / 10000.0, wave_done, SUCCEEDED(hr) && wave_done);
    for (unsigned i = 0; i < count; i++) HeapFree(GetProcessHeap(), 0, pictures[i].data);
    HeapFree(GetProcessHeap(), 0, audio); if (reader) IMFSourceReader_Release(reader);
    MFShutdown(); CoUninitialize(); fclose(report);
    return FAILED(hr) || !wave_done;
}

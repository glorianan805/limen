/* Original PCM/ADPCM/xWMA and XACT wave-bank controls; normal audio completion. */
#define COBJMACROS
#include <initguid.h>
#include <windows.h>
#include <xaudio2.h>
#undef INTERFACE
#include <xact3.h>
#include <stdio.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

static uint32_t u32(const BYTE *p) { uint32_t x; memcpy(&x, p, 4); return x; }

int wmain(int argc, wchar_t **argv)
{
    if (argc != 4) return 2;
    FILE *input = _wfopen(argv[2], L"rb"), *report = _wfopen(argv[3], L"w");
    if (!input || !report) return 3;
    fseek(input, 0, SEEK_END); long length = ftell(input); rewind(input);
    if (length < 12 || length > 4 * 1024 * 1024) return 4;
    BYTE *data = malloc((size_t)length);
    if (!data || fread(data, 1, (size_t)length, input) != (size_t)length) return 5;
    fclose(input);
    CoInitializeEx(NULL, COINIT_MULTITHREADED);
    HRESULT hr = E_FAIL;
    ULONGLONG samples = 0;
    DWORD elapsed = 0;
    BOOL completed = FALSE;
    if (!wcscmp(argv[1], L"xaudio")) {
        IXAudio2 *engine = NULL;
        IXAudio2MasteringVoice *master = NULL;
        IXAudio2SourceVoice *voice = NULL;
        BYTE format_bytes[256] = {0};
        WAVEFORMATEX *format = (WAVEFORMATEX *)format_bytes;
        const BYTE *audio = NULL, *dpds = NULL;
        DWORD bytes = 0, packets = 0;
        if (memcmp(data, "RIFF", 4) || (memcmp(data + 8, "WAVE", 4) && memcmp(data + 8, "XWMA", 4))) goto done;
        for (size_t at = 12; at + 8 <= (size_t)length;) {
            DWORD size = u32(data + at + 4);
            if (size > (size_t)length - at - 8) goto done;
            if (!memcmp(data + at, "fmt ", 4)) {
                if (size < 16 || size > sizeof(format_bytes)) goto done;
                memcpy(format_bytes, data + at + 8, size);
            } else if (!memcmp(data + at, "data", 4)) { audio = data + at + 8; bytes = size; }
            else if (!memcmp(data + at, "dpds", 4)) { dpds = data + at + 8; packets = size / 4; }
            at += 8 + size + size % 2;
        }
        if (!audio || !format->nSamplesPerSec) goto done;
        hr = XAudio2Create(&engine, 0, XAUDIO2_DEFAULT_PROCESSOR);
        if (FAILED(hr)) goto xaudio_done;
        hr = IXAudio2_CreateMasteringVoice(engine, &master, 0, 0, 0, NULL, NULL, AudioCategory_GameEffects);
        if (FAILED(hr)) goto xaudio_done;
        hr = IXAudio2_CreateSourceVoice(engine, &voice, format, 0, XAUDIO2_DEFAULT_FREQ_RATIO, NULL, NULL, NULL);
        if (FAILED(hr)) goto xaudio_done;
        XAUDIO2_BUFFER buffer = {.Flags = XAUDIO2_END_OF_STREAM, .AudioBytes = bytes, .pAudioData = audio};
        XAUDIO2_BUFFER_WMA wma = {.pDecodedPacketCumulativeBytes = (const UINT32 *)dpds, .PacketCount = packets};
        hr = IXAudio2SourceVoice_SubmitSourceBuffer(voice, &buffer, dpds ? &wma : NULL);
        if (FAILED(hr)) goto xaudio_done;
        DWORD start = GetTickCount();
        hr = IXAudio2SourceVoice_Start(voice, 0, XAUDIO2_COMMIT_NOW);
        if (FAILED(hr)) goto xaudio_done;
        for (;;) {
            XAUDIO2_VOICE_STATE state = {0};
            IXAudio2SourceVoice_GetState(voice, &state, 0);
            elapsed = GetTickCount() - start;
            if (state.SamplesPlayed > samples) samples = state.SamplesPlayed;
            if (!state.BuffersQueued) { completed = TRUE; break; }
            if (elapsed > 12000) { hr = HRESULT_FROM_WIN32(WAIT_TIMEOUT); break; }
            Sleep(10);
        }
        completed &= samples > format->nSamplesPerSec * 3 / 2 &&
                     samples < format->nSamplesPerSec * 5 / 2;
xaudio_done:
        if (voice) IXAudio2SourceVoice_DestroyVoice(voice);
        if (master) IXAudio2MasteringVoice_DestroyVoice(master);
        if (engine) { IXAudio2_StopEngine(engine); IXAudio2_Release(engine); }
    } else if (!wcscmp(argv[1], L"xact")) {
        IXACT3Engine *engine = NULL;
        IXACT3WaveBank *bank = NULL;
        IXACT3Wave *wave = NULL;
        XACT_RUNTIME_PARAMETERS params = {.lookAheadTime = XACT_ENGINE_LOOKAHEAD_DEFAULT};
        hr = CoCreateInstance(&CLSID_XACTEngine, NULL, CLSCTX_INPROC_SERVER, &IID_IXACT3Engine, (void **)&engine);
        if (FAILED(hr)) goto xact_done;
        hr = IXACT3Engine_Initialize(engine, &params);
        if (FAILED(hr)) goto xact_done;
        hr = IXACT3Engine_CreateInMemoryWaveBank(engine, data, (DWORD)length, 0, 0, &bank);
        if (FAILED(hr)) goto xact_done;
        hr = IXACT3WaveBank_Prepare(bank, 0, XACT_FLAG_UNITS_SAMPLES, 0, 0, &wave);
        if (FAILED(hr)) goto xact_done;
        DWORD start = GetTickCount();
        hr = IXACT3Wave_Play(wave);
        if (FAILED(hr)) goto xact_done;
        for (;;) {
            DWORD state = 0;
            IXACT3Engine_DoWork(engine);
            hr = IXACT3Wave_GetState(wave, &state);
            elapsed = GetTickCount() - start;
            if (FAILED(hr)) break;
            if (state & XACT_STATE_STOPPED) { completed = TRUE; break; }
            if (elapsed > 12000) { hr = HRESULT_FROM_WIN32(WAIT_TIMEOUT); break; }
            Sleep(10);
        }
xact_done:
        if (wave) IXACT3Wave_Destroy(wave);
        if (bank) IXACT3WaveBank_Destroy(bank);
        if (engine) { IXACT3Engine_Shutdown(engine); IXACT3Engine_Release(engine); }
    }
done:;
    BOOL passed = SUCCEEDED(hr) && completed && elapsed > 1500 && elapsed < 5000;
    fprintf(report, "AUDIO_RESULT hr=%08lx completed=%d elapsed_ms=%lu samples=%llu passed=%d\n",
            (unsigned long)hr, completed, (unsigned long)elapsed, (unsigned long long)samples, passed);
    fclose(report);
    free(data);
    CoUninitialize();
    return !passed;
}

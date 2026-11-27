/* Output for the tiny pinned original fixtures, not a general media player.
 * Decode first, then present against the audio queue's drained-sample clock. */
#include <SDL2/SDL.h>
#include <dlfcn.h>
#include <math.h>
#include <string.h>

struct media_output {
    uint8_t *video[256];
    double seconds[256];
    unsigned video_count, video_presented, audio_count, audio_rate;
    float audio[240000];
    int enabled, valid;
    double first_video_time, maximum_skew_ms;
};

static void output_collect(struct media_output *out, AVFrame *frame, AVRational timebase)
{
    if (!out->enabled || !out->valid) return;
    if (frame->width) {
        unsigned index = out->video_count;
        if (index == 256 || frame->width != 128 || frame->height != 96 ||
            (frame->format != AV_PIX_FMT_YUV420P && frame->format != AV_PIX_FMT_YUVJ420P)) {
            out->valid = 0; return;
        }
        out->video[index] = malloc(128 * 96 * 3 / 2);
        if (!out->video[index]) { out->valid = 0; return; }
        for (unsigned plane = 0; plane < 3; plane++) {
            unsigned width = plane ? 64 : 128, height = plane ? 48 : 96;
            uint8_t *pixels = out->video[index] + (plane ? 128 * 96 + (plane - 1) * 64 * 48 : 0);
            for (unsigned y = 0; y < height; y++) memcpy(pixels + y * width, frame->data[plane] + y * frame->linesize[plane], width);
        }
        double pts = frame->best_effort_timestamp == AV_NOPTS_VALUE ?
                     index / 25.0 + out->first_video_time : frame->best_effort_timestamp * av_q2d(timebase);
        if (!index) out->first_video_time = pts;
        out->seconds[index] = pts - out->first_video_time;
        out->video_count++;
    } else {
#if LIBAVUTIL_VERSION_MAJOR >= 57
        unsigned channels = frame->ch_layout.nb_channels;
#else
        unsigned channels = frame->channels;
#endif
        enum AVSampleFormat packed = av_get_packed_sample_fmt(frame->format);
        int planar = av_sample_fmt_is_planar(frame->format);
        if (!channels || channels > 8 || out->audio_count + frame->nb_samples > 240000 ||
            (out->audio_rate && out->audio_rate != (unsigned)frame->sample_rate)) {
            out->valid = 0; return;
        }
        out->audio_rate = frame->sample_rate;
        for (int sample = 0; sample < frame->nb_samples; sample++) {
            double mixed = 0;
            for (unsigned channel = 0; channel < channels; channel++) {
                const void *data = frame->extended_data[planar ? channel : 0];
                unsigned index = planar ? (unsigned)sample : sample * channels + channel;
                switch (packed) {
                case AV_SAMPLE_FMT_U8: mixed += (((const uint8_t *)data)[index] - 128) / 128.0; break;
                case AV_SAMPLE_FMT_S16: mixed += ((const int16_t *)data)[index] / 32768.0; break;
                case AV_SAMPLE_FMT_S32: mixed += ((const int32_t *)data)[index] / 2147483648.0; break;
                case AV_SAMPLE_FMT_S64: mixed += ((const int64_t *)data)[index] / 9223372036854775808.0; break;
                case AV_SAMPLE_FMT_FLT: mixed += ((const float *)data)[index]; break;
                case AV_SAMPLE_FMT_DBL: mixed += ((const double *)data)[index]; break;
                default: out->valid = 0; return;
                }
            }
            mixed /= channels;
            if (!isfinite(mixed) || mixed < -1 || mixed > 1) { out->valid = 0; return; }
            out->audio[out->audio_count++] = mixed;
        }
    }
}

static int output_play(struct media_output *out)
{
    struct {
#define LIMEN_SDL_FUNCTION(name) __typeof__(&SDL_##name) name;
        LIMEN_SDL_FUNCTION(Init) LIMEN_SDL_FUNCTION(Quit) LIMEN_SDL_FUNCTION(CreateWindow) LIMEN_SDL_FUNCTION(DestroyWindow)
        LIMEN_SDL_FUNCTION(CreateRenderer) LIMEN_SDL_FUNCTION(DestroyRenderer) LIMEN_SDL_FUNCTION(CreateTexture)
        LIMEN_SDL_FUNCTION(DestroyTexture) LIMEN_SDL_FUNCTION(UpdateYUVTexture) LIMEN_SDL_FUNCTION(RenderClear)
        LIMEN_SDL_FUNCTION(RenderCopy) LIMEN_SDL_FUNCTION(RenderPresent) LIMEN_SDL_FUNCTION(PollEvent)
        LIMEN_SDL_FUNCTION(OpenAudioDevice) LIMEN_SDL_FUNCTION(CloseAudioDevice) LIMEN_SDL_FUNCTION(QueueAudio)
        LIMEN_SDL_FUNCTION(GetQueuedAudioSize) LIMEN_SDL_FUNCTION(PauseAudioDevice) LIMEN_SDL_FUNCTION(Delay)
        LIMEN_SDL_FUNCTION(GetError) LIMEN_SDL_FUNCTION(GetTicks64)
#undef LIMEN_SDL_FUNCTION
    } sdl = {0};
    void *library = NULL;
    SDL_Window *window = NULL;
    SDL_Renderer *renderer = NULL;
    SDL_Texture *texture = NULL;
    SDL_AudioDeviceID audio = 0;
    int passed = out->valid;
    if (!out->enabled) return 1;
    if (!passed) goto done;
    const char *selected_library = getenv("LIMEN_MEDIA_SDL_LIBRARY");
    if (!(library = dlopen(selected_library ? selected_library : "libSDL2-2.0.so.0", RTLD_NOW | RTLD_LOCAL))) { passed = 0; goto done; }
#define LIMEN_SDL_FUNCTION(name) do { sdl.name = dlsym(library, "SDL_" #name); if (!sdl.name) { passed = 0; goto done; } } while (0)
    LIMEN_SDL_FUNCTION(Init); LIMEN_SDL_FUNCTION(Quit); LIMEN_SDL_FUNCTION(CreateWindow); LIMEN_SDL_FUNCTION(DestroyWindow);
    LIMEN_SDL_FUNCTION(CreateRenderer); LIMEN_SDL_FUNCTION(DestroyRenderer); LIMEN_SDL_FUNCTION(CreateTexture);
    LIMEN_SDL_FUNCTION(DestroyTexture); LIMEN_SDL_FUNCTION(UpdateYUVTexture); LIMEN_SDL_FUNCTION(RenderClear);
    LIMEN_SDL_FUNCTION(RenderCopy); LIMEN_SDL_FUNCTION(RenderPresent); LIMEN_SDL_FUNCTION(PollEvent);
    LIMEN_SDL_FUNCTION(OpenAudioDevice); LIMEN_SDL_FUNCTION(CloseAudioDevice); LIMEN_SDL_FUNCTION(QueueAudio);
    LIMEN_SDL_FUNCTION(GetQueuedAudioSize); LIMEN_SDL_FUNCTION(PauseAudioDevice); LIMEN_SDL_FUNCTION(Delay);
    LIMEN_SDL_FUNCTION(GetError); LIMEN_SDL_FUNCTION(GetTicks64);
#undef LIMEN_SDL_FUNCTION
    if (sdl.Init(SDL_INIT_VIDEO | SDL_INIT_AUDIO)) { passed = 0; goto done; }
    if (out->video_count) {
        window = sdl.CreateWindow("Limen native media check", 60, 60, 512, 384, SDL_WINDOW_SHOWN);
        if (!window || !(renderer = sdl.CreateRenderer(window, -1, SDL_RENDERER_SOFTWARE)) ||
            !(texture = sdl.CreateTexture(renderer, SDL_PIXELFORMAT_IYUV, SDL_TEXTUREACCESS_STREAMING, 128, 96))) {
            passed = 0; goto done;
        }
    }
    if (out->audio_count) {
        SDL_AudioSpec wanted = {0}, actual = {0};
        wanted.freq = out->audio_rate; wanted.format = AUDIO_F32SYS; wanted.channels = 1; wanted.samples = 1024;
        audio = sdl.OpenAudioDevice(NULL, 0, &wanted, &actual, 0);
        if (!audio || actual.freq != wanted.freq || actual.format != wanted.format || actual.channels != 1 ||
            sdl.QueueAudio(audio, out->audio, out->audio_count * sizeof(float))) { passed = 0; goto done; }
    }
    uint64_t start = sdl.GetTicks64();
    if (audio) sdl.PauseAudioDevice(audio, 0);
    for (unsigned index = 0; index < out->video_count; index++) {
        double clock = 0;
        do {
            SDL_Event event;
            while (sdl.PollEvent(&event)) if (event.type == SDL_QUIT) { passed = 0; goto done; }
            clock = audio ? (out->audio_count - sdl.GetQueuedAudioSize(audio) / sizeof(float)) / (double)out->audio_rate :
                            (sdl.GetTicks64() - start) / 1000.0;
            if (sdl.GetTicks64() - start > 5000) { passed = 0; goto done; }
            if (clock < out->seconds[index]) sdl.Delay(2);
        } while (clock < out->seconds[index]);
        double skew = fabs(clock - out->seconds[index]) * 1000;
        if (skew > out->maximum_skew_ms) out->maximum_skew_ms = skew;
        uint8_t *frame = out->video[index];
        if (sdl.UpdateYUVTexture(texture, NULL, frame, 128, frame + 128 * 96,
            64, frame + 128 * 96 + 64 * 48, 64) || sdl.RenderClear(renderer) ||
            sdl.RenderCopy(renderer, texture, NULL, NULL)) { passed = 0; goto done; }
        sdl.RenderPresent(renderer); out->video_presented++;
    }
    while (audio && sdl.GetQueuedAudioSize(audio)) {
        if (sdl.GetTicks64() - start > 5000) { passed = 0; goto done; }
        sdl.Delay(2);
    }
    sdl.Delay(100);
    passed &= out->maximum_skew_ms < 250 && out->video_presented == out->video_count;
done:
    if (!passed && sdl.GetError) fprintf(stderr, "media output failed: %s\n", sdl.GetError());
    if (audio) sdl.CloseAudioDevice(audio);
    if (texture) sdl.DestroyTexture(texture);
    if (renderer) sdl.DestroyRenderer(renderer);
    if (window) sdl.DestroyWindow(window);
    if (sdl.Quit) sdl.Quit();
    if (library) dlclose(library);
    for (unsigned index = 0; index < out->video_count; index++) free(out->video[index]);
    return passed;
}

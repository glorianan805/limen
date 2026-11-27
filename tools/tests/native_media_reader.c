/* Original-file decode/output control, built separately for each FFmpeg ABI.
 * A window submission doesn't identify a game's library or prove Mac output. */
#include <libavformat/avformat.h>
#include <libavcodec/avcodec.h>
#include <libavcodec/bsf.h>
#include <libavutil/samplefmt.h>
#include <inttypes.h>
#include <stdio.h>
#include <stdlib.h>
#include "native_media_output.h"

struct stream {
    AVCodecContext *decoder;
    unsigned frames, first_hash;
    int changed, nonzero;
    int64_t first_pts, last_pts;
    uint64_t audio_samples;
    unsigned timestamped;
};

static void receive(struct stream *s, AVFrame *frame, struct media_output *output, AVRational timebase)
{
    while (avcodec_receive_frame(s->decoder, frame) == 0) {
        unsigned hash = 2166136261u;
        if (s->decoder->codec_type == AVMEDIA_TYPE_VIDEO) {
            for (int y = 0; y < frame->height; y++)
                for (int x = 0; x < frame->width; x++) {
                    unsigned byte = frame->data[0][y * frame->linesize[0] + x];
                    hash = (hash ^ byte) * 16777619u;
                    s->nonzero |= byte != 0;
                }
        } else {
            s->audio_samples += frame->nb_samples;
            int bytes = av_get_bytes_per_sample((enum AVSampleFormat)frame->format) * frame->nb_samples;
            for (int x = 0; x < bytes; x++) {
                hash = (hash ^ frame->data[0][x]) * 16777619u;
                s->nonzero |= frame->data[0][x] != 0;
            }
        }
        if (!s->frames) s->first_hash = hash;
        else s->changed |= s->first_hash != hash;
        if (frame->best_effort_timestamp != AV_NOPTS_VALUE) {
            if (!s->timestamped) s->first_pts = frame->best_effort_timestamp;
            s->last_pts = frame->best_effort_timestamp;
            s->timestamped++;
        }
        s->frames++;
        output_collect(output, frame, timebase);
        av_frame_unref(frame);
    }
}

int main(int argc, char **argv)
{
    if (argc != 2 && !(argc == 3 && !strcmp(argv[2], "--display"))) return 2;
    struct media_output output = {.enabled = argc == 3, .valid = 1};
    AVFormatContext *format = NULL;
    struct stream streams[8] = {{0}};
    int result = avformat_open_input(&format, argv[1], NULL, NULL);
    if (result < 0 || avformat_find_stream_info(format, NULL) < 0 || format->nb_streams > 8) return 3;
    int passed = 1;
    for (unsigned i = 0; i < format->nb_streams; i++) {
        AVCodecParameters *parameters = format->streams[i]->codecpar;
        fprintf(stderr, "stream=%u type=%d codec_id=%d name=%s\n", i,
                parameters->codec_type, parameters->codec_id, avcodec_get_name(parameters->codec_id));
        if (parameters->codec_type != AVMEDIA_TYPE_AUDIO && parameters->codec_type != AVMEDIA_TYPE_VIDEO) continue;
        const AVCodec *codec = avcodec_find_decoder(parameters->codec_id);
        if (!codec) { fprintf(stderr, "decoder absent\n"); passed = 0; continue; }
        streams[i].decoder = avcodec_alloc_context3(codec);
        int setup = streams[i].decoder ? avcodec_parameters_to_context(streams[i].decoder, parameters) : -1;
        int opened = setup >= 0 ? avcodec_open2(streams[i].decoder, codec, NULL) : -1;
        if (opened < 0) { fprintf(stderr, "decoder=%s setup=%d open=%d\n", codec->name, setup, opened); passed = 0; break; }
    }
    AVPacket *packet = av_packet_alloc();
    AVFrame *frame = av_frame_alloc();
    while ((result = av_read_frame(format, packet)) >= 0) {
        struct stream *s = &streams[packet->stream_index];
        if (s->decoder) {
            if (avcodec_send_packet(s->decoder, packet) < 0) passed = 0;
            receive(s, frame, &output, format->streams[packet->stream_index]->time_base);
        }
        av_packet_unref(packet);
    }
    passed &= result == AVERROR_EOF;
    printf("{\"avcodec_major\":%u,\"annex_b_h264\":%s,\"annex_b_hevc\":%s,\"streams\":[",
           avcodec_version() >> 16, av_bsf_get_by_name("h264_mp4toannexb") ? "true" : "false",
           av_bsf_get_by_name("hevc_mp4toannexb") ? "true" : "false");
    int comma = 0;
    for (unsigned i = 0; i < format->nb_streams; i++) {
        struct stream *s = &streams[i];
        if (!s->decoder) continue;
        avcodec_send_packet(s->decoder, NULL);
        receive(s, frame, &output, format->streams[i]->time_base);
        double span = (s->last_pts - s->first_pts) * av_q2d(format->streams[i]->time_base);
        int video = s->decoder->codec_type == AVMEDIA_TYPE_VIDEO;
        double duration = video ? span : (double)s->audio_samples / s->decoder->sample_rate;
        passed &= s->frames > 1 && s->nonzero && duration > 1.5 && duration < 2.5 &&
            (!video || (s->changed && s->decoder->width == 128 && s->decoder->height == 96));
        printf("%s{\"codec\":\"%s\",\"frames\":%u,\"changed\":%d,\"nonzero\":%d,\"pts_span\":%.6f,\"timestamped_frames\":%u,\"decoded_seconds\":%.6f}",
               comma++ ? "," : "", avcodec_get_name(s->decoder->codec_id), s->frames, s->changed, s->nonzero, span, s->timestamped, duration);
        avcodec_free_context(&s->decoder);
    }
    if (!passed) output.valid = 0;
    int output_passed = output_play(&output);
    passed &= output_passed;
    printf("],\"display_requested\":%s,\"output_passed\":%s,\"video_presented\":%u,"
           "\"audio_output_frames\":%u,\"maximum_clock_skew_ms\":%.3f,"
           "\"presenter\":\"%s\",\"passed\":%s}\n",
           output.enabled ? "true" : "false", output_passed ? "true" : "false",
           output.video_presented, output.audio_count, output.maximum_skew_ms,
           output.enabled ? "explicit SDL software window" : "none", passed && comma ? "true" : "false");
    av_packet_free(&packet); av_frame_free(&frame); avformat_close_input(&format);
    return !(passed && comma);
}

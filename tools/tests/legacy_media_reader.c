/* Scout Libav ABI-53 file control. Never aliases a newer avcodec soname. */
#include <libavformat/avformat.h>
#include <libavcodec/avcodec.h>
#include <libavutil/samplefmt.h>
#include <inttypes.h>
#include <stdio.h>

struct stream { unsigned frames, first_hash; int changed, nonzero; uint64_t samples; };
static void content(struct stream *s, AVCodecContext *codec, AVFrame *frame)
{
    unsigned hash = 2166136261u;
    if (codec->codec_type == AVMEDIA_TYPE_VIDEO) {
        for (int y = 0; y < codec->height; y++) for (int x = 0; x < codec->width; x++) {
            unsigned byte = frame->data[0][y * frame->linesize[0] + x];
            hash = (hash ^ byte) * 16777619u; s->nonzero |= byte != 0;
        }
    } else {
        s->samples += frame->nb_samples;
        int bytes = frame->nb_samples * av_get_bytes_per_sample(codec->sample_fmt);
        for (int i = 0; i < bytes; i++) {
            hash = (hash ^ frame->data[0][i]) * 16777619u; s->nonzero |= frame->data[0][i] != 0;
        }
    }
    if (!s->frames) s->first_hash = hash;
    else s->changed |= hash != s->first_hash;
    s->frames++;
}
static int decode(AVCodecContext *codec, AVFrame *frame, AVPacket *packet, struct stream *s)
{
    int got = 0;
    int used = codec->codec_type == AVMEDIA_TYPE_VIDEO ?
        avcodec_decode_video2(codec, frame, &got, packet) : avcodec_decode_audio4(codec, frame, &got, packet);
    if (got) content(s, codec, frame);
    return used;
}
int main(int argc, char **argv)
{
    if (argc != 2) return 2;
    av_register_all();
    unsigned decoders = 0, demuxers = 0;
    AVCodec *entry = NULL;
    AVInputFormat *input = NULL;
    while ((entry = av_codec_next(entry))) decoders += entry->decode != NULL;
    while ((input = av_iformat_next(input))) demuxers++;
    AVFormatContext *format = NULL;
    struct stream streams[8] = {{0}};
    int source_open = avformat_open_input(&format, argv[1], NULL, NULL);
    int stream_info = source_open < 0 ? source_open : avformat_find_stream_info(format, NULL);
    fprintf(stderr, "source_open=%d stream_info=%d configuration=%s\n", source_open, stream_info, avformat_configuration());
    if (source_open < 0 || stream_info < 0 || format->nb_streams > 8) {
        printf("{\"avcodec_major\":%u,\"decoder_count\":%u,\"demuxer_count\":%u,\"source_open\":%d,\"stub\":%s,\"passed\":false}\n",
            avcodec_version() >> 16, decoders, demuxers, source_open, !decoders && !demuxers ? "true" : "false");
        if (format) avformat_close_input(&format);
        return 3;
    }
    int passed = 1, opened[8] = {0};
    for (unsigned i = 0; i < format->nb_streams; i++) {
        AVCodecContext *codec = format->streams[i]->codec;
        if (codec->codec_type != AVMEDIA_TYPE_VIDEO && codec->codec_type != AVMEDIA_TYPE_AUDIO) continue;
        AVCodec *decoder = avcodec_find_decoder(codec->codec_id);
        if (!decoder || avcodec_open2(codec, decoder, NULL) < 0) { passed = 0; continue; }
        opened[i] = 1;
    }
    AVPacket packet; av_init_packet(&packet);
    AVFrame *frame = avcodec_alloc_frame();
    int result;
    while ((result = av_read_frame(format, &packet)) >= 0) {
        unsigned i = packet.stream_index;
        AVPacket part = packet;
        if (opened[i]) while (part.size > 0) {
            int used = decode(format->streams[i]->codec, frame, &part, &streams[i]);
            if (used < 0) passed = 0;
            if (used <= 0) break;
            part.data += used; part.size -= used;
        }
        av_free_packet(&packet);
    }
    passed &= result == (int)AVERROR_EOF;
    AVBitStreamFilterContext *h264 = av_bitstream_filter_init("h264_mp4toannexb");
    printf("{\"avcodec_major\":%u,\"annex_b_h264\":%s,\"annex_b_hevc\":false,\"streams\":[",
        avcodec_version() >> 16, h264 ? "true" : "false");
    if (h264) av_bitstream_filter_close(h264);
    int comma = 0;
    for (unsigned i = 0; i < format->nb_streams; i++) if (opened[i]) {
        AVCodecContext *codec = format->streams[i]->codec; struct stream *s = &streams[i];
        AVPacket flush; av_init_packet(&flush); flush.data = NULL; flush.size = 0;
        for (int n = 0; n < 20; n++) { unsigned before = s->frames; decode(codec, frame, &flush, s); if (before == s->frames) break; }
        int video = codec->codec_type == AVMEDIA_TYPE_VIDEO;
        double seconds = video ? s->frames / 25.0 : (double)s->samples / codec->sample_rate;
        passed &= s->nonzero && seconds > 1.5 && seconds < 2.5 &&
            (!video || (s->changed && codec->width == 128 && codec->height == 96));
        printf("%s{\"codec\":\"%s\",\"frames\":%u,\"changed\":%d,\"nonzero\":%d,\"decoded_seconds\":%.6f}",
            comma++ ? "," : "", codec->codec->name, s->frames, s->changed, s->nonzero, seconds);
        avcodec_close(codec);
    }
    printf("],\"passed\":%s}\n", passed && comma ? "true" : "false");
    av_free(frame); avformat_close_input(&format);
    return !(passed && comma);
}

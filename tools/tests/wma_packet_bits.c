/* Fixture-only: recover exact WMAv2 frame bit lengths with the pinned 4.4.8
 * decoder. Its private context is never used across versions or shipped. */
#include "config.h"
#include "libavformat/avformat.h"
#include "libavcodec/avcodec.h"
#include "libavcodec/wma.h"
#include <stdio.h>

int main(int argc, char **argv)
{
    if (argc != 2 || avcodec_version() != AV_VERSION_INT(58, 134, 100)) return 2;
    AVFormatContext *format = NULL;
    if (avformat_open_input(&format, argv[1], NULL, NULL) < 0 || avformat_find_stream_info(format, NULL) < 0) return 3;
    const AVCodec *decoder = avcodec_find_decoder(AV_CODEC_ID_WMAV2);
    int stream = av_find_best_stream(format, AVMEDIA_TYPE_AUDIO, -1, -1, NULL, 0);
    if (stream < 0 || format->streams[stream]->codecpar->codec_id != AV_CODEC_ID_WMAV2) return 4;
    AVCodecContext *codec = avcodec_alloc_context3(decoder);
    avcodec_parameters_to_context(codec, format->streams[stream]->codecpar);
    codec->thread_count = 1;
    if (codec->extradata_size < 6 || codec->extradata[4] != 1 || avcodec_open2(codec, decoder, NULL) < 0) return 5;
    AVPacket *packet = av_packet_alloc(); AVFrame *frame = av_frame_alloc();
    while (av_read_frame(format, packet) >= 0) {
        if (packet->stream_index == stream) {
            if (avcodec_send_packet(codec, packet) < 0 || avcodec_receive_frame(codec, frame) < 0) return 6;
            WMACodecContext *wma = codec->priv_data;
            int bits = get_bits_count(&wma->gb);
            unsigned hash = 2166136261u;
            for (int i = 0; i < packet->size; i++) hash = (hash ^ packet->data[i]) * 16777619u;
            if (bits <= 0 || bits > packet->size * 8 || frame->nb_samples != 2048) return 7;
            printf("%d %d %u\n", packet->size, bits, hash);
            av_frame_unref(frame);
        }
        av_packet_unref(packet);
    }
    av_frame_free(&frame); av_packet_free(&packet); avcodec_free_context(&codec); avformat_close_input(&format);
    return 0;
}

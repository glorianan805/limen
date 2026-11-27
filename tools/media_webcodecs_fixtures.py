"""Original encoded access units for actual WebCodecs decoder checks."""
import base64
from decimal import Decimal
import hashlib
import json
import subprocess
import struct
from media_audio_fixtures import FFPROBE_SHA256


def generate(output, ffmpeg, manifest):
    ffprobe = ffmpeg.with_name('ffprobe')
    if hashlib.sha256(ffprobe.read_bytes()).hexdigest() != FFPROBE_SHA256:
        raise ValueError('WebCodecs packet tool differs from pinned FFprobe')
    def unhex(value):
        return bytes.fromhex(''.join(line.split(':', 1)[1].split('  ', 1)[0]
                                    for line in value.splitlines() if ':' in line))
    rows = []
    for family, file, codec in [('h264', 'h264.mp4', None), ('hevc', 'hevc.mp4', None),
                               ('vp8', 'vp8.webm', 'vp8'), ('vp9', 'vp9.webm', 'vp09.00.10.08'),
                               ('av1', 'av1.mp4', 'av01.0.00M.08')]:
        data = json.loads(subprocess.check_output([str(ffprobe), '-v', 'error', '-select_streams', 'v',
            '-show_streams', '-show_packets', '-show_data', '-of', 'json', str(output / file)]))
        extra = unhex(data['streams'][0].get('extradata', ''))
        if family == 'h264':
            codec = 'avc1.' + extra[1:4].hex().upper()
            manifest['mse'][0]['mime'] = 'video/mp4; codecs="' + codec + ',mp4a.40.2"'
        elif family == 'hevc':
            profile = ('', 'A', 'B', 'C')[extra[1] >> 6] + str(extra[1] & 31)
            compatibility = int(f'{int.from_bytes(extra[2:6], "big"):032b}'[::-1], 2)
            constraints = list(extra[6:12])
            while constraints and not constraints[-1]: constraints.pop()
            codec = f'hvc1.{profile}.{compatibility:X}.{"H" if extra[1] & 32 else "L"}{extra[12]}'
            codec += ''.join(f'.{byte:X}' for byte in constraints)
        config = dict(codec=codec, codedWidth=128, codedHeight=96)
        if family in ('h264', 'hevc'):
            config['description_base64'] = base64.b64encode(extra).decode()
        chunks = [dict(type='key' if 'K' in p['flags'] else 'delta',
                       timestamp=int(Decimal(p['pts_time']) * 1_000_000),
                       duration=int(Decimal(p['duration_time']) * 1_000_000),
                       data_base64=base64.b64encode(unhex(p['data'])).decode()) for p in data['packets']]
        rows.append(dict(family=family, source=file, source_sha256=hashlib.sha256((output / file).read_bytes()).hexdigest(),
                         config=config, chunks=chunks))
    file = output / 'webcodecs.json'
    file.write_text(json.dumps(rows, separators=(',', ':')) + '\n')
    manifest['webcodecs'] = dict(file=file.name, sha256=hashlib.sha256(file.read_bytes()).hexdigest(),
                                ffprobe_sha256=FFPROBE_SHA256)
    audio_rows = []
    for family, source, codec in [('aac', 'aac.m4a', 'mp4a.40.2'), ('mp3', 'mp3.mp3', 'mp3'),
                                  ('opus', 'opus.ogg', 'opus'), ('vorbis', 'vorbis.ogg', 'vorbis'),
                                  ('flac', 'flac.flac', 'flac'), ('pcm', 'pcm.wav', 'pcm-s16')]:
        data = json.loads(subprocess.check_output([str(ffprobe), '-v', 'error', '-select_streams', 'a:0',
            '-show_streams', '-show_packets', '-show_data', '-of', 'json', str(output / source)]))
        stream = data['streams'][0]
        extra = unhex(stream.get('extradata', ''))
        config = dict(codec=codec, sampleRate=int(stream['sample_rate']), numberOfChannels=stream['channels'])
        # W3C codec registrations: AAC uses ASC, Opus its identification
        # header, Vorbis Xiph extradata. FLAC requires its marker and metadata
        # block header as well as FFmpeg's raw 34-byte STREAMINFO payload.
        if family == 'flac':
            if len(extra) != 34:
                raise ValueError('expected the FLAC STREAMINFO payload')
            extra = b'fLaC\x80\x00\x00\x22' + extra
        if family in ('aac', 'opus', 'vorbis', 'flac'):
            config['description_base64'] = base64.b64encode(extra).decode()
        chunks = [dict(type='key', timestamp=int(Decimal(p['pts_time']) * 1_000_000),
                       duration=int(Decimal(p['duration_time']) * 1_000_000),
                       data_base64=base64.b64encode(unhex(p['data'])).decode()) for p in data['packets']]
        audio_rows.append(dict(family=family, source=source,
            source_sha256=hashlib.sha256((output / source).read_bytes()).hexdigest(), config=config, chunks=chunks))
    pcm = audio_rows.pop()
    for layout in ('u8', 's16', 's24', 's32', 'f32'):
        converted = []
        for chunk in pcm['chunks']:
            raw = base64.b64decode(chunk['data_base64'])
            samples = [x[0] for x in struct.iter_unpack('<h', raw)]
            if layout == 'u8':
                raw = bytes((s + 32768) >> 8 for s in samples)
            elif layout == 's24':
                raw = b''.join(struct.pack('<i', s << 8)[:3] for s in samples)
            elif layout == 's32':
                raw = b''.join(struct.pack('<i', s << 16) for s in samples)
            elif layout == 'f32':
                raw = b''.join(struct.pack('<f', s / 32768) for s in samples)
            converted.append(dict(chunk, data_base64=base64.b64encode(raw).decode()))
        audio_rows.append(dict(pcm, family='pcm-' + layout,
            config=dict(pcm['config'], codec='pcm-' + layout), chunks=converted))
    file = output / 'webcodecs-audio.json'
    file.write_text(json.dumps(audio_rows, separators=(',', ':')) + '\n')
    manifest['webcodecs_audio'] = dict(file=file.name, sha256=hashlib.sha256(file.read_bytes()).hexdigest(),
        ffprobe_sha256=FFPROBE_SHA256,
        registrations='https://www.w3.org/TR/webcodecs-codec-registry/',
        unregistered_families=['mp2', 'wmav2', 'adpcm_ms', 'adpcm_ima_wav'])

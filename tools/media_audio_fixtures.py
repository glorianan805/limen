"""Repacketize original FFmpeg audio as xWMA and documented XACT wave banks.

The bank layout follows Wine's pinned xact3wb.h and FAudio's seek-table reader;
no Microsoft XACT authoring tool, downloaded sound bank or CDM is required.
Ordinary ASF packets are not xWMA: xWMA implies reservoir/block-size flags
0x1f and carries no codec extradata. Validate identical decoded samples first.
"""
import hashlib
import json
from pathlib import Path
import struct
import subprocess
import tempfile
from media_audio_monitor import Signal

FFPROBE_SHA256 = 'bfe676bfc3a889bebe63af07c71a926a6167f568c7a932a79c2f1fe51ae6d5a1'
SDK = 'registry.gitlab.steamos.cloud/proton/steamrt4/sdk/arm64-llvm@sha256:99db33ac7a587feb12e91150787b5e7ca5380d5506ae019574b44d3c7b611f7a'


def xwma_packets(packets, bit_lengths):
    """Reframe fixed full-size WMAv2 blocks for xWMA's implied flags 0x1f.

    FFmpeg's encoder emits flags 1, without reservoir or block-size headers.
    We preserve its coded coefficients, add full-block size fields, and pack
    them into reservoir superframes. This is fixture-specific packetization,
    validated by an independent decode before either fixture is admitted.
    """
    if len(packets) != len(bit_lengths):
        raise ValueError('WMA packet metadata differs')
    frames = []
    for packet, size in zip(packets, bit_lengths):
        if not 0 < size <= len(packet) * 8:
            raise ValueError('invalid WMAv2 frame bit length')
        frames.append(''.join(f'{byte:08b}' for byte in packet)[:size])
    capacity = 1280 * 8 - 23  # index/count: 8 bits; bit offset: 15 bits
    pending = ''; at = completed_total = 0; output = []; dpds = []
    while at < len(frames) or pending:
        carry = bool(pending); offset = len(pending)
        if offset > capacity:
            raise ValueError('fixture frame needs an unsupported continuation-only packet')
        payload = pending; completed = int(carry); pending = ''; first = True
        while at < len(frames) and len(payload) < capacity:
            # Five block sizes => three bits per index. The decoder resets
            # previous/current sizes at each new superframe section.
            frame = '0' * (9 if first else 3) + frames[at]
            at += 1; first = False
            space = capacity - len(payload)
            payload += frame[:space]
            if len(frame) > space:
                pending = frame[space:]; break
            completed += 1
        count = completed + int(not carry)
        if not completed or not 1 <= count <= 15:
            raise ValueError('invalid xWMA superframe frame count')
        header = f'{len(output) % 16:04b}{count:04b}{offset:015b}'
        output.append(int(header + payload.ljust(capacity, '0'), 2).to_bytes(1280, 'big'))
        completed_total += completed
        dpds.append(completed_total * 2048 * 2)
    if completed_total != len(frames):
        raise ValueError('xWMA packetizer lost a coded frame')
    return output, dpds


def frame_bits(source):
    project = Path(__file__).resolve().parents[1]
    tool = project / 'build/build/media-wma-tool/wma-packet-bits'
    runtime = project / 'build/runtime/proton-media-4.4.8'
    result = subprocess.check_output(['docker', 'run', '--rm', '--platform', 'linux/arm64', '--network', 'none',
        '-e', 'LD_LIBRARY_PATH=/media/lib',
        '-v', str(source.parent.resolve()) + ':/input:ro', '-v', str(tool.parent) + ':/tools:ro',
        '-v', str(runtime) + ':/media:ro', SDK, '/tools/wma-packet-bits', '/input/' + source.name], text=True)
    return [tuple(map(int, line.split())) for line in result.splitlines()], hashlib.sha256(tool.read_bytes()).hexdigest()


def chunks(data):
    if data[:4] != b'RIFF' or data[8:12] not in (b'WAVE', b'XWMA'):
        raise ValueError('expected an original RIFF audio fixture')
    result = {}
    at = 12
    while at + 8 <= len(data):
        size = struct.unpack_from('<I', data, at + 4)[0]
        if at + 8 + size > len(data):
            raise ValueError('truncated RIFF chunk')
        result[data[at:at + 4]] = data[at + 8:at + 8 + size]
        at += 8 + size + size % 2
    return result


def wavebank(audio, mini, samples, dpds=None):
    seek = struct.pack('<II', 0, len(dpds)) + struct.pack('<' + 'I' * len(dpds), *dpds) if dpds else b''
    data_offset = (52 + 96 + 24 + len(seek) + 15) & ~15
    segments = (52, 96, 148, 24, 172 if seek else 0, len(seek), 0, 0, data_offset, len(audio))
    header = struct.pack('<13I', 0x444e4257, 46, 44, *segments)
    bank = struct.pack('<II64s6I', 0x80000 if seek else 0, 1, b'Limen media check', 24, 0, 16, 0, 0, 0)
    entry = struct.pack('<6I', samples << 4, mini, 0, len(audio), 0, 0)
    assert len(header) == 52 and len(bank) == 96 and len(entry) == 24
    return (header + bank + entry + seek).ljust(data_offset, b'\0') + audio


def generate(output, ffmpeg, manifest):
    ffprobe = ffmpeg.with_name('ffprobe')
    if hashlib.sha256(ffprobe.read_bytes()).hexdigest() != FFPROBE_SHA256:
        raise ValueError('audio packet metadata tool differs from pinned FFprobe')
    command = ['-hide_banner', '-loglevel', 'error', '-y', '-fflags', '+bitexact', '-f', 'lavfi',
               '-i', 'sine=frequency=1000:sample_rate=44100:duration=2', '-c:a', 'adpcm_ms',
               '-block_size', '256', '-threads:a', '1', '-flags:a', '+bitexact', '-fflags', '+bitexact']
    subprocess.run([str(ffmpeg), *command, str(output / 'adpcm-xact.wav')], check=True)
    wma_command = ['-hide_banner', '-loglevel', 'error', '-y', '-fflags', '+bitexact', '-f', 'lavfi',
                   '-i', 'sine=frequency=1000:sample_rate=32000:duration=2[t];'
                         'anoisesrc=sample_rate=32000:duration=2:amplitude=0.01:seed=12345[n];'
                         '[t][n]amix=inputs=2:normalize=0', '-c:a', 'wmav2',
                   '-b:a', '144k', '-threads:a', '1', '-flags:a', '+bitexact', '-fflags', '+bitexact']
    with tempfile.TemporaryDirectory(prefix='original-wma-', dir=output) as directory:
        source = Path(directory) / 'source.asf'
        subprocess.run([str(ffmpeg), *wma_command, str(source)], check=True)
        metadata = json.loads(subprocess.check_output([str(ffprobe), '-v', 'error', '-select_streams', 'a',
            '-show_streams', '-show_packets', '-show_data', '-of', 'json', str(source)]))
        packet_bits, bit_tool_hash = frame_bits(source)
        reference_pcm = subprocess.check_output([str(ffmpeg), '-v', 'error', '-i', str(source),
            '-map', '0:a:0', '-af', 'asetpts=N/SR/TB', '-c:a', 'pcm_s16le', '-ar', '32000', '-ac', '1', '-f', 's16le', '-'])
    def unhex(value):
        return bytes.fromhex(''.join(line.split(':', 1)[1].split('  ', 1)[0]
                                    for line in value.splitlines() if ':' in line))
    stream = metadata['streams'][0]
    packets = [unhex(packet['data']) for packet in metadata['packets']]
    assert all(len(packet) == 1152 for packet in packets)
    assert stream['codec_name'] == 'wmav2' and int(stream['sample_rate']) == 32000 and stream['channels'] == 1
    for packet, (size, unused, expected_hash) in zip(packets, packet_bits):
        value = 2166136261
        for byte in packet:
            value = ((value ^ byte) * 16777619) & 0xffffffff
        if len(packet) != size or value != expected_hash:
            raise ValueError('WMA bit counts do not belong to the original packets')
    superframes, dpds = xwma_packets(packets, [row[1] for row in packet_bits])
    audio = b''.join(superframes)
    fmt = struct.pack('<HHIIHHH', 0x161, 1, 32000, 20000, 1280, 16, 0)
    def chunk(tag, data):
        return tag + struct.pack('<I', len(data)) + data + b'\0' * (len(data) % 2)
    payload = b'XWMA' + chunk(b'fmt ', fmt) + chunk(b'dpds', struct.pack('<' + 'I' * len(dpds), *dpds)) + chunk(b'data', audio)
    (output / 'xwma.wav').write_bytes(b'RIFF' + struct.pack('<I', len(payload)) + payload)
    decoded = subprocess.check_output([str(ffmpeg), '-v', 'error', '-i', str(output / 'xwma.wav'),
        '-map', '0:a:0', '-af', 'asetpts=N/SR/TB', '-c:a', 'pcm_s16le', '-ar', '32000', '-ac', '1', '-f', 's16le', '-'])
    if decoded != reference_pcm:
        raise ValueError('repacketized xWMA does not decode to the original WMA samples')
    measured = Signal(); measured.rate = 32000
    for at in range(0, len(decoded), 4096):
        measured.feed(decoded[at:at + 4096])
    if not measured.report()['passed']:
        raise ValueError('original xWMA tone is silent, truncated or at the wrong rate')
    for source, target in (('pcm.wav', 'pcm.xwb'), ('adpcm-xact.wav', 'adpcm.xwb')):
        riff = chunks((output / source).read_bytes())
        tag, channels, rate, unused, align, bits = struct.unpack_from('<HHIIHH', riff[b'fmt '])
        if tag == 1:
            mini = (channels << 2) | (rate << 5) | (align << 23) | (1 << 31)
            samples = len(riff[b'data']) // align
        else:
            assert tag == 2 and align == 256 and channels == 1
            mini = 2 | (channels << 2) | (rate << 5) | ((align // channels - 22) << 23)
            samples = struct.unpack_from('<I', riff[b'fact'])[0]
        (output / target).write_bytes(wavebank(riff[b'data'], mini, samples))
    # FAudio's documented WMA mini-format tables: 20000 bytes/s and 1280-byte blocks.
    mini = 3 | (1 << 2) | (32000 << 5) | (((5 << 5) | 2) << 23)
    (output / 'wma.xwb').write_bytes(wavebank(audio, mini, dpds[-1] // 2, dpds))
    manifest['audio_apis'] = [dict(api=api, file=name, sha256=hashlib.sha256((output / name).read_bytes()).hexdigest())
        for api, names in [('xaudio', ['pcm.wav', 'adpcm-ms.wav', 'adpcm-xact.wav', 'xwma.wav']),
                           ('xact', ['pcm.xwb', 'adpcm.xwb', 'wma.xwb'])] for name in names]
    manifest['audio_generation'] = dict(ffprobe_sha256=FFPROBE_SHA256, adpcm_command=command,
        wma_command=wma_command, xwma_packet_count=len(superframes), coded_frame_count=len(packets),
        samples_per_wma_frame=2048, bit_counter_sha256=bit_tool_hash, bit_counter_sdk=SDK,
        xwma_pcm_sha256=hashlib.sha256(decoded).hexdigest(), xwma_pcm_equals_asf=True,
        wavebank_format_source='Wine dc26e61847081a1b5cb0733dc30feba6ee575482 include/xact3wb.h; FAudio FACT_internal.c')

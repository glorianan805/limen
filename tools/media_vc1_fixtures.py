# SPDX-License-Identifier: LGPL-2.1-or-later
"""Original DC-only WMV3/VC-1 pictures, muxed by the pinned fixture FFmpeg.

The syntax and VLC tables follow FFmpeg's LGPL VC-1 decoder at the revision
below. No movie, FATE payload or third-party pixel content is used. This is
a deliberately small fixture generator, not a general-purpose video encoder.
"""
import hashlib
import json
import math
from pathlib import Path
import re
import struct
import subprocess
import tempfile

REVISION = '209fceb8783e7996d04f35503d62fae0c42f2575'


class Bits:
    def __init__(self):
        self.value = ''

    def put(self, value, width):
        if not 0 <= value < 1 << width:
            raise ValueError('invalid fixture bit field')
        self.value += f'{value:0{width}b}'

    def fields(self, values):
        for value, width in values:
            self.put(value, width)
        return self.finish()

    def finish(self):
        return int(self.value + '0' * (-len(self.value) % 8), 2).to_bytes((len(self.value) + 7) // 8, 'big')


def escape(raw):
    out = bytearray()
    for byte in raw:
        if len(out) >= 2 and out[-2:] == b'\0\0' and byte <= 3:
            out.append(3)
        out.append(byte)
    return bytes(out)


def sequence(advanced):
    if not advanced:
        return Bits().fields([(1,2),(0,1),(0,1),(6,3),(0,5),(0,1),(0,1),(0,1),(1,1),
            (1,1),(0,1),(0,2),(0,1),(0,1),(0,1),(0,1),(0,1),(0,3),(3,2),(0,1),(1,1)])
    header = Bits().fields([(3,2),(0,3),(1,2),(6,3),(0,5),(0,1),(63,12),(47,12),(0,1),(0,1),
        (0,1),(0,1),(1,1),(0,1),(1,1),(127,14),(95,14),(1,1),(1,4),(1,1),(0,1),(2,8),(1,4),(0,1),(0,1)])
    entry = Bits().fields([(0,1),(1,1),(0,1),(0,1),(0,1),(1,1),(0,1),(0,2),(0,1),(0,1),(3,2),(0,1),(0,1),(0,1)])
    return b'\0\0\0\1\x0f' + escape(header) + b'\0\0\1\x0e' + escape(entry)


def pictures(advanced, luma, chroma):
    result = []
    for index in range(50):
        bits = Bits()
        header = ([(6,3),(1,1),(8,5),(0,1),(0,1),(0,4),(0,1),(0,1),(0,1)] if advanced else
                  [(index % 4,2),(0,1),(0,7),(8,5),(0,1),(0,1),(0,1),(0,1)])
        bits.fields(header)
        for mb in range(48):
            bits.put(1, 1)  # zero AC coded-block pattern
            bits.put(0, 1)  # no AC prediction
            for plane in range(6):
                difference = 0
                if mb == 0:
                    phase = 2 * math.pi * index / 25
                    if plane == 0:
                        difference = round(30 * math.sin(phase))
                    elif plane == 4:
                        difference = round(20 * math.cos(phase))
                    elif plane == 5:
                        difference = round(20 * math.sin(phase))
                code, width = (luma if plane < 4 else chroma)[abs(difference)]
                bits.put(code, width)
                if difference:
                    bits.put(int(difference < 0), 1)
        frame = bits.finish()
        result.append(b'\0\0\1\x0d' + escape(frame) if advanced else frame)
    return result


def avi(extra, frames, advanced):
    def chunk(tag, data):
        return tag + struct.pack('<I', len(data)) + data + b'\0' * (len(data) % 2)

    def listing(tag, data):
        return chunk(b'LIST', tag + data)

    tag = b'WVC1' if advanced else b'WMV3'
    main = struct.pack('<14I', 40000,0,0,0,50,0,1,max(map(len, frames)),128,96,0,0,0,0)
    stream = struct.pack('<4s4sIHHIIIIIIIIhhhh', b'vids',tag,0,0,0,0,1,25,0,50,
                         max(map(len, frames)),0xffffffff,0,0,0,128,96)
    bitmap = struct.pack('<IiiHH4sIiiII', 40,128,96,1,24,tag,128*96*3,0,0,0,0) + extra
    body = (b'AVI ' + listing(b'hdrl', chunk(b'avih', main) + listing(b'strl',
        chunk(b'strh', stream) + chunk(b'strf', bitmap))) + listing(b'movi',
        b''.join(chunk(b'00dc', frame) for frame in frames)))
    return chunk(b'RIFF', body)


def generate(output, ffmpeg, manifest):
    source = Path(__file__).resolve().parents[1] / 'build/upstream/ffmpeg-4.4.8'
    revision = subprocess.check_output(['git', '-C', str(source), 'rev-parse', 'HEAD'], text=True).strip()
    if revision != REVISION or subprocess.check_output(['git', '-C', str(source), 'status', '--porcelain', '--untracked-files=no']):
        raise ValueError('VC-1 fixture reference must be the clean pinned FFmpeg source')
    tables = (source / 'libavcodec/msmpeg4data.c').read_text()

    def table(name):
        body = tables.split(name + '[120][2] = {', 1)[1].split('};', 1)[0]
        values = [(int(a, 0), int(b)) for a, b in re.findall(r'\{\s*(0x[\da-f]+|\d+),\s*(\d+)\s*\}', body)]
        if len(values) != 120:
            raise ValueError('unexpected DC VLC table')
        return values

    luma, chroma = table('ff_table0_dc_lum'), table('ff_table0_dc_chroma')
    for advanced, name, codec in [(False, 'wmv3.asf', 'wmv3'), (True, 'vc1.asf', 'vc1')]:
        with tempfile.TemporaryDirectory(prefix='limen-original-vc1-') as temporary:
            source_avi = Path(temporary) / 'original.avi'
            source_avi.write_bytes(avi(sequence(advanced), pictures(advanced, luma, chroma), advanced))
            subprocess.run([str(ffmpeg), '-hide_banner', '-loglevel', 'error', '-nostdin', '-y',
                '-fflags', '+bitexact', '-i', str(source_avi), '-i', str(output / 'wmv.asf'),
                '-map', '0:v:0', '-map', '1:a:0', '-map_metadata', '-1', '-c', 'copy',
                '-fflags', '+bitexact', str(output / name)], check=True)
            subprocess.run([str(ffmpeg), '-hide_banner', '-loglevel', 'error', '-nostdin', '-xerror',
                '-i', str(output / name), '-map', '0:v:0', '-f', 'null', '-'], check=True)
        manifest['cases'].append(dict(file=name, video=codec, audio='wmav2', mime='video/x-ms-asf',
            duration=2, width=128, height=96, sha256=hashlib.sha256((output / name).read_bytes()).hexdigest(),
            profile='Advanced level 0' if advanced else 'Main', fixture='original animated DC-only intra pictures'))
    manifest['vc1_generation'] = dict(reference_revision=REVISION,
        reference='https://github.com/FFmpeg/FFmpeg/tree/' + REVISION + '/libavcodec',
        table_sha256=hashlib.sha256(tables.encode()).hexdigest(),
        generator='tools/media_vc1_fixtures.py',
        generator_sha256=hashlib.sha256(Path(__file__).read_bytes()).hexdigest(),
        scope='original intra/DC-only Main and Advanced profiles; no inter prediction or interlace')

#!/usr/bin/env python3
"""Small, original codec fixtures; never fetch player media or FATE samples.

The generator is a non-shipping tool. Its exact binary hash and configuration,
commands and output hashes travel with each fixture set. Codec libraries in
the runtime have their own LGPL build, independent of this tool's licence.
"""
import argparse
import hashlib
import json
from pathlib import Path
import subprocess


# 128x96 and a moving test pattern distinguish originals from Wine's 320x240
# replacement movie. Audio has a known tone and both streams last two seconds.
CASES = (
    ("h264.mp4", "h264", "aac", "video/mp4", "libx264"),
    ("h264.mkv", "h264", "aac", "video/x-matroska", "libx264"),
    ("h264.ts", "h264", "aac", "video/mp2t", "libx264"),
    ("hevc.mp4", "hevc", "aac", "video/mp4", "libx265"),
    ("vp8.webm", "vp8", "vorbis", "video/webm", "libvpx"),
    ("vp9.webm", "vp9", "opus", "video/webm", "libvpx-vp9"),
    ("av1.webm", "av1", "opus", "video/webm", "libsvtav1"),
    ("av1.mp4", "av1", "aac", "video/mp4", "libsvtav1"),
    ("mpeg1.mpg", "mpeg1video", "mp2", "video/mpeg", "mpeg1video"),
    ("mpeg2.mpg", "mpeg2video", "mp2", "video/mpeg", "mpeg2video"),
    ("mpeg4.avi", "mpeg4", "mp3", "video/x-msvideo", "mpeg4"),
    ("wmv.asf", "wmv2", "wmav2", "video/x-ms-asf", "wmv2"),
    ("theora.ogv", "theora", "vorbis", "video/ogg", "libtheora"),
    ("aac.m4a", None, "aac", "audio/mp4", None),
    ("mp3.mp3", None, "mp3", "audio/mpeg", None),
    ("opus.ogg", None, "opus", "audio/ogg", None),
    ("vorbis.ogg", None, "vorbis", "audio/ogg", None),
    ("flac.flac", None, "flac", "audio/flac", None),
    ("pcm.wav", None, "pcm_s16le", "audio/wav", None),
    ("adpcm-ms.wav", None, "adpcm_ms", "audio/wav", None),
    ("adpcm-ima.wav", None, "adpcm_ima_wav", "audio/wav", None),
)


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def generate(output, ffmpeg, expected_sha256, theora_receipt=None):
    ffmpeg = ffmpeg.resolve()
    if sha(ffmpeg) != expected_sha256:
        raise ValueError("fixture generator differs from the pinned binary")
    output.mkdir(parents=True, exist_ok=True)
    version = subprocess.check_output([str(ffmpeg), "-version"], text=True)
    manifest = dict(schema_version=1, generator_sha256=expected_sha256,
                    generator_version=version, cases=[], unavailable=[])
    encoders = subprocess.check_output([str(ffmpeg), "-hide_banner", "-encoders"], text=True)
    for name, video, audio, mime, encoder in CASES:
        if encoder and encoder not in encoders:
            if name == 'theora.ogv' and theora_receipt:
                receipt = json.loads(theora_receipt.read_text())
                if sha(output / name) != receipt['sha256']:
                    raise ValueError('Theora fixture differs from its pinned generation receipt')
                manifest['cases'].append(dict(file=name, video=video, audio=audio, mime=mime,
                    duration=2, width=128, height=96, **receipt))
                continue
            manifest["unavailable"].append(dict(file=name, reason="generator has no " + encoder))
            continue
        cmd = [str(ffmpeg), "-hide_banner", "-loglevel", "error", "-y", '-fflags', '+bitexact']
        if video:
            cmd += ["-f", "lavfi", "-i", "testsrc2=size=128x96:rate=25:duration=2"]
        cmd += ["-f", "lavfi", "-i", "sine=frequency=1000:sample_rate=44100:duration=2"]
        if video:
            cmd += ["-c:v", encoder, "-pix_fmt", "yuv420p", "-threads:v", "1", '-flags:v', '+bitexact']
            if encoder in ("libx264", "libx265"):
                cmd += ["-preset", "ultrafast"]
            if encoder == "libx265":
                cmd += ["-x265-params", "pools=none:frame-threads=1:log-level=error", "-tag:v", "hvc1"]
            if encoder == "libsvtav1":
                cmd += ["-preset", "12", "-svtav1-params", "lp=1"]
        audio_encoder = {"opus": "libopus", "vorbis": "libvorbis", "mp3": "libmp3lame"}.get(audio, audio)
        if audio_encoder == "libvorbis" and "libvorbis" not in encoders:
            audio_encoder = "vorbis"
            cmd += ["-strict", "experimental", "-ac", "2"]
        cmd += ["-c:a", audio_encoder, "-threads:a", "1", '-flags:a', '+bitexact', "-t", "2", "-map_metadata", "-1"]
        if audio == "opus":
            cmd += ["-ar", "48000"]
        if name.endswith((".mp4", ".m4a")):
            cmd += ["-movflags", "+faststart"]
        cmd += ['-fflags', '+bitexact', str(output / name)]
        subprocess.run(cmd, check=True)
        row = dict(file=name, video=video, audio=audio, mime=mime,
                   duration=2, width=128 if video else None, height=96 if video else None,
                   sha256=sha(output / name), command=cmd[1:-1])
        manifest["cases"].append(row)
    from media_vc1_fixtures import generate as vc1_fixtures
    vc1_fixtures(output, ffmpeg, manifest)
    mse = [str(ffmpeg), "-hide_banner", "-loglevel", "error", "-y", '-fflags', '+bitexact', "-i", str(output / "h264.mp4"),
           "-c", "copy", "-movflags", "frag_keyframe+empty_moov+default_base_moof", '-fflags', '+bitexact', str(output / "h264-mse.mp4")]
    subprocess.run(mse, check=True)
    manifest["mse"] = [dict(file="h264-mse.mp4", video="h264", audio="aac", mime='video/mp4; codecs="avc1.42E01E,mp4a.40.2"',
                            sha256=sha(output / "h264-mse.mp4"),
                            command=[arg if arg != str(output / 'h264.mp4') else 'h264.mp4' for arg in mse[1:-1]])]
    # Separate audio/video SourceBuffers are the ordinary DASH layout. The
    # file muxer's codec-delay adjustment can put interleaved WebM block
    # timecodes out of order, which Chromium's MSE parser correctly rejects.
    for source, video, audio, mime in (
            ('vp8.webm', 'vp8', 'vorbis', 'video/webm; codecs="vp8,vorbis"'),
            ('vp9.webm', 'vp9', 'opus', 'video/webm; codecs="vp9,opus"'),
            ('av1.webm', 'av1', 'opus', 'video/webm; codecs="av01.0.04M.08,opus"')):
        parts = []
        for kind, codec in (('v', video), ('a', audio)):
            name = Path(source).stem + '-' + kind + '-mse.webm'
            codec = {'av1': 'av01.0.04M.08'}.get(codec, codec)
            part_mime = ('video' if kind == 'v' else 'audio') + '/webm; codecs="' + codec + '"'
            command = ['-hide_banner', '-loglevel', 'error', '-y', '-fflags', '+bitexact', '-i', str(output / source),
                       '-map', '0:' + kind + ':0', '-c', 'copy', '-f', 'webm', '-live', '1', '-fflags', '+bitexact']
            subprocess.run([str(ffmpeg), *command, str(output / name)], check=True)
            parts.append(dict(file=name, mime=part_mime, sha256=sha(output / name),
                              command=[source if arg == str(output / source) else arg for arg in command]))
        manifest['mse'].append(dict(file=parts[0]['file'], sha256=parts[0]['sha256'],
                                   video=video, audio=audio, mime=mime, parts=parts))
    from media_audio_fixtures import generate as audio_fixtures
    audio_fixtures(output, ffmpeg, manifest)
    from media_webcodecs_fixtures import generate as webcodecs_fixtures
    webcodecs_fixtures(output, ffmpeg, manifest)
    (output / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")
    return manifest


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    parser.add_argument("--ffmpeg", type=Path, required=True)
    parser.add_argument("--sha256", required=True)
    parser.add_argument("--theora-receipt", type=Path)
    args = parser.parse_args()
    generate(args.output, args.ffmpeg, args.sha256, args.theora_receipt)


if __name__ == "__main__":
    main()

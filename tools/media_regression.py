#!/usr/bin/env python3
"""In-guest codec regression controls. Every run uses a new disposable prefix.

The default build gate checks original decoded content and timestamps through
both GStreamer ABIs, Windows MF/DirectShow at both bitnesses, and both
browsers. --display uses actual sinks/windows and requires an already-running
diagnostic real Steam client in addition to its standalone CEF control.
Actual Steam store/broadcast playback, a native game's loader selection,
inter-predicted VC-1 and displayed sync still require separate live qualification.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
from media_progress import progress
from media_audio_monitor import Monitor, desktop_scheduling


CONSUMERS = ('system-gstreamer', 'proton-gstreamer', 'mf', 'directshow', 'chromium', 'firefox',
             'native-ffmpeg', 'linux-ffmpeg', 'steam-cef', 'xaudio', 'xact', 'steam-client')
FIXTURES = {'h264.mp4', 'h264.mkv', 'h264.ts', 'hevc.mp4', 'vp8.webm', 'vp9.webm',
            'av1.webm', 'av1.mp4', 'mpeg1.mpg', 'mpeg2.mpg', 'mpeg4.avi', 'wmv.asf',
            'theora.ogv', 'aac.m4a', 'mp3.mp3', 'opus.ogg', 'vorbis.ogg', 'flac.flac',
            'pcm.wav', 'adpcm-ms.wav', 'adpcm-ima.wav', 'wmv3.asf', 'vc1.asf'}
AUDIO_APIS = {('xaudio', 'pcm.wav'), ('xaudio', 'adpcm-ms.wav'), ('xaudio', 'adpcm-xact.wav'),
              ('xaudio', 'xwma.wav'), ('xact', 'pcm.xwb'), ('xact', 'adpcm.xwb'), ('xact', 'wma.xwb')}
AUDIO_ONLY = {'aac.m4a', 'mp3.mp3', 'opus.ogg', 'vorbis.ogg', 'flac.flac',
              'pcm.wav', 'adpcm-ms.wav', 'adpcm-ima.wav'}
AUDIO_CODECS = {'aac', 'mp3', 'opus', 'vorbis', 'flac', 'pcm-u8', 'pcm-s16', 'pcm-s24', 'pcm-s32', 'pcm-f32'}
# Limen ships Debian's browsers unmodified (2026-11-04). These upstream
# defects stay visible as failed rows but don't fail the gate; candidate fixes
# are in docs/UPSTREAM_CANDIDATES.md. A known failure that passes is reported
# so the entry can be removed. Never add a row here to hide a new regression.
KNOWN_FAILURES = {
    # RemovePlanar() omits kSampleFormatS24 and traps the renderer, so it isn't run.
    'chromium': {'audio_webcodecs': {'pcm-s24'}},
    # Integer PCM is mapped to float, and empty Vorbis priming output can be
    # emitted (the source defect is present; one stock run passed).
    # H.264 WebRTC needs Firefox's OpenH264 download, unavailable offline.
    'firefox': {'audio_webcodecs': {'vorbis', 'pcm-u8', 'pcm-s16', 'pcm-s24', 'pcm-s32'},
                'webrtc': {'video/H264'}},
}


def run(command, environment, output, timeout=300):
    output.mkdir(parents=True, exist_ok=True)
    env = dict(environment, LD_DEBUG='libs,versions', LD_DEBUG_OUTPUT=str(output / 'loader'))
    with (output / 'run.log').open('w') as log:
        try:
            return subprocess.run(command, env=env, stdout=log, stderr=log, timeout=timeout).returncode
        except subprocess.TimeoutExpired:
            return 'timeout'


def audible_run(command, environment, output, timeout):
    with Monitor(environment) as monitor:
        result = run(command, environment, output, timeout=timeout)
    measurement = monitor.report()
    (output / 'audio-monitor.json').write_text(json.dumps(measurement, indent=2) + '\n')
    return result, measurement['passed']


def verify_fixtures(fixtures):
    manifest = json.loads((fixtures / 'manifest.json').read_text())
    if len(manifest['cases']) != len(FIXTURES) or {r['file'] for r in manifest['cases']} != FIXTURES:
        raise ValueError('the complete 23-file media baseline is required')
    audio = manifest.get('audio_apis', [])
    if len(audio) != len(AUDIO_APIS) or {(r['api'], r['file']) for r in audio} != AUDIO_APIS:
        raise ValueError('the complete XAudio/XACT/xWMA baseline is required')
    for row in [*manifest['cases'], *manifest['mse'], manifest['webcodecs'], manifest['webcodecs_audio'],
                *[part for case in manifest['mse'] for part in case.get('parts', [])],
                *manifest.get('audio_apis', [])]:
        if Path(row['file']).name != row['file']:
            raise ValueError('fixture must be a file in the fixture directory')
        if hashlib.sha256((fixtures / row['file']).read_bytes()).hexdigest() != row['sha256']:
            raise ValueError('fixture hash mismatch: ' + row['file'])
    packets = json.loads((fixtures / manifest['webcodecs_audio']['file']).read_text())
    if len(packets) != len(AUDIO_CODECS) or {r['family'] for r in packets} != AUDIO_CODECS:
        raise ValueError('the complete WebCodecs audio baseline is required')
    for row in packets:
        if row['source'] not in FIXTURES or row['source_sha256'] != hashlib.sha256((fixtures / row['source']).read_bytes()).hexdigest():
            raise ValueError('WebCodecs audio source differs from its original fixture')
    return manifest


def windows_report_passed(text, kind):
    content = re.search(r'bytes=(\d+) first=(-?\d+) last=(-?\d+) duration=(-?\d+) changed=(\d+) nonzero=(\d+) eos=(\d+)', text)
    result = re.search(r'MEDIA_RESULT kind=' + kind + r' hr=00000000 samples=(\d+)', text)
    if not content or not result:
        return False
    size, first, last, duration, changed, nonzero, eos = map(int, content.groups())
    return bool(size and nonzero and eos and int(result[1]) > 1
                and 15_000_000 < last + duration - first < 25_000_000
                and (kind == 'audio' or (changed and 'width=128 height=96' in text)))


def browser_report_passed(data, consumer):
    if consumer == 'steam-client' and 'Valve Steam Client' not in data.get('userAgent', ''):
        return False
    entries = data.get('rows', [])
    if len(entries) != len(FIXTURES) or {r['file'] for r in entries} != FIXTURES:
        return False
    if any(r.get('element') != ('audio' if r['file'] in AUDIO_ONLY else 'video') for r in entries):
        return False
    required = {'h264.mp4', 'vp8.webm', 'vp9.webm', 'av1.webm', 'av1.mp4',
                'aac.m4a', 'mp3.mp3', 'opus.ogg', 'vorbis.ogg', 'flac.flac', 'pcm.wav'}
    if consumer in ('firefox', 'steam-client'):
        required.add('hevc.mp4')
    if consumer in ('chromium', 'steam-client'):
        required.add('h264.mkv')
    if consumer == 'steam-cef':
        required.remove('h264.mp4')
    passed = required <= {r['file'] for r in data.get('rows', []) if r.get('passed')}
    passed &= data.get('webaudio', {}).get('passed', False)
    webaudio = data.get('webaudio', {}).get('rows', [])
    expected_audio = {'h264.mp4', 'hevc.mp4', 'vp8.webm', 'vp9.webm', 'av1.webm', 'av1.mp4',
                      'theora.ogv', 'aac.m4a', 'mp3.mp3', 'opus.ogg', 'vorbis.ogg', 'flac.flac', 'pcm.wav'}
    if consumer != 'firefox':
        expected_audio.add('h264.mkv')
    passed &= len(webaudio) == len(FIXTURES) and {r['file'] for r in webaudio} == FIXTURES
    passed &= expected_audio <= {r['file'] for r in webaudio if r.get('passed')}
    known = KNOWN_FAILURES.get(consumer, {})
    known_rtc, known_audio = known.get('webrtc', set()), known.get('audio_webcodecs', set())
    rtc = data.get('webrtc', {})
    passed &= rtc.get('supported', False)
    advertised = rtc.get('advertisedCommon', [])
    rtc_cases = rtc.get('cases', [])
    passed &= {'video/VP8', 'video/VP9', 'video/AV1', 'video/H264'} - known_rtc <= set(advertised)
    passed &= len(rtc_cases) == len(advertised) and {r['family'] for r in rtc_cases} == set(advertised)
    # CEF 126's embedded H.264 decoder is a known missing feature, also
    # recorded as failed in the returned matrix. Don't let that exception
    # hide a regression in any other advertised family or desktop browser.
    required_rtc = [r for r in rtc_cases if not (consumer == 'steam-cef' and r['family'] == 'video/H264')
                    and r['family'] not in known_rtc]
    passed &= all(r.get('passed') and r.get('remote', {}).get('changed') and r.get('remote', {}).get('nonzero')
                  and r.get('actualVideoCodec', '').lower() == r['family'].lower()
                  and r.get('actualAudioCodec', '').lower() == 'audio/opus' for r in required_rtc)
    expected_mse = {'vp8-v-mse.webm', 'vp9-v-mse.webm', 'av1-v-mse.webm'}
    if consumer != 'steam-cef':
        expected_mse.add('h264-mse.mp4')
    passed &= data.get('mse', {}).get('supported', False)
    mse_rows = data.get('mse', {}).get('rows', [])
    passed &= len(mse_rows) == 4 and {r['file'] for r in mse_rows} == expected_mse | {'h264-mse.mp4'}
    passed &= expected_mse <= {r['file'] for r in mse_rows if r.get('passed')}
    expected_webcodecs = {'vp8', 'vp9', 'av1'}
    if consumer != 'steam-cef':
        expected_webcodecs.add('h264')
    video_api = data.get('webcodecs', {})
    video_cases = video_api.get('decode_cases', [])
    passed &= len(video_cases) == 5 and {r['family'] for r in video_cases} == {'h264', 'hevc', 'vp8', 'vp9', 'av1'}
    passed &= expected_webcodecs <= {r['family'] for r in video_cases if r.get('passed')}
    # The real CEF 126 client advertises HEVC WebCodecs but cannot decode it.
    # Keep that failed row visible; it cannot excuse any other supported loss.
    passed &= all(r.get('passed') for r in video_cases if r.get('supported')
                  and not (consumer == 'steam-client' and r['family'] == 'hevc')
                  and not (consumer == 'steam-cef' and r['family'] in ('h264', 'hevc')))
    passed &= video_api.get('decoded') == 5 and video_api.get('changed', False) and video_api.get('errors') == []
    audio_api = data.get('audio_webcodecs', {})
    audio_cases = audio_api.get('decode_cases', [])
    expected_audio_codecs = AUDIO_CODECS if consumer not in ('steam-cef', 'steam-client') else {'aac', 'mp3', 'opus', 'vorbis', 'flac'}
    expected_audio_codecs = expected_audio_codecs - known_audio
    passed &= audio_api.get('supported', False)
    passed &= all(r.get('passed') or r.get('skipped') or r['family'] in known_audio
                  for r in audio_cases if r.get('supported'))
    passed &= len(audio_cases) == len(AUDIO_CODECS) and {r['family'] for r in audio_cases} == AUDIO_CODECS
    passed &= expected_audio_codecs <= {r['family'] for r in audio_cases if r.get('passed')
        and not r.get('zeroFrameOutputs') and (not r['family'].startswith('pcm-') or r.get('samplesMatch') is True)}
    passed &= audio_api.get('roundtrip', {}).get('passed', False)
    for api in ('mse', 'webcodecs', 'webrtc'):
        value = data.get(api, {})
        if value.get('supported'):
            if api == 'mse':
                passed &= all(r.get('passed', False) for r in value['rows'] if r.get('supported')
                              and not (consumer == 'steam-cef' and r['file'] == 'h264-mse.mp4'))
            elif api == 'webrtc' and known_rtc:
                pass  # per-family cases are checked above
            elif not (api == 'webrtc' and consumer == 'steam-cef'):
                passed &= value.get('passed', False)
    return bool(passed)


def known_failures_now_passing(data, consumer):
    known = KNOWN_FAILURES.get(consumer, {})
    cases = {'audio_webcodecs': data.get('audio_webcodecs', {}).get('decode_cases', []),
             'webrtc': data.get('webrtc', {}).get('cases', [])}
    return sorted(api + ':' + r['family'] for api, families in known.items()
                  for r in cases.get(api, []) if r['family'] in families and r.get('passed'))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--root', type=Path, default=Path(__file__).resolve().parent)
    parser.add_argument('--proton', type=Path, default=Path('/opt/limen/proton'))
    parser.add_argument('--steam', type=Path, default=Path.home() / '.local/share/Steam')
    parser.add_argument('--scout-libraries', type=Path,
                        help='qualification-only public Scout library snapshot; defaults to the installed Scout')
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--consumer', action='append', choices=CONSUMERS)
    parser.add_argument('--display', action='store_true')
    parser.add_argument('--steam-cdp-port', type=int, default=8080,
                        help='guest-loopback diagnostic port of the already-running owned Steam client')
    parser.add_argument('--progress-file', type=Path)
    args = parser.parse_args()
    args.root, args.proton, args.output = args.root.resolve(), args.proton.resolve(), args.output.resolve()
    args.output.mkdir(parents=True, exist_ok=True)
    if any(args.output.iterdir()):
        raise ValueError('media output must be empty; stale reports cannot qualify a new run')
    fixtures = args.root / 'fixtures'
    manifest = verify_fixtures(fixtures)
    env = dict(os.environ)
    if args.progress_file:
        env['LIMEN_MEDIA_PROGRESS_FILE'] = str(args.progress_file.resolve())
        os.environ['LIMEN_MEDIA_PROGRESS_FILE'] = env['LIMEN_MEDIA_PROGRESS_FILE']
    # The system probe must not inherit a game's Proton 1.22 search paths.
    for key in ('LD_LIBRARY_PATH', 'LD_PRELOAD', 'GST_PLUGIN_PATH', 'GST_PLUGIN_SYSTEM_PATH', 'GST_REGISTRY',
                'GST_PLUGIN_PATH_1_0', 'GST_PLUGIN_SYSTEM_PATH_1_0'):
        env.pop(key, None)
    rows = []
    if args.display:
        scheduling = desktop_scheduling(env)
        (args.output / 'desktop-audio-scheduling.json').write_text(json.dumps(scheduling, indent=2) + '\n')
        if not scheduling['passed']:
            raise RuntimeError('desktop audio lacks its PAM real-time limit or FIFO data thread')
    consumers = args.consumer or [c for c in CONSUMERS if args.display or c != 'steam-client']
    if 'steam-client' in consumers and not args.display:
        parser.error('steam-client requires --display and an already-running diagnostic client')
    for consumer in consumers:
        env['LIMEN_MEDIA_CONSUMER'] = consumer
        os.environ['LIMEN_MEDIA_CONSUMER'] = consumer
        progress('starting')
        directory = args.output / consumer
        directory.mkdir(exist_ok=True)
        if consumer == 'linux-ffmpeg':
            command = [sys.executable, str(args.root / 'media_native_probe.py'),
                       '--fixtures', str(fixtures), '--probes', str(args.root),
                       '--libraries', '/usr/lib/x86_64-linux-gnu', '--emulator', '/usr/bin/FEX',
                       '--output', str(directory / 'abi-61-x86_64'), '--major', '61']
            command.append('--display')
            result = run(command, env, directory / 'trace')
            rows.append(dict(consumer=consumer, passed=result == 0, exit=result,
                             scope='base FEX Linux RootFS; individual Steam containers require live inspection'))
            scout = args.scout_libraries or (args.steam / 'steamapps/common/SteamLinuxRuntime/steam-runtime/amd64/usr/lib/x86_64-linux-gnu')
            command = [sys.executable, str(args.root / 'media_native_probe.py'),
                       '--fixtures', str(fixtures), '--probes', str(args.root), '--libraries', str(scout),
                       '--emulator', '/usr/bin/FEX', '--major', '53', '--inventory-stub',
                       '--output', str(directory / 'scout-inventory')]
            inventory_exit = run(command, env, directory / 'scout-trace')
            inventory = directory / 'scout-inventory/results.json'
            entries = json.loads(inventory.read_text()) if inventory.exists() else []
            stub = len(entries) == len(FIXTURES) and all(r.get('stub') and r.get('avcodec_major') == 53
                and r.get('decoder_count') == 0 and r.get('demuxer_count') == 0 for r in entries)
            rows.append(dict(consumer='scout-libav-inventory', passed=stub and inventory_exit == 0, exit=inventory_exit,
                control='compatibility stub, zero registered decoders/demuxers; no decoded-format success claimed'))
        elif consumer == 'native-ffmpeg':
            for major in (58, 61, 62):
                command = [sys.executable, str(args.root / 'media_native_probe.py'),
                           '--fixtures', str(fixtures), '--probes', str(args.root),
                           '--libraries', str(args.steam / 'steamrtarm64'), '--steam-baseline',
                           '--output', str(directory / ('abi-' + str(major))), '--major', str(major)]
                command.append('--display')
                # The ABI-61 discovery control touches about 2 GiB before
                # returning. Keep the complete file sweep within an explicit
                # bound, without confusing slow setup with decoder failure.
                result = run(command, env, directory / ('trace-' + str(major)), timeout=600 if major == 61 else 300)
                rows.append(dict(consumer=consumer, major=major, passed=result == 0, exit=result,
                                 coverage='known Valve baseline; see individual unsupported formats'))
        elif consumer.endswith('gstreamer'):
            e = dict(env, GST_REGISTRY=str(directory / 'registry.bin'), GST_REGISTRY_FORK='no')
            if consumer == 'proton-gstreamer':
                lib = args.proton / 'files/lib/aarch64-linux-gnu'
                e.update(LD_LIBRARY_PATH=str(args.proton / 'files/lib/limen-media') + ':' + str(lib),
                         GST_PLUGIN_SYSTEM_PATH=str(lib / 'gstreamer-1.0'))
            command = [sys.executable, str(args.root / 'media_gstreamer_probe.py'), str(fixtures), str(directory)]
            command.append('--asf-malformed-index')
            if args.display:
                command.append('--display')
            result = run(command, e, directory)
            rows.append(dict(consumer=consumer, passed=result == 0, exit=result))
        elif consumer in ('mf', 'directshow', 'xaudio', 'xact'):
            with tempfile.TemporaryDirectory(prefix='media-prefix-', dir=args.output) as prefix:
                e = dict(env, STEAM_COMPAT_DATA_PATH=prefix, STEAM_COMPAT_CLIENT_INSTALL_PATH=str(args.steam),
                         SteamAppId='0', SteamGameId='0',
                         WINEDEBUG=os.environ.get('LIMEN_MEDIA_WINEDEBUG', '-all,+loaddll,+gstreamer,+dmo'))
                proton = [sys.executable, str(args.proton / 'proton')]
                result = run(proton + ['prepareprefix'], e, directory / 'prefix', timeout=180)
                if result:
                    rows.append(dict(consumer=consumer, passed=False, stage='prefix', exit=result))
                    continue
                try:
                    for arch in ('x86_64', 'i686'):
                        if consumer in ('xaudio', 'xact'):
                            for case in manifest['audio_apis']:
                                if case['api'] != consumer:
                                    continue
                                out = directory / (case['file'] + '-' + arch)
                                report = out / 'content.txt'
                                path = 'Z:' + str(fixtures / case['file']).replace('/', '\\')
                                argv = [str(args.root / ('audio-player-' + arch + '.exe')), consumer, path,
                                        'Z:' + str(report).replace('/', '\\')]
                                progress(case['file'], arch=arch, kind='audio')
                                result, audible = audible_run(proton + ['runinprefix', *argv], e, out, timeout=30)
                                passed = result == 0 and audible and report.is_file() and 'passed=1' in report.read_text()
                                rows.append(dict(consumer=consumer, arch=arch, file=case['file'], passed=passed, exit=result,
                                                 decoded_tone=audible))
                            continue
                        for case in manifest['cases']:
                            kinds = ('video', 'audio', 'av') if consumer == 'mf' else ('av',)
                            for kind in kinds:
                                if kind != 'av' and not case[kind]:
                                    continue
                                if consumer == 'mf' and kind == 'av' and not (case['audio'] and case['video']):
                                    continue
                                name = case['file'].replace('.', '-') + '-' + arch + '-' + kind
                                out = directory / name
                                report = out / 'content.txt'
                                exe = args.root / (('mf-av-player-' if consumer == 'mf' and kind == 'av' else
                                    'media-reader-' if consumer == 'mf' else 'directshow-player-') + arch + '.exe')
                                path = 'Z:' + str(fixtures / case['file']).replace('/', '\\')
                                argv = [str(exe), path, *([kind] if consumer == 'mf' and kind != 'av' else []),
                                        'Z:' + str(report).replace('/', '\\')]
                                if consumer == 'directshow':
                                    argv.append('video' if case['video'] else 'audio')
                                if consumer == 'mf' and args.display and kind != 'av':
                                    argv.append('--display')
                                progress(case['file'], arch=arch, kind=kind)
                                audible = None
                                if consumer == 'directshow' or kind == 'av' or (args.display and kind == 'audio'):
                                    result, audible = audible_run(proton + ['runinprefix', *argv], e, out, timeout=45)
                                else:
                                    result = run(proton + ['runinprefix', *argv], e, out, timeout=45)
                                passed = result == 0 and report.is_file() and audible is not False
                                if consumer == 'mf':
                                    text = report.read_text() if report.exists() else ''
                                    passed &= ('MF_AV_RESULT' in text and 'passed=1' in text) if kind == 'av' else windows_report_passed(text, kind)
                                rows.append(dict(consumer=consumer, arch=arch, file=case['file'], kind=kind,
                                                 passed=bool(passed), exit=result, decoded_tone=audible))
                                (args.output / 'results.json').write_text(json.dumps(rows, indent=2) + '\n')
                                if result == 'timeout':
                                    raise RuntimeError('stalled Windows decoder in disposable prefix')
                finally:
                    # Ask only this prefix's server to exit before removing it.
                    server_env = dict(e, WINEPREFIX=prefix + '/pfx')
                    run([str(args.proton / 'files/bin-arm64/wineserver'), '-k'], server_env, directory / 'server-stop', timeout=20)
                    run([str(args.proton / 'files/bin-arm64/wineserver'), '-w'], server_env, directory / 'server-wait', timeout=20)
        elif consumer == 'steam-client':
            command = [sys.executable, str(args.root / 'media_steam_client_probe.py'),
                       '--fixtures', str(fixtures), '--output', str(directory),
                       '--steam', str(args.steam), '--port', str(args.steam_cdp_port)]
            result, decoded_tone = audible_run(command, env, directory, timeout=360)
            passed = result == 0 and decoded_tone
            if passed:
                passed = browser_report_passed(json.loads((directory / 'results.json').read_text()), consumer)
            rows.append(dict(consumer=consumer, passed=bool(passed), exit=result, decoded_tone=decoded_tone))
        else:
            binary = ('/usr/local/bin/limen-browser' if consumer == 'chromium' else
                      str(args.steam / 'steamrtarm64/cefsimple') if consumer == 'steam-cef' else '/usr/lib/firefox-esr/firefox-esr')
            browser = 'cef' if consumer == 'steam-cef' else consumer
            browser_env = dict(env)
            if consumer == 'steam-cef':
                browser_env['LD_LIBRARY_PATH'] = str(args.steam / 'steamrtarm64')
            cmd = [sys.executable, str(args.root / 'media_browser_probe.py'), browser, str(fixtures),
                   str(directory), '--binary', binary]
            skip = KNOWN_FAILURES.get(consumer, {}).get('audio_webcodecs', set()) if consumer == 'chromium' else set()
            if skip:
                cmd += ['--skip', ','.join(sorted(skip))]
            if args.display:
                cmd.append('--display')
            result, decoded_tone = audible_run(cmd, browser_env, directory, timeout=300)
            # Retain the complete matrix; expected web formats are narrower than
            # file-player formats. Unsupported containers remain visible rows.
            passed = result == 0 and decoded_tone
            fixed = []
            if passed:
                data = json.loads((directory / 'results.json').read_text())
                passed = browser_report_passed(data, consumer)
                fixed = known_failures_now_passing(data, consumer)
            rows.append(dict(consumer=consumer, passed=bool(passed), exit=result, decoded_tone=decoded_tone,
                             known_failures=sorted(api + ':' + f for api, fs in KNOWN_FAILURES.get(consumer, {}).items() for f in fs),
                             known_failures_now_passing=fixed))
    (args.output / 'results.json').write_text(json.dumps(rows, indent=2) + '\n')
    print(json.dumps(dict(passed=all(r['passed'] for r in rows), checks=len(rows),
                         missing_fixtures=manifest['unavailable'],
                         live_only=['Steam store/broadcast', 'native game FFmpeg selection',
                                    'displayed A/V sync', 'guest desktop audio output'])))
    return int(any(not row['passed'] for row in rows))


if __name__ == '__main__':
    raise SystemExit(main())

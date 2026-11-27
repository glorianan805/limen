"""Catch truncated, replaced and stale media controls, without launching Wine."""
import json
import struct
from pathlib import Path
import tempfile
import os
import subprocess
import textwrap
import threading
from types import SimpleNamespace
from unittest.mock import Mock, patch
import unittest

from media_regression import (AUDIO_CODECS, AUDIO_ONLY, FIXTURES, browser_report_passed, known_failures_now_passing,
                              verify_fixtures, windows_report_passed)


class MediaRegressionTests(unittest.TestCase):
    def browser_data(self):
        return dict(userAgent='Linux aarch64; Valve Steam Client', rows=[dict(file=f, element='audio' if f in AUDIO_ONLY else 'video', passed=True) for f in FIXTURES],
                    webaudio=dict(supported=True, passed=True, rows=[dict(file=f, passed=True) for f in FIXTURES]),
                    audio_webcodecs=dict(supported=True, passed=True,
                        decode_cases=[dict(family=f, passed=True, samplesMatch=True) for f in AUDIO_CODECS], roundtrip=dict(passed=True)),
                    webrtc=dict(supported=True, passed=True, advertisedCommon=['video/VP8', 'video/VP9', 'video/AV1', 'video/H264'],
                        cases=[dict(family=f, passed=True, actualVideoCodec=f, actualAudioCodec='audio/opus',
                                    remote=dict(changed=True, nonzero=True)) for f in ('video/VP8', 'video/VP9', 'video/AV1', 'video/H264')]),
                    mse=dict(supported=True, rows=[dict(file=f, supported=True, passed=True) for f in
                        ('h264-mse.mp4', 'vp8-v-mse.webm', 'vp9-v-mse.webm', 'av1-v-mse.webm')]),
                    webcodecs=dict(supported=True, passed=True, decoded=5, changed=True, errors=[],
                        decode_cases=[dict(family=f, passed=True, supported=True) for f in ('h264', 'hevc', 'vp8', 'vp9', 'av1')]))

    def test_browser_cannot_lose_working_formats_or_apis_silently(self):
        data = self.browser_data()
        for browser in ('chromium', 'firefox', 'steam-cef', 'steam-client'):
            self.assertTrue(browser_report_passed(data, browser))
            self.assertFalse(browser_report_passed(dict(data, webrtc=dict(supported=False)), browser))
            self.assertFalse(browser_report_passed(dict(data, webrtc=dict(data['webrtc'],
                cases=data['webrtc']['cases'][:1])), browser))
            black = dict(data['webrtc'], cases=[dict(r, remote=dict(changed=False, nonzero=False)) for r in data['webrtc']['cases']])
            self.assertFalse(browser_report_passed(dict(data, webrtc=black), browser))
            wrong_codec = dict(data['webrtc'], cases=[dict(r, actualVideoCodec='video/VP8') for r in data['webrtc']['cases']])
            self.assertFalse(browser_report_passed(dict(data, webrtc=wrong_codec), browser))
            self.assertFalse(browser_report_passed(dict(data, webcodecs=dict(supported=False)), browser))
            self.assertFalse(browser_report_passed(dict(data, webcodecs=dict(data['webcodecs'],
                decode_cases=data['webcodecs']['decode_cases'][:-1])), browser))
            self.assertFalse(browser_report_passed(dict(data, webcodecs=dict(data['webcodecs'], decoded=0)), browser))
            self.assertFalse(browser_report_passed(dict(data, mse=dict(data['mse'], rows=data['mse']['rows'][1:])), browser))
            self.assertFalse(browser_report_passed(dict(data, audio_webcodecs=dict(supported=False)), browser))
            lost = dict(data['audio_webcodecs'], decode_cases=[dict(family=f, passed=f!='aac') for f in AUDIO_CODECS])
            self.assertFalse(browser_report_passed(dict(data, audio_webcodecs=lost), browser))
            self.assertFalse(browser_report_passed(dict(data, webaudio=dict(supported=True, passed=True,
                rows=[dict(file=f, passed=f!='opus.ogg') for f in FIXTURES])), browser))
        without_mkv = dict(data, rows=[r for r in data['rows'] if r['file'] != 'h264.mkv'])
        self.assertFalse(browser_report_passed(without_mkv, 'chromium'))
        without_hevc = dict(data, rows=[r for r in data['rows'] if r['file'] != 'hevc.mp4'])
        self.assertFalse(browser_report_passed(without_hevc, 'firefox'))
        cef_h264_missing = dict(data, webrtc=dict(data['webrtc'], passed=False,
            cases=[dict(r, passed=r['family'] != 'video/H264') for r in data['webrtc']['cases']]))
        self.assertTrue(browser_report_passed(cef_h264_missing, 'steam-cef'))
        # Stock Firefox has no OpenH264 offline; a known, still-visible failure.
        self.assertTrue(browser_report_passed(cef_h264_missing, 'firefox'))
        vp9_missing = dict(data, webrtc=dict(data['webrtc'], passed=False,
            cases=[dict(r, passed=r['family'] != 'video/VP9') for r in data['webrtc']['cases']]))
        self.assertFalse(browser_report_passed(vp9_missing, 'firefox'))
        self.assertFalse(browser_report_passed(cef_h264_missing, 'chromium'))
        self.assertFalse(browser_report_passed(cef_h264_missing, 'steam-client'))
        self.assertFalse(browser_report_passed(dict(data, userAgent='ordinary Chromium'), 'steam-client'))
        hevc_failed = dict(data, webcodecs=dict(data['webcodecs'], decode_cases=[
            dict(r, passed=r['family'] != 'hevc') for r in data['webcodecs']['decode_cases']]))
        self.assertTrue(browser_report_passed(hevc_failed, 'steam-client'))
        self.assertFalse(browser_report_passed(hevc_failed, 'firefox'))
        h264_failed = dict(hevc_failed, webcodecs=dict(hevc_failed['webcodecs'], decode_cases=[
            dict(r, passed=r['family'] not in ('hevc', 'h264')) for r in data['webcodecs']['decode_cases']]))
        self.assertFalse(browser_report_passed(h264_failed, 'steam-client'))
        self.assertTrue(browser_report_passed(h264_failed, 'steam-cef'))
        false_pcm = dict(data['audio_webcodecs'], decode_cases=[dict(family=f, passed=f!='pcm-s16') for f in AUDIO_CODECS])
        self.assertFalse(browser_report_passed(dict(data, audio_webcodecs=false_pcm), 'chromium'))
        bad_samples = dict(data['audio_webcodecs'], decode_cases=[dict(family=f, passed=True,
            samplesMatch=f!='pcm-s32') for f in AUDIO_CODECS])
        self.assertFalse(browser_report_passed(dict(data, audio_webcodecs=bad_samples), 'chromium'))
        empty_priming = dict(data['audio_webcodecs'], decode_cases=[dict(family=f, passed=True,
            zeroFrameOutputs=int(f=='vorbis')) for f in AUDIO_CODECS])
        self.assertFalse(browser_report_passed(dict(data, audio_webcodecs=empty_priming), 'chromium'))

    def test_known_stock_browser_failures_stay_visible_without_hiding_others(self):
        base = self.browser_data()
        firefox_known = {'vorbis', 'pcm-u8', 'pcm-s16', 'pcm-s24', 'pcm-s32'}
        stock_firefox = dict(base, audio_webcodecs=dict(base['audio_webcodecs'], passed=False,
            decode_cases=[dict(family=f, supported=True, samplesMatch=True, passed=f not in firefox_known) for f in AUDIO_CODECS]))
        self.assertTrue(browser_report_passed(stock_firefox, 'firefox'))
        self.assertFalse(browser_report_passed(stock_firefox, 'chromium'))
        self.assertEqual(known_failures_now_passing(stock_firefox, 'firefox'), ['webrtc:video/H264'])
        f32_lost = dict(stock_firefox, audio_webcodecs=dict(stock_firefox['audio_webcodecs'],
            decode_cases=[dict(r, passed=r['passed'] and r['family'] != 'pcm-f32')
                          for r in stock_firefox['audio_webcodecs']['decode_cases']]))
        self.assertFalse(browser_report_passed(f32_lost, 'firefox'))
        skipped = dict(base, audio_webcodecs=dict(base['audio_webcodecs'], passed=True,
            decode_cases=[dict(family=f, supported=True, samplesMatch=True, passed=f != 'pcm-s24', skipped='known crash' if f == 'pcm-s24' else None)
                          for f in AUDIO_CODECS]))
        self.assertTrue(browser_report_passed(skipped, 'chromium'))
        self.assertEqual(known_failures_now_passing(skipped, 'chromium'), [])
        self.assertEqual(known_failures_now_passing(base, 'chromium'), ['audio_webcodecs:pcm-s24'])

    def report(self, **changes):
        fields = dict(size=178164, first=0, last=20192517, duration=7482,
                      changed=1, nonzero=1, eos=1)
        fields.update(changes)
        return ('MEDIA_SIZE width=128 height=96\n'
                'MEDIA_CONTENT bytes={size} first={first} last={last} duration={duration} '
                'changed={changed} nonzero={nonzero} eos={eos}\n'
                'MEDIA_RESULT kind=audio hr=00000000 samples=102\n').format(**fields)

    def test_original_full_duration_audio_passes(self):
        self.assertTrue(windows_report_passed(self.report(), 'audio'))

    def test_decoder_success_with_half_the_audio_fails(self):
        self.assertFalse(windows_report_passed(self.report(first=9935000), 'audio'))

    def test_silence_and_missing_eos_fail(self):
        for change in ({'nonzero': 0}, {'eos': 0}, {'size': 0}):
            with self.subTest(change=change):
                self.assertFalse(windows_report_passed(self.report(**change), 'audio'))

    def test_unchanged_or_placeholder_video_fails(self):
        good = self.report().replace('kind=audio', 'kind=video')
        self.assertTrue(windows_report_passed(good, 'video'))
        self.assertFalse(windows_report_passed(good.replace('changed=1', 'changed=0'), 'video'))
        self.assertFalse(windows_report_passed(good.replace('width=128 height=96', 'width=320 height=240'), 'video'))

    def test_frozen_fixture_set_is_complete_and_hashes_match(self):
        fixtures = Path(__file__).parent / 'fixtures/media'
        manifest = verify_fixtures(fixtures)
        self.assertEqual(len(manifest['cases']), 23)
        self.assertEqual(len(manifest['audio_apis']), 7)
        self.assertEqual(manifest['unavailable'], [])
        self.assertEqual({r['video'] for r in manifest['cases'] if r['file'] in ('wmv3.asf', 'vc1.asf')},
                         {'wmv3', 'vc1'})
        self.assertIn('no inter prediction', manifest['vc1_generation']['scope'])

    def test_xwma_has_implicit_codec_flags_and_bank_has_same_validated_packets(self):
        from media_audio_fixtures import chunks
        fixtures = Path(__file__).parent / 'fixtures/media'
        manifest = json.loads((fixtures / 'manifest.json').read_text())
        riff = chunks((fixtures / 'xwma.wav').read_bytes())
        self.assertEqual(len(riff[b'fmt ']), 18)
        self.assertEqual(struct.unpack_from('<H', riff[b'fmt '], 16)[0], 0)
        bank = (fixtures / 'wma.xwb').read_bytes()
        offset, size = struct.unpack_from('<II', bank, 44)
        self.assertEqual(bank[offset:offset + size], riff[b'data'])
        seek_offset, seek_size = struct.unpack_from('<II', bank, 28)
        self.assertEqual(bank[seek_offset + 8:seek_offset + seek_size], riff[b'dpds'])
        self.assertTrue(manifest['audio_generation']['xwma_pcm_equals_asf'])

    def test_dropped_or_renamed_format_cannot_shrink_the_gate(self):
        manifest = json.loads((Path(__file__).parent / 'fixtures/media/manifest.json').read_text())
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            manifest['cases'][0]['file'] = 'not-h264.mp4'
            (root / 'manifest.json').write_text(json.dumps(manifest))
            with self.assertRaisesRegex(ValueError, 'complete 23-file'):
                verify_fixtures(root)

    def test_dropped_audio_api_case_cannot_shrink_the_gate(self):
        manifest = json.loads((Path(__file__).parent / 'fixtures/media/manifest.json').read_text())
        manifest['audio_apis'].pop()
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / 'manifest.json').write_text(json.dumps(manifest))
            with self.assertRaisesRegex(ValueError, 'complete XAudio'):
                verify_fixtures(root)


class PrefixMediaMigrationTests(unittest.TestCase):
    def test_partial_registration_does_not_advance_and_retries_both_bitnesses(self):
        root = Path(__file__).resolve().parents[2]
        lines = (root / 'patches/proton/0018-refresh-media-registration.patch').read_text().splitlines()
        start = lines.index('+    def update_media_registration(self):')
        body = []
        for line in lines[start:]:
            if not line.startswith('+'):
                break
            body.append(line[1:])
        with tempfile.TemporaryDirectory() as directory:
            runtime = Path(directory) / 'runtime'
            prefix = Path(directory) / 'prefix'
            runtime.mkdir()
            prefix.mkdir()
            version = 'a' * 64
            (runtime / 'limen-media.version').write_text(version + '\n')
            marker = prefix / 'limen-media.version'
            marker.write_text('b' * 64 + '\n')
            # A registry written before this media build hides its decoders.
            registry = prefix / 'gstreamer-1.0'
            registry.mkdir()
            (registry / 'registry.aarch64.bin').write_bytes(b'avdec_valve_h264')
            (registry / 'unrelated.txt').write_text('kept')
            # Registration, server wait, registration, then a reset client.
            invoke = Mock(side_effect=[None, None, subprocess.CalledProcessError(1, ['unstarted-test'])])
            logged = []
            namespace = dict(os=os, subprocess=subprocess, log=logged.append,
                g_proton=SimpleNamespace(path=lambda name: runtime / name, wine_bin='/unstarted/wine',
                                         wineserver_bin='/unstarted/wineserver'),
                g_compatdata=SimpleNamespace(path=lambda name: str(prefix / name), prefix_lock=threading.Lock()))
            exec(textwrap.dedent('\n'.join(body)), namespace)
            refresh = namespace['update_media_registration']
            session = SimpleNamespace(env={}, log_file=None)
            with patch.object(subprocess, 'run', invoke):
                refresh(session)  # a failed refresh never stops the game
            self.assertEqual(marker.read_text().strip(), 'b' * 64)
            self.assertEqual(len(logged), 1)
            invoke.reset_mock(side_effect=True)
            with patch.object(subprocess, 'run', invoke):
                refresh(session)
            self.assertEqual(marker.read_text().strip(), version)
            self.assertFalse((registry / 'registry.aarch64.bin').exists())
            self.assertEqual((registry / 'unrelated.txt').read_text(), 'kept')
            self.assertEqual(invoke.call_count, 8)
            commands = [call.args[0] for call in invoke.call_args_list]
            # Every helper is followed by waiting for wineserver to exit.
            self.assertEqual([c[0] for c in commands[1::2]], ['/unstarted/wineserver'] * 4)
            paths = [c[1] for c in commands[0::2]]
            self.assertEqual(sum('system32' in path for path in paths), 2)
            self.assertEqual(sum('syswow64' in path for path in paths), 2)
            invoke.reset_mock()
            with patch.object(subprocess, 'run', invoke):
                refresh(session)
            invoke.assert_not_called()


if __name__ == '__main__':
    unittest.main()

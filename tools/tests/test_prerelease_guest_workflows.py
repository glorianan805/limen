"""Prevent a previous API's Heaven window from qualifying the next arm."""
import sys
from pathlib import Path
import unittest
from unittest.mock import Mock, patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from prerelease_guest_workflows import game_windows, video_played, requested_page_ready, quit_browser, firefox_environment


class GameWindowTests(unittest.TestCase):
    def test_crash_reporting_unsets_even_a_zero_disable_flag(self):
        with patch.dict('os.environ', {'MOZ_CRASHREPORTER_DISABLE': '0',
                                      'MESA_LOG_FILE': '/do/not/touch/user.log', 'MESA_LOG_FILE_AUTO': '1'}):
            env = firefox_environment(Path('/tmp/owned-test'))
        self.assertNotIn('MOZ_CRASHREPORTER_DISABLE', env)
        self.assertEqual(env['MOZ_CRASHREPORTER'], '1')
        self.assertEqual(env['MOZ_CRASHREPORTER_NO_REPORT'], '1')
        self.assertNotIn('MESA_LOG_FILE', env)
        self.assertNotIn('MESA_LOG_FILE_AUTO', env)

    def test_quit_eof_needs_normal_process_exit(self):
        browser, child = Mock(), Mock()
        browser.command.side_effect = EOFError('closed during quit')
        child.wait.return_value = 0
        quit_browser(browser, child)
        child.wait.return_value = -11
        with self.assertRaisesRegex(RuntimeError, 'Firefox exit: -11'):
            quit_browser(browser, child)

    def test_async_navigation_cannot_count_the_previous_site(self):
        self.assertFalse(requested_page_ready('https://www.softonic.com/', None))
        state = {'url': 'https://www.youtube.com/watch?v=example', 'text': 1000}
        self.assertFalse(requested_page_ready('https://www.softonic.com/', state))
        state['url'] = 'https://www.softonic.com/'
        self.assertTrue(requested_page_ready('https://www.softonic.com/', state))
        state['url'] = 'https://en.softonic.com/'
        self.assertTrue(requested_page_ready('https://www.softonic.com/', state))
        state['url'] = 'https://evilsoftonic.com/'
        self.assertFalse(requested_page_ready('https://www.softonic.com/', state))
        state['url'] = 'https://www.softonic.com/'
        state['text'] = 0
        self.assertFalse(requested_page_ready('https://www.softonic.com/', state))

    def test_video_requires_decoded_and_advancing_playback(self):
        sample = dict(paused=False, width=640, ready=4, error=None, frames=0)
        self.assertTrue(video_played([dict(sample, time=i * 6, frames=i * 10) for i in range(6)]))
        self.assertFalse(video_played([dict(sample, time=i * 6) for i in range(6)]))
        self.assertFalse(video_played([dict(sample, time=0) for _ in range(30)]))
        self.assertFalse(video_played([dict(sample, width=0, time=i * 6) for i in range(6)]))
        self.assertFalse(video_played([dict(sample, paused=True, time=i * 6) for i in range(6)]))
        self.assertFalse(video_played([None] * 30))
        self.assertFalse(video_played([dict(sample, time=i * 6) for i in range(6)] + [None]))
        self.assertFalse(video_played([dict(sample, ad_showing=True, time=i * 6) for i in range(6)]))

    def test_each_api_requires_its_own_window(self):
        windows = ('0x001 0 645 limen Unigine Heaven Benchmark 4.0 Basic (Direct3D11)\n'
                   '0x002 0 812 limen Unigine Heaven Benchmark 4.0 Basic (Direct3D9)\n'
                   '0x003 0 999 limen Unigine Heaven Benchmark 4.0 Basic (OpenGL)\n')
        self.assertEqual(game_windows('d3d11', windows), ['0x001'])
        self.assertEqual(game_windows('d3d9', windows), ['0x002'])
        self.assertEqual(game_windows('opengl', windows), ['0x003'])
        self.assertEqual(game_windows('d3d9', windows.splitlines()[0]), [])


if __name__ == '__main__':
    unittest.main()

"""Steam desktop recovery: real candidate selection and narrow file edits."""
try:
    from tools.guest_test_env import protect_guest_tests
except ModuleNotFoundError:
    from guest_test_env import protect_guest_tests

protect_guest_tests()

from pathlib import Path
import runpy
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
HELPER = runpy.run_path(str(ROOT / 'guest/runtime/limen-steam-icons'))


class SteamDesktopIcons(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.home = Path(self.temp.name)
        self.desktop = self.home / 'Custom Desktop'
        self.desktop.mkdir()
        self.app = self.home / '.local/share/Steam/appcache/librarycache/7710'
        self.app.mkdir(parents=True)
        self.steam = self.home / 'steam.svg'
        self.steam.write_bytes(b'steam picture')
        self.shortcut = self.desktop / 'Bioshock Demo.desktop'
        self.original = ('[Desktop Entry]\nType=Application\nName=Bioshock Demo\n'
                         'Exec=steam steam://rungameid/7710\nIcon=steam\n'
                         '[Desktop Action Other]\nIcon=other\nExec=other\n')
        self.shortcut.write_text(self.original)
        self.shortcut.chmod(0o700)
        self.converted = []

    def convert(self, source, target):
        self.converted.append(source)
        if source.read_bytes() == b'bad':
            raise ValueError('invalid picture')
        target.write_bytes(source.read_bytes())

    def lookup(self, name):
        if name == 'steam':
            return str(self.steam)
        return name if Path(name).is_absolute() and Path(name).is_file() else None

    def refresh(self):
        HELPER['refresh'](self.home, self.desktop, self.home / 'build',
                          self.lookup, self.convert)
        return Path(HELPER['desktop_fields'](self.shortcut.read_text())['Icon'])

    def test_demo_uses_library_picture_preserving_every_other_field_and_mode(self):
        (self.app / 'library_600x900.jpg').write_bytes(b'bioshock art')
        target = self.refresh()
        self.assertEqual(target.read_bytes(), b'bioshock art')
        self.assertEqual(self.shortcut.read_text(),
                         self.original.replace('Icon=steam\n', f'Icon={target}\n'))
        self.assertEqual(self.shortcut.stat().st_mode & 0o777, 0o700)
        self.refresh()
        self.assertEqual(len(self.converted), 1)

    def test_missing_icon_uses_steam_then_upgrades_when_art_arrives(self):
        self.shortcut.write_text(self.original.replace('Icon=steam\n', 'Icon=steam_icon_7710\n'))
        target = self.refresh()
        self.assertEqual(target.read_bytes(), b'steam picture')
        (self.app / 'header.jpg').write_bytes(b'later art')
        updated = self.refresh()
        self.assertNotEqual(updated, target)
        self.assertFalse(target.exists())
        self.assertEqual(updated.read_bytes(), b'later art')

    def test_square_icon_then_logo_then_library_art_with_corrupt_candidate(self):
        (self.app / ('a' * 40 + '.jpg')).write_bytes(b'bad')
        (self.app / 'logo.png').write_bytes(b'logo')
        (self.app / 'library_600x900.jpg').write_bytes(b'portrait')
        self.assertEqual(self.refresh().read_bytes(), b'logo')

    def test_hash_named_logo_directory(self):
        (self.app / 'logo').mkdir()
        (self.app / 'logo' / ('c' * 40 + '.png')).write_bytes(b'cached logo')
        self.assertEqual(self.refresh().read_bytes(), b'cached logo')

    def test_custom_icon_and_unrelated_desktop_and_symlink_are_untouched(self):
        custom = self.home / 'custom.png'
        custom.write_bytes(b'personal icon')
        self.shortcut.write_text(self.original.replace('Icon=steam\n', f'Icon={custom}\n'))
        other = self.desktop / 'diagnostic.desktop'
        other.write_text('[Desktop Entry]\nType=Application\nExec=/bin/sh capture.sh\nIcon=steam\n')
        link = self.desktop / 'link.desktop'
        link.symlink_to(self.shortcut)
        before = {p: p.read_bytes() for p in (self.shortcut, other, link)}
        self.refresh()
        self.assertEqual(before, {p: p.read_bytes() for p in before})
        self.assertEqual(self.converted, [])

    def test_all_shortcuts_missing_icon_field_and_legacy_cache(self):
        self.shortcut.write_text(self.original.replace('Icon=steam\n', ''))
        second = self.desktop / 'second.desktop'
        second.write_text(self.original.replace('7710', '480'))
        legacy = self.app.parent / '480_header.jpg'
        legacy.write_bytes(b'legacy art')
        self.refresh()
        self.assertIn('Icon=', self.shortcut.read_text())
        target = Path(HELPER['desktop_fields'](second.read_text())['Icon'])
        self.assertEqual(target.read_bytes(), b'legacy art')

    def test_existing_theme_migration_only_changes_old_default(self):
        config = self.home / 'settings.conf'
        config.write_text('[System]\nFallbackIconThemeName=Adwaita\n[Desktop]\nSize=48\n')
        HELPER['migrate_theme'](config)
        self.assertEqual(config.read_text(),
                         '[System]\nFallbackIconThemeName=Papirus\n[Desktop]\nSize=48\n')
        config.write_text('[System]\nFallbackIconThemeName=MyTheme\n')
        HELPER['migrate_theme'](config)
        self.assertIn('MyTheme', config.read_text())

    def test_builder_and_both_sessions_ship_the_helper(self):
        builder = (ROOT / 'scripts/build-runtime-guest').read_text()
        self.assertIn('"$stage/usr/local/bin/limen-steam-icons"', builder)
        self.assertIn('/usr/local/bin/limen-steam-icons \\', builder)
        for name in ('limen-desktop-session', 'labwc-autostart'):
            self.assertIn('/usr/local/bin/limen-steam-icons --watch',
                          (ROOT / 'guest/runtime' / name).read_text())
        self.assertIn('FallbackIconThemeName=Papirus',
                      (ROOT / 'guest/runtime/pcmanfm-qt-settings.conf').read_text())

    def test_desktop_shortcuts_open_without_the_execute_question_once(self):
        import subprocess, tempfile
        self.assertIn('QuickExec=true',
                      (ROOT / 'guest/runtime/pcmanfm-qt-settings.conf').read_text())
        autostart = (ROOT / 'guest/runtime/labwc-autostart').read_text()
        start = autostart.index('    quick_exec_marker=')
        block = autostart[start:autostart.index('    fi\n', start) + len('    fi\n')]
        with tempfile.TemporaryDirectory() as home:
            settings = Path(home) / 'pcmanfm-qt/limen/settings.conf'
            settings.parent.mkdir(parents=True)
            settings.write_text('[Behavior]\nQuickExec=false\n')
            run = lambda: subprocess.run(
                ['/bin/sh', '-ec', f'desktop_settings="{settings}"\n{block}'],
                env={'XDG_CONFIG_HOME': home, 'PATH': '/usr/bin:/bin'}, check=True)
            run()
            self.assertIn('QuickExec=true', settings.read_text())
            # A player who turns the question back on keeps it.
            settings.write_text('[Behavior]\nQuickExec=false\n')
            run()
            self.assertIn('QuickExec=false', settings.read_text())


if __name__ == '__main__':
    unittest.main()

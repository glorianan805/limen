"""A copied session marker must never mask a failed clone filesystem check."""
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

from shader_prepare import check_clone_disk


class ShaderPrepareTests(unittest.TestCase):
    def test_only_verified_offline_clone_loses_its_copied_marker(self):
        with tempfile.TemporaryDirectory() as temporary:
            root=Path(temporary);state=root/'clone';machine=state/'machines/default'
            machine.mkdir(parents=True);marker=machine/'runtime.ext4.limen-unclean'
            source=root/'source-marker';source.write_text('source stays unchanged')
            marker.write_text(source.read_text())
            with patch('shader_prepare.vms',return_value=''), patch('shader_prepare.subprocess.run',side_effect=subprocess.CalledProcessError(4,['fsck'])):
                with self.assertRaises(subprocess.CalledProcessError):check_clone_disk(state,root/'app',root/'before.log')
            self.assertTrue(marker.exists())
            with patch('shader_prepare.vms',return_value='owned or unowned VM'), patch('shader_prepare.subprocess.run') as run:
                with self.assertRaises(ValueError):check_clone_disk(state,root/'app',root/'before.log')
                run.assert_not_called()
            self.assertTrue(marker.exists())
            with patch('shader_prepare.vms',return_value=''), patch('shader_prepare.subprocess.run') as run:
                check_clone_disk(state,root/'app',root/'before.log')
                self.assertEqual(run.call_args.args[0][1],'-fn')
                self.assertTrue(run.call_args.kwargs['check'])
            self.assertFalse(marker.exists())
            self.assertEqual(source.read_text(),'source stays unchanged')
            self.assertTrue((root/'clone-adjustments.json').is_file())

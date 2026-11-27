import json
from pathlib import Path
import struct
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from ordered_pipeline_replay import prepare


class OrderedReplayTests(unittest.TestCase):
    def recording(self, directory):
        app = dict(applicationName='game.exe', engineName='DXVK',
                   applicationVersion=1, engineVersion=2, apiVersion=4206592)
        data = b'\x81FOSSILIZEDB' + bytes(4)
        for tag, key, doc in [(0, 1, dict(applicationInfo=app)), (7, 9, {}), (6, 2, {})]:
            payload = json.dumps(doc).encode()
            data += f'{tag:024x}{key:016x}'.encode() + struct.pack('<IIII', len(payload), 1, 0, len(payload)) + payload
        database = directory / 'recording.foz'
        database.write_bytes(data)
        profile = dict(origin='limen-vkCreateDevice-capture-v1', complete=True,
                       vkCreateDevice_result=0, process=dict(pid=42),
                       application=dict(name='game.exe', engine='DXVK', version=1,
                                        engine_version=2, api_version=4206592))
        profile_bytes = json.dumps(profile).encode()
        (directory / 'profile.json').write_bytes(profile_bytes)
        receipt = dict(origin='limen-fossilize-device-capture-v1',
                       association='successful-vkCreateDevice', closed=True, pid=42,
                       device_token='device-42-1', database_bytes=len(data),
                       database_entries=3, profile_bytes=len(profile_bytes))
        (directory / 'complete.json').write_text(json.dumps(receipt))
        return database, receipt

    def test_first_seen_order_is_not_hash_order_and_profile_is_bound(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            database, _ = self.recording(root)
            result = prepare(database, root / 'order', root)
            self.assertEqual((root / 'order/order.tsv').read_text(),
                             '7\t0000000000000009\n6\t0000000000000002\n')
            self.assertFalse(result['full_call_order'])
            self.assertEqual(result['captured_device']['device_token'], 'device-42-1')

    def test_unclosed_or_wrong_process_profile_is_rejected(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            database, receipt = self.recording(root)
            for key, value in [('closed', False), ('pid', 43)]:
                bad = dict(receipt, **{key: value})
                (root / 'complete.json').write_text(json.dumps(bad))
                with self.assertRaises(ValueError):
                    prepare(database, root / 'order', root)
                self.assertFalse((root / 'order').exists())


if __name__ == '__main__':
    unittest.main()

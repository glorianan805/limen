"""Keep distinct prefix overlay flags and grouped rejected forms in the sweep."""
from pathlib import Path
import unittest
from fex_decoder_inventory import entries


class DecoderInventoryTests(unittest.TestCase):
    def test_prefix_bypass_flags_are_distinct(self):
        rows = list(entries(Path('fixture.cpp'), '''
constexpr U8U8InfoStruct Table[] = {
{0x10, 1, X86InstInfo{"A", TYPE_INST, FLAGS_NO_OVERLAY66, 0}},
{0x11, 1, X86InstInfo{"B", TYPE_INST, FLAGS_NO_OVERLAY, 0}},
{OPD(TYPE_GROUP_6, PF_NONE, 0), 1, X86InstInfo{"SLDT", TYPE_UNDEC, FLAGS_NONE, 0}},
};
'''))
        self.assertFalse(rows[0]['no_overlay'])
        self.assertTrue(rows[0]['no_overlay66'])
        self.assertTrue(rows[1]['no_overlay'])
        self.assertFalse(rows[1]['no_overlay66'])
        self.assertEqual(rows[2]['opcode_expression'], 'OPD(TYPE_GROUP_6, PF_NONE, 0)')


if __name__ == '__main__':
    unittest.main()

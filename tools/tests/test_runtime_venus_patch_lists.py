"""The runtime builder repeats the guest Venus patch set in two places.

`scripts/build-venus-guest` applies the patches; `scripts/build-runtime-guest`
checks a reused Venus build against its own list and writes another list into
the seed's provenance manifest, which the package step compares with the
builder. A patch added to the builder but not to both runtime lists fails the
package step after a full runtime build (R26, 2026-11-17: 0035).
"""
from pathlib import Path
import re
import unittest

ROOT = Path(__file__).resolve().parents[2]


def builder_venus_patches() -> set[str]:
    text = (ROOT / 'scripts/build-venus-guest').read_text()
    return {Path(name).name for name in re.findall(r'patches/mesa/[\w.-]+\.patch', text)}


def runtime_text() -> str:
    return (ROOT / 'scripts/build-runtime-guest').read_text().replace('\\\n', ' ')


class RuntimeVenusPatchLists(unittest.TestCase):
    # Mutually exclusive by Mesa pin; the builder carries both.
    PIN_SPECIFIC = {'0010-upstream-venus-tls-unload.patch'}

    def test_manifest_lists_every_venus_patch(self):
        recorded = set()
        for args in re.findall(r'write_component_patches venus\s+([^\n]+)', runtime_text()):
            recorded |= {Path(p).name for p in re.findall(r'patches/mesa/[\w.-]+\.patch', args)}
        missing = builder_venus_patches() - recorded
        self.assertFalse(missing, f'add to write_component_patches venus: {sorted(missing)}')

    def test_reuse_check_lists_every_venus_patch(self):
        text = runtime_text()
        reused = set()
        for value in re.findall(r'venus_reuse_patches=["\']([^"\']+)["\']', text):
            reused |= {name for name in value.split() if name.endswith('.patch')}
        missing = builder_venus_patches() - reused - self.PIN_SPECIFIC
        self.assertFalse(missing, f'add to venus_reuse_patches: {sorted(missing)}')


if __name__ == '__main__':
    unittest.main()

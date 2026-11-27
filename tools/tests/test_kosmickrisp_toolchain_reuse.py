"""Reject toolchain receipts after their linked Python/LLVM tools change."""
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]


class ToolchainReuse(unittest.TestCase):
    def test_reuse_checks_running_tools_and_receipt_versions(self):
        source = (ROOT / 'scripts/build-kosmickrisp-host').read_text()
        start = source.index('    1)\n        test -f "$toolchain_dir/build.lock"')
        body = source[start + len('    1)\n'):source.index('        ;;', start)]
        for actual_python, actual_llvm, receipt_python, receipt_llvm, expected in (
                ('3.14.9', '23.1.4', '3.14.9', '23.1.4', 0),
                ('3.14.10', '23.1.4', '3.14.9', '23.1.4', 1),
                ('3.14.9', '23.1.5', '3.14.9', '23.1.4', 1),
                ('3.14.9', '23.1.4', '3.14.7', '23.1.4', 1),
                ('3.14.9', '23.1.4', '3.14.9', '23.1.1', 1)):
            with self.subTest(python=actual_python, llvm=actual_llvm,
                              receipt=(receipt_python, receipt_llvm)):
                with tempfile.TemporaryDirectory() as directory:
                    root = Path(directory)
                    python = root / 'tools/python/bin/python3'
                    llvm = root / 'llvm/bin/llvm-config'
                    for binary, version in ((python, 'Python ' + actual_python), (llvm, actual_llvm)):
                        binary.parent.mkdir(parents=True)
                        binary.write_text('#!/bin/sh\nprintf "%s\\n" "' + version + '"\n')
                        binary.chmod(0o755)
                    import hashlib
                    digest = hashlib.sha256((ROOT / 'tools/requirements-kosmickrisp-host.txt').read_bytes()).hexdigest()
                    receipt = (f'requirements_sha256={digest}\n'
                        'spirv_llvm_translator_revision=c808623558686b7b285cabfa71542a93a5390f55\n'
                        f'python=Python {receipt_python}\nllvm={receipt_llvm}\n')
                    record = root / 'tools/build.lock'
                    record.write_text(receipt)
                    env = dict(os.environ, project_dir=str(ROOT), toolchain_dir=str(root / 'tools'),
                               llvm_prefix=str(root / 'llvm'))
                    result = subprocess.run(['sh', '-eu', '-c', body], env=env,
                                            capture_output=True, text=True)
                    self.assertEqual(result.returncode, expected, result.stderr)
                    self.assertEqual(record.read_text(), receipt)


if __name__ == '__main__':
    unittest.main()

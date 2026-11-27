#!/usr/bin/env python3
"""Read FEX tables without changing FEX code or generating an implementation.

This is a source inventory, not an x86 validity oracle. Prefix combinations
reserved by Intel still need Intel/AMD hardware controls. In particular the
frontend bypasses overlay tables for FLAGS_NO_OVERLAY; counting those entries
as decoder rejections would be wrong.
"""
import argparse
import hashlib
import json
from pathlib import Path
import re
import subprocess


ENTRY = re.compile(r'^\s*\{(.+?),\s*(\d+),\s*X86InstInfo\{"([^"]*)",\s*(TYPE_\w+),\s*(.*)')
TABLE = re.compile(r'constexpr\s+\w+InfoStruct\s+(\w+)\[\]\s*=')


def entries(path, text=None):
    table = None
    for number, line in enumerate((text if text is not None else path.read_text()).splitlines(), 1):
        match = TABLE.search(line)
        if match:
            table = match[1]
        match = ENTRY.search(line)
        if match:
            start, count, name, kind, flags = match.groups()
            yield dict(table=table, opcode=int(start, 16) if re.fullmatch(r'0x[0-9a-fA-F]+', start) else None,
                       opcode_expression=start, count=int(count),
                       mnemonic=name, kind=kind, no_overlay=bool(re.search(r'\bFLAGS_NO_OVERLAY\b', flags)),
                       no_overlay66=bool(re.search(r'\bFLAGS_NO_OVERLAY66\b', flags)), line=number)


def inventory(source, revision='HEAD'):
    revision = subprocess.check_output(['git', '-C', str(source), 'rev-parse', revision], text=True).strip()
    def tracked(relative):
        return subprocess.check_output(['git', '-C', str(source), 'show', revision + ':' + relative], text=True)
    root = source / 'FEXCore/Source/Interface/Core/X86Tables'
    files, rejected = {}, []
    for path in sorted(root.glob('*.cpp')):
        text = tracked(str(path.relative_to(source)))
        files[path.name] = hashlib.sha256(text.encode()).hexdigest()
        for row in entries(path, text):
            if row['kind'] in ('TYPE_INVALID', 'TYPE_UNDEC'):
                rejected.append(dict(file=path.name, **row))
    secondary = list(entries(root / 'SecondaryTables.cpp', tracked('FEXCore/Source/Interface/Core/X86Tables/SecondaryTables.cpp')))
    tables = {}
    for row in secondary:
        table = tables.setdefault(row['table'], {})
        if row['opcode'] is None:
            continue
        for opcode in range(row['opcode'], row['opcode'] + row['count']):
            table[opcode] = row
    base = tables['TwoByteOpTable']
    candidates = []
    for table_name, prefix in [('RepModOpTable', 'f3'), ('RepNEModOpTable', 'f2'), ('OpSizeModOpTable', '66')]:
        for opcode, overlay in tables[table_name].items():
            original = base.get(opcode)
            if overlay['kind'] != 'TYPE_INVALID' or not original or original['kind'] != 'TYPE_INST':
                continue
            if original['no_overlay'] or (prefix == '66' and original['no_overlay66']):
                continue
            candidates.append(dict(prefix=prefix, opcode=f'0f {opcode:02x}', mnemonic=original['mnemonic'],
                                   base_line=original['line'], overlay_line=overlay['line'],
                                   hardware_validity='requires instruction-specific SDM and hardware check'))
    test_paths = subprocess.check_output(['git', '-C', str(source), 'ls-tree', '-r', '--name-only', revision, 'unittests/ASM'], text=True).splitlines()
    test_names = [p for p in test_paths if p.endswith('.asm')
                  and any(word in Path(p).name.lower() for word in ('prefix', 'repeat', 'bsf', 'bsr', 'salc', '82'))]
    return dict(schema_version=1, revision=revision, table_sha256=files,
                explicit_invalid_or_undecoded_ranges=rejected,
                secondary_prefix_candidates=candidates, related_test_names=test_names,
                completeness='explicit table ranges only; group dispatch, runtime CPUID, mode and ModRM validity need separate review')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('source', type=Path)
    parser.add_argument('output', type=Path)
    parser.add_argument('--revision', default='HEAD')
    args = parser.parse_args()
    args.output.write_text(json.dumps(inventory(args.source, args.revision), indent=2) + '\n')


if __name__ == '__main__':
    main()

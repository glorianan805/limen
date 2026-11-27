"""Build the pinned, declarative guest payload without executing title recipes."""
import argparse
import ast
import hashlib
import json
from pathlib import Path
import re
import tarfile

WINETRICKS_SHA = '672a1ff4442e8691a3ffc0e6860137e201a1d1227e9b3044245f1731e9e9837e'
UMU_SHA = '1af1f34f124754e69342c71acca7fe3b8c7ece104f350e2519963226b53bcb48'
UMU_REV = 'e89ce7b43800b0df4c37015239d64952fb42ed8b'
# Restrict the first integration to dependencies; graphics/settings verbs do
# not get to overwrite Limen's route. Expand with installer evidence.
SUPPORTED = {'vcrun2005', 'vcrun2008', 'vcrun2010', 'vcrun2012', 'vcrun2013',
             'vcrun2015', 'vcrun2017', 'vcrun2019', 'vcrun2022', 'd3dx9',
             'd3dcompiler_43', 'd3dcompiler_47', 'dotnet40', 'dotnet48',
             'xna40', 'physx', 'openal', 'xact', 'xact_x64'} | {
                 f'd3dx9_{i}' for i in range(24, 44)}


def recipe(source):
    tree = ast.parse(source)
    calls = [node for node in ast.walk(tree) if isinstance(node, ast.Call)
             and isinstance(node.func, ast.Attribute)
             and isinstance(node.func.value, ast.Name)
             and node.func.value.id == 'util' and node.func.attr == 'protontricks']
    main = next((node for node in tree.body if isinstance(node, ast.FunctionDef)
                 and node.name == 'main'), None)
    unconditional = {id(node.value) for node in main.body
                     if isinstance(node, ast.Expr) and isinstance(node.value, ast.Call)} if main else set()
    # A top-level call after an early-return branch is not unconditional.
    # Keep an entire branching recipe for review instead of flattening it.
    if main and any(isinstance(node, (ast.If, ast.For, ast.While, ast.Try, ast.Return,
                                     ast.With, ast.Match, ast.Raise)) for node in ast.walk(main)):
        unconditional = set()
    verbs, skipped = [], []
    for call in calls:
        verb = call.args[0].value if len(call.args) == 1 and isinstance(call.args[0], ast.Constant) else None
        if id(call) in unconditional and verb in SUPPORTED:
            if verb not in verbs:
                verbs.append(verb)
        else:
            skipped.append({'line': call.lineno, 'verb': str(verb),
                            'reason': 'conditional/dynamic or unsupported dependency'})
    return {'verbs': verbs, 'skipped': skipped}


def harden(script):
    # Microsoft serves its original 2010 XNA 4 MSI again (7054848 bytes),
    # different from the archived copy. Pin that vendor artifact explicitly.
    old = 'https://web.archive.org/web/20120325002813/https://download.microsoft.com/download/A/C/2/AC2C903B-E6E8-42C2-9FD7-BEBAC362A930/xnafx40_redist.msi e6c41d692ebcba854dad4b1c52bb7ddd05926bad3105595d6596b8bab01c25e7'
    new = 'https://download.microsoft.com/download/A/C/2/AC2C903B-E6E8-42C2-9FD7-BEBAC362A930/xnafx40_redist.msi 47260420773a20443fb1e38a89b7f39c5237a80a842de598e6c8f7f90a3bbd6d'
    assert script.count(old) == 1
    script = script.replace(old, new)
    start = script.index('        if [ "${WINETRICKS_FORCE}" = 1 ]; then', script.index('w_verify_sha256sum()'))
    end = script.index('\n    fi\n    unset _W_vs_wantsum', start)
    script = script[:start] + '        w_die "LIMEN_DEPS_CHECKSUM_REJECTED: ${_W_vs_file} expected ${_W_vs_wantsum} got ${_W_gotsha256sum}"' + script[end:]
    anchor = '    _W_cookiejar="$5"\n'
    assert script.count(anchor) == 1
    script = script.replace(anchor, anchor + '''
    test "${#_W_sum}" = 64 || w_die "LIMEN_DEPS_CHECKSUM_REQUIRED: ${_W_url}"
    case "${_W_url}" in
        https://web.archive.org/*|http://web.archive.org/*)
            w_die "LIMEN_DEPS_VENDOR_SOURCE_REQUIRED: ${_W_url}" ;;
        https://*) ;;
        *) w_die "LIMEN_DEPS_HTTPS_REQUIRED: ${_W_url}" ;;
    esac
''')
    return script


def build(vendor, output):
    script = (vendor / 'winetricks').read_bytes()
    archive = vendor / 'umu-protonfixes.tar.gz'
    if hashlib.sha256(script).hexdigest() != WINETRICKS_SHA or hashlib.sha256(archive.read_bytes()).hexdigest() != UMU_SHA:
        raise ValueError('pinned dependency source checksum mismatch')
    titles = {}
    with tarfile.open(archive) as tar:
        for member in tar.getmembers():
            match = re.fullmatch(r'[^/]+/gamefixes-steam/(\d+)\.py', member.name)
            if match and member.isfile():
                result = recipe(tar.extractfile(member).read().decode())
                if result['verbs'] or result['skipped']:
                    titles[match[1]] = result
    output.mkdir(parents=True, exist_ok=True)
    own = json.loads((vendor.parents[1] / 'config/windows-dependencies.json').read_text())
    if own['format'] != 1 or any(verb not in SUPPORTED for entry in own['direct'].values() for verb in entry['verbs']):
        raise ValueError('unsupported Limen title recipe')
    functions = {match[0]: re.findall(r'\bw_call\s+(\w+)', match[1]) for match in
                 re.findall(r'\nload_(\w+)\(\)\n\{(.*?)\n\}', script.decode(), re.S)}
    def dependencies(verb, seen=None):
        seen = set() if seen is None else seen
        for prerequisite in functions.get(verb, []):
            if prerequisite not in seen:
                seen.add(prerequisite)
                dependencies(prerequisite, seen)
        return sorted(seen - {verb})
    (output / 'winetricks').write_text(harden(script.decode()))
    (output / 'winetricks').chmod(0o755)
    (output / 'dependency-table.json').write_text(json.dumps({
        'format': 1, 'revision': UMU_REV, 'supported': sorted(SUPPORTED),
        'steam': titles, 'direct': own['direct'],
        'prerequisites': {verb: dependencies(verb) for verb in sorted(SUPPORTED)}}, indent=2, sort_keys=True) + '\n')
    for name in ('winetricks.COPYING', 'umu-protonfixes.LICENSE', 'README.md'):
        (output / name).write_bytes((vendor / name).read_bytes())


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('output', type=Path)
    args = parser.parse_args()
    build(Path(__file__).resolve().parents[1] / 'vendor/windows-dependencies', args.output)

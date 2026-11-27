#!/usr/bin/env python3
"""Seed R4 AIR without submitting it, then check admission before cache reuse."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess

from msc_host_common import verify_loaded_libraries


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--baseline', type=Path, required=True)
    p.add_argument('--driver', type=Path, required=True)
    p.add_argument('--output', type=Path, required=True)
    a = p.parse_args()
    root = Path(__file__).resolve().parents[1]
    out = a.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    baseline, driver = a.baseline.resolve(), a.driver.resolve()
    subprocess.run(['clang', '-O2', '-Wall', '-Wextra', '-Werror',
                    '-I'+str(root/'build/upstream/vulkan-headers-build/install/include'),
                    str(root/'tools/tests/msc_ssbo_loop.c'), '-L'+str(driver/'loader/lib'),
                    '-lvulkan', '-o', str(out/'probe')], check=True)
    rows = []
    for name, limit in [('long', 16384), ('short', 8192)]:
        source = out/(name+'.vert')
        source.write_text('#version 450\n'
            'layout(set=0,binding=0,std140) readonly buffer Input {uvec4 data[16384];} a;\n'
            'layout(set=0,binding=1,std140) writeonly buffer Output {uvec4 data[16384];} b;\n'
            'void main(){for(int i=0;i<'+str(limit)+';++i)b.data[i]=a.data[i];'
            'gl_Position=vec4(0,0,0,1);}\n')
        spv = source.with_suffix('.spv')
        subprocess.run(['glslangValidator', '-V', str(source), '-o', str(spv)],
                       check=True, capture_output=True)
        seeded_key = None
        for phase, d, seed in [('seed', baseline, True), ('verify-seed', baseline, True),
                               ('candidate', driver, False)]:
            env = {k: v for k, v in os.environ.items() if k != 'DISPLAY' and
                   not k.startswith(('DYLD_', 'VK_', 'MESA_', 'LIMEN_', 'MTL_', 'SSBO_LOOP_'))}
            env.update(DYLD_LIBRARY_PATH=f'{d}/lib:{d}/loader/lib', DYLD_PRINT_LIBRARIES='1',
                VK_DRIVER_FILES=str(d/'icd.d/kosmickrisp_mesa_icd.aarch64.json'),
                LIMEN_KK_MSC_DYLIB=str(d/'lib/libmetalirconverter.dylib'),
                LIMEN_KK_SHADER_COMPILER='msc', LIMEN_KK_METAL_CACHE_DIR='0',
                LIMEN_KK_PIPELINE_FUTURES='0', LIMEN_KK_MSC_WORKERS='0',
                LIMEN_KK_CACHE_LOG='1', MESA_SHADER_CACHE_DISABLE='false',
                MESA_SHADER_CACHE_DIR=str(out/'mesa'), SSBO_LOOP_EXPECT_BYTES=str(limit*16))
            if seed:
                env['SSBO_LOOP_PIPELINE_ONLY'] = '1'
            command = [str(out/'probe'), str(spv), '262144', '1']
            tag = out/(name+'-'+phase)
            with tag.with_suffix('.log').open('w') as log:
                code = subprocess.run(command, env=env, stdout=log, stderr=subprocess.STDOUT,
                                      timeout=90).returncode
            text = tag.with_suffix('.log').read_text(errors='replace')
            loader = verify_loaded_libraries(text, d, d/'lib/libmetalirconverter.dylib', 'msc')
            hits = re.findall(r'LIMEN_KK_MSC_CACHE kind=air result=hit key=([a-f0-9]{64})', text)
            misses = re.findall(r'LIMEN_KK_MSC_CACHE kind=air result=miss key=([a-f0-9]{64})', text)
            if phase == 'seed':
                assert len(misses) == 1, text[-5000:]
                seeded_key = misses[0]
            elif phase == 'verify-seed' or name == 'short':
                assert hits == [seeded_key], (name, phase, hits, seeded_key)
            else:
                assert not hits and not misses and 'long vertex SSBO loop requires MSL' in text
            assert code == 0 and loader['verified'], (code, loader)
            assert ('pipeline_only=1:submitted=0' if seed else 'bad_words=0') in text
            row = dict(case=name, phase=phase, exit=code, seeded_key=seeded_key,
                air_hits=hits, air_misses=misses, loader=loader,
                result=re.findall(r'^SSBO_LOOP:.*$', text, re.M),
                driver_sha256=hashlib.sha256((d/'lib/libvulkan_kosmickrisp.dylib').read_bytes()).hexdigest())
            rows.append(row)
            (out/'results.json').write_text(json.dumps(rows, indent=2)+'\n')
            print(name, phase, code, row['result'], flush=True)
    return 0


if __name__ == '__main__':
    raise SystemExit(main())

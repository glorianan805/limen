#!/usr/bin/env python3
"""Reduce the MSC timeline failures to checked native SSBO stage/loop cases."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess

from msc_host_common import verify_loaded_libraries


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--driver', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--baseline', action='store_true', help='Record known losses without qualifying them')
    parser.add_argument('--validation', choices=('api', 'shader'), help='Separate diagnostic instrumented run')
    args = parser.parse_args()
    root = Path(__file__).resolve().parents[1]
    driver, out = args.driver.resolve(), args.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    subprocess.run(['clang', '-O2', '-Wall', '-Wextra', '-Werror',
                    '-I'+str(root/'build/upstream/vulkan-headers-build/install/include'),
                    str(root/'tools/tests/msc_ssbo_loop.c'), '-L'+str(driver/'loader/lib'),
                    '-lvulkan', '-o', str(out/'probe')], check=True)
    env = {k: v for k, v in os.environ.items() if k != 'DISPLAY' and
           not k.startswith(('DYLD_', 'VK_', 'MESA_', 'LIMEN_KK_', 'MTL_', 'SSBO_LOOP_'))}
    converter = driver/'lib/libmetalirconverter.dylib'
    env.update(DYLD_LIBRARY_PATH=f'{driver}/lib:{driver}/loader/lib', DYLD_PRINT_LIBRARIES='1',
               VK_DRIVER_FILES=str(driver/'icd.d/kosmickrisp_mesa_icd.aarch64.json'),
               LIMEN_KK_MSC_DYLIB=str(converter), LIMEN_KK_SHADER_COMPILER='msc',
               LIMEN_KK_MSC_COMPARE='0', LIMEN_KK_METAL_CACHE_DIR='0',
               MESA_SHADER_CACHE_DISABLE='true', LIMEN_KK_CACHE_LOG='1')
    if args.validation:
        env['MTL_DEBUG_LAYER'] = '1'
    if args.validation == 'shader':
        env['MTL_SHADER_VALIDATION'] = '1'
    (out/'inputs.json').write_text(json.dumps(dict(environment={k: v for k, v in env.items()
        if k.startswith(('DYLD_', 'VK_', 'MESA_', 'LIMEN_KK_', 'MTL_'))},
        sha256={str(p): hashlib.sha256(p.read_bytes()).hexdigest() for p in
            (driver/'lib/libvulkan_kosmickrisp.dylib', converter, root/'tools/tests/msc_ssbo_loop.c')}
        ), indent=2)+'\n')
    decl = ('layout(set=0,binding=0,std140) readonly buffer Input {uvec4 data[16384];} a;\n'
            'layout(set=0,binding=1,std140) writeonly buffer Output {uvec4 data[16384];} b;\n')
    rows = []
    cases = [
        ('vertex-full', 'vert', '16384', 262144, 1, 'msl'),
        ('vertex-six', 'vert', '16384', 262144, 6, 'msl'),
        ('vertex-half-same-buffer', 'vert', '8192', 131072, 1, 'msc'),
        ('vertex-small', 'vert', '1024', 16384, 1, 'msc'),
        ('vertex-zero', 'vert', '0', 0, 1, 'msc'),
        ('vertex-dynamic-zero', 'vert', 'gl_VertexIndex', 0, 1, 'msc'),
        ('compute-full', 'comp', '16384', 262144, 1, 'msc'),
        ('tcs-full', 'tesc', '16384', 262144, 3, 'msl'),
    ]
    passthrough = {
        'vert': '#version 450\nvoid main(){gl_Position=vec4(0,0,0,1);}\n',
        'tese': '#version 450\nlayout(triangles,equal_spacing,ccw) in;\n'
                'void main(){gl_Position=gl_in[0].gl_Position;}\n',
    }

    def compile_shader(name, stage, source):
        path = out/(name+'.'+stage)
        path.write_text(source)
        spv = path.with_suffix('.'+stage+'.spv')
        subprocess.run(['glslangValidator', '-V', str(path), '-o', str(spv)],
                       check=True, capture_output=True)
        return str(spv)

    for name, stage, limit, expected, vertices, selected in cases:
        source = '#version 450\n'
        if stage == 'comp':
            source += 'layout(local_size_x=1) in;\n'
        if stage == 'tesc':
            source += 'layout(vertices=3) out;\n'
        source += decl+'void main(){\n'
        if stage == 'tesc':
            source += 'gl_out[gl_InvocationID].gl_Position=gl_in[gl_InvocationID].gl_Position;\n'
            source += 'if(gl_InvocationID==0){gl_TessLevelInner[0]=1;'
            source += 'gl_TessLevelOuter[0]=1;gl_TessLevelOuter[1]=1;gl_TessLevelOuter[2]=1;\n'
        source += 'for(int i=0;i<'+limit+';++i)b.data[i]=a.data[i];\n'
        if stage == 'tesc':
            source += '}\n'
        if stage == 'vert':
            source += 'gl_Position=vec4(0,0,0,1);\n'
        source += '}\n'
        shader = compile_shader(name, stage, source)
        cmd = [str(out/'probe'), shader, '262144', str(vertices)]
        if stage == 'tesc':
            cmd[1] = compile_shader(name+'-pass', 'vert', passthrough['vert'])
            cmd += [shader, compile_shader(name+'-pass', 'tese', passthrough['tese'])]
        for mode in ('msc', 'msl'):
            run_env = dict(env, LIMEN_KK_SHADER_COMPILER=mode, SSBO_LOOP_EXPECT_BYTES=str(expected))
            if stage == 'comp':
                run_env['SSBO_LOOP_COMPUTE'] = '1'
            tag = name+'-'+mode
            with (out/(tag+'.log')).open('w') as stream:
                try:
                    code = subprocess.run(cmd, env=run_env, stdout=stream,
                                          stderr=subprocess.STDOUT, timeout=90).returncode
                except subprocess.TimeoutExpired:
                    code = 'timeout'
            text = (out/(tag+'.log')).read_text(errors='replace')
            loaded = verify_loaded_libraries(text, driver, converter, mode)
            result = re.findall(r'^SSBO_LOOP:.*$', text, re.M)
            loss = 'VK_ERROR_DEVICE_LOST' in text
            actual = 'msl' if 'path=msl' in text or '"path":"msl"' in text else 'msc' if 'path=msc' in text else None
            ok = code == 0 and bool(result) and 'bad_words=0' in result[-1] and not loss
            policy = actual == (selected if mode == 'msc' else 'msl')
            row = dict(case=name, mode=mode, exit=code, result=result, device_lost=loss,
                       actual=actual, loader=loaded, passed=ok and loaded['verified'] and policy)
            rows.append(row)
            print(tag, code, actual, result, flush=True)
            (out/'results.json').write_text(json.dumps(dict(baseline=args.baseline,
                qualified=not args.baseline and all(r['passed'] for r in rows), rows=rows), indent=2)+'\n')
    return int(not args.baseline and not all(r['passed'] for r in rows))


if __name__ == '__main__':
    raise SystemExit(main())

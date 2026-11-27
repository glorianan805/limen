#!/usr/bin/env python3
"""Prepare a private Amber output fixture from an actual recorded Warframe VS/FS pair.

The pair is unmodified; layout, rectangle, and clear color are controlled test
inputs. This is an output check, not replay of a recorded game frame. The
generated archive contains game-derived SPIR-V and must remain private.
"""
import argparse
import hashlib
import json
from pathlib import Path


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--corpus', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    args = parser.parse_args()
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=False)
    pairs = [('vertex', '380b0e2c7ce15638', 'vert'),
             ('fragment', 'f3cfae7aea6df376', 'frag')]
    relative = 'vulkan/amber/binding_model/dynamic_offset/shader_reuse_differing_layout_graphics.amber'
    fixture = output / relative
    fixture.parent.mkdir(parents=True)
    text = '#!amber\n# Private real-shader controlled rectangle fixture.\n'
    identities = {}
    for stage, shader_hash, suffix in pairs:
        path = args.corpus / f'warframe_{shader_hash}.{suffix}.spv'
        data = path.read_bytes()
        if len(data) < 20 or len(data) % 4 or data[:4] != b'\x03\x02\x23\x07':
            raise ValueError(f'invalid SPIR-V: {path}')
        identities[stage] = dict(fossilize_hash=shader_hash,
                                sha256=hashlib.sha256(data).hexdigest())
        (fixture.parent/path.name).write_bytes(data)
        text += f'SHADER {stage} {stage}_shader SPIRV-BIN FILE {path.name}\n'
    text += '''BUFFER framebuffer FORMAT R8G8B8A8_UNORM
PIPELINE graphics test
  ATTACH vertex_shader
  ATTACH fragment_shader
  BIND BUFFER framebuffer AS color LOCATION 0
  FRAMEBUFFER_SIZE 64 64
END
CLEAR_COLOR test 17 51 85 255
CLEAR test
RUN test DRAW_RECT POS 16 16 SIZE 32 32
EXPECT framebuffer IDX 16 16 SIZE 32 32 EQ_RGBA 0 0 0 0
EXPECT framebuffer IDX 0 0 SIZE 64 16 EQ_RGBA 17 51 85 255
EXPECT framebuffer IDX 0 48 SIZE 64 16 EQ_RGBA 17 51 85 255
EXPECT framebuffer IDX 0 16 SIZE 16 32 EQ_RGBA 17 51 85 255
EXPECT framebuffer IDX 48 16 SIZE 16 32 EQ_RGBA 17 51 85 255
'''
    fixture.write_text(text)
    metadata = dict(recorded_pipeline='warframe:490a061a5860184b', shaders=identities,
                    fixture=relative, fixture_sha256=hashlib.sha256(fixture.read_bytes()).hexdigest(),
                    cts_case='dEQP-VK.binding_model.dynamic_offset.shader_reuse_differing_layout_graphics',
                    custom_archive=True, pixels_checked=4096,
                    drawn_pixels=1024, guard_pixels=3072,
                    qualification='unmodified real VS/FS pair, controlled state and data; not a recorded frame')
    (output/'fixture.json').write_text(json.dumps(metadata, indent=2)+'\n')
    print(json.dumps(metadata))


if __name__ == '__main__':
    main()

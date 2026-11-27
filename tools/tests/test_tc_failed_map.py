#!/usr/bin/env python3
"""Compile Mesa's actual direct-map tail with a failed Gallium map callback.

This isolates the transfer-record crash without a Vulkan allocation failure.
It is a native unit check of that branch, not an end-to-end Zink test.
"""
import argparse
from pathlib import Path
import subprocess
import tempfile


PRELUDE = r'''
#include <assert.h>
#include <stdbool.h>
#include <stdint.h>
struct pipe_resource { int unused; };
struct pipe_box { unsigned width; };
struct pipe_transfer { int unused; };
struct threaded_transfer {
    struct pipe_transfer base;
    void *valid_buffer_range;
    bool cpu_storage_mapped;
};
struct pipe_context {
    void *(*buffer_map)(struct pipe_context *, struct pipe_resource *, unsigned,
                       unsigned, const struct pipe_box *, struct pipe_transfer **);
};
struct threaded_context { unsigned bytes_mapped_estimate; };
struct threaded_resource { struct pipe_resource *latest; int valid_buffer_range; };
#define TC_TRANSFER_MAP_THREADED_UNSYNC 1
#define threaded_transfer(x) ((struct threaded_transfer *)(x))
static unsigned clears;
static void tc_clear_driver_thread(struct threaded_context *tc) { (void)tc; clears++; }
static void *actual_map_tail(struct threaded_context *tc, struct threaded_resource *tres,
                            struct pipe_context *pipe, struct pipe_resource *resource,
                            unsigned level, unsigned usage, const struct pipe_box *box,
                            struct pipe_transfer **transfer) {
'''

TEST = r'''
static struct threaded_transfer valid;
static uint8_t bytes[8];
static bool fail;
static void *mock_map(struct pipe_context *pipe, struct pipe_resource *resource,
                     unsigned level, unsigned usage, const struct pipe_box *box,
                     struct pipe_transfer **transfer) {
    (void)pipe; (void)resource; (void)level; (void)usage; (void)box;
    if (fail) return 0; /* Gallium failure leaves the output argument untouched. */
    *transfer = &valid.base;
    return bytes;
}
int main(void) {
    struct threaded_context tc = {0};
    struct threaded_resource resource = {0};
    struct pipe_context pipe = {mock_map};
    struct pipe_resource buffer = {0};
    struct pipe_box box = {8};
    for (unsigned unsync = 0; unsync < 2; unsync++) {
        for (unsigned null_output = 0; null_output < 2; null_output++) {
            struct pipe_transfer *transfer = null_output ? 0 : (void *)(uintptr_t)0x1030000000;
            unsigned before = clears;
            fail = true;
            assert(actual_map_tail(&tc, &resource, &pipe, &buffer, 0, unsync, &box, &transfer) == 0);
            assert(clears == before + !unsync);
        }
        struct pipe_transfer *transfer = 0;
        valid.cpu_storage_mapped = true;
        fail = false;
        assert(actual_map_tail(&tc, &resource, &pipe, &buffer, 0, unsync, &box, &transfer) == bytes);
        assert(valid.valid_buffer_range == &resource.valid_buffer_range);
        assert(!valid.cpu_storage_mapped);
    }
    return 0;
}
'''


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('mesa_source', type=Path)
    args = parser.parse_args()
    source = (args.mesa_source / 'src/gallium/auxiliary/util/u_threaded_context.c').read_text()
    function = source.split('\ntc_buffer_map(', 1)[1].split('\nstatic void *\ntc_texture_map(', 1)[0]
    tail = function[function.rindex('   tc->bytes_mapped_estimate += box->width;'):]
    with tempfile.TemporaryDirectory(prefix='limen-tc-map-') as directory:
        root = Path(directory)
        (root / 'test.c').write_text(PRELUDE + tail + TEST)
        subprocess.run(['clang', '-std=c11', '-Wall', '-Wextra', '-Werror',
                        '-fsanitize=address,undefined', '-g', str(root / 'test.c'),
                        '-o', str(root / 'test')], check=True)
        subprocess.run([str(root / 'test')], check=True)
    print('TC_FAILED_MAP_PASS: four failure and two success cases')


if __name__ == '__main__':
    main()

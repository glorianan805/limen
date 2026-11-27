#!/usr/bin/env python3
"""Native control for the actual wlroots cursor request branch.

The fake-commit completion is held after the primary flip, reproducing the
kernel ordering in DRM issue 13410. This tests request construction, not DRM.
"""
import argparse
from pathlib import Path
import subprocess
import tempfile


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('atomic_source', type=Path)
    args = parser.parse_args()
    source = args.atomic_source.read_text()
    apply_body = source.split('void drm_atomic_connector_apply_commit(', 1)[1].split(
        'void drm_atomic_connector_rollback_commit(', 1)[0]
    update = next((line for line in apply_body.splitlines()
                   if 'crtc->cursor_disabled =' in line), '')
    rollback_body = source.split('void drm_atomic_connector_rollback_commit(', 1)[1].split(
        '\n}', 1)[0]
    assert 'cursor_disabled =' not in rollback_body, 'rollback changes committed state'
    branch = source.split('static void atomic_connector_add(', 1)[1].split('\t\tif (crtc->cursor) {', 1)[1].split(
        '\n\t} else {\n\t\tplane_disable(atom, crtc->primary);', 1)[0]
    code = r'''
#include <assert.h>
#include <stdbool.h>
struct wlr_fbox { double width, height; };
struct wlr_box { int x, y, width, height; };
struct buffer { int width, height; };
struct fb { struct buffer *wlr_buf; };
struct plane { int id; struct { int hotspot_x, hotspot_y; } props; };
struct crtc { struct plane *cursor; int id; bool cursor_disabled; };
struct connector { bool visible; int cursor_x, cursor_y, cursor_hotspot_x, cursor_hotspot_y; };
struct state { struct fb *cursor_fb; bool active; };
struct atomic { int disables, enables; bool busy, failed; };
static bool drm_connector_is_cursor_visible(struct connector *c) { return c->visible; }
static bool supports_cursor_hotspots(struct plane *p) { (void)p; return false; }
static void atomic_add(struct atomic *a, int id, int prop, int value) {
    (void)a; (void)id; (void)prop; (void)value;
}
static void plane_disable(struct atomic *a, struct plane *p) {
    (void)p; a->disables++; if (a->busy) a->failed = true;
}
static void set_plane_props(struct atomic *a, void *drm, struct plane *p,
                           struct fb *fb, int id, struct wlr_box *dst, struct wlr_fbox *src) {
    (void)drm; (void)p; (void)fb; (void)id; (void)dst; (void)src; a->enables++;
}
static void request(struct atomic *atom, struct crtc *crtc, struct connector *conn,
                    struct state *state, bool modeset) {
    void *drm = 0;
    (void)modeset;
    if (crtc->cursor) {
''' + branch + r'''
}
static void applied(struct crtc *crtc, struct connector *conn, struct state *state) {
    (void)crtc; (void)conn; (void)state;
''' + update + r'''
}
int main(void) {
    struct plane plane = {0}; struct crtc crtc = {&plane, 1, false};
    struct connector conn = {0}; struct buffer buffer = {32,32};
    struct fb fb = {&buffer}; struct state state = {&fb, true}; struct atomic atom = {0};
    request(&atom,&crtc,&conn,&state,false); assert(atom.disables == 1);
    /* Successful apply, then primary event before disabled-plane fake completion. */
    applied(&crtc,&conn,&state); atom = (struct atomic){.busy=true};
    request(&atom,&crtc,&conn,&state,false); assert(!atom.failed && atom.disables == 0);
    atom = (struct atomic){0}; request(&atom,&crtc,&conn,&state,true);
    assert(atom.disables == 1); /* Restore after another DRM master. */
    conn.visible = true; atom = (struct atomic){0};
    request(&atom,&crtc,&conn,&state,false); assert(atom.enables == 1);
    applied(&crtc,&conn,&state); assert(!crtc.cursor_disabled);
    conn.visible = false; atom = (struct atomic){0};
    request(&atom,&crtc,&conn,&state,false); assert(atom.disables == 1);
    /* Failed commit/rollback must leave the last successful state unchanged. */
    atom = (struct atomic){0}; request(&atom,&crtc,&conn,&state,false);
    assert(atom.disables == 1);
    crtc.cursor = 0; atom = (struct atomic){0};
    request(&atom,&crtc,&conn,&state,false); assert(atom.disables == 0);
}
'''
    with tempfile.TemporaryDirectory(prefix='limen-cursor-') as directory:
        root = Path(directory)
        (root/'test.c').write_text(code)
        subprocess.run(['clang','-std=c11','-Wall','-Wextra','-Werror',
                        '-fsanitize=address,undefined',str(root/'test.c'),'-o',str(root/'test')],check=True)
        subprocess.run([str(root/'test')],check=True)
    print('CURSOR_DISABLE_PASS: initial, repeated, modeset, enable, rollback, absent')


if __name__ == '__main__':
    main()

#!/usr/bin/env python3
"""Probe CEF's GBM plane-FD boundary in an owned background Linux guest.

This checks exportability only; it does not claim pixel correctness or that
CEF requested these exact usage flags. No host input, network or user state.
"""
import ctypes as c
import glob
import json
import os
from pathlib import Path

gbm = c.CDLL('libgbm.so.1', use_errno=True)
gbm.gbm_create_device.argtypes = [c.c_int]
gbm.gbm_create_device.restype = c.c_void_p
gbm.gbm_device_destroy.argtypes = [c.c_void_p]
gbm.gbm_bo_create.argtypes = [c.c_void_p, c.c_uint, c.c_uint, c.c_uint, c.c_uint]
gbm.gbm_bo_create.restype = c.c_void_p
gbm.gbm_bo_get_fd.argtypes = [c.c_void_p]
gbm.gbm_bo_get_fd.restype = c.c_int
gbm.gbm_bo_destroy.argtypes = [c.c_void_p]
gbm.gbm_bo_get_modifier.argtypes = [c.c_void_p]
gbm.gbm_bo_get_modifier.restype = c.c_uint64
rows = []
for node in sorted(glob.glob('/dev/dri/renderD*')):
    fd = os.open(node, os.O_RDWR | os.O_CLOEXEC)
    device = gbm.gbm_create_device(fd)
    if not device:
        raise RuntimeError('gbm_create_device failed: ' + node)
    try:
        for flags, label in [(4, 'render'), (5, 'render-scanout'), (20, 'render-linear')]:
            c.set_errno(0)
            bo = gbm.gbm_bo_create(device, 64, 64, int.from_bytes(b'AR24', 'little'), flags)
            row = {'node': node, 'flags': flags, 'label': label, 'created': bool(bo),
                   'create_errno': c.get_errno()}
            if bo:
                try:
                    c.set_errno(0)
                    exported = gbm.gbm_bo_get_fd(bo)
                    row.update(exported=exported >= 0, export_errno=c.get_errno(),
                               modifier=gbm.gbm_bo_get_modifier(bo))
                    if exported >= 0:
                        os.close(exported)
                finally:
                    gbm.gbm_bo_destroy(bo)
            rows.append(row)
    finally:
        gbm.gbm_device_destroy(device)
        os.close(fd)
print(json.dumps({'buffers': rows, 'maps': Path('/proc/self/maps').read_text()}, indent=2))
if not rows:
    raise RuntimeError('no render node')

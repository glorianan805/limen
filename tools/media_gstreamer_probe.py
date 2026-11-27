#!/usr/bin/env python3
"""Decode original clips with the selected GStreamer core, without GI ABI mixing.

Run once for system 1.26 and once with Proton's coherent 1.22 library/plugin
environment. LD_DEBUG=libs,versions supplies independent loader evidence.
Default sinks measure decoded bytes/timestamps, not displayed output. --display
also uses the real video/audio sinks and must be reviewed on the guest desktop.
"""
import argparse
import ctypes as C
import hashlib
import json
from pathlib import Path
import time
import zlib
from media_progress import progress


class MiniObject(C.Structure):
    _fields_ = [("type", C.c_size_t), ("refcount", C.c_int), ("lockstate", C.c_int),
                ("flags", C.c_uint), ("copy", C.c_void_p), ("dispose", C.c_void_p),
                ("free", C.c_void_p), ("priv_uint", C.c_uint), ("priv_pointer", C.c_void_p)]


class Buffer(C.Structure):
    _fields_ = [("mini", MiniObject), ("pool", C.c_void_p),
                ("pts", C.c_uint64), ("dts", C.c_uint64), ("duration", C.c_uint64)]


class Message(C.Structure):
    _fields_ = [("mini", MiniObject), ("type", C.c_uint)]


class GError(C.Structure):
    _fields_ = [("domain", C.c_uint), ("code", C.c_int), ("message", C.c_char_p)]


def bind(lib, name, result, *args):
    function = getattr(lib, name)
    function.restype, function.argtypes = result, args
    return function


class Gst:
    def __init__(self):
        ptr, u64 = C.c_void_p, C.c_uint64
        gst = C.CDLL("libgstreamer-1.0.so.0")
        obj = C.CDLL("libgobject-2.0.so.0")
        glib = C.CDLL("libglib-2.0.so.0")
        bind(gst, "gst_init", None, ptr, ptr)(None, None)
        self.version = bind(gst, "gst_version_string", C.c_char_p)().decode()
        self.new = bind(gst, "gst_pipeline_new", ptr, C.c_char_p)
        self.make = bind(gst, "gst_element_factory_make", ptr, C.c_char_p, C.c_char_p)
        self.add = bind(gst, "gst_bin_add", C.c_int, ptr, ptr)
        self.link = bind(gst, "gst_element_link", C.c_int, ptr, ptr)
        self.pad = bind(gst, "gst_element_get_static_pad", ptr, ptr, C.c_char_p)
        self.pad_link = bind(gst, "gst_pad_link", C.c_int, ptr, ptr)
        self.set = bind(obj, "g_object_set", None, ptr, C.c_char_p)
        self.get = bind(gst, "gst_bin_get_by_name", ptr, ptr, C.c_char_p)
        self.state = bind(gst, "gst_element_set_state", C.c_int, ptr, C.c_int)
        self.bus = bind(gst, "gst_element_get_bus", ptr, ptr)
        self.pop = bind(gst, "gst_bus_timed_pop_filtered", ptr, ptr, u64, C.c_uint)
        self.error = bind(gst, "gst_message_parse_error", None, ptr, C.POINTER(ptr), C.POINTER(ptr))
        self.unref = bind(gst, "gst_object_unref", None, ptr)
        self.msg_unref = bind(gst, "gst_mini_object_unref", None, ptr)
        self.size = bind(gst, "gst_buffer_get_size", C.c_size_t, ptr)
        self.extract = bind(gst, "gst_buffer_extract", C.c_size_t, ptr, C.c_size_t, ptr, C.c_size_t)
        self.caps = bind(gst, "gst_pad_get_current_caps", ptr, ptr)
        self.caps_string = bind(gst, "gst_caps_to_string", ptr, ptr)
        self.free = bind(glib, "g_free", None, ptr)
        self.connect = bind(obj, "g_signal_connect_data", C.c_ulong, ptr, C.c_char_p, ptr, ptr, ptr, C.c_int)

    def read(self, case, path, display=False):
        results, callbacks, sinks = {}, [], []
        pipe = self.new(None)
        queues = {}

        def element(factory, name=None):
            item = self.make(factory.encode(), name.encode() if name else None)
            if not item:
                raise RuntimeError("missing GStreamer element: " + factory)
            if not self.add(pipe, item):
                raise RuntimeError("could not add " + factory)
            return item

        def chain(*items):
            for a, b in zip(items, items[1:]):
                if not self.link(a, b):
                    raise RuntimeError("could not link media pipeline")

        source = element("uridecodebin")
        self.set(source, b"uri", C.c_char_p(path.as_uri().encode()), None)
        for kind in ("video", "audio"):
            if not case[kind]:
                continue
            queue = queues[kind] = element("queue")
            convert = element("videoconvert" if kind == "video" else "audioconvert")
            sink = element("fakesink", kind)
            self.set(sink, b"sync", C.c_int(1), None)
            self.set(sink, b"signal-handoffs", C.c_int(1), None)
            chain(queue, convert)
            if display:
                tee = element("tee")
                q1, q2 = element("queue"), element("queue")
                real = element("autovideosink" if kind == "video" else "autoaudiosink")
                chain(convert, tee)
                chain(tee, q1, sink)
                chain(tee, q2, real)
            else:
                chain(convert, sink)

        @C.CFUNCTYPE(None, C.c_void_p, C.c_void_p, C.c_void_p)
        def pad_added(source, pad, unused):
            caps = self.caps(pad)
            value = self.caps_string(caps)
            name = C.string_at(value).decode().split("/", 1)[0]
            self.free(value)
            self.msg_unref(caps)
            if name in queues:
                sinkpad = self.pad(queues[name], b"sink")
                self.pad_link(pad, sinkpad)
                self.unref(sinkpad)

        callbacks.append(pad_added)
        self.connect(source, b"pad-added", pad_added, None, None, 0)

        def callback_for(kind):
            row = results[kind] = dict(buffers=0, bytes=0, first_pts=None, last_pts=None,
                                       first_crc32=None, changed=False, nonzero=False, caps=None)

            @C.CFUNCTYPE(None, C.c_void_p, C.c_void_p, C.c_void_p, C.c_void_p)
            def handoff(sink, buffer, pad, unused):
                size = self.size(buffer)
                data = C.create_string_buffer(size)
                self.extract(buffer, 0, data, size)
                crc = zlib.crc32(data.raw)
                pts = C.cast(buffer, C.POINTER(Buffer)).contents.pts
                row["buffers"] += 1
                row["bytes"] += size
                if row["first_pts"] is None:
                    row["first_pts"] = pts
                    row["first_crc32"] = crc
                    caps = self.caps(pad)
                    value = self.caps_string(caps)
                    row["caps"] = C.string_at(value).decode()
                    self.free(value)
                    self.msg_unref(caps)
                row["last_pts"] = pts
                row["changed"] |= crc != row["first_crc32"]
                row["nonzero"] |= any(data.raw)
            return handoff

        try:
            for kind in ("video", "audio"):
                if not case[kind]:
                    continue
                sink = self.get(pipe, kind.encode())
                sinks.append(sink)
                callback = callback_for(kind)
                callbacks.append(callback)  # retain C callbacks until NULL state
                self.connect(sink, b"handoff", callback, None, None, 0)
            bus = self.bus(pipe)
            start = time.monotonic()
            if self.state(pipe, 4) == 0:
                raise RuntimeError("pipeline refused PLAYING")
            # Both types must be requested together: timed_pop_filtered discards
            # unmatched messages, including EOS when waiting for ERROR alone.
            outcome = "timeout"
            while time.monotonic() - start < 15:
                message = self.pop(bus, 20_000_000, 3)
                if message:
                    if C.cast(message, C.POINTER(Message)).contents.type == 1:
                        self.msg_unref(message)
                        outcome = "eos"
                        break
                    err, debug = C.c_void_p(), C.c_void_p()
                    self.error(message, C.byref(err), C.byref(debug))
                    outcome = C.cast(err, C.POINTER(GError)).contents.message.decode()
                    self.msg_unref(message)
                    break
            self.state(pipe, 1)
            self.unref(bus)
        finally:
            self.state(pipe, 1)
            for sink in sinks:
                self.unref(sink)
            self.unref(pipe)
        passed = outcome == "eos"
        for kind, row in results.items():
            passed &= row["buffers"] > 1 and row["nonzero"] and row["bytes"] > 0
            passed &= row["last_pts"] is not None and row["last_pts"] - row["first_pts"] > 1_500_000_000
            if kind == "video":
                passed &= row["changed"]
                passed &= "width=(int)128" in (row["caps"] or "") and "height=(int)96" in (row["caps"] or "")
        skew = None
        if len(results) == 2 and all(r["last_pts"] is not None for r in results.values()):
            skew = abs(results["video"]["last_pts"] - results["audio"]["last_pts"]) / 1e9
            passed &= skew < 0.25
        return dict(file=case["file"], result=outcome, passed=bool(passed), streams=results,
                    end_timestamp_skew_seconds=skew, display_sink_requested=display,
                    displayed="requires screenshot review" if display else "not tested")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("fixtures", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--display", action="store_true")
    parser.add_argument("--asf-malformed-index", action="store_true")
    args = parser.parse_args()
    manifest = json.loads((args.fixtures / "manifest.json").read_text())
    args.output.mkdir(parents=True, exist_ok=True)
    gst, rows = Gst(), []
    for case in manifest["cases"]:
        progress(case['file'])
        path = (args.fixtures / case["file"]).resolve()
        if hashlib.sha256(path.read_bytes()).hexdigest() != case["sha256"]:
            raise ValueError("fixture hash mismatch: " + case["file"])
        rows.append(gst.read(case, path, args.display))
        print(json.dumps(rows[-1]), flush=True)
        (args.output / "results.json").write_text(json.dumps(dict(version=gst.version, rows=rows), indent=2) + "\n")
    if args.asf_malformed_index:
        # The advertised index allocation must be bounded by bytes actually
        # present. Keep the test's address-space ceiling below the old 32 GiB
        # allocation so a regression fails this process without OOMing the VM.
        import resource
        import struct
        # Plugin scanners/decoders can already reserve more than 2 GiB of VA.
        # Bound additional space, rather than placing the limit below existing
        # mappings and turning ordinary ctypes callback allocations into errors.
        status = Path('/proc/self/status').read_text().splitlines()
        mapped = int(next(line.split()[1] for line in status if line.startswith('VmSize:'))) * 1024
        ceiling = mapped + (2 << 30)
        resource.setrlimit(resource.RLIMIT_AS, (ceiling, ceiling))
        original = next(row for row in manifest['cases'] if row['file'] == 'wmv.asf')
        data = bytearray((args.fixtures / original['file']).read_bytes())
        index = data.find(struct.pack('<4I', 0x33000890, 0x11cfe5b1, 0xA000F489, 0xCB4903c9))
        if index < 0 or index + 56 > len(data):
            raise ValueError('original ASF fixture must include its generated SimpleIndex')
        struct.pack_into('<I', data, index + 52, 0xffffffff)
        path = args.output / 'asf-malformed-index.asf'
        path.write_bytes(data)
        row = gst.read(dict(original, file=path.name), path.resolve(), False)
        row['additional_address_space_limit'] = 2 << 30
        rows.append(row)
        (args.output / 'asf-malformed-index.json').write_text(json.dumps(row, indent=2) + '\n')
        path.unlink()
    (args.output / "maps.txt").write_text(Path("/proc/self/maps").read_text())
    raise SystemExit(any(not row["passed"] for row in rows))


if __name__ == "__main__":
    main()

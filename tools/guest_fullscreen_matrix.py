"""Guest fullscreen-placement matrix: run inside a Limen guest desktop.

Opens one X11 window per case and prints where labwc placed it, whether it is
fullscreen or maximized, and PASS/FAIL against the expected outcome. Cases:
borderless (screen-sized, fullscreen request at map and later, small, larger
than the screen, resizable), decorated game windows (screen-sized fixed and
resizable, taller than the screen, fits the screen but not the work area,
largest that fits, small, a late resize to screen size, leaving fullscreen
must stick), a maximized request, a transient dialog and non-game windows.
Sizes assume a 1280x720 output with Limen's bar and dock (work area about
0,24,1280,658). limen-window-control acts on
the host's 1-second window poll, so run it while the Limen app is attached.
Usage: DISPLAY=:0 python3 -I guest_fullscreen_matrix.py [CASE-LETTERS]
(needs xwininfo, xprop).
"""
import ctypes as C, sys, time, subprocess
x = C.CDLL('libX11.so.6')
x.XOpenDisplay.restype = C.c_void_p; x.XOpenDisplay.argtypes = [C.c_char_p]
x.XDefaultRootWindow.restype = C.c_ulong; x.XDefaultRootWindow.argtypes = [C.c_void_p]
x.XCreateSimpleWindow.restype = C.c_ulong
x.XCreateSimpleWindow.argtypes = [C.c_void_p, C.c_ulong, C.c_int, C.c_int, C.c_uint, C.c_uint, C.c_uint, C.c_ulong, C.c_ulong]
x.XInternAtom.restype = C.c_ulong; x.XInternAtom.argtypes = [C.c_void_p, C.c_char_p, C.c_int]
x.XChangeProperty.argtypes = [C.c_void_p, C.c_ulong, C.c_ulong, C.c_ulong, C.c_int, C.c_int, C.c_void_p, C.c_int]
x.XMapWindow.argtypes = [C.c_void_p, C.c_ulong]; x.XFlush.argtypes = [C.c_void_p]
x.XDestroyWindow.argtypes = [C.c_void_p, C.c_ulong]; x.XStoreName.argtypes = [C.c_void_p, C.c_ulong, C.c_char_p]
x.XSendEvent.argtypes = [C.c_void_p, C.c_ulong, C.c_int, C.c_long, C.c_void_p]
class SizeHints(C.Structure):
    _fields_ = [('flags', C.c_long), ('x', C.c_int), ('y', C.c_int), ('width', C.c_int), ('height', C.c_int),
                ('min_width', C.c_int), ('min_height', C.c_int), ('max_width', C.c_int), ('max_height', C.c_int),
                ('width_inc', C.c_int), ('height_inc', C.c_int), ('min_aspect', C.c_int * 2), ('max_aspect', C.c_int * 2),
                ('base_width', C.c_int), ('base_height', C.c_int), ('win_gravity', C.c_int)]
class ClassHint(C.Structure):
    _fields_ = [('res_name', C.c_char_p), ('res_class', C.c_char_p)]
x.XSetWMNormalHints.argtypes = [C.c_void_p, C.c_ulong, C.POINTER(SizeHints)]
x.XSetClassHint.argtypes = [C.c_void_p, C.c_ulong, C.POINTER(ClassHint)]
d = x.XOpenDisplay(None); root = x.XDefaultRootWindow(d)
A = lambda n: x.XInternAtom(d, n, 0)
def window(name, w, h, borderless, fixed, cls=b'harness.exe', state_fullscreen=False, x0=0, y0=0,
           maximized=False, transient_for=0, **_):
    win = x.XCreateSimpleWindow(d, root, x0, y0, w, h, 0, 0, 0x203040)
    x.XStoreName(d, win, name.encode())
    ch = ClassHint(cls, cls); x.XSetClassHint(d, win, C.byref(ch))
    sh = SizeHints(); sh.flags = 1 | 4 | 8  # USPosition|PPosition|PSize
    sh.x, sh.y, sh.width, sh.height = x0, y0, w, h
    if fixed: sh.flags |= 16 | 32; sh.min_width = sh.max_width = w; sh.min_height = sh.max_height = h
    x.XSetWMNormalHints(d, win, C.byref(sh))
    if borderless:
        m = (C.c_ulong * 5)(2, 0, 0, 0, 0)
        x.XChangeProperty(d, win, A(b'_MOTIF_WM_HINTS'), A(b'_MOTIF_WM_HINTS'), 32, 0, m, 5)
    if state_fullscreen:
        s = (C.c_ulong * 1)(A(b'_NET_WM_STATE_FULLSCREEN'))
        x.XChangeProperty(d, win, A(b'_NET_WM_STATE'), 4, 32, 0, s, 1)
    if maximized:  # Wine's WS_MAXIMIZE|WS_CAPTION window covering the monitor
        s = (C.c_ulong * 2)(A(b'_NET_WM_STATE_MAXIMIZED_VERT'), A(b'_NET_WM_STATE_MAXIMIZED_HORZ'))
        x.XChangeProperty(d, win, A(b'_NET_WM_STATE'), 4, 32, 0, s, 2)
    if transient_for:
        t = (C.c_ulong * 1)(transient_for)
        x.XChangeProperty(d, win, A(b'WM_TRANSIENT_FOR'), 33, 32, 0, t, 1)
    x.XMapWindow(d, win); x.XFlush(d)
    return win
def request_fullscreen(win, add=True):
    class Ev(C.Structure):
        _fields_ = [('type', C.c_int), ('serial', C.c_ulong), ('send_event', C.c_int), ('display', C.c_void_p),
                    ('window', C.c_ulong), ('message_type', C.c_ulong), ('format', C.c_int), ('l', C.c_long * 5), ('pad', C.c_char * 64)]
    e = Ev(); e.type = 33; e.window = win; e.message_type = A(b'_NET_WM_STATE'); e.format = 32
    e.l[0] = 1 if add else 0; e.l[1] = A(b'_NET_WM_STATE_FULLSCREEN'); e.l[3] = 1
    x.XSendEvent(d, root, 0, (1 << 20) | (1 << 19), C.byref(e)); x.XFlush(d)
x.XResizeWindow.argtypes = [C.c_void_p, C.c_ulong, C.c_uint, C.c_uint]
def resize_fixed(win, w, h):
    sh = SizeHints(); sh.flags = 8 | 16 | 32; sh.width, sh.height = w, h
    sh.min_width = sh.max_width = w; sh.min_height = sh.max_height = h
    x.XSetWMNormalHints(d, win, C.byref(sh)); x.XResizeWindow(d, win, w, h); x.XFlush(d)
def observe(win):
    # wmctrl -lG segfaults on this guest's client list; read the window directly.
    info = subprocess.run(['xwininfo', '-id', hex(win)], capture_output=True, text=True).stdout
    val = lambda key: next((l.split(':', 1)[1].strip() for l in info.splitlines() if l.strip().startswith(key)), '?')
    geo = f"{val('Absolute upper-left X')} {val('Absolute upper-left Y')} {val('Width')} {val('Height')}"
    st = subprocess.run(['xprop', '-id', hex(win), '_NET_WM_STATE'], capture_output=True, text=True).stdout.strip()
    return geo, 'FULLSCREEN' in st, 'MAXIMIZED_VERT' in st
F, W, M = 'fullscreen', 'windowed', 'maximized'
D = dict(borderless=False, fixed=True)            # decorated, fixed size (Wine non-resizable)
B = dict(borderless=True, fixed=True)
cases = [
    ('A borderless fixed = screen (game.exe)', F, dict(B, w=1280, h=720)),
    ('B requests fullscreen at map (game.exe)', F, dict(B, w=1280, h=720, state_fullscreen=True)),
    ('C decorated windowed 800x600 (game.exe)', W, dict(D, w=800, h=600, fixed=False, x0=100, y0=100)),
    ('D borderless fixed 800x600 (game.exe)', W, dict(B, w=800, h=600, x0=240, y0=60)),
    ('E borderless fixed 1920x1080 > screen (game.exe)', F, dict(B, w=1920, h=1080)),
    ('F borderless resizable = screen (game.exe)', F, dict(B, w=1280, h=720, fixed=False)),
    ('G borderless fixed = screen, not a game (xterm)', W, dict(B, w=1280, h=720, cls=b'xterm')),
    ('H decorated, then asks fullscreen via message (game.exe)', F, dict(D, w=1024, h=600, fixed=False, x0=50, y0=50)),
    ('I decorated fixed = screen (TmForever.exe)', F, dict(D, w=1280, h=720, cls=b'TmForever.exe')),
    ('J decorated resizable = screen (steam_app_1)', F, dict(D, w=1280, h=720, fixed=False, cls=b'steam_app_1')),
    ('K decorated fixed 1024x768 taller than screen (game.exe)', F, dict(D, w=1024, h=768)),
    ('L decorated fixed 1280x640, too tall with titlebar (game.exe)', F, dict(D, w=1280, h=640)),
    ('M decorated fixed 1200x620, fits with titlebar (game.exe)', W, dict(D, w=1200, h=620, x0=40, y0=40)),
    ('N decorated maximized request (game.exe)', M, dict(D, w=1280, h=720, fixed=False, maximized=True)),
    ('O decorated = screen, transient dialog (game.exe)', W, dict(D, w=1280, h=720, transient=True)),
    ('P decorated = screen, not a game (xterm)', W, dict(D, w=1280, h=720, cls=b'xterm')),
    ('Q decorated 640x480, resized to 1280x720 after 8 s (game.exe)', F, dict(D, w=640, h=480, late=(1280, 720), x0=80, y0=80)),
    ('R decorated = screen, player leaves fullscreen (game.exe)', W, dict(D, w=1280, h=720, leave=True)),
]
only = sys.argv[1] if len(sys.argv) > 1 else ''
failures = 0
for name, expected, kw in cases:
    if only and name[0] not in only:
        continue
    owner = window(name + ' owner', 320, 200, False, False, x0=600, y0=300) if kw.get('transient') else 0
    win = window(name, transient_for=owner, **kw)
    time.sleep(1.5)
    if name.startswith('H'): request_fullscreen(win)
    if kw.get('leave'):  # as Wine does when the game switches to windowed
        time.sleep(4.0); request_fullscreen(win, add=False); time.sleep(12.0)
    if 'late' in kw:
        time.sleep(6.5); resize_fixed(win, *kw['late']); time.sleep(5.0)
    time.sleep(3.0)
    geo, fs, mx = observe(win)
    got = F if fs else M if mx else W
    ok = got == expected and (got != F or geo.startswith('0 0 1280 720'))
    failures += not ok
    print(f'{"PASS" if ok else "FAIL"} {name:62s} -> x y w h = {geo:20s} {got} (expected {expected})', flush=True)
    x.XDestroyWindow(d, win)
    if owner: x.XDestroyWindow(d, owner)
    x.XFlush(d); time.sleep(0.8)
sys.exit(1 if failures else 0)

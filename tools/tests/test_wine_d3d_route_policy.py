"""Execute the actual loader policy from the carried Wine patch as native C."""
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]


class WineRoutePolicyTests(unittest.TestCase):
    def test_actual_consent_gate_accepts_only_an_explicit_switch(self):
        patch = (ROOT / 'patches/proton/0010-wine-per-process-d3d-routes.patch').read_text()
        header = '\n'.join(line[1:] for line in patch.splitlines()
                           if line.startswith('+') and not line.startswith('+++'))
        start = header.index('static BOOL limen_route_consent(')
        end = header.index('\n}', start) + 2
        stubs = r"""
#include <wchar.h>
#include <stdio.h>
#include <string.h>
#include <assert.h>
typedef wchar_t WCHAR;
typedef int BOOL;
typedef int HANDLE;
typedef int OBJECT_ATTRIBUTES;
typedef int IO_STATUS_BLOCK;
typedef struct { int dummy; } UNICODE_STRING;
typedef struct { long long QuadPart; } LARGE_INTEGER;
#define FALSE 0
#define TRUE 1
#define ARRAY_SIZE(a) (sizeof(a)/sizeof((a)[0]))
#define HandleToULong(v) ((unsigned long)(v))
#define FILE_OPEN 1
#define FILE_OVERWRITE_IF 2
#define FILE_WRITE_DATA 0
#define FILE_READ_DATA 0
#define SYNCHRONIZE 0
#define FILE_SHARE_READ 0
#define FILE_SHARE_WRITE 0
#define FILE_SYNCHRONOUS_IO_NONALERT 0
#define FILE_NON_DIRECTORY_FILE 0
#define OBJ_CASE_INSENSITIVE 0
#define InitializeObjectAttributes(a,b,c,d,e) ((void)(a), (void)(b))
static struct { struct { unsigned long UniqueProcess; } ClientId; } teb = {{42}};
#define NtCurrentTeb() (&teb)
static char reply, request[512];
static int waits, invalid, kept;
static const WCHAR *selected11 = L"dxmt", *selected10 = L"wined3d-zink-kosmickrisp";
static int get_env(const WCHAR *name, WCHAR *value, unsigned int size) {
    (void)size;
    if (!wcscmp(name, L"LIMEN_ROUTE_KEEP_D3D11") || !wcscmp(name, L"LIMEN_ROUTE_KEEP_D3D10")) { if (!kept) return 0; wcscpy(value, L"1"); return 1; }
    if (!wcscmp(name, L"LIMEN_API_D3D11_PROFILE")) { wcscpy(value, selected11); return 1; }
    if (!wcscmp(name, L"LIMEN_API_D3D10_PROFILE")) { wcscpy(value, selected10); return 1; }
    wcscpy(value, !wcscmp(name,L"LIMEN_ROUTE_TITLE_ID") ? L"steam-480" :
                    invalid ? L"../../bad" : L"0123456789abcdef01234567");
    return 1;
}
static int RtlDosPathNameToNtPathName_U_WithStatus(const WCHAR *a, UNICODE_STRING *b, void *c, void *d) {
    (void)a;(void)b;(void)c;(void)d; return 0;
}
static void RtlFreeUnicodeString(UNICODE_STRING *a) { (void)a; }
static int NtCreateFile(HANDLE *a, int b, OBJECT_ATTRIBUTES *c, IO_STATUS_BLOCK *d, void *e,
                       int f,int g,int mode,int h,void *i,int j) {
    (void)a;(void)b;(void)c;(void)d;(void)e;(void)f;(void)g;(void)h;(void)i;(void)j;
    return mode == FILE_OPEN && !reply;
}
static int NtWriteFile(HANDLE a,void *b,void *c,void *d,IO_STATUS_BLOCK *e,const char *data,int len,void *f,void *g) {
    (void)a;(void)b;(void)c;(void)d;(void)e;(void)f;(void)g;
    memcpy(request,data,len); request[len]=0; return 0;
}
static int NtReadFile(HANDLE a,void *b,void *c,void *d,IO_STATUS_BLOCK *e,char *data,int len,void *f,void *g) {
    (void)a;(void)b;(void)c;(void)d;(void)e;(void)len;(void)f;(void)g; *data=reply; return 0;
}
static void NtClose(HANDLE a) { (void)a; }
static void NtDelayExecution(int a, LARGE_INTEGER *b) { (void)a;(void)b; waits++; }
"""
        harness = r"""
int main(void) {
    WCHAR approved[96];
    reply='S';
    assert(limen_route_consent(L"C:\\windows\\limen\\dxvk", L"kosmickrisp", FALSE, L"LIMEN_API_D3D10_PROFILE", TRUE, approved));
    assert(strstr(request,"\"title_id\":\"steam-480\""));
    assert(strstr(request,"\"alternative\":\"dxvk-kosmickrisp\""));
    assert(strstr(request,"\"requested\":\"dxmt\""));
    assert(!wcscmp(approved, L"dxvk-kosmickrisp"));
    reply='K'; assert(!limen_route_consent(L"C:\\windows\\limen\\dxvk",L"kosmickrisp", FALSE, L"LIMEN_API_D3D10_PROFILE", TRUE, approved));
    reply=0; assert(!limen_route_consent(L"C:\\windows\\limen\\dxvk",L"kosmickrisp", FALSE, L"LIMEN_API_D3D10_PROFILE", TRUE, approved));
    assert(waits==120);
    invalid=1; reply='S'; assert(!limen_route_consent(L"C:\\windows\\limen\\dxvk",L"kosmickrisp", FALSE, L"LIMEN_API_D3D10_PROFILE", TRUE, approved));
    invalid=0; reply='S'; selected11=L"dxvk-moltenvk";
    assert(limen_route_consent(L"C:\\windows\\limen\\wined3d",L"kosmickrisp", TRUE, L"LIMEN_API_D3D10_PROFILE", TRUE, approved));
    assert(strstr(request,"\"alternative\":\"wined3d-zink-kosmickrisp\""));
    assert(strstr(request,"\"requested\":\"dxvk-moltenvk\""));
    assert(strstr(request,"\"api\":\"d3d11\""));
    selected11=L"wined3d-llvmpipe";
    assert(limen_route_consent(L"C:\\windows\\limen\\wined3d",L"lavapipe", FALSE, L"LIMEN_API_D3D11_PROFILE", FALSE, approved));
    assert(strstr(request,"\"alternative\":\"wined3d-llvmpipe\""));
    assert(strstr(request,"\"api\":\"d3d10\""));
    assert(limen_route_consent(L"C:\\windows\\limen\\dxvk",L"kosmickrisp", TRUE, L"LIMEN_API_D3D10_PROFILE", TRUE, approved));
    assert(strstr(request,"\"alternative\":\"dxvk-kosmickrisp\""));
    invalid=0; kept=1; assert(!limen_route_consent(L"C:\\windows\\limen\\dxvk",L"kosmickrisp", FALSE, L"LIMEN_API_D3D10_PROFILE", TRUE, approved));
    return 0;
}
"""
        with tempfile.TemporaryDirectory() as name:
            root = Path(name)
            source = root / 'gate.c'
            source.write_text(stubs + header[start:end] + harness)
            subprocess.run(['cc', '-Wall', '-Wextra', '-Werror', str(source), '-o', str(root / 'gate')], check=True, capture_output=True)
            subprocess.run([str(root / 'gate')], check=True, capture_output=True)

    def test_actual_c_policy(self):
        patch = (ROOT / 'patches/proton/0010-wine-per-process-d3d-routes.patch').read_text()
        header = '\n'.join(line[1:] for line in patch.splitlines()
                           if line.startswith('+') and not line.startswith('+++'))
        start = header.index('static const WCHAR *limen_choose_route(')
        end = header.index('\n}', start) + 2
        source = '#include <wchar.h>\n#include <assert.h>\ntypedef wchar_t WCHAR;\n'
        source += header[start:end]
        harness = r'''
int main(void) {
    const WCHAR *reason, *chosen;
    for (unsigned int apis = 0; apis < 8; apis++) {
        chosen = limen_choose_route(apis, L"C:\windows\limen\dxvk",
                    L"C:\windows\limen\dxmt", L"C:\windows\limen\wined3d", &reason);
        assert(wcsstr(chosen, apis & 4 ? L"\wined3d" : apis & 1 ? L"\dxvk" : L"\dxmt"));
        assert(*reason);
    }
    chosen = limen_choose_route(3, L"C:\windows\limen\wined3d",
                L"C:\windows\limen\dxvk", L"unused", &reason);
    assert(wcsstr(chosen, L"\dxvk"));
    assert(!wcscmp(reason, L"mixed-apis-d3d11-route-supports-d3d10"));
    chosen = limen_choose_route(3, L"C:\windows\limen\dxvk",
                L"C:\windows\limen\wined3d", L"unused", &reason);
    assert(wcsstr(chosen, L"\wined3d"));
    return 0;
}
'''
        source += harness.replace(chr(92), chr(92) * 2)
        compiler = shutil.which('cc')
        if not compiler:
            self.skipTest('native C compiler unavailable')
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory)
            (path / 'policy.c').write_text(source)
            subprocess.run([compiler, '-Wall', '-Wextra', '-Werror', str(path / 'policy.c'),
                            '-o', str(path / 'policy')], check=True, capture_output=True)
            subprocess.run([str(path / 'policy')], check=True, capture_output=True)


if __name__ == '__main__':
    unittest.main()

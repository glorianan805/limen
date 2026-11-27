#!/usr/bin/env python3
"""Curator-only shader package format and publication, paired with limen-core.

Packages are uncompressed, bounded byte streams, not tar/zip files. Paths are
allowlisted; every member and the exact manifest/index bytes are authenticated.
The private signing key is read only by OpenSSL at the developer key path.
"""
import argparse
import base64
import hashlib
import json
import os
from pathlib import Path
import re
import runpy
import shutil
import struct
import subprocess
import sys
import tempfile
import urllib.parse
import contextlib

ROOT = Path(__file__).resolve().parents[1]
KEY = Path.home() / "Library/Application Support/LimenDeveloper/shader-signing.key"
PUBLIC = ROOT / "config/shader-signing.pub"
KEY_ID = "limen-shaders-1"
MAGIC = b"LMNSHDR1"
MAX_PACKAGE = 256 * 1024**2
MAX_MANIFEST = 1024**2
SERVICE = "https://limen-telemetry.jilrot.workers.dev"
BUCKET = "limen-telemetry-raw"
OPENSSL = "/opt/homebrew/bin/openssl"


def digest(path):
    h = hashlib.sha256()
    with Path(path).open("rb") as source:
        for chunk in iter(lambda: source.read(1024**2), b""):
            h.update(chunk)
    return h.hexdigest()


def canonical(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=True).encode()


def strict_json(data):
    def pairs(items):
        result = {}
        for k, v in items:
            if k in result:
                raise ValueError("duplicate JSON key")
            result[k] = v
        return result
    return json.loads(data, object_pairs_hook=pairs)


def fields(value, names):
    if not isinstance(value, dict) or set(value) != set(names.split()):
        raise ValueError("unexpected document fields")


def valid_key(key):
    fields(key, "steam_app_id build_id route codegen_identity converter_sha256 translator_revision venus_revision transport_revision device_profile_sha256 runtime_sha256")
    if type(key["steam_app_id"]) is not int or not 0 < key["steam_app_id"] <= 0xffffffff or key["steam_app_id"] == 480:
        raise ValueError("invalid title")
    if not isinstance(key["build_id"],str) or not re.fullmatch(r"[0-9]{1,24}", key["build_id"]) or not isinstance(key["route"],str) or key["route"] not in {"dxvk-kosmickrisp", "vkd3d-proton-kosmickrisp", "venus-kosmickrisp"}:
        raise ValueError("unsupported build/route")
    for name in ("codegen_identity", "converter_sha256", "translator_revision", "venus_revision", "transport_revision", "device_profile_sha256", "runtime_sha256"):
        if not isinstance(key[name],str) or not re.fullmatch(r"[a-f0-9]{40}" if name.endswith("revision") else r"[a-f0-9]{64}", key[name]):
            raise ValueError("invalid component identity")


def valid_path(name):
    return isinstance(name,str) and bool(re.fullmatch(r"recordings/[0-9a-f]{64}/(?:profile\.json|complete\.json|recording\.foz)|air/mesa_shader_cache/[0-9a-f]{2}/[0-9a-f]{62}", name))


def sign(payload, key=KEY):
    if key.stat().st_mode & 0o077 or key.is_symlink():
        raise ValueError("signing key must be a regular private 0600 file")
    with tempfile.TemporaryDirectory(prefix="limen-shader-sign-") as temp:
        source = Path(temp) / "payload"
        source.write_bytes(payload)
        signature = subprocess.check_output([OPENSSL, "pkeyutl", "-sign", "-rawin", "-inkey", str(key), "-in", str(source)])
    return canonical(dict(schema_version=1, key_id=KEY_ID, payload=base64.b64encode(payload).decode(), signature=base64.b64encode(signature).decode()))


def verify_document(data, public=PUBLIC):
    if len(data) > MAX_MANIFEST * 2:
        raise ValueError("document too large")
    signed = strict_json(data)
    fields(signed, "schema_version key_id payload signature")
    if type(signed["schema_version"]) is not int or signed["schema_version"] != 1 or signed["key_id"] != KEY_ID:
        raise ValueError("wrong signing identity")
    payload = base64.b64decode(signed["payload"], validate=True)
    signature = base64.b64decode(signed["signature"], validate=True)
    raw_key = base64.b64decode(public.read_text().strip(), validate=True)
    if len(payload) > MAX_MANIFEST or len(signature) != 64 or len(raw_key) != 32:
        raise ValueError("invalid signed document")
    with tempfile.TemporaryDirectory(prefix="limen-shader-verify-") as temp:
        t = Path(temp)
        (t / "public.der").write_bytes(bytes.fromhex("302a300506032b6570032100") + raw_key)
        (t / "payload").write_bytes(payload)
        (t / "signature").write_bytes(signature)
        result = subprocess.run([OPENSSL,"pkeyutl","-verify","-rawin","-pubin","-keyform","DER","-inkey",str(t/"public.der"),"-in",str(t/"payload"),"-sigfile",str(t/"signature")],capture_output=True)
        if result.returncode:
            raise ValueError("shader signature rejected")
    return strict_json(payload)


SHARE_RULES = ROOT / "config/share-privacy-rules.json"


def scan(paths):
    # The app's upload check (shader_hygiene.rs): the same rules over the
    # UTF-8 and both UTF-16 views, plus the account name. Fail, never waive.
    rules = [re.compile(pattern) for pattern in json.loads(SHARE_RULES.read_text()).values()]
    personal = os.environ.get("USER", "")
    personal = personal if len(personal) >= 3 and personal != "limen" else ""
    files = [item for path in map(Path, paths)
             for item in ([path] if not path.is_dir() else sorted(path.rglob("*")))
             if item.is_file() and not item.is_symlink()]
    for path in files:
        data = path.read_bytes()
        views = [data.decode("utf-8", "replace")]
        views += [data[offset:len(data) - (len(data) - offset) % 2].decode(codec, "replace")
                  for offset in (0, 1) for codec in ("utf-16-le", "utf-16-be")]
        if any(rule.search(view) for rule in rules for view in views) or (
                personal and any(personal in view for view in views)):
            raise ValueError("privacy check rejected shader data")


def verify(package, expected=None, public=PUBLIC, hygiene=True):
    package = Path(package)
    if package.is_symlink() or not package.is_file() or not 12 < package.stat().st_size <= MAX_PACKAGE:
        raise ValueError("invalid package file")
    with package.open("rb") as source:
        header = source.read(12)
        if header[:8] != MAGIC:
            raise ValueError("unsupported package format")
        length, = struct.unpack("<I", header[8:])
        if length > MAX_MANIFEST * 2:
            raise ValueError("manifest too large")
        manifest = verify_document(source.read(length), public)
        fields(manifest, "schema_version document_type key pipeline_count files")
        if type(manifest["schema_version"]) is not int or manifest["schema_version"] != 1 or manifest["document_type"] != "shader-package":
            raise ValueError("wrong package manifest")
        if type(manifest['pipeline_count']) is not int or not 0<manifest['pipeline_count']<=1000000:
            raise ValueError('invalid pipeline count')
        valid_key(manifest["key"])
        if expected is not None and manifest["key"] != expected:
            raise ValueError("package key mismatch")
        if not isinstance(manifest['files'],list) or not 0 < len(manifest["files"]) <= 65536:
            raise ValueError("member count")
        seen, offsets = set(), []
        for member in manifest["files"]:
            fields(member, "path size sha256")
            name, size = member["path"], member["size"]
            if not valid_path(name) or name in seen or type(size) is not int or not 0 < size <= MAX_PACKAGE or not isinstance(member['sha256'],str) or not re.fullmatch(r"[a-f0-9]{64}",member["sha256"]):
                raise ValueError("unsafe package member")
            seen.add(name); offsets.append(source.tell())
            h = hashlib.sha256(); remaining = size
            while remaining:
                chunk = source.read(min(65536, remaining))
                if not chunk:
                    raise ValueError("truncated package")
                h.update(chunk); remaining -= len(chunk)
            if h.hexdigest() != member["sha256"]:
                raise ValueError("member hash mismatch")
        if source.read(1):
            raise ValueError("trailing package bytes")
    if hygiene:
        # Scan decoded members, not a base64 envelope or an unknown extension.
        with tempfile.TemporaryDirectory(prefix="limen-shader-scan-") as temp, package.open("rb") as source:
            for n, (member, offset) in enumerate(zip(manifest["files"], offsets)):
                source.seek(offset)
                target=Path(temp)/str(n)
                with target.open("wb") as out:
                    remaining=member["size"]
                    while remaining:
                        chunk=source.read(min(65536,remaining));out.write(chunk);remaining-=len(chunk)
            scan([Path(temp)])
    return manifest, offsets


def pipeline_count(path):
    helper=runpy.run_path(str(ROOT/'guest/runtime/limen-shader-cache'))
    helper['validate_recording'](path,bound=True)
    total=0
    with path.open('rb') as source:
        source.read(16)
        while header:=source.read(56):
            total+=int(header[:24],16) in (6,7)
            source.seek(struct.unpack_from('<I',header,40)[0],1)
    return total

@contextlib.contextmanager
def merge_recordings(sources):
    """Merge raw private captures only when their enabled devices agree.

    Identical resource keys are copied once; conflicting bytes fail closed.
    This is file framing only. Actual parser/replay stays inside the guest.
    """
    with tempfile.TemporaryDirectory(prefix='limen-shader-merge-') as temporary:
        target=Path(temporary);primary=sources[0]
        def device(path):
            value=strict_json((path/'profile.json').read_bytes())
            return {k:v for k,v in value.items() if k not in ('session','process')}
        expected=device(primary);keys={};size=16;entries=0
        for folder in sources:
            if device(folder)!=expected:raise ValueError('cannot merge different enabled device profiles')
            pipeline_count(folder/'recording.foz')
        shutil.copyfile(primary/'profile.json',target/'profile.json')
        with (target/'recording.foz').open('wb') as out:
            out.write(b'\x81FOSSILIZEDB\0\0\0\x06')
            for folder in sources:
                with (folder/'recording.foz').open('rb') as source:
                    source.read(16)
                    while header:=source.read(56):
                        stored=struct.unpack_from('<I',header,40)[0]
                        if stored>128*1024**2:raise ValueError('recording member too large')
                        payload=source.read(stored);entry=header+payload;identity=hashlib.sha256(entry).digest();key=header[:40].lower()
                        if key in keys:
                            if keys[key]!=identity:raise ValueError('conflicting shader resource key')
                            continue
                        size+=len(entry)
                        if size>128*1024**2:raise ValueError('merged recording too large')
                        keys[key]=identity;out.write(entry);entries+=1
        receipt=strict_json((primary/'complete.json').read_bytes())
        if receipt.get('closed') is not True:raise ValueError('capture is not closed')
        receipt.update(database_bytes=size,database_entries=entries,coverage='curator-merged-replay-required')
        (target/'complete.json').write_bytes(canonical(receipt))
        yield target

def build(key, recordings, air, output, pipelines=None):
    if isinstance(recordings,list):
        if len(recordings)>32:raise ValueError('too many capture inputs')
        with merge_recordings(recordings) as merged:return build(key,merged,air,output,pipelines)
    valid_key(key)
    actual=pipeline_count(recordings/'recording.foz')
    if not actual or (pipelines is not None and pipelines!=actual):raise ValueError('pipeline count differs from recording')
    files = []
    profile = key["device_profile_sha256"]
    for name in ("profile.json", "complete.json", "recording.foz"):
        source = recordings/name
        if source.is_symlink() or not source.is_file():
            raise ValueError("closed recording set required")
        files.append((f"recordings/{profile}/{name}",source))
    if digest(recordings/"profile.json") != profile:
        raise ValueError("device profile hash mismatch")
    for source in sorted(air.glob("mesa_shader_cache/*/*")):
        if source.is_file() and not source.is_symlink():
            name="air/"+source.relative_to(air).as_posix()
            if valid_path(name):files.append((name,source))
    if len(files) == 3:
        raise ValueError("package needs prepared AIR, not only recordings")
    scan([p for _,p in files])
    members=[dict(path=n,size=p.stat().st_size,sha256=digest(p)) for n,p in files]
    manifest=dict(schema_version=1,document_type="shader-package",key=key,pipeline_count=actual,files=members)
    signed=sign(canonical(manifest))
    if len(signed)>MAX_MANIFEST*2 or 12+len(signed)+sum(m["size"] for m in members)>MAX_PACKAGE:
        raise ValueError("package exceeds bounds")
    output.parent.mkdir(parents=True,exist_ok=True)
    if output.exists():raise ValueError("output exists")
    with output.open("xb") as out:
        out.write(MAGIC+struct.pack("<I",len(signed))+signed)
        for _,path in files:
            with path.open("rb") as src:shutil.copyfileobj(src,out,65536)
    verify(output,key)
    return manifest


def get(path, token=None):
    # Match the shipped app's TLS path; Python's default client is rejected by
    # the service edge on some developer hosts. Never follow redirects.
    with tempfile.TemporaryDirectory(prefix="limen-shader-index-") as temp:
        target=Path(temp)/"document"
        command=["/usr/bin/curl","--disable","--silent","--proto","=https","--max-redirs","0","--connect-timeout","5","--max-time","30","--max-filesize",str(MAX_MANIFEST*2),"--output",str(target),"--write-out","%{http_code}"]
        if token:command+=['--header','@-']
        result=subprocess.run(command+[SERVICE+path],input=(('Authorization: Bearer '+token+'\n') if token else '').encode(),capture_output=True,check=True)
        status=int(result.stdout)
        if status!=200:raise urllib.error.HTTPError(SERVICE+path,status,"service download rejected",None,None)
        data=target.read_bytes()
        if len(data)>MAX_MANIFEST*2:raise ValueError("service document too large")
        return data


def wrangler(*args):
    subprocess.run([str(ROOT/"services/telemetry/node_modules/.bin/wrangler"),*args],cwd=ROOT/"services/telemetry",check=True)


def publish(package):
    manifest,_=verify(package)
    entry=dict(key=manifest["key"],size=package.stat().st_size,sha256=digest(package),pipeline_count=manifest["pipeline_count"])
    try:index=verify_document(get("/v1/shaders/index"))
    except urllib.error.HTTPError as error:
        if error.code != 404:raise
        index=dict(schema_version=1,document_type="shader-index",packages=[])
    fields(index,"schema_version document_type packages")
    index["packages"]=[p for p in index["packages"] if 'runtime_sha256' in p['key'] and p["key"]!=entry["key"]]+[entry]
    if len(index["packages"])>2000:raise ValueError("index full")
    # Publish immutable content first, then the signed index. Never serve uploads.
    wrangler("r2","object","put",f"{BUCKET}/shader-packages/packages/{entry['sha256']}","--file",str(package.resolve()),"--remote")
    with tempfile.TemporaryDirectory(prefix="limen-shader-index-") as temp:
        path=Path(temp)/"index.json";path.write_bytes(sign(canonical(index)))
        wrangler("r2","object","put",f"{BUCKET}/shader-packages/index.json","--file",str(path),"--content-type","application/json","--remote")
    print(json.dumps(entry))


def import_upload(source,output):
    """An unsigned quarantine stream can only become private curator inputs."""
    if source.is_symlink() or not 12<source.stat().st_size<=64*1024**2:raise ValueError('invalid upload bounds')
    with source.open('rb') as stream:
        header=stream.read(12)
        if header[:8]!=b'LMNSUPL1':raise ValueError('invalid upload format')
        length,=struct.unpack('<I',header[8:])
        if length>16384:raise ValueError('upload metadata too large')
        metadata=strict_json(stream.read(length));fields(metadata,'schema_version steam_app_id build_id route profile_sha256 files')
        if (type(metadata['schema_version']) is not int or metadata['schema_version']!=1 or type(metadata['steam_app_id']) is not int or not 0<metadata['steam_app_id']<=0xffffffff or metadata['steam_app_id']==480 or not isinstance(metadata['build_id'],str) or not re.fullmatch('[0-9]{1,24}',metadata['build_id']) or not isinstance(metadata['route'],str) or metadata['route'] not in {'dxvk-kosmickrisp','vkd3d-proton-kosmickrisp','venus-kosmickrisp'} or not isinstance(metadata['files'],list) or len(metadata['files'])!=3 or not isinstance(metadata['profile_sha256'],str) or not re.fullmatch('[a-f0-9]{64}',metadata['profile_sha256'])):raise ValueError('invalid upload identity')
        output.parent.mkdir(parents=True,exist_ok=True,mode=0o700)
        if output.exists():raise ValueError('import output exists')
        with tempfile.TemporaryDirectory(prefix='limen-shader-import-',dir=output.parent) as temporary:
            stage=Path(temporary)
            for member,name in zip(metadata['files'],('profile.json','complete.json','recording.foz')):
                fields(member,'path size sha256')
                if member['path']!=name or type(member['size']) is not int or not 0<member['size']<=64*1024**2:raise ValueError('unsafe upload member')
                h=hashlib.sha256();remaining=member['size']
                with (stage/name).open('xb') as out:
                    while remaining:
                        data=stream.read(min(65536,remaining))
                        if not data:raise ValueError('truncated upload')
                        out.write(data);h.update(data);remaining-=len(data)
                if h.hexdigest()!=member['sha256']:raise ValueError('upload member hash mismatch')
            if stream.read(1):raise ValueError('upload trailing bytes')
            if digest(stage/'profile.json')!=metadata['profile_sha256']:raise ValueError('upload profile differs')
            profile=strict_json((stage/'profile.json').read_bytes());receipt=strict_json((stage/'complete.json').read_bytes())
            if (not isinstance(profile,dict) or not isinstance(receipt,dict) or profile.get('origin')!='limen-vkCreateDevice-capture-v2' or profile.get('synthetic') is not False or receipt.get('origin')!='limen-fossilize-device-capture-v1' or receipt.get('closed') is not True):raise ValueError('upload lacks an exact captured device')
            helper=runpy.run_path(str(ROOT/'guest/runtime/limen-shader-cache'))
            helper['validate_recording'](stage/'recording.foz',bound=True)
            scan([stage])
            output.mkdir(mode=0o700)
            for name in ('profile.json','complete.json','recording.foz'):shutil.copyfile(stage/name,output/name);(output/name).chmod(0o600)
            (output/'quarantine.json').write_bytes(canonical(dict(metadata,untrusted=True,needs_guest_rebuild=True)))
    return metadata


def import_uploads(output):
    secret=Path.home()/'Library/Application Support/LimenDeveloper/telemetry-admin-token'
    if secret.stat().st_mode&0o077 or secret.is_symlink():raise ValueError('admin token must be a private regular file')
    token=secret.read_text().strip()
    if not 32<=len(token)<=512 or any(ord(c)<32 for c in token):raise ValueError('invalid admin token')
    cursor=None;count=0
    while True:
        listing=strict_json(get('/v1/admin/shaders/uploads'+(('?cursor='+urllib.parse.quote(cursor,safe='')) if cursor else ''),token))
        for item in listing['uploads']:
            key=item['key']
            if not re.fullmatch(r'shader-uploads/[0-9]{4}-[0-9]{2}-[0-9]{2}/[0-9a-f-]{36}',key) or not 12<item['size']<=64*1024**2:continue
            target=output/key.rsplit('/',1)[1]
            if target.exists():continue
            with tempfile.TemporaryDirectory(prefix='limen-quarantine-') as temporary:
                source=Path(temporary)/'recording.upload'
                wrangler('r2','object','get',BUCKET+'/'+key,'--file',str(source),'--remote')
                try:metadata=import_upload(source,target)
                except ValueError as error:print(json.dumps(dict(upload=key,rejected=str(error))));continue
                print(json.dumps(dict(upload=key,steam_app_id=metadata['steam_app_id'],build_id=metadata['build_id'],state='quarantined; rebuild in guest before publication')));count+=1
        cursor=listing.get('cursor')
        if not cursor:break
    return count


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    commands=parser.add_subparsers(dest="command",required=True)
    b=commands.add_parser("build");b.add_argument("appid",type=int);b.add_argument("--key",type=Path,required=True);b.add_argument("--recordings",type=Path,nargs='+',required=True);b.add_argument("--air",type=Path,required=True);b.add_argument("--output",type=Path,required=True);b.add_argument("--pipelines",type=int)
    for command in ("verify","publish"):
        p=commands.add_parser(command);p.add_argument("package",type=Path)
    p=commands.add_parser('install');p.add_argument('package',type=Path);p.add_argument('--application-support-root',type=Path,required=True);p.add_argument('--app',type=Path,required=True)
    p=commands.add_parser('import-uploads');p.add_argument('--output',type=Path,required=True)
    p=commands.add_parser('prepare');p.add_argument('games',type=int,nargs='+');p.add_argument('--source-state',type=Path,required=True);p.add_argument('--app',type=Path,required=True);p.add_argument('--runtime-package',type=Path,required=True);p.add_argument('--components',type=Path,required=True);p.add_argument('--output',type=Path,required=True);p.add_argument('--seconds',type=int,default=180);p.add_argument('--resume',action='store_true')
    commands.add_parser("requests");commands.add_parser("status")
    args=parser.parse_args()
    if args.command=="build":
        key=strict_json(args.key.read_bytes())
        if key["steam_app_id"]!=args.appid:raise ValueError("title differs from key")
        build(key,args.recordings,args.air,args.output,args.pipelines)
        print(json.dumps(dict(package=str(args.output),bytes=args.output.stat().st_size,sha256=digest(args.output))))
    elif args.command=="verify":print(json.dumps(verify(args.package)[0]))
    elif args.command=="publish":publish(args.package)
    elif args.command=='install':
        verify(args.package)
        subprocess.run([str((args.app/'Contents/MacOS/Limen').resolve()),'--install-shader-package',str(args.package.resolve()),str(args.application_support_root.resolve())],check=True)
    elif args.command=='import-uploads':import_uploads(args.output.resolve())
    elif args.command=='prepare':
        from shader_prepare import prepare
        prepare(args.games,args.source_state,args.app,args.runtime_package,args.components,args.output,args.seconds,args.resume)
    else:
        path="/v1/requests" if args.command=="requests" else "/v1/shaders/index"
        print(get(path).decode())


if __name__=="__main__":
    try:main()
    except (ValueError,OSError,subprocess.CalledProcessError) as error:
        print(f"Shader operation failed: {type(error).__name__}: {error}",file=sys.stderr);raise SystemExit(1)

import base64
import hashlib
import json
from pathlib import Path
import struct
import subprocess
import tempfile
import unittest
import shader_packages as shaders


class ShaderPackages(unittest.TestCase):
    def setUp(self):
        self.temp=tempfile.TemporaryDirectory()
        self.root=Path(self.temp.name)
        self.key=self.root/'key.pem'
        with self.key.open('wb') as out:
            subprocess.run([shaders.OPENSSL,'genpkey','-algorithm','ED25519'],stdout=out,check=True)
        self.key.chmod(0o600)
        raw=subprocess.check_output([shaders.OPENSSL,'pkey','-in',str(self.key),'-pubout','-outform','DER'])
        self.public=self.root/'public';self.public.write_bytes(base64.b64encode(raw[-32:]))
        self.package=self.root/'test.limenshaders'
        self.identity=dict(steam_app_id=570,build_id='123',route='dxvk-kosmickrisp',codegen_identity='a'*64,converter_sha256='b'*64,translator_revision='c'*40,venus_revision='d'*40,transport_revision='e'*40,device_profile_sha256='f'*64,runtime_sha256='1'*64)
    def tearDown(self):
        self.temp.cleanup()
    def package_for(self,path=None,data=b'AIR\x00payload',extra=b'',size=None):
        member=dict(path=path or 'air/mesa_shader_cache/aa/'+'a'*62,size=len(data) if size is None else size,sha256=hashlib.sha256(data).hexdigest())
        manifest=dict(schema_version=1,document_type='shader-package',key=self.identity,pipeline_count=1,files=[member])
        signed=shaders.sign(shaders.canonical(manifest),self.key)
        self.package.write_bytes(shaders.MAGIC+struct.pack('<I',len(signed))+signed+data+extra)
        return manifest
    def test_signatures_streaming_hashes_and_exact_keys(self):
        expected=self.package_for()
        self.assertEqual(shaders.verify(self.package,self.identity,self.public,hygiene=False)[0],expected)
        with self.assertRaises(ValueError):shaders.verify(self.package,{**self.identity,'build_id':'456'},self.public,hygiene=False)
        with self.assertRaises(ValueError):shaders.verify(self.package,self.identity,shaders.PUBLIC,hygiene=False)
        b=self.package.read_bytes();self.package.write_bytes(b[:-1]+b'!')
        with self.assertRaises(ValueError):shaders.verify(self.package,self.identity,self.public,hygiene=False)
    def test_unsafe_paths_trailing_bytes_and_unbounded_sizes(self):
        for path in ['../x','/x','recordings/a/profile.json','air/mesa_shader_cache/index','air/aa/link']:
            self.package_for(path=path)
            with self.subTest(path=path),self.assertRaises(ValueError):shaders.verify(self.package,self.identity,self.public,hygiene=False)
        self.package_for(extra=b'x')
        with self.assertRaises(ValueError):shaders.verify(self.package,self.identity,self.public,hygiene=False)
        self.package_for(size=shaders.MAX_PACKAGE+1)
        with self.assertRaises(ValueError):shaders.verify(self.package,self.identity,self.public,hygiene=False)
    def test_no_loose_json_or_world_readable_private_key(self):
        with self.assertRaises(ValueError):shaders.strict_json(b'{"a":1,"a":2}')
        self.key.chmod(0o644)
        with self.assertRaises(ValueError):shaders.sign(b'hello',self.key)
    def test_identity_types_fail_as_invalid_input(self):
        for field in self.identity:
            with self.subTest(field=field),self.assertRaises(ValueError):shaders.valid_key({**self.identity,field:[]})


if __name__=='__main__':unittest.main()

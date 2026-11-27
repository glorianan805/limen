"""Run the patched DXVK methods with controlled device/cache results.

This tests admission, specialization, retries and errors, not GPU output.
GPU readback is covered by d3d11_compute_at_load.c on the real guest route.
"""
from pathlib import Path
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
PATCH = ROOT / 'patches/dxvk/0001-compute-precompile-without-gpl.patch'


def method(text, name):
    start = text.index('  ', text.index(name) - 70)
    # Signatures in this file are single-line. Avoid depending on line numbers.
    start = text.rfind('\n', 0, text.index(name)) + 1
    return text[start:text.index('\n  }', start) + 4]


class ComputeAtLoadTests(unittest.TestCase):
    def test_specialized_first_use_preserves_state_and_reuses_variants(self):
        source = ROOT/'build/upstream/proton/dxvk/src/dxvk/dxvk_compute.cpp'
        text = source.read_text()
        start = text.index('  VkPipeline DxvkComputePipeline::getPipelineHandle(')
        body = text[start:text.index('\n  }', start)+4]
        prelude = r'''
#include <cassert>
#include <mutex>
#include <optional>
#define unlikely(x) (x)
namespace dxvk {using mutex=std::mutex;}
using VkPipeline=unsigned;
struct DxvkComputePipelineStateInfo {unsigned value;};
struct DxvkComputePipelineInstance {unsigned handle=0;};
struct Library {struct Handle {unsigned handle;}; unsigned result=0,calls=0;
 Handle acquirePipelineHandle(){calls++;return {result};} };
struct DxvkComputePipeline {
 Library* m_library; std::optional<unsigned> m_libraryHandle; std::mutex m_mutex;
 unsigned compiled=0,last=0; DxvkComputePipelineInstance instances[2];
 VkPipeline getPipelineHandle(const DxvkComputePipelineStateInfo&);
 DxvkComputePipelineInstance* findInstance(const DxvkComputePipelineStateInfo&s){
  return instances[s.value].handle?&instances[s.value]:nullptr;}
 DxvkComputePipelineInstance* createInstance(const DxvkComputePipelineStateInfo&s){
  compiled++;last=s.value;instances[s.value].handle=100+s.value;return &instances[s.value];}
};
'''
        control = r'''
int main(){ Library library; DxvkComputePipeline p{&library};
 assert(p.getPipelineHandle({1})==101 && p.last==1 && p.compiled==1);
 assert(p.getPipelineHandle({1})==101 && p.compiled==1);
 assert(p.getPipelineHandle({0})==100 && p.last==0 && p.compiled==2);
 assert(library.calls==1); // null standalone handle remembered, state variants retained
}
'''
        with tempfile.TemporaryDirectory() as tmp:
            path=Path(tmp);code=path/'specialized.cpp';code.write_text(prelude+body+control)
            subprocess.run(['c++','-std=c++17','-Wall','-Wextra',
                '-Wno-missing-field-initializers',str(code),'-o',str(path/'test')],check=True)
            subprocess.run([str(path/'test')],check=True)

    def test_actual_admission_and_retry_methods_on_both_pins(self):
        for source in ['build/upstream/proton/dxvk',
                       'build/upstream/proton-fex-2610-candidate/dxvk',
                       'build/upstream/dxvk-compat-3.1.1']:
            with self.subTest(source=source), tempfile.TemporaryDirectory() as tmp:
                path = Path(tmp)
                with (path/'source.tar').open('wb') as archive:
                    subprocess.run(['git', '-C', str(ROOT/source), 'archive', 'HEAD'],
                        stdout=archive, check=True)
                subprocess.run(['tar', '-xf', str(path/'source.tar'), '-C', tmp], check=True)
                subprocess.run(['git', 'apply', str(PATCH)], cwd=tmp, check=True)
                text = (path/'src/dxvk/dxvk_shader.cpp').read_text()
                admission = method(text, 'bool DxvkShaderPipelineLibrary::canCreatePipelineLibrary()')
                # Keep the full graphics branch in the compiled control too.
                single = method(text, 'bool DxvkShaderPipelineLibrary::canCreatePipelineLibraryForShader(')
                retry = method(text, 'DxvkShaderPipelineLibraryHandle DxvkShaderPipelineLibrary::compileShaderPipelineLocked()')
                prelude = r'''
#include <cassert>
#include <cstdint>
#include <utility>
#include <vector>
enum { VK_SHADER_STAGE_VERTEX_BIT=1, VK_SHADER_STAGE_TESSELLATION_CONTROL_BIT=2,
 VK_SHADER_STAGE_TESSELLATION_EVALUATION_BIT=4, VK_SHADER_STAGE_GEOMETRY_BIT=8,
 VK_SHADER_STAGE_FRAGMENT_BIT=16, VK_SHADER_STAGE_COMPUTE_BIT=32,
 MaxNumSpecConstants=12, VK_NULL_HANDLE=0,
 VK_PIPELINE_CREATE_2_FAIL_ON_PIPELINE_COMPILE_REQUIRED_BIT=256 };
enum class Tristate { Auto, True, False };
enum class DxvkShaderFlag { HasTransformFeedback, ExportsPosition, SemanticIo };
struct Flags { unsigned value=0; bool test(DxvkShaderFlag f)const{return value&(1u<<unsigned(f));} };
struct Meta { unsigned stage=32, specConstantMask=0, patchVertexCount=0; Flags flags; int inputs=0,outputs=0; };
struct DxvkShader { Meta data; const Meta& metadata()const{return data;} };
struct Key { std::vector<DxvkShader*> shaders;
 unsigned getShaderCount()const{return shaders.size();}
 DxvkShader* getShader(unsigned i)const{return shaders.at(i);}
 DxvkShader* findShader(unsigned stage)const{for(auto*s:shaders)if(s->data.stage==stage)return s;return nullptr;} };
struct Config { Tristate enableComputePipelineLibrary=Tristate::Auto; };
struct Device { Config options; bool gpl=false;
 const Config& config()const{return options;} bool canUseGraphicsPipelineLibrary()const{return gpl;} };
struct DxvkShaderIo { static bool checkStageCompatibility(unsigned,int,unsigned,int,bool){return true;} };
struct DxvkShaderPipelineLibraryHandle { unsigned handle=0,flags=0; };
struct Manager { struct {unsigned numComputePipelines=0,numGraphicsLibraries=0;}m_stats; };
struct DxvkShaderPipelineLibrary {
 Device* m_device; Manager* m_manager; Key m_shaders; bool m_compiledOnce=false;
 bool cache=false, fail=false; unsigned decoded=0,notified=0; std::vector<unsigned> attempts;
 unsigned getShaderStages()const{unsigned stages=0;for(auto*s:m_shaders.shaders)stages|=s->data.stage;return stages;}
 bool canCreatePipelineLibrary()const;
 bool canCreatePipelineLibraryForShader(DxvkShader&,bool)const;
 DxvkShaderPipelineLibraryHandle compileShaderPipelineLocked();
 void compileShaders(){decoded++;} void notifyLibraryCompile(){notified++;}
 bool canUsePipelineCacheControl()const{return cache;}
 DxvkShaderPipelineLibraryHandle compileShaderPipeline(unsigned flags){
  attempts.push_back(flags); return {(!fail && !flags)?99u:0u,flags}; }
};
'''
                control = r'''
int main(){
 Device d; Manager m; DxvkShader cs; DxvkShaderPipelineLibrary l{&d,&m,{{&cs}}};
 assert(!l.canCreatePipelineLibrary()); // historical GPL-off behaviour
 d.options.enableComputePipelineLibrary=Tristate::True;
 assert(l.canCreatePipelineLibrary());
 for(unsigned mask: {1u,1u<<MaxNumSpecConstants}) {
  cs.data.specConstantMask=mask; assert(!l.canCreatePipelineLibrary()); }
 cs.data.specConstantMask=0;
 d.options.enableComputePipelineLibrary=Tristate::False; d.gpl=true;
 assert(!l.canCreatePipelineLibrary());
 d.options.enableComputePipelineLibrary=Tristate::Auto;
 assert(l.canCreatePipelineLibrary());
 // The option never bypasses graphics GPL or missing-stage checks.
 cs.data.stage=VK_SHADER_STAGE_GEOMETRY_BIT;
 for(auto mode:{Tristate::True,Tristate::Auto,Tristate::False}) {
  d.options.enableComputePipelineLibrary=mode; assert(!l.canCreatePipelineLibrary()); }
 cs.data.stage=32; d.gpl=false; d.options.enableComputePipelineLibrary=Tristate::True;
 auto first=l.compileShaderPipelineLocked(); assert(first.handle==99);
 assert(m.m_stats.numComputePipelines==1 && l.notified==1 && l.attempts.size()==1);
 l.cache=true; auto retry=l.compileShaderPipelineLocked(); assert(retry.handle==99);
 assert(l.attempts.size()==3 && l.attempts[1]==256 && l.attempts[2]==0);
 assert(m.m_stats.numComputePipelines==1); // repeat does not inflate stats
 l.fail=true; auto failed=l.compileShaderPipelineLocked(); assert(!failed.handle);
 assert(l.attempts.size()==5); // cache miss retried and failure stays null
 cs.data.specConstantMask=1; auto slow=l.compileShaderPipelineLocked();
 assert(!slow.handle && l.attempts.size()==5); // no default-specialization create
}
'''
                code = path/'control.cpp'
                code.write_text(prelude+admission+single+retry+control)
                subprocess.run(['c++', '-std=c++17', '-Wall', '-Wextra',
                    '-Wno-missing-field-initializers', str(code), '-o', str(path/'control')], check=True)
                subprocess.run([str(path/'control')], check=True)


if __name__ == '__main__':
    unittest.main()

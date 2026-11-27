"""Execute the pinned DXVK lifetime method, including a last-ref revival."""
from pathlib import Path
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]


class DxvkCacheLifetimeTests(unittest.TestCase):
    SOURCE = 'build/upstream/proton/dxvk'
    REVISION = 'a6764047e587178283fcde4073ae6e1410af594f'
    PATCH = '0008-dxvk-flush-cache-on-last-reference.patch'

    def test_partial_writer_batch_reaches_disk_while_device_stays_alive(self):
        original = subprocess.check_output(['git','-C',str(ROOT/self.SOURCE),
            'show',self.REVISION+':src/dxvk/dxvk_shader_cache.cpp'],text=True)
        prelude = r'''
#include <atomic>
#include <chrono>
#include <condition_variable>
#include <memory>
#include <mutex>
#include <queue>
#include <thread>
#include <vector>
template<typename T> using Rc=std::shared_ptr<T>;
template<typename T,size_t N> struct small_vector:std::vector<T> { small_vector(){this->reserve(N);} };
struct DxvkIrShader {};
namespace env { void setThreadName(const char*){} }
struct Logger { static void err(const char*){} };
struct File { void flush(){} };
class DxvkShaderCache {
public:
 std::mutex m_writeMutex, m_fileMutex, oracleMutex;
 std::condition_variable m_writeCond, oracle;
 std::queue<Rc<DxvkIrShader>> m_writeQueue;
 File m_binFile, m_lutFile;
 enum class Status { CacheDisabled }; Status m_status{};
 unsigned writes=0;
 bool writeShaderToCache(DxvkIrShader&) {
  std::lock_guard lock(oracleMutex); writes++; oracle.notify_all(); return true;
 }
 void runWriter();
};
'''
        control = r'''
int main(){
 DxvkShaderCache cache;
 cache.m_writeQueue.push(std::make_shared<DxvkIrShader>());
 std::thread worker([&]{cache.runWriter();});
 bool drained;
 {std::unique_lock lock(cache.oracleMutex);
  drained=cache.oracle.wait_for(lock,std::chrono::seconds(1),[&]{return cache.writes==1;});}
 {std::unique_lock lock(cache.m_writeMutex); cache.m_writeQueue.push(nullptr); cache.m_writeCond.notify_one();}
 worker.join();
 return drained?0:1;
}
'''
        with tempfile.TemporaryDirectory() as temporary:
            directory=Path(temporary)
            source=directory/'src/dxvk/dxvk_shader_cache.cpp';source.parent.mkdir(parents=True)
            source.write_text(original)
            subprocess.run(['git','apply',str(ROOT/'patches/proton'/self.PATCH)],cwd=directory,check=True)
            for phase,text,expected in [('before',original,1),('after',source.read_text(),0)]:
                start=text.index('  void DxvkShaderCache::runWriter()')
                method=text[start:text.index('\n  }',start)+4]
                code=directory/(phase+'.cpp');binary=directory/phase;code.write_text(prelude+method+control)
                subprocess.run(['c++','-std=c++17','-Wall','-Wextra','-Werror','-pthread',str(code),'-o',str(binary)],check=True)
                self.assertEqual(subprocess.run([str(binary)],timeout=5).returncode,expected)

    def test_last_reference_and_revival_before_after(self):
        original = subprocess.check_output(['git','-C',str(ROOT/self.SOURCE),
            'show',self.REVISION+':src/dxvk/dxvk_shader_cache.cpp'],text=True)
        start = original.index('  void DxvkShaderCache::freeInstance()')
        body = original[start:original.index('\n  }',start)+4]
        prelude = '''#include <atomic>
#include <mutex>
#include <cstdio>
static int destroyed;
class DxvkShaderCache {
public:
 std::atomic<unsigned> m_useCount{0};
 struct Instance { std::mutex mutex; DxvkShaderCache *instance=nullptr; };
 static Instance s_instance;
 void freeInstance();
 ~DxvkShaderCache() { destroyed++; }
};
DxvkShaderCache::Instance DxvkShaderCache::s_instance;
'''
        control = '''
int main() {
 auto *zero=new DxvkShaderCache;
 DxvkShaderCache::s_instance.instance=zero;
 zero->freeInstance();
 if (destroyed!=1 || DxvkShaderCache::s_instance.instance) return 1;
 // Another getInstance wins the singleton mutex before last-ref cleanup.
 auto *revived=new DxvkShaderCache;
 DxvkShaderCache::s_instance.instance=revived;
 revived->m_useCount=1;
 revived->freeInstance();
 if (destroyed!=1 || DxvkShaderCache::s_instance.instance!=revived) return 2;
 revived->m_useCount=0;
 revived->freeInstance();
 if (destroyed!=2 || DxvkShaderCache::s_instance.instance) return 3;
 puts("DXVK_CACHE_LIFETIME_PASS:last-ref-destroyed,revived-ref-preserved");
}
'''
        with tempfile.TemporaryDirectory() as temporary:
            directory=Path(temporary)
            source=directory/'src/dxvk/dxvk_shader_cache.cpp'
            source.parent.mkdir(parents=True)
            source.write_text(original)
            subprocess.run(['git','apply',str(ROOT/'patches/proton'/self.PATCH)],cwd=directory,check=True)
            patched=source.read_text();start=patched.index('  void DxvkShaderCache::freeInstance()')
            patched_body=patched[start:patched.index('\n  }',start)+4]
            for phase,method,expected in [('before',body,1),('after',patched_body,0)]:
                code=directory/(phase+'.cpp'); binary=directory/phase
                code.write_text(prelude+method+control)
                subprocess.run(['c++','-std=c++17','-Wall','-Wextra','-Werror',str(code),'-o',str(binary)],check=True)
                result=subprocess.run([str(binary)],capture_output=True,text=True)
                self.assertEqual(result.returncode,expected,result.stdout+result.stderr)


class DxvkCandidateCacheLifetimeTests(DxvkCacheLifetimeTests):
    SOURCE = 'build/upstream/proton-fex-2610-candidate/dxvk'
    REVISION = '852d454f6a023f04453a164e0981785fd5802cc9'
    PATCH = '0009-dxvk-seq-cst-cache-flush.patch'

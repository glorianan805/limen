"""Exercise the actual patched decoder's lock lifetime and failure paths."""
from pathlib import Path
import os
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]


def function(text, name):
    start = text.rfind('static', 0, text.index(name + '('))
    return text[start:text.index('\n}\n', start) + 3]


class DescriptorDecode(unittest.TestCase):
    def test_decoder_lock_lifetime_and_policy(self):
        checkout = Path(os.environ.get('LIMEN_VENUS_HOST_SOURCE_DIR',
                                      ROOT / 'build/upstream/virglrenderer'))
        with tempfile.TemporaryDirectory() as directory:
            directory = Path(directory)
            path = directory / 'src/venus/vkr_cs.h'
            path.parent.mkdir(parents=True)
            path.write_bytes(subprocess.check_output([
                'git', '-C', str(checkout), 'show',
                'a2c0dbada964e2f2fa3cdf26f2fa736b6e32ec0e:src/venus/vkr_cs.h']))
            for name in ('0021-pipeline-creation-errors.patch',
                         '0025-pipeline-activity-and-failed-objects.patch',
                         '0029-contain-failed-pipeline-device.patch',
                         '0035-pipeline-thread-ring-timestamps.patch',
                         '0039-frame-timeline.patch',
                         '0053-batch-descriptor-decode.patch'):
                subprocess.run(['git', 'apply', '--include=src/venus/vkr_cs.h',
                                str(ROOT / 'patches/virglrenderer' / name)],
                               cwd=directory, check=True)
            bodies = '\n'.join(function(path.read_text(), name) for name in (
                'vkr_cs_decoder_end_object_batch', 'vkr_cs_decoder_unlock_object',
                'vkr_cs_decoder_lookup_object'))
            code = r'''
#include <assert.h>
#include <stdbool.h>
#include <stdint.h>
#include <inttypes.h>
#include <stdio.h>
#include <stdlib.h>
#include <pthread.h>
#include <errno.h>
#include <time.h>
#include <string.h>
#include "limen_vkr_decode.h"
#define VK_NULL_HANDLE 0
#define VK_OBJECT_TYPE_PIPELINE 19
#define likely(x) (x)
#define unlikely(x) (x)
#define vkr_log(...) ((void)0)
typedef uint64_t vkr_object_id;
typedef int VkObjectType;
struct list_head { int unused; };
struct vkr_object { uint64_t id; int type; union { uint64_t pipeline; } handle; struct list_head track_head; };
struct hash_entry { void *data; };
struct hash_table { struct hash_entry entry; };
struct vkr_cs_decoder {
 const struct hash_table *object_table;
 pthread_mutex_t *object_mutex;
 bool *fatal_error;
 uint32_t command_type;
 bool objects_locked, trace_lookups;
 uint64_t lookup_count;
};
static unsigned locks, unlocks;
static void mtx_lock(pthread_mutex_t *m) { assert(!pthread_mutex_lock(m)); locks++; }
static void mtx_unlock(pthread_mutex_t *m) { unlocks++; assert(!pthread_mutex_unlock(m)); }
__attribute__((noinline)) static const struct hash_entry *
_mesa_hash_table_search(struct hash_table *table, const uint64_t *id) {
 struct vkr_object *obj=table->entry.data;
 return obj && obj->id==*id ? &table->entry : NULL;
}
static void _mesa_hash_table_remove(struct hash_table *t, struct hash_entry *e) { assert(e==&t->entry);e->data=NULL; }
static void list_del(struct list_head *p) { (void)p; }
static void vkr_cs_decoder_set_fatal(const struct vkr_cs_decoder *d) { *d->fatal_error=true; }
''' + bodies + r'''
static void *contender(void *arg) {
 int r=pthread_mutex_trylock(arg); assert(r==EBUSY); return NULL;
}
static void batch_begin(struct vkr_cs_decoder *d) {
 assert(!d->objects_locked);mtx_lock(d->object_mutex);
 d->objects_locked=true;
}
static uint64_t now(void) {
 struct timespec t;clock_gettime(CLOCK_MONOTONIC,&t);return (uint64_t)t.tv_sec*1000000000+t.tv_nsec;
}
int main(void) {
 unsetenv("LIMEN_VKR_DESCRIPTOR_BATCH");unsetenv("LIMEN_VKR_DESCRIPTOR_BATCH_APPS");
 assert(!limen_vkr_descriptor_batch("re4demo.exe"));
 setenv("LIMEN_VKR_DESCRIPTOR_BATCH","0",1);assert(!limen_vkr_descriptor_batch("re4demo.exe"));
 setenv("LIMEN_VKR_DESCRIPTOR_BATCH_APPS","bad,0e10199883a4aff2=1",1);
 assert(limen_vkr_descriptor_batch("limen-draw-count-probe"));assert(!limen_vkr_descriptor_batch("other"));
 setenv("LIMEN_VKR_DESCRIPTOR_BATCH","1",1);
 setenv("LIMEN_VKR_DESCRIPTOR_BATCH_APPS","0e10199883a4aff2=0",1);
 assert(!limen_vkr_descriptor_batch("limen-draw-count-probe"));assert(limen_vkr_descriptor_batch(NULL));
 struct vkr_object obj={.id=31,.type=7,.handle.pipeline=100};
 struct hash_table t={{&obj}};pthread_mutex_t mutex=PTHREAD_MUTEX_INITIALIZER;bool fatal=false;
 struct vkr_cs_decoder d={.object_table=&t,.object_mutex=&mutex,.fatal_error=&fatal,.command_type=79};
 for (unsigned mode=0;mode<2;mode++) {
  unsigned before=locks;d.trace_lookups=true;d.lookup_count=0;
  if(mode)batch_begin(&d);
  for(unsigned i=0;i<128;i++)assert(vkr_cs_decoder_lookup_object(&d,31,7)==&obj);
  assert(d.lookup_count==128);vkr_cs_decoder_end_object_batch(&d);
  assert(locks-before==(mode?1:128));assert(locks==unlocks);
  assert(!pthread_mutex_trylock(&mutex));pthread_mutex_unlock(&mutex);
 }
 batch_begin(&d);pthread_t thread;assert(!pthread_create(&thread,NULL,contender,&mutex));assert(!pthread_join(thread,NULL));
 assert(!vkr_cs_decoder_lookup_object(&d,999,7));assert(fatal && d.objects_locked);
 vkr_cs_decoder_end_object_batch(&d);vkr_cs_decoder_end_object_batch(&d);assert(locks==unlocks);
 fatal=false;assert(!vkr_cs_decoder_lookup_object(&d,0,7));assert(!fatal);
 batch_begin(&d);assert(vkr_cs_decoder_lookup_object(&d,31,8)==&obj);assert(fatal);
 vkr_cs_decoder_end_object_batch(&d);assert(locks==unlocks);
 struct vkr_object *failed=calloc(1,sizeof(*failed));assert(failed);*failed=(struct vkr_object){.id=32,.type=19};t.entry.data=failed;
 fatal=false;batch_begin(&d);assert(!vkr_cs_decoder_lookup_object(&d,32,7));assert(fatal);vkr_cs_decoder_end_object_batch(&d);
 fatal=false;d.command_type=67;batch_begin(&d);assert(!vkr_cs_decoder_lookup_object(&d,32,19));assert(!fatal && !t.entry.data);
 vkr_cs_decoder_end_object_batch(&d);assert(locks==unlocks);
 t.entry.data=&obj;d.command_type=79;d.trace_lookups=false;
 for(unsigned mode=0;mode<2;mode++) {
  uint64_t begin=now();unsigned before=locks;
  for(unsigned batch=0;batch<512;batch++) {
   if(mode)batch_begin(&d);
   for(unsigned i=0;i<8192;i++)assert(vkr_cs_decoder_lookup_object(&d,31,7)==&obj);
   vkr_cs_decoder_end_object_batch(&d);
  }
  printf("mode=%u lookups=4194304 locks=%u elapsed_ms=%.3f\n",mode,locks-before,(now()-begin)/1e6);
  assert(locks==unlocks);
 }
 assert(!pthread_mutex_destroy(&mutex));return 0;
}
'''
            source = directory / 'test.c'
            source.write_text(code)
            binary = directory / 'test'
            subprocess.run(['cc', '-O2', '-std=c11', '-Wall', '-Wextra', '-Werror',
                            '-I' + str(ROOT / 'tools'), str(source), '-o', str(binary)], check=True)
            subprocess.run([str(binary)], check=True)


if __name__ == '__main__':
    unittest.main()

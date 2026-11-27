"""Compile real Venus resource-creation branches against native error results."""

try:
    from tools.guest_test_env import protect_guest_tests
except ModuleNotFoundError:
    import sys as _test_sys
    from pathlib import Path as _TestPath
    _test_sys.path.insert(0, str(_TestPath(__file__).resolve().parents[1]))
    from guest_test_env import protect_guest_tests

protect_guest_tests()

import os
from pathlib import Path
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]


def source(file):
    path = 'src/virtio/vulkan/' + file
    text = subprocess.check_output(['git', '-C', str(ROOT / 'build/upstream/mesa-venus-guest-26.2.3'), 'show', 'HEAD:' + path], text=True)
    if os.environ.get('BEFORE') == '1':
        return text
    with tempfile.TemporaryDirectory() as directory:
        target = Path(directory) / path; target.parent.mkdir(parents=True); target.write_text(text)
        for patch in ['0013-venus-pipeline-creation-errors.patch',
                      '0017-venus-resource-creation-errors.patch',
                      '0018-venus-constructor-errors.patch']:
            subprocess.run(['git', 'apply', '--include=' + path, str(ROOT / 'patches/mesa' / patch)], cwd=directory, check=True)
        return target.read_text()


def body(text, name):
    start = text.index('{', text.index(name + '('))
    return text[start:text.index('\n}\n', start) + 2]


def execute(code):
    with tempfile.TemporaryDirectory() as directory:
        path = Path(directory) / 'fixture.c'; path.write_text(code)
        binary = Path(directory) / 'fixture'
        subprocess.run(['cc', '-std=c11', str(path), '-o', str(binary)], check=True)
        subprocess.run([str(binary)], check=True)


class ResourceErrors(unittest.TestCase):
    def test_constructor_failures_release_local_state_without_host_destroy(self):
        cases = [
            ('vn_pipeline.c', 'ShaderModule', 'mod', 'shader_module', 'pShaderModule', ''),
            ('vn_pipeline.c', 'PipelineLayout', 'layout', 'pipeline_layout', 'pPipelineLayout', 'assert(unrefs == 3);'),
            ('vn_pipeline.c', 'PipelineCache', 'cache', 'pipeline_cache', 'pPipelineCache', ''),
            ('vn_image.c', 'Sampler', 'sampler', 'sampler', 'pSampler', ''),
            ('vn_image.c', 'SamplerYcbcrConversion', 'conv', 'sampler_ycbcr_conversion', 'pYcbcrConversion', ''),
            ('vn_acceleration_structure.c', 'AccelerationStructureKHR', 'accel', 'acceleration_structure', 'pAccelerationStructure', ''),
            ('vn_command_buffer.c', 'CommandPool', 'pool', 'command_pool', 'pCommandPool', 'assert(storage_fini == 3 && pool_fini == 3);'),
            ('vn_descriptor_set.c', 'DescriptorPool', 'pool', 'descriptor_pool', 'pDescriptorPool', ''),
            ('vn_query_pool.c', 'QueryPool', 'pool', 'query_pool', 'pQueryPool', 'assert(mutex_fini == 3);'),
            ('vn_render_pass.c', 'RenderPass', 'pass', 'render_pass', 'pRenderPass', 'assert(stack_fini == 4);'),
            ('vn_render_pass.c', 'RenderPass2', 'pass', 'render_pass', 'pRenderPass', 'assert(stack_fini == 4);'),
            ('vn_render_pass.c', 'Framebuffer', 'fb', 'framebuffer', 'pFramebuffer', ''),
        ]
        for file, command, obj, lower, output, extra in cases:
            with self.subTest(command=command):
                text = body(source(file), 'vn_Create' + command)
                kind = command.removesuffix('2') if command == 'RenderPass2' else command
                start = text.index('   Vk' + kind + ' ')
                # The first handle declaration is the call/cleanup tail for
                # these constructors; preserve its real branches and labels.
                branch = text[start:-1]
                code = r'''
#include <assert.h>
#include <stdint.h>
#include <stdbool.h>
#include <stdlib.h>
#define VK_SUCCESS 0
#define VK_NULL_HANDLE 0
#define vn_error(instance,r) (r)
#define vn_async_vkCreateCOMMAND(...) ((void)0)
#define vn_call_vkCreateCOMMAND(...) driver_result
#define vn_LOWER_to_handle(p) ((uintptr_t)(p))
#define vn_descriptor_set_layout_unref(...) (++unrefs)
#define vn_cached_storage_fini(...) (++storage_fini)
#define vn_command_pool_base_fini(...) (++pool_fini)
#define simple_mtx_destroy(...) (++mutex_fini)
#define STACK_ARRAY_FINISH(...) (++stack_fini)
#define vn_tls_set_async_pipeline_create() ((void)0)
typedef uintptr_t VkKIND; typedef int VkResult;
static int driver_result,freed,finalized,unrefs,storage_fini,pool_fini,mutex_fini,stack_fini;
static void vn_object_base_fini(void *p) {(void)p;finalized++;}
static void vk_free(void *a,void *p) {(void)a;freed++;free(p);}
struct object {int base;bool push_descriptor_set_layout;};
static int create(VkKIND *OUTPUT) {
 struct object *OBJ=calloc(1,sizeof(*OBJ)); OBJ->push_descriptor_set_layout=true;
 void *dev=0,*device=0,*alloc=0,*pCreateInfo=0;
 BRANCH
}
int main(void) {
 int errors[]={-1,-2,-11};
 for(unsigned i=0;i<3;i++){driver_result=errors[i];VkKIND out=99;assert(create(&out)==driver_result);assert(out==0);}
 assert(freed==3); EXPECT_FINALIZED
 driver_result=0;VkKIND out=0;assert(create(&out)==0);assert(out);free((void *)out);
 EXTRA return 0;
}
'''.replace('COMMAND', command).replace('KIND', kind).replace('LOWER', lower).replace('OUTPUT', output).replace('OBJ', obj).replace('BRANCH', branch).replace('EXTRA', extra).replace('EXPECT_FINALIZED', 'assert(finalized==0);' if command == 'CommandPool' else 'assert(finalized==3);')
                execute(code)

    def test_array_allocation_failure_rolls_back_every_guest_object(self):
        for kind, file, field in [('CommandBuffer', 'vn_command_buffer.c', 'commandBufferCount'),
                                  ('DescriptorSet', 'vn_descriptor_set.c', 'descriptorSetCount')]:
            text = body(source(file), 'vn_Allocate' + kind + 's')
            if kind == 'CommandBuffer':
                start = text.index('   VkResult result = vn_call_vkAllocateCommandBuffers') if '   VkResult result = vn_call' in text else text.index('   vn_async_vkAllocateCommandBuffers')
            else:
                start = text.index('   /* Pool accounting') if '   /* Pool accounting' in text else text.index('   if (pool->current_state != VN_ASYNC_SET_ALLOC_NONE) {\n      vn_async_vkAllocateDescriptorSets')
            branch = text[start:-1]
            code = r'''
#include <assert.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#define VK_SUCCESS 0
#define VN_ASYNC_SET_ALLOC_NONE 0
#define vn_error(instance,r) (r)
#define vn_async_vkAllocateKINDs(...) ((void)0)
#define vn_call_vkAllocateKINDs(...) native_alloc(pKINDs, pAllocateInfo->FIELD)
#define vn_LOWER_from_handle(p) ((struct vn_LOWER *)(p))
#define vn_descriptor_pool_free_descriptors(...) (++rolled_back)
#define vn_cs_encoder_fini(...) (++encoders)
#define vn_command_buffer_base_fini(...) (++finalized)
struct vn_LOWER {int base,cs,layout,last_binding_descriptor_count;};
typedef struct vn_LOWER *VkKIND; typedef int VkResult;
struct allocate_info {unsigned FIELD;};
static int freed,finalized,encoders,rolled_back,driver_result;
static int native_alloc(VkKIND *out,unsigned count) {
 for(unsigned i=0;i<count;i++)out[i]->base=driver_result ? 0 : 1;
 return driver_result;
}
static void vk_free(void *a,void *p) {(void)a;freed++;free(p);}
static void vn_descriptor_set_destroy(void *d,struct vn_LOWER *p,void *a) {(void)d;finalized++;vk_free(a,p);}
static int create(unsigned state,VkKIND *pKINDs) {
 void *dev=0,*device=0,*alloc=0;
 struct {unsigned current_state;} pool_struct={state},*pool=&pool_struct;
 struct allocate_info info={2},*pAllocateInfo=&info;
 unsigned i=2;
 RESULT_DECL
 BRANCH
}
int main(void) {
 for(unsigned state=0;state<2;state++) {
  VkKIND out[2]={calloc(1,sizeof(*out[0])),calloc(1,sizeof(*out[1]))};
  driver_result=-2;assert(create(state,out)==-2);assert(!out[0]&&!out[1]);
 }
 assert(freed==4&&finalized==4);EXTRA
 driver_result=0;VkKIND out[2]={calloc(1,sizeof(*out[0])),calloc(1,sizeof(*out[1]))};
 assert(create(0,out)==0);assert(out[0]&&out[1]);assert(out[0]->base==1&&out[1]->base==1);
 free(out[0]);free(out[1]);return 0;
}
'''.replace('RESULT_DECL', 'int result;' if kind == 'DescriptorSet' else '').replace('EXTRA', 'assert(rolled_back==2);' if kind == 'DescriptorSet' else 'assert(encoders==4);').replace('KIND', kind).replace('LOWER', 'command_buffer' if kind == 'CommandBuffer' else 'descriptor_set').replace('FIELD', field).replace('BRANCH', branch)
            with self.subTest(kind=kind):
                execute(code)

    def test_descriptor_layout_error_reaches_caller_and_cleans_stack(self):
        text = source('vn_descriptor_set.c')
        init = body(text, 'vn_descriptor_set_layout_init')
        init = init[init.index('   return vn_call_vkCreateDescriptorSetLayout'):-1]
        create = body(text, 'vn_CreateDescriptorSetLayout')
        create = create[create.index('   VkResult result ='):-1]
        execute(r'''
#include <assert.h>
#include <stdlib.h>
#include <stdint.h>
#define VK_SUCCESS 0
#define VK_NULL_HANDLE 0
#define vn_call_vkCreateDescriptorSetLayout(...) driver_result
#define vn_descriptor_set_layout_init(...) init_layout()
#define vn_descriptor_set_layout_to_handle(p) ((uintptr_t)(p))
#define vn_error(instance,r) (r)
#define STACK_ARRAY_FINISH(...) (++stack_fini)
typedef int VkResult;typedef uintptr_t VkDescriptorSetLayout;
static int driver_result,freed,finalized,stack_fini;
static void vn_object_base_fini(void *p) {(void)p;finalized++;}
static void vk_free(void *a,void *p) {(void)a;freed++;free(p);}
static int init_layout(void) { INIT }
static int create(VkDescriptorSetLayout *pSetLayout) {
 struct {int base;} *layout=calloc(1,sizeof(*layout));void *alloc=0;
 CREATE
}
int main(void){driver_result=-2;VkDescriptorSetLayout out=99;
 assert(create(&out)==-2);assert(!out);assert(freed==1&&finalized==1&&stack_fini==1);return 0;}
'''.replace('INIT', init).replace('CREATE', create))

    def test_semaphore_failure_releases_feedback_and_payloads(self):
        text = body(source('vn_sync.c'), 'vn_CreateSemaphore')
        text = text[text.index('   VkSemaphore sem_handle ='):-1]
        execute(r'''
#include <assert.h>
#include <stdlib.h>
#include <stdint.h>
#include <stdbool.h>
#define VK_SUCCESS 0
#define VK_NULL_HANDLE 0
#define vn_semaphore_to_handle(p) ((uintptr_t)(p))
#define vn_async_vkCreateSemaphore(...) ((void)0)
#define vn_call_vkCreateSemaphore(...) driver_result
#define vn_sync_feedback_fini(...) (++feedback_fini)
#define vn_sync_payload_release_internal(...) (++internal_release)
#define vn_sync_payload_release(...) (++temporary_release)
#define vn_error(instance,r) (r)
typedef int VkResult;typedef uintptr_t VkSemaphore;
static int driver_result,freed,finalized,feedback_fini,internal_release,temporary_release;
static void vn_object_base_fini(void *p) {(void)p;finalized++;}
static void vk_free(void *a,void *p) {(void)a;freed++;free(p);}
static int create(VkSemaphore *pSemaphore) {
 struct {int base;bool sync_fd_export;} *sem=calloc(1,sizeof(*sem));
 void *alloc=0;int result=0;
 BODY
}
int main(void){driver_result=-2;VkSemaphore out=99;
 assert(create(&out)==-2);assert(!out);assert(freed==1&&finalized==1);
 assert(feedback_fini==1&&internal_release==1&&temporary_release==1);return 0;}
'''.replace('BODY', text))

    def test_event_host_and_feedback_failures_free_guest_object(self):
        text = body(source('vn_sync.c'), 'vn_CreateEvent')
        text = text[text.index('   VkResult result = VK_SUCCESS;'):-1]
        execute(r'''
#include <assert.h>
#include <stdlib.h>
#include <stdint.h>
#define VK_SUCCESS 0
#define VK_NULL_HANDLE 0
#define VK_EVENT_CREATE_DEVICE_ONLY_BIT 1
#define vn_event_to_handle(p) ((uintptr_t)(p))
#define vn_call_vkCreateEvent(...) driver_result
#define vn_event_feedback_init(...) feedback_result
#define vn_event_feedback_fini(...) (++feedback_fini)
#define vn_error(instance,r) (r)
typedef int VkResult;typedef uintptr_t VkEvent;
static int driver_result,feedback_result,freed,finalized,feedback_fini;
static void vn_object_base_fini(void *p) {(void)p;finalized++;}
static void vk_free(void *a,void *p) {(void)a;freed++;free(p);}
static int create(VkEvent *pEvent) {
 struct {int base;} *ev=calloc(1,sizeof(*ev));void *alloc=0;
 struct {int flags;} info={0},*pCreateInfo=&info;
 BODY
}
int main(void){VkEvent out=99;driver_result=-2;
 assert(create(&out)==-2);assert(!out);feedback_result=-1;out=99;
 assert(create(&out)==-1);assert(!out);assert(freed==2&&finalized==2&&feedback_fini==2);return 0;}
'''.replace('BODY', text))

    def test_binding_preserves_host_error_and_per_binding_status(self):
        for kind, file in [('Buffer', 'vn_buffer.c'), ('Image', 'vn_image.c')]:
            text = body(source(file), 'vn_Bind' + kind + 'Memory2')
            code = r'''
#include <assert.h>
#include <stdint.h>
#define VK_SUCCESS 0
#define VK_NULL_HANDLE 0
#define vn_device_from_handle(...) ((struct vn_device *)0)
#define vn_async_vkBindKINDMemory2(...) ((void)0)
#define vn_call_vkBindKINDMemory2(...) native_bind(bindInfoCount,pBindInfos)
#define vk_find_struct(p,t) ((const VkBindMemoryStatus *)(p))
#define vn_image_bind_wsi_memory(...) -99
typedef struct {int *pResult;} VkBindMemoryStatus;
typedef struct {const void *pNext;int memory;} VkBindKINDMemoryInfo;
static int native_bind(unsigned count,const VkBindKINDMemoryInfo *infos) {
 for(unsigned i=0;i<count;i++)*((VkBindMemoryStatus *)infos[i].pNext)->pResult=-2-(int)i;
 return -2;
}
static int bind(unsigned bindInfoCount,const VkBindKINDMemoryInfo *pBindInfos) BODY
int main(void){int results[2]={99,99};VkBindMemoryStatus statuses[2]={{results},{results+1}};
 VkBindKINDMemoryInfo infos[2]={{statuses,1},{statuses+1,1}};
 assert(bind(2,infos)==-2);assert(results[0]==-2&&results[1]==-3);return 0;}
'''.replace('KIND', kind).replace('BODY', text)
            with self.subTest(kind=kind):
                execute(code)

    def test_cached_requirements_do_not_hide_creation_failure(self):
        for file, name, condition, async_name, sync_name in [
            ('vn_buffer.c', 'vn_buffer_init', 'if (buf->requirements.memory.memoryRequirements.size)', 'vn_async_vkCreateBuffer', 'vn_call_vkCreateBuffer'),
            ('vn_image.c', 'vn_image_init', 'if (cacheable && vn_image_init_reqs_from_cache(dev, img, key))', 'vn_async_vkCreateImage', 'vn_call_vkCreateImage'),
        ]:
            with self.subTest(name=name):
                text = body(source(file), name)
                start = text.index(condition)
                branch = text[start:text.index('\n   }', start) + 5]
                branch = branch.replace(condition, 'if (1)')
                code = '''
#include <assert.h>
#define VK_SUCCESS 0
#define ASYNC(...) ((void)0)
#define SYNC(...) (result)
static int result;
static int cached(void) { BRANCH return 0; }
int main(void) { int results[]={-1,-2,-11}; for(unsigned i=0;i<3;i++){result=results[i];assert(cached()==result);}return 0; }
'''.replace('ASYNC', async_name).replace('SYNC', sync_name).replace('BRANCH', branch)
                execute(code)

    def test_memory_allocation_returns_host_oom(self):
        text = body(source('vn_device_memory.c'), 'vn_device_memory_alloc_simple')
        code = '''
#include <assert.h>
#include <stdbool.h>
#define VK_SUCCESS 0
#define VK_ERROR_OUT_OF_HOST_MEMORY -1
#define VN_PERF(x) false
#define vn_submit_vkAllocateMemory(...) ((void)0)
#define vn_call_vkAllocateMemory(...) -2
typedef int VkDevice; typedef int VkDeviceMemory; typedef int VkMemoryAllocateInfo;
struct vn_device { int primary_ring; }; struct vn_device_memory {bool bo_ring_seqno_valid;unsigned bo_ring_seqno;};
struct vn_ring_submit_command {bool ring_seqno_valid;unsigned ring_seqno;};
static int vn_device_to_handle(void *p) {(void)p;return 1;}
static int vn_device_memory_to_handle(void *p) {(void)p;return 2;}
static int alloc(struct vn_device *dev,struct vn_device_memory *mem,const VkMemoryAllocateInfo *alloc_info) BODY
int main(void){struct vn_device dev={0};struct vn_device_memory mem={0};assert(alloc(&dev,&mem,0)==-2);assert(!mem.bo_ring_seqno_valid);return 0;}
'''.replace('BODY', text)
        execute(code)

    def test_view_error_frees_guest_object_and_returns_null(self):
        for kind, file in [('Buffer', 'vn_buffer.c'), ('Image', 'vn_image.c')]:
            with self.subTest(kind=kind):
                text = body(source(file), 'vn_Create' + kind + 'View')
                # Run the actual host call and cleanup block; allocation setup
                # preceding it supplies this test's one live guest object.
                start = text.index('   Vk' + kind + 'View view_handle =')
                branch = text[start:-1]
                code = '''
#include <assert.h>
#include <stdlib.h>
#include <stdint.h>
#define VK_SUCCESS 0
#define VK_NULL_HANDLE 0
#define vn_async_vkCreateKINDView(...) ((void)0)
#define vn_call_vkCreateKINDView(...) driver_result
#define vn_error(instance,r) (r)
typedef uintptr_t VkKINDView;typedef int VkResult;
static int driver_result,freed,finalized;
static VkKINDView vn_LOWER_view_to_handle(void *v) {return (uintptr_t)v;}
static void vn_object_base_fini(void *v) {(void)v;finalized++;}
static void vk_free(void *a,void *v){(void)a;free(v);freed++;}
struct view {int base;};
static int create(VkKINDView *pView) {struct view *view=calloc(1,sizeof(*view));void *dev=0,*device=0,*alloc=0,*pCreateInfo=0; BRANCH }
int main(void){int errors[]={-1,-2,-11};for(unsigned i=0;i<3;i++){driver_result=errors[i];VkKINDView out=99;assert(create(&out)==driver_result);assert(out==0);}assert(freed==3);assert(finalized==3);return 0;}
'''.replace('KIND', kind).replace('LOWER', kind.lower()).replace('BRANCH', branch)
                execute(code)


if __name__ == '__main__':
    unittest.main()

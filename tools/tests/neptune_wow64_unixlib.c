/*
 * Host-side unit tests for Neptune's PE32 -> native AArch64 unixlib thunks.
 * The production WoW64 marshaller is linked against these mock native entry
 * points so the tests exercise conversion and dispatch without a VM or GPU.
 */

#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "npt_unix_internal.h"
#include "npt_unixlib.h"
#include "npt_unix_wow64.h"

#define STATUS_INVALID_PARAMETER ((NTSTATUS)0xc000000dU)
#define STATUS_TEST_FAILURE ((NTSTATUS)0xc0000001U)

extern const unixlib_entry_t __wine_unix_call_wow64_funcs[];

static int last_call = -1;
static NTSTATUS mock_status;
static uintptr_t mock_pointer;
static int mmap_calls;
static int munmap_calls;
static int virtgpu_map_calls;
static int last_mapping_policy = -1;
static int singleton_publish_calls;
static int singleton_release_calls;
static void *last_native_pointer;
static uint64_t last_size;
static int32_t last_fd;
static bool fill_output_list;

#define CHECK(expr) do { \
   if (!(expr)) { \
      fprintf(stderr, "FAIL %s:%d: %s\n", __FILE__, __LINE__, #expr); \
      exit(1); \
   } \
} while (0)

static NTSTATUS
record_call(int call)
{
   last_call = call;
   return mock_status;
}

NTSTATUS npt_do_connect(void *args)
{
   struct npt_unix_connect_params *p = args;
   last_native_pointer = (void *)p->path;
   last_fd = p->result_fd;
   if (record_call(npt_unix_connect))
      return mock_status;
   p->result_fd = 41;
   return STATUS_SUCCESS;
}

NTSTATUS npt_do_read(void *args)
{
   struct npt_unix_rw_params *p = args;
   last_native_pointer = p->buf;
   last_size = p->size;
   last_fd = p->fd;
   if (record_call(npt_unix_read))
      return mock_status;
   p->result = -123;
   return STATUS_SUCCESS;
}

NTSTATUS npt_do_write(void *args)
{
   struct npt_unix_rw_params *p = args;
   last_native_pointer = p->buf;
   last_size = p->size;
   last_fd = p->fd;
   if (record_call(npt_unix_write))
      return mock_status;
   p->result = 77;
   return STATUS_SUCCESS;
}

NTSTATUS npt_do_close(void *args)
{
   last_fd = ((struct npt_unix_close_params *)args)->fd;
   return record_call(npt_unix_close);
}

NTSTATUS npt_do_receive_fd(void *args)
{
   struct npt_unix_receive_fd_params *p = args;
   if (record_call(npt_unix_receive_fd))
      return mock_status;
   p->result_fd = 52;
   return STATUS_SUCCESS;
}

NTSTATUS npt_do_mmap_policy(void *args, enum npt_unix_mapping_policy policy)
{
   struct npt_unix_mmap_params *p = args;
   mmap_calls++;
   last_mapping_policy = policy;
   last_size = p->size;
   last_fd = p->fd;
   if (record_call(npt_unix_mmap))
      return mock_status;
   p->result_ptr = (void *)mock_pointer;
   return STATUS_SUCCESS;
}

NTSTATUS npt_do_mmap(void *args)
{
   return npt_do_mmap_policy(args, NPT_UNIX_MAPPING_NATIVE);
}

NTSTATUS npt_do_munmap(void *args)
{
   struct npt_unix_munmap_params *p = args;
   munmap_calls++;
   last_native_pointer = p->addr;
   last_size = p->size;
   return record_call(npt_unix_munmap);
}

NTSTATUS npt_do_wait_fd(void *args)
{
   struct npt_unix_wait_fd_params *p = args;
   if (record_call(npt_unix_wait_fd))
      return mock_status;
   p->result = 1;
   return STATUS_SUCCESS;
}

#define MOCK_ONLY(name, index) \
NTSTATUS name(void *args) \
{ \
   (void)args; \
   return record_call(index); \
}

MOCK_ONLY(npt_do_wsi_init, npt_unix_wsi_init)
MOCK_ONLY(npt_do_wsi_present, npt_unix_wsi_present)
MOCK_ONLY(npt_do_wsi_destroy, npt_unix_wsi_destroy)
MOCK_ONLY(npt_do_wsi_drain, npt_unix_wsi_drain)
MOCK_ONLY(npt_do_virtgpu_open, npt_unix_virtgpu_open)
MOCK_ONLY(npt_do_virtgpu_getparam, npt_unix_virtgpu_getparam)
MOCK_ONLY(npt_do_virtgpu_get_caps, npt_unix_virtgpu_get_caps)
MOCK_ONLY(npt_do_virtgpu_context_init, npt_unix_virtgpu_context_init)
MOCK_ONLY(npt_do_virtgpu_create_blob, npt_unix_virtgpu_create_blob)

NTSTATUS npt_do_virtgpu_map_policy(void *args, enum npt_unix_mapping_policy policy)
{
   struct npt_unix_virtgpu_map_params *p = args;
   virtgpu_map_calls++;
   last_mapping_policy = policy;
   last_size = p->size;
   last_fd = p->fd;
   if (record_call(npt_unix_virtgpu_map))
      return mock_status;
   p->result_ptr = (void *)mock_pointer;
   return STATUS_SUCCESS;
}

NTSTATUS npt_do_virtgpu_map(void *args)
{
   return npt_do_virtgpu_map_policy(args, NPT_UNIX_MAPPING_NATIVE);
}

MOCK_ONLY(npt_do_virtgpu_execbuffer, npt_unix_virtgpu_execbuffer)
MOCK_ONLY(npt_do_virtgpu_gem_close, npt_unix_virtgpu_gem_close)
MOCK_ONLY(npt_do_virtgpu_prime_handle_to_fd, npt_unix_virtgpu_prime_handle_to_fd)

NTSTATUS npt_do_enumerate_outputs(void *args)
{
   struct npt_unix_enumerate_outputs_params *p = args;
   if (record_call(npt_unix_enumerate_outputs))
      return mock_status;
   if (fill_output_list) {
      memset(&p->list, 0, sizeof(p->list));
      p->list.num_outputs = 1;
      strcpy(p->list.outputs[0].name, "Virtual-7");
      p->list.outputs[0].desktop_x = -20;
      p->list.outputs[0].current_width = 1920;
      p->list.outputs[0].current_height = 1080;
      p->list.outputs[0].num_modes = 1;
      p->list.outputs[0].modes[0].width = 1920;
      p->list.outputs[0].modes[0].height = 1080;
      p->list.outputs[0].modes[0].preferred = true;
   }
   return STATUS_SUCCESS;
}

NTSTATUS npt_do_dup(void *args)
{
   struct npt_unix_dup_params *p = args;
   if (record_call(npt_unix_dup))
      return mock_status;
   p->result = 64;
   return STATUS_SUCCESS;
}

NTSTATUS npt_do_singleton_acquire(void *args)
{
   struct npt_unix_singleton_acquire_params *p = args;
   if (record_call(npt_unix_singleton_acquire))
      return mock_status;
   p->device_out = (void *)mock_pointer;
   p->won_creation = 0;
   return STATUS_SUCCESS;
}

NTSTATUS npt_do_singleton_publish(void *args)
{
   struct npt_unix_singleton_publish_params *p = args;
   singleton_publish_calls++;
   last_native_pointer = p->device;
   return record_call(npt_unix_singleton_publish);
}

NTSTATUS npt_do_singleton_release(void *args)
{
   struct npt_unix_singleton_release_params *p = args;
   singleton_release_calls++;
   if (record_call(npt_unix_singleton_release))
      return mock_status;
   p->device_out = (void *)mock_pointer;
   return STATUS_SUCCESS;
}

NTSTATUS npt_do_alloc_obj_id(void *args)
{
   struct npt_unix_alloc_obj_id_params *p = args;
   if (record_call(npt_unix_alloc_obj_id))
      return mock_status;
   p->result_id = UINT64_C(0x1122334455667788);
   return STATUS_SUCCESS;
}

#undef MOCK_ONLY

static void
reset_mocks(void)
{
   last_call = -1;
   mock_status = STATUS_SUCCESS;
   mock_pointer = 0;
   mmap_calls = 0;
   munmap_calls = 0;
   virtgpu_map_calls = 0;
   last_mapping_policy = -1;
   singleton_publish_calls = 0;
   singleton_release_calls = 0;
   last_native_pointer = NULL;
   last_size = 0;
   last_fd = 0;
   fill_output_list = false;
}

static void
test_all_table_indices(void)
{
   union {
      uint64_t align;
      unsigned char bytes[sizeof(struct npt_unix_enumerate_outputs_params32)];
   } storage;

   for (unsigned int i = 0; i < npt_unix_funcs_count; i++) {
      reset_mocks();
      memset(&storage, 0, sizeof(storage));
      CHECK(__wine_unix_call_wow64_funcs[i] != NULL);
      CHECK(__wine_unix_call_wow64_funcs[i](storage.bytes) == STATUS_SUCCESS);
      CHECK(last_call == (int)i);
   }
}

static void
test_input_pointer_and_scalar_conversion(void)
{
   reset_mocks();
   struct npt_unix_connect_params32 connect = {
      .path = UINT32_C(0x12345678),
      .result_fd = -9,
   };
   CHECK(__wine_unix_call_wow64_funcs[npt_unix_connect](&connect) == STATUS_SUCCESS);
   CHECK((uintptr_t)last_native_pointer == UINT32_C(0x12345678));
   CHECK(connect.result_fd == 41);

   reset_mocks();
   struct npt_unix_rw_params32 read = {
      .fd = 7,
      .buf = UINT32_C(0x23456000),
      .size = UINT64_C(0x1122334455667788),
      .result = 999,
   };
   CHECK(__wine_unix_call_wow64_funcs[npt_unix_read](&read) == STATUS_SUCCESS);
   CHECK(last_fd == 7);
   CHECK((uintptr_t)last_native_pointer == UINT32_C(0x23456000));
   CHECK(last_size == UINT64_C(0x1122334455667788));
   CHECK(read.result == -123);
}

static void
test_pointer_outputs(void)
{
   reset_mocks();
   mock_pointer = UINT32_C(0x34567000);
   struct npt_unix_mmap_params32 mmap32 = {
      .size = UINT64_C(0x2000),
      .fd = 5,
   };
   CHECK(__wine_unix_call_wow64_funcs[npt_unix_mmap](&mmap32) == STATUS_SUCCESS);
   CHECK(mmap_calls == 1);
   CHECK(last_mapping_policy == NPT_UNIX_MAPPING_PE32_LOWVA);
   CHECK(munmap_calls == 0);
   CHECK(mmap32.result_ptr == UINT32_C(0x34567000));

   reset_mocks();
   mock_pointer = (uintptr_t)UINT32_MAX + UINT64_C(1);
   mmap32.result_ptr = UINT32_C(0xdeadbeef);
   CHECK(__wine_unix_call_wow64_funcs[npt_unix_mmap](&mmap32) == STATUS_INVALID_PARAMETER);
   CHECK(mmap_calls == 1);
   CHECK(last_mapping_policy == NPT_UNIX_MAPPING_PE32_LOWVA);
   CHECK(munmap_calls == 1);
   CHECK(mmap32.result_ptr == 0);
   CHECK((uintptr_t)last_native_pointer == (uintptr_t)UINT32_MAX + UINT64_C(1));
   CHECK(last_size == UINT64_C(0x2000));

   reset_mocks();
   mock_pointer = (uintptr_t)UINT32_MAX + UINT64_C(0x1000);
   struct npt_unix_virtgpu_map_params32 map32 = {
      .fd = 9,
      .gem_handle = 17,
      .size = UINT64_C(0x4000),
      .result_ptr = UINT32_C(0xaaaaaaaa),
   };
   CHECK(__wine_unix_call_wow64_funcs[npt_unix_virtgpu_map](&map32) == STATUS_INVALID_PARAMETER);
   CHECK(virtgpu_map_calls == 1);
   CHECK(last_mapping_policy == NPT_UNIX_MAPPING_PE32_LOWVA);
   CHECK(munmap_calls == 1);
   CHECK(map32.result_ptr == 0);
}

static void
test_singleton_pointer_policy(void)
{
   reset_mocks();
   mock_pointer = UINT32_C(0x45678000);
   struct npt_unix_singleton_acquire_params32 acquire = {0};
   CHECK(__wine_unix_call_wow64_funcs[npt_unix_singleton_acquire](&acquire) == STATUS_SUCCESS);
   CHECK(acquire.device_out == UINT32_C(0x45678000));

   reset_mocks();
   mock_pointer = (uintptr_t)UINT32_MAX + UINT64_C(8);
   acquire.device_out = UINT32_C(0xffffffff);
   CHECK(__wine_unix_call_wow64_funcs[npt_unix_singleton_acquire](&acquire) == STATUS_INVALID_PARAMETER);
   CHECK(acquire.device_out == 0);
   CHECK(singleton_release_calls == 1);

   reset_mocks();
   mock_pointer = (uintptr_t)UINT32_MAX + UINT64_C(0x10);
   struct npt_unix_singleton_release_params32 release = {0};
   CHECK(__wine_unix_call_wow64_funcs[npt_unix_singleton_release](&release) == STATUS_INVALID_PARAMETER);
   CHECK(release.device_out == 0);
   CHECK(singleton_release_calls == 1);
   CHECK(singleton_publish_calls == 1);
   CHECK((uintptr_t)last_native_pointer == mock_pointer);

   reset_mocks();
   struct npt_unix_singleton_publish_params32 publish = {
      .device = UINT32_C(0x56789000),
      .success = 1,
   };
   CHECK(__wine_unix_call_wow64_funcs[npt_unix_singleton_publish](&publish) == STATUS_SUCCESS);
   CHECK((uintptr_t)last_native_pointer == UINT32_C(0x56789000));
}

static void
test_nested_structure_copy(void)
{
   reset_mocks();
   fill_output_list = true;
   struct npt_unix_enumerate_outputs_params32 outputs;
   memset(&outputs, 0xa5, sizeof(outputs));
   outputs.expose_all_modes = 1;
   CHECK(__wine_unix_call_wow64_funcs[npt_unix_enumerate_outputs](&outputs) == STATUS_SUCCESS);
   CHECK(outputs.list.num_outputs == 1);
   CHECK(strcmp(outputs.list.outputs[0].name, "Virtual-7") == 0);
   CHECK(outputs.list.outputs[0].desktop_x == -20);
   CHECK(outputs.list.outputs[0].current_width == 1920);
   CHECK(outputs.list.outputs[0].modes[0].height == 1080);
   CHECK(outputs.list.outputs[0].modes[0].preferred);
}

static void
test_failure_propagation(void)
{
   reset_mocks();
   mock_status = STATUS_TEST_FAILURE;
   struct npt_unix_rw_params32 read = {
      .fd = 3,
      .buf = UINT32_C(0x1000),
      .size = 16,
      .result = INT64_C(0x102030405060708),
   };
   CHECK(__wine_unix_call_wow64_funcs[npt_unix_read](&read) == STATUS_TEST_FAILURE);
   CHECK(read.result == INT64_C(0x102030405060708));
   CHECK(last_call == npt_unix_read);
}

int
main(void)
{
   CHECK(npt_unix_funcs_count == 27);
   test_all_table_indices();
   test_input_pointer_and_scalar_conversion();
   test_pointer_outputs();
   test_singleton_pointer_policy();
   test_nested_structure_copy();
   test_failure_propagation();
   puts("neptune wow64 unixlib thunk tests: PASS");
   return 0;
}

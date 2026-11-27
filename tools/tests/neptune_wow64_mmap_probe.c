/*
 * PE32 end-to-end Neptune mmap proof through Wine WoW64 unixlib dispatch.
 *
 * A native peer supplies a shared memfd.  This probe asks nptunix.so to map
 * it through npt_unix_mmap, verifies the returned address is PE32-safe, reads
 * native-written bytes, writes an acknowledgement through the mapping, and
 * dispatches npt_unix_munmap.  The peer independently verifies the write and
 * that the VMA disappeared.
 */

#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <windows.h>
#include <winternl.h>

#include "npt_unixlib.h"

#define MemoryWineUnixFuncs 1000
#define SOCKET_PATH "/tmp/neptune-wow64-mmap.sock"
#define MAP_SIZE UINT64_C(65536)
#define LOWVA_BEGIN UINT32_C(0x68000000)
#define LOWVA_END UINT32_C(0x7f000000)
#define NATIVE_MAGIC "NPT-NATIVE-OK"
#define PE32_ACK "PE32-ACK"
#define ACK_OFFSET 32

typedef NTSTATUS (WINAPI *pfn_NtQueryVirtualMemory)(
   HANDLE, LPCVOID, int, PVOID, SIZE_T, SIZE_T *);
typedef uint64_t unixlib_handle_t;
typedef NTSTATUS (WINAPI *pfn_unix_call_dispatcher)(
   unixlib_handle_t, unsigned int, void *);

static unixlib_handle_t unix_handle;
static pfn_unix_call_dispatcher dispatcher;

static int
unix_call(unsigned int call, void *params, const char *what)
{
   NTSTATUS status = dispatcher(unix_handle, call, params);
   if (status) {
      fprintf(stderr, "%s failed: 0x%08lx\n", what, (unsigned long)status);
      return 0;
   }
   return 1;
}

static int
setup_unixlib(void)
{
   HMODULE bridge = LoadLibraryA("nptunix.dll");
   HMODULE ntdll;
   pfn_unix_call_dispatcher *dispatcher_slot;
   pfn_NtQueryVirtualMemory query_virtual_memory;
   NTSTATUS status;

   if (!bridge) {
      fprintf(stderr, "LoadLibraryA(nptunix.dll) failed: %lu\n",
              (unsigned long)GetLastError());
      return 0;
   }
   ntdll = GetModuleHandleA("ntdll.dll");
   if (!ntdll)
      return 0;

   dispatcher_slot = (pfn_unix_call_dispatcher *)GetProcAddress(
      ntdll, "__wine_unix_call_dispatcher");
   if (!dispatcher_slot || !*dispatcher_slot)
      return 0;
   dispatcher = *dispatcher_slot;

   query_virtual_memory = (pfn_NtQueryVirtualMemory)GetProcAddress(
      ntdll, "NtQueryVirtualMemory");
   if (!query_virtual_memory)
      return 0;

   status = query_virtual_memory(GetCurrentProcess(), bridge,
                                 MemoryWineUnixFuncs, &unix_handle,
                                 sizeof(unix_handle), NULL);
   if (status) {
      fprintf(stderr, "MemoryWineUnixFuncs failed: 0x%08lx\n",
              (unsigned long)status);
      return 0;
   }
   return 1;
}

int
main(void)
{
   struct npt_unix_connect_params connect = {
      .path = SOCKET_PATH,
      .result_fd = -1,
   };
   struct npt_unix_receive_fd_params receive = { .sock_fd = -1, .result_fd = -1 };
   struct npt_unix_mmap_params map = { .size = MAP_SIZE, .fd = -1, .result_ptr = NULL };
   struct npt_unix_munmap_params unmap;
   struct npt_unix_rw_params io;
   struct npt_unix_close_params close_params;
   uint32_t address;
   char byte;

   if (!setup_unixlib())
      return 10;
   if (!unix_call(npt_unix_connect, &connect, "connect") || connect.result_fd < 0)
      return 11;

   receive.sock_fd = connect.result_fd;
   if (!unix_call(npt_unix_receive_fd, &receive, "receive_fd") || receive.result_fd < 0)
      return 12;

   map.fd = receive.result_fd;
   if (!unix_call(npt_unix_mmap, &map, "mmap") || !map.result_ptr)
      return 13;

   address = (uint32_t)(uintptr_t)map.result_ptr;
   if ((uintptr_t)map.result_ptr > UINT32_MAX ||
       address < LOWVA_BEGIN || address >= LOWVA_END) {
      fprintf(stderr, "mmap returned non-PE32-safe address: %p\n", map.result_ptr);
      return 14;
   }
   if (strcmp((const char *)map.result_ptr, NATIVE_MAGIC) != 0) {
      fprintf(stderr, "native bytes mismatch at %p: %.20s\n",
              map.result_ptr, (const char *)map.result_ptr);
      return 15;
   }
   memcpy((char *)map.result_ptr + ACK_OFFSET, PE32_ACK, sizeof(PE32_ACK));

   io.fd = connect.result_fd;
   io.buf = &address;
   io.size = sizeof(address);
   io.result = -1;
   if (!unix_call(npt_unix_write, &io, "write(address)") ||
       io.result != (int64_t)sizeof(address))
      return 16;

   byte = 0;
   io.buf = &byte;
   io.size = 1;
   io.result = -1;
   if (!unix_call(npt_unix_read, &io, "read(ready)") || io.result != 1 || byte != 'R')
      return 17;

   unmap.addr = map.result_ptr;
   unmap.size = MAP_SIZE;
   if (!unix_call(npt_unix_munmap, &unmap, "munmap"))
      return 18;

   byte = 'D';
   io.buf = &byte;
   io.size = 1;
   io.result = -1;
   if (!unix_call(npt_unix_write, &io, "write(done)") || io.result != 1)
      return 19;

   close_params.fd = receive.result_fd;
   if (!unix_call(npt_unix_close, &close_params, "close(memfd)"))
      return 20;
   close_params.fd = connect.result_fd;
   if (!unix_call(npt_unix_close, &close_params, "close(socket)"))
      return 21;

   printf("NEPTUNE_WOW64_MMAP_PASS addr=0x%08lx native_read=1 pe32_write=1 munmap_dispatched=1\n",
          (unsigned long)address);
   return 0;
}

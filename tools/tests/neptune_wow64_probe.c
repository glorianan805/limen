/*
 * Minimal PE32 Wine unixlib boundary probe for Neptune.
 *
 * This deliberately calls the same Wine dispatcher setup used by Neptune's
 * Windows-side runtime, then invokes the pointer-free alloc_obj_id thunk.  A
 * success proves:
 *
 *   PE32 nptunix.dll -> Wine WoW64 unixlib lookup -> wow64 function table
 *   -> explicit Neptune thunk -> existing native implementation.
 */

#include <stdint.h>
#include <stdio.h>
#include <windows.h>
#include <winternl.h>

#include "npt_unixlib.h"

#define MemoryWineUnixFuncs 1000

typedef NTSTATUS (WINAPI *pfn_NtQueryVirtualMemory)(
   HANDLE, LPCVOID, int, PVOID, SIZE_T, SIZE_T *);

typedef uint64_t unixlib_handle_t;
typedef NTSTATUS (WINAPI *pfn_unix_call_dispatcher)(
   unixlib_handle_t, unsigned int, void *);

int
main(void)
{
   HMODULE bridge = LoadLibraryA("nptunix.dll");
   if (!bridge) {
      fprintf(stderr, "probe: LoadLibraryA(nptunix.dll) failed: %lu\n",
              (unsigned long)GetLastError());
      return 10;
   }

   HMODULE ntdll = GetModuleHandleA("ntdll.dll");
   if (!ntdll) {
      fprintf(stderr, "probe: ntdll.dll not loaded\n");
      return 11;
   }

   pfn_unix_call_dispatcher *dispatcher_slot =
      (pfn_unix_call_dispatcher *)GetProcAddress(
         ntdll, "__wine_unix_call_dispatcher");
   if (!dispatcher_slot || !*dispatcher_slot) {
      fprintf(stderr, "probe: __wine_unix_call_dispatcher not found\n");
      return 12;
   }

   pfn_NtQueryVirtualMemory query_virtual_memory =
      (pfn_NtQueryVirtualMemory)GetProcAddress(ntdll, "NtQueryVirtualMemory");
   if (!query_virtual_memory) {
      fprintf(stderr, "probe: NtQueryVirtualMemory not found\n");
      return 13;
   }

   unixlib_handle_t unix_handle = 0;
   NTSTATUS status = query_virtual_memory(
      GetCurrentProcess(), bridge, MemoryWineUnixFuncs,
      &unix_handle, sizeof(unix_handle), NULL);
   if (status) {
      fprintf(stderr,
              "probe: MemoryWineUnixFuncs query failed: 0x%08lx\n",
              (unsigned long)status);
      return 14;
   }

   struct npt_unix_alloc_obj_id_params params = {0};
   status = (*dispatcher_slot)(unix_handle, npt_unix_alloc_obj_id, &params);
   if (status) {
      fprintf(stderr, "probe: unix call failed: 0x%08lx\n",
              (unsigned long)status);
      return 15;
   }
   if (!params.result_id) {
      fprintf(stderr, "probe: native alloc_obj_id returned zero\n");
      return 16;
   }

   printf("NEPTUNE_WOW64_PROBE_PASS handle=0x%llx call=%u result_id=%llu\n",
          (unsigned long long)unix_handle,
          (unsigned)npt_unix_alloc_obj_id,
          (unsigned long long)params.result_id);
   return 0;
}

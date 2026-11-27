#define WIN32_LEAN_AND_MEAN
#include <windows.h>

#include <inttypes.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

#define RESERVED_PROBE_BEGIN UINT64_C(0x10000000)
#define RESERVED_PROBE_END   UINT64_C(0x60000000)
#define LIVE_LOWVA_BLOCKER_ADDR UINT64_C(0x68000000)
#define LIVE_LOWVA_ADDR         UINT64_C(0x68010000)
#define LIVE_LOWVA_SIZE         65536
#define LIVE_LOWVA_MAGIC     "NPTLOWVA-FD-OFFSET"
#define LIVE_LOWVA_ACK       "PE32-ACK"

static const char *state_name(DWORD state)
{
    switch (state) {
    case MEM_FREE: return "free";
    case MEM_RESERVE: return "reserve";
    case MEM_COMMIT: return "commit";
    default: return "other";
    }
}

static void dump_virtual_query(void)
{
    uint64_t cursor = RESERVED_PROBE_BEGIN;
    unsigned free_regions = 0;
    unsigned occupied_regions = 0;
    uint64_t free_bytes = 0;
    uint64_t occupied_bytes = 0;

    while (cursor < RESERVED_PROBE_END) {
        MEMORY_BASIC_INFORMATION mbi;
        SIZE_T got = VirtualQuery((LPCVOID)(uintptr_t)cursor, &mbi, sizeof(mbi));
        if (!got) {
            printf("WOW64_VQ_FAIL:cursor=0x%08" PRIx64 " error=%lu\n",
                   cursor, (unsigned long)GetLastError());
            break;
        }

        uint64_t base = (uint64_t)(uintptr_t)mbi.BaseAddress;
        uint64_t end = base + (uint64_t)mbi.RegionSize;
        if (end <= cursor)
            break;
        uint64_t clipped_begin = base < RESERVED_PROBE_BEGIN ? RESERVED_PROBE_BEGIN : base;
        uint64_t clipped_end = end > RESERVED_PROBE_END ? RESERVED_PROBE_END : end;
        uint64_t bytes = clipped_end > clipped_begin ? clipped_end - clipped_begin : 0;

        if (mbi.State == MEM_FREE) {
            ++free_regions;
            free_bytes += bytes;
        } else {
            ++occupied_regions;
            occupied_bytes += bytes;
            printf("WOW64_VQ_OCCUPIED:0x%08" PRIx64 "-0x%08" PRIx64
                   " state=%s protect=0x%lx type=0x%lx\n",
                   clipped_begin, clipped_end, state_name(mbi.State),
                   (unsigned long)mbi.Protect, (unsigned long)mbi.Type);
        }
        cursor = end;
    }

    printf("WOW64_VQ_SUMMARY:free_regions=%u free_bytes=%" PRIu64
           " occupied_regions=%u occupied_bytes=%" PRIu64 "\n",
           free_regions, free_bytes, occupied_regions, occupied_bytes);
}

static void dump_proc_maps(long unix_pid)
{
    char proc_path[128];
    snprintf(proc_path, sizeof(proc_path), "Z:\\proc\\%ld\\maps", unix_pid);
    FILE *f = fopen(proc_path, "r");
    if (!f) {
        printf("WOW64_PROC_MAPS_UNAVAILABLE:unix_pid=%ld\n", unix_pid);
        return;
    }

    char line[1024];
    unsigned low_count = 0;
    unsigned overlap_count = 0;
    while (fgets(line, sizeof(line), f)) {
        unsigned long long begin = 0, end = 0;
        if (sscanf(line, "%llx-%llx", &begin, &end) != 2)
            continue;
        if (begin < UINT64_C(0x100000000)) {
            ++low_count;
            if ((uint64_t)begin < RESERVED_PROBE_END && (uint64_t)end > RESERVED_PROBE_BEGIN) {
                ++overlap_count;
                line[strcspn(line, "\r\n")] = 0;
                printf("WOW64_PROC_OVERLAP:%s\n", line);
            }
        }
    }
    fclose(f);
    printf("WOW64_PROC_SUMMARY:unix_pid=%ld low_mappings=%u aperture_overlaps=%u\n",
           unix_pid, low_count, overlap_count);
}

static long current_unix_pid(void)
{
    typedef LONG (WINAPI *nt_query_process_fn)(HANDLE, int, PVOID, ULONG, PULONG);
    HMODULE ntdll = GetModuleHandleA("ntdll.dll");
    nt_query_process_fn query = ntdll
        ? (nt_query_process_fn)GetProcAddress(ntdll, "NtQueryInformationProcess")
        : NULL;
    LONG unix_pid = -1;
    ULONG returned = 0;
    if (!query)
        return -1;

    LONG status = query(GetCurrentProcess(), 1101, &unix_pid, sizeof(unix_pid), &returned);
    printf("WOW64_UNIX_PID:status=0x%08lx pid=%ld returned=%lu\n",
           (unsigned long)status, (long)unix_pid, (unsigned long)returned);
    return status >= 0 ? (long)unix_pid : -1;
}

int main(void)
{
    SYSTEM_INFO si;
    MEMORY_BASIC_INFORMATION shared;
    BOOL wow = FALSE;

    GetSystemInfo(&si);
    IsWow64Process(GetCurrentProcess(), &wow);

    printf("WOW64_LOWVA_ENV:pointer_bits=%zu wow64=%d min=%p max=%p granularity=%lu page=%lu\n",
           sizeof(void *) * 8, wow ? 1 : 0,
           si.lpMinimumApplicationAddress, si.lpMaximumApplicationAddress,
           (unsigned long)si.dwAllocationGranularity,
           (unsigned long)si.dwPageSize);

    memset(&shared, 0, sizeof(shared));
    if (VirtualQuery((LPCVOID)(uintptr_t)UINT32_C(0x7ffe0000), &shared, sizeof(shared))) {
        printf("WOW64_SHARED_USER_DATA:base=%p size=%zu state=%s protect=0x%lx\n",
               shared.BaseAddress, (size_t)shared.RegionSize, state_name(shared.State),
               (unsigned long)shared.Protect);
    }

    long unix_pid = current_unix_pid();
    dump_virtual_query();
    if (unix_pid > 0)
        dump_proc_maps(unix_pid);

    void *low_blocker = VirtualAlloc((LPVOID)(uintptr_t)LIVE_LOWVA_BLOCKER_ADDR,
                                     LIVE_LOWVA_SIZE,
                                     MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
    printf("WOW64_LOWVA_BLOCKER:requested=0x%08" PRIx64 " result=%p error=%lu\n",
           LIVE_LOWVA_BLOCKER_ADDR, low_blocker, (unsigned long)GetLastError());
    if (low_blocker != (void *)(uintptr_t)LIVE_LOWVA_BLOCKER_ADDR)
        return 4;

    void *guest_fixed = VirtualAlloc((LPVOID)(uintptr_t)RESERVED_PROBE_BEGIN, 65536,
                                     MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
    printf("WOW64_FIXED_VIRTUALALLOC:requested=0x%08" PRIx64 " result=%p error=%lu\n",
           RESERVED_PROBE_BEGIN, guest_fixed, (unsigned long)GetLastError());
    if (guest_fixed) {
        ((volatile unsigned char *)guest_fixed)[0] = 0x5a;
        ((volatile unsigned char *)guest_fixed)[65535] = 0xa5;
        MEMORY_BASIC_INFORMATION mbi;
        if (VirtualQuery(guest_fixed, &mbi, sizeof(mbi))) {
            printf("WOW64_FIXED_VQ:base=%p size=%zu state=%s protect=0x%lx\n",
                   mbi.BaseAddress, (size_t)mbi.RegionSize, state_name(mbi.State),
                   (unsigned long)mbi.Protect);
        }
        if (unix_pid > 0)
            dump_proc_maps(unix_pid);
        printf("WOW64_FIXED_HOLD:milliseconds=5000\n");
        fflush(stdout);
        Sleep(5000);
        VirtualFree(guest_fixed, 0, MEM_RELEASE);
    }

    char live_buf[sizeof(LIVE_LOWVA_MAGIC)] = {0};
    SIZE_T live_read = 0;
    BOOL read_ok = ReadProcessMemory(GetCurrentProcess(),
                                     (LPCVOID)(uintptr_t)LIVE_LOWVA_ADDR,
                                     live_buf, sizeof(live_buf), &live_read);
    printf("WOW64_LIVE_LOWVA_READ:ok=%d bytes=%zu data=%s error=%lu\n",
           read_ok ? 1 : 0, (size_t)live_read, read_ok ? live_buf : "",
           (unsigned long)GetLastError());
    if (!read_ok || live_read != sizeof(live_buf) ||
        memcmp(live_buf, LIVE_LOWVA_MAGIC, sizeof(live_buf))) {
        printf("WOW64_LIVE_LOWVA_FAIL:shared native mapping not PE32-readable\n");
        return 5;
    }

    volatile unsigned char *live_direct =
        (volatile unsigned char *)(uintptr_t)LIVE_LOWVA_ADDR;
    int direct_read_ok = 1;
    for (size_t i = 0; i < sizeof(LIVE_LOWVA_MAGIC); ++i) {
        if (live_direct[i] != (unsigned char)LIVE_LOWVA_MAGIC[i]) {
            direct_read_ok = 0;
            break;
        }
    }
    printf("WOW64_LIVE_LOWVA_DIRECT_READ:ok=%d\n", direct_read_ok);
    if (!direct_read_ok)
        return 6;

    for (size_t i = 0; i < sizeof(LIVE_LOWVA_ACK); ++i)
        live_direct[32 + i] = (unsigned char)LIVE_LOWVA_ACK[i];
    printf("WOW64_LIVE_LOWVA_DIRECT_WRITE:bytes=%zu\n", sizeof(LIVE_LOWVA_ACK));

    SetLastError(0);
    void *collision = VirtualAlloc((LPVOID)(uintptr_t)LIVE_LOWVA_ADDR,
                                   LIVE_LOWVA_SIZE,
                                   MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
    DWORD collision_error = GetLastError();
    printf("WOW64_LIVE_LOWVA_COLLISION:result=%p error=%lu\n",
           collision, (unsigned long)collision_error);
    if (collision) {
        VirtualFree(collision, 0, MEM_RELEASE);
        printf("WOW64_LIVE_LOWVA_FAIL:Wine overwrote native low mapping\n");
        return 7;
    }

    MEMORY_BASIC_INFORMATION live_mbi;
    memset(&live_mbi, 0, sizeof(live_mbi));
    if (VirtualQuery((LPCVOID)(uintptr_t)LIVE_LOWVA_ADDR, &live_mbi, sizeof(live_mbi))) {
        printf("WOW64_LIVE_LOWVA_VQ:base=%p size=%zu state=%s protect=0x%lx type=0x%lx\n",
               live_mbi.BaseAddress, (size_t)live_mbi.RegionSize,
               state_name(live_mbi.State), (unsigned long)live_mbi.Protect,
               (unsigned long)live_mbi.Type);
    }

    memset(live_buf, 0, sizeof(live_buf));
    live_read = 0;
    read_ok = ReadProcessMemory(GetCurrentProcess(),
                                (LPCVOID)(uintptr_t)LIVE_LOWVA_ADDR,
                                live_buf, sizeof(live_buf), &live_read);
    if (!read_ok || memcmp(live_buf, LIVE_LOWVA_MAGIC, sizeof(live_buf))) {
        printf("WOW64_LIVE_LOWVA_FAIL:data changed after Wine collision attempt\n");
        return 8;
    }

    printf("WOW64_LIVE_LOWVA_SHARED_OK:addr=0x%08" PRIx64 "\n", LIVE_LOWVA_ADDR);
    VirtualFree(low_blocker, 0, MEM_RELEASE);
    printf("LIMEN_WOW64_LOWVA_MAP_PROBE_OK\n");
    return 0;
}

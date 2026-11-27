#ifndef LIMEN_LEGACY_PROBE_H
#define LIMEN_LEGACY_PROBE_H

#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <stdio.h>
#include <stdint.h>

#ifndef IMAGE_FILE_MACHINE_UNKNOWN
#define IMAGE_FILE_MACHINE_UNKNOWN 0
#endif
#ifndef IMAGE_FILE_MACHINE_I386
#define IMAGE_FILE_MACHINE_I386 0x014c
#endif
#ifndef IMAGE_FILE_MACHINE_AMD64
#define IMAGE_FILE_MACHINE_AMD64 0x8664
#endif
#ifndef IMAGE_FILE_MACHINE_ARM64
#define IMAGE_FILE_MACHINE_ARM64 0xaa64
#endif

static const char *limen_process_arch(void)
{
    return sizeof(void *) == 4 ? "x86" : "x86-64";
}

static int limen_probe_system_dll(const char *name)
{
    HMODULE module = GetModuleHandleA(name);
    char path[MAX_PATH];
    DWORD length;
    if (!module)
        module = LoadLibraryA(name);
    if (!module) {
        fprintf(stderr, "LIMEN_LEGACY_FAILED:dll:%s:error=%lu\n",
                name, (unsigned long)GetLastError());
        return 0;
    }
    length = GetModuleFileNameA(module, path, (DWORD)sizeof(path));
    if (!length || length >= sizeof(path)) {
        fprintf(stderr, "LIMEN_LEGACY_FAILED:dll-path:%s:error=%lu\n",
                name, (unsigned long)GetLastError());
        return 0;
    }
    printf("LIMEN_SYSTEM_DLL:name=%s path=%s\n", name, path);
    return 1;
}

static void limen_print_process_architecture(const char *role)
{
    typedef BOOL (WINAPI *is_wow64_process2_fn)(HANDLE, USHORT *, USHORT *);
    HMODULE kernel32 = GetModuleHandleA("kernel32.dll");
    is_wow64_process2_fn query = kernel32
        ? (is_wow64_process2_fn)(void *)GetProcAddress(kernel32, "IsWow64Process2")
        : NULL;
    USHORT process_machine = IMAGE_FILE_MACHINE_UNKNOWN;
    USHORT native_machine = IMAGE_FILE_MACHINE_UNKNOWN;

    if (query && query(GetCurrentProcess(), &process_machine, &native_machine)) {
        printf("LIMEN_PROCESS_ARCH:role=%s pointer_bits=%u process=%s process_machine=0x%04x native_machine=0x%04x\n",
               role, (unsigned)(sizeof(void *) * 8), limen_process_arch(),
               (unsigned)process_machine, (unsigned)native_machine);
    } else {
        SYSTEM_INFO info;
        GetNativeSystemInfo(&info);
        printf("LIMEN_PROCESS_ARCH:role=%s pointer_bits=%u process=%s native_processor_arch=%u wow64_process2=unavailable\n",
               role, (unsigned)(sizeof(void *) * 8), limen_process_arch(),
               (unsigned)info.wProcessorArchitecture);
    }
}

static int limen_probe_runtime(const char *role, const char *graphics_dll)
{
    static const char *const dlls[] = {
        "ntdll.dll", "kernel32.dll", "user32.dll", "gdi32.dll"
    };
    unsigned i;
    limen_print_process_architecture(role);
    for (i = 0; i < sizeof(dlls) / sizeof(dlls[0]); ++i) {
        if (!limen_probe_system_dll(dlls[i]))
            return 0;
    }
    if (graphics_dll && !limen_probe_system_dll(graphics_dll))
        return 0;
    printf("LIMEN_RUNTIME_DLLS_OK:role=%s arch=%s\n", role, limen_process_arch());
    return 1;
}

static int __attribute__((unused)) limen_spawn_i386_helper(void)
{
    static const char application[] =
        "Z:\\opt\\limen\\workloads\\legacy-helper-i386.exe";
    char command[] =
        "\"Z:\\opt\\limen\\workloads\\legacy-helper-i386.exe\" --installer-helper";
    STARTUPINFOA startup = {0};
    PROCESS_INFORMATION process = {0};
    DWORD exit_code = 0;

    if (sizeof(void *) != 8) {
        fprintf(stderr, "LIMEN_LEGACY_FAILED:mixed-parent-not-x64\n");
        return 0;
    }

    startup.cb = sizeof(startup);
    printf("LIMEN_MIXED_LAUNCH_BEGIN:parent=x86-64 child=x86\n");
    if (!CreateProcessA(application, command, NULL, NULL, TRUE, 0, NULL, NULL,
                        &startup, &process)) {
        fprintf(stderr, "LIMEN_LEGACY_FAILED:CreateProcessA:error=%lu\n",
                (unsigned long)GetLastError());
        return 0;
    }
    if (WaitForSingleObject(process.hProcess, 15000) != WAIT_OBJECT_0 ||
        !GetExitCodeProcess(process.hProcess, &exit_code)) {
        fprintf(stderr, "LIMEN_LEGACY_FAILED:helper-wait:error=%lu\n",
                (unsigned long)GetLastError());
        TerminateProcess(process.hProcess, 125);
        CloseHandle(process.hThread);
        CloseHandle(process.hProcess);
        return 0;
    }
    CloseHandle(process.hThread);
    CloseHandle(process.hProcess);
    if (exit_code != 0) {
        fprintf(stderr, "LIMEN_LEGACY_FAILED:helper-exit:%lu\n",
                (unsigned long)exit_code);
        return 0;
    }
    printf("LIMEN_MIXED_BITNESS_OK:parent=x86-64 child=x86\n");
    printf("LIMEN_INSTALLER_PATTERN_OK:bootstrap=x86-64 helper=x86 child_window=1\n");
    return 1;
}

#endif

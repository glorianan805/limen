/* Local MSI host-selection fixture. No vendor code or installer payload. */
#include <windows.h>
#include <msi.h>
#include <msiquery.h>
#include <stdio.h>

#ifndef FIXTURE_MACHINE
#error Define the PE architecture being tested
#endif

__declspec(dllexport) UINT WINAPI Observe(MSIHANDLE install)
{
    USHORT process_machine, native_machine, effective;
    WCHAR property[32], value[64], executable[MAX_PATH];
    SYSTEM_INFO system, native;
    BOOL (WINAPI *is_wow64_process2)(HANDLE, USHORT *, USHORT *) =
        (void *)GetProcAddress(GetModuleHandleA("kernel32.dll"), "IsWow64Process2");
    USHORT (WINAPI *current_machine)(void) =
        (void *)GetProcAddress(GetModuleHandleA("ntdll.dll"), "RtlWow64GetCurrentMachine");
    if (!is_wow64_process2 || !is_wow64_process2(GetCurrentProcess(), &process_machine, &native_machine))
        return ERROR_INSTALL_FAILURE;
    /* ARM64EC can report UNKNOWN through IsWow64Process2. Query the current
     * Wine machine rather than mistaking that for native ARM64 execution. */
    if (!current_machine) return ERROR_INSTALL_FAILURE;
    effective = current_machine();
    GetSystemInfo(&system);
    GetNativeSystemInfo(&native);
    GetModuleFileNameW(NULL, executable, MAX_PATH);
    printf("MSI_CA: dll=%04x current=%04x wow64=%04x native=%04x pid=%lu host=%ls\n",
           FIXTURE_MACHINE, effective, process_machine, native_machine, GetCurrentProcessId(), executable);
    fflush(stdout);
    if (effective != FIXTURE_MACHINE) return ERROR_INSTALL_FAILURE;
    swprintf(property, 32, L"CA_%04X", FIXTURE_MACHINE);
    swprintf(value, 64, L"%04x:%lu:%u:%u", effective, GetCurrentProcessId(),
             system.wProcessorArchitecture, native.wProcessorArchitecture);
    return MsiSetPropertyW(install, property, value);
}

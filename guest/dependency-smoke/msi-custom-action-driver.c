/* One real MSI database, three DLL architectures, repeated host reuse.
 * Run on ARM64 Wine; the fixture checks both architecture and PID isolation.
 */
#include <windows.h>
#include <msi.h>
#include <msiquery.h>
#include <stdio.h>
#include <stdlib.h>

static void require(UINT result, const char *operation)
{
    if (result != ERROR_SUCCESS)
    {
        fprintf(stderr, "MSI_FIXTURE: %s failed: %u\n", operation, result);
        exit(1);
    }
}

static void query(MSIHANDLE database, const char *sql, MSIHANDLE record)
{
    MSIHANDLE view;
    require(MsiDatabaseOpenViewA(database, sql, &view), sql);
    require(MsiViewExecute(view, record), "execute query");
    MsiViewClose(view);
    MsiCloseHandle(view);
}

int main(int argc, char **argv)
{
    const char *actions[] = {"ObserveX86", "ObserveX64", "ObserveArm64"};
    const char *properties[] = {"CA_014C", "CA_8664", "CA_AA64"};
    const unsigned int machines[] = {0x014c, 0x8664, 0xaa64};
    DWORD pids[3] = {0};
    MSIHANDLE database, summary, record, package;
    char temporary[MAX_PATH], path[MAX_PATH], sql[256], value[64];
    unsigned int pass, i, observed, pid, system_arch, native_arch;
    DWORD length;
    if (argc != 4) return 2;
    GetTempPathA(sizeof(temporary), temporary);
    GetTempFileNameA(temporary, "lca", 0, path);
    DeleteFileA(path);
    MsiSetInternalUI(INSTALLUILEVEL_NONE, NULL);
    require(MsiOpenDatabaseA(path, MSIDBOPEN_CREATE, &database), "create database");
    query(database, "CREATE TABLE `Property` (`Property` CHAR(72) NOT NULL, `Value` CHAR(0) LOCALIZABLE PRIMARY KEY `Property`)", 0);
    query(database, "INSERT INTO `Property` (`Property`,`Value`) VALUES ('ProductCode','{DE75C909-6131-45C6-9CB4-F7BFCF44F649}')", 0);
    query(database, "INSERT INTO `Property` (`Property`,`Value`) VALUES ('ProductName','Limen MSI architecture fixture')", 0);
    query(database, "INSERT INTO `Property` (`Property`,`Value`) VALUES ('ProductVersion','1.0.0')", 0);
    query(database, "INSERT INTO `Property` (`Property`,`Value`) VALUES ('ProductLanguage','1033')", 0);
    query(database, "CREATE TABLE `Binary` (`Name` CHAR(72) NOT NULL, `Data` OBJECT NOT NULL PRIMARY KEY `Name`)", 0);
    query(database, "CREATE TABLE `CustomAction` (`Action` CHAR(72) NOT NULL, `Type` SHORT NOT NULL, `Source` CHAR(72), `Target` CHAR(255) PRIMARY KEY `Action`)", 0);
    for (i = 0; i < 3; i++)
    {
        record = MsiCreateRecord(2);
        require(MsiRecordSetStringA(record, 1, actions[i]), "set binary name");
        require(MsiRecordSetStreamA(record, 2, argv[i + 1]), "set DLL stream");
        query(database, "INSERT INTO `Binary` (`Name`,`Data`) VALUES (?,?)", record);
        MsiCloseHandle(record);
        snprintf(sql, sizeof(sql), "INSERT INTO `CustomAction` (`Action`,`Type`,`Source`,`Target`) VALUES ('%s',1,'%s','Observe')", actions[i], actions[i]);
        query(database, sql, 0);
    }
    require(MsiGetSummaryInformationA(database, NULL, 3, &summary), "summary");
    require(MsiSummaryInfoSetPropertyA(summary, 7, VT_LPSTR, 0, NULL, "Intel;1033"), "template");
    require(MsiSummaryInfoSetPropertyA(summary, 9, VT_LPSTR, 0, NULL, "{58142CAC-2D1A-42DA-B1A4-5C2D98F6A174}"), "package code");
    require(MsiSummaryInfoSetPropertyA(summary, 14, VT_I4, 200, NULL, NULL), "installer version");
    require(MsiSummaryInfoPersist(summary), "persist summary");
    MsiCloseHandle(summary);
    require(MsiDatabaseCommit(database), "commit database");
    MsiCloseHandle(database);
    require(MsiOpenPackageA(path, &package), "open package");
    for (pass = 0; pass < 2; pass++)
        for (i = 0; i < 3; i++)
        {
            require(MsiDoActionA(package, actions[i]), actions[i]);
            length = sizeof(value);
            require(MsiGetPropertyA(package, properties[i], value, &length), "read observation");
            printf("MSI_FIXTURE: pass=%u action=%s value=%s\n", pass, actions[i], value);
            if (sscanf(value, "%x:%u:%u:%u", &observed, &pid, &system_arch, &native_arch) != 4 ||
                observed != machines[i] || !pid || system_arch != (i == 0 ? 0 : i == 1 ? 9 : 12) ||
                native_arch != (i == 2 ? 12 : 9))
                return 1;
            if (pass && pid != pids[i]) return 1;
            pids[i] = pid;
        }
    if (pids[0] == pids[1] || pids[0] == pids[2] || pids[1] == pids[2]) return 1;
    MsiCloseHandle(package); /* all three servers must exit */
    DeleteFileA(path);
    puts("MSI_FIXTURE: all architectures, isolated hosts, reuse and shutdown pass");
    return 0;
}

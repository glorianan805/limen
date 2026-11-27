// Standalone, offline macOS capacity probe/recorder. No developer tools at runtime.
// Build: clang -O2 -mmacosx-version-min=12.0 -fobjc-arc -Wall -Wextra -Werror
//        -framework Foundation tools/limen-capacity.m -o limen-capacity
// proc_pid_rusage CPU fields are Mach ticks; footprint/resident fields are bytes.
#import <Foundation/Foundation.h>
#include <libproc.h>
#include <mach/mach.h>
#include <mach/mach_time.h>
#include <sys/resource.h>
#include <sys/stat.h>
#include <sys/mount.h>
#include <sys/sysctl.h>
#include <signal.h>
#include <math.h>

static volatile sig_atomic_t stopped;
static void stopRecording(int sig) { (void)sig; stopped = 1; }
static id nullValue(void) { return [NSNull null]; }
static id numberSysctl(NSString *key) {
    uint64_t value = 0;
    size_t size = sizeof(value);
    if (sysctlbyname(key.UTF8String, &value, &size, NULL, 0)) return nullValue();
    if (size != 4 && size != 8) return nullValue();
    return @(value);
}
static id stringSysctl(NSString *key) {
    char text[512] = {0}; size_t size = sizeof(text);
    if (sysctlbyname(key.UTF8String, text, &size, NULL, 0)) return nullValue();
    return [NSString stringWithUTF8String:text] ?: nullValue();
}
static double monotonic(void) { return NSProcessInfo.processInfo.systemUptime; }
static NSDictionary *conditions(void) {
    NSProcessInfo *info = NSProcessInfo.processInfo;
    double load[3] = {0}; int n = getloadavg(load, 3);
    vm_statistics64_data_t vm = {0}; mach_msg_type_number_t count = HOST_VM_INFO64_COUNT;
    mach_port_t host = mach_host_self();
    kern_return_t ok = host_statistics64(host, HOST_VM_INFO64, (host_info64_t)&vm, &count);
    mach_port_deallocate(mach_task_self(), host);
    struct xsw_usage swap = {0}; size_t size = sizeof(swap);
    BOOL hasSwap = !sysctlbyname("vm.swapusage", &swap, &size, NULL, 0);
    return @{@"load": n == 3 ? @[@(load[0]), @(load[1]), @(load[2])] : nullValue(),
        @"thermal_state": @(info.thermalState),
        @"low_power_mode": @(info.lowPowerModeEnabled),
        @"memory_pressure_level": numberSysctl(@"kern.memorystatus_vm_pressure_level"),
        @"memory": ok == KERN_SUCCESS ? @{@"page_size": @(vm_kernel_page_size),
            @"free_pages": @(vm.free_count), @"active_pages": @(vm.active_count),
            @"inactive_pages": @(vm.inactive_count), @"wired_pages": @(vm.wire_count),
            @"compressor_pages": @(vm.compressor_page_count), @"compressions": @(vm.compressions),
            @"decompressions": @(vm.decompressions), @"swapins": @(vm.swapins),
            @"swapouts": @(vm.swapouts)} : nullValue(),
        @"swap_used_bytes": hasSwap ? @(swap.xsu_used) : nullValue()};
}
static NSDictionary *probe(NSString *disk) {
    NSMutableArray *tiers = [NSMutableArray array];
    id n = numberSysctl(@"hw.nperflevels");
    // Never assume perflevel0 means Performance or that other tiers are Efficiency.
    unsigned levels = [n isKindOfClass:NSNumber.class] ? [n unsignedIntValue] : 0;
    for (unsigned i = 0; i < MIN(levels, 64); ++i) {
        NSMutableDictionary *tier = [@{@"index": @(i)} mutableCopy];
        NSString *base = [NSString stringWithFormat:@"hw.perflevel%u.", i];
        for (NSString *key in @[@"name", @"physicalcpu", @"physicalcpu_max", @"logicalcpu",
                @"logicalcpu_max", @"cpusperl2", @"l1icachesize", @"l1dcachesize",
                @"l2cachesize", @"l3cachesize"]) {
            tier[key] = [key isEqual:@"name"] ? stringSysctl([base stringByAppendingString:key])
                : numberSysctl([base stringByAppendingString:key]);
        }
        [tiers addObject:tier];
    }
    // system_profiler is shipped with macOS. Run once, never in the sample loop.
    NSTask *task = [NSTask new]; NSPipe *pipe = [NSPipe pipe];
    task.executableURL = [NSURL fileURLWithPath:@"/usr/sbin/system_profiler"];
    task.arguments = @[@"SPDisplaysDataType", @"-json", @"-detailLevel", @"mini"];
    task.standardOutput = pipe; task.standardError = [NSFileHandle fileHandleWithNullDevice];
    NSMutableArray *gpus = [NSMutableArray array]; NSError *error = nil;
    if ([task launchAndReturnError:&error]) {
        NSData *data = [pipe.fileHandleForReading readDataToEndOfFile]; [task waitUntilExit];
        id json = [NSJSONSerialization JSONObjectWithData:data options:0 error:nil];
        if ([json isKindOfClass:NSDictionary.class]) {
            for (id gpu in json[@"SPDisplaysDataType"]) {
                if (![gpu isKindOfClass:NSDictionary.class]) continue;
                [gpus addObject:@{@"name": gpu[@"sppci_model"] ?: nullValue(),
                    @"cores": gpu[@"sppci_cores"] ?: nullValue()}];
            }
        }
    }
    struct statfs fs = {0}; BOOL hasDisk = !statfs(disk.fileSystemRepresentation, &fs);
    NSProcessInfo *info = NSProcessInfo.processInfo;
    return @{@"schema": @1, @"kind": @"inventory", @"unix_seconds": @(NSDate.date.timeIntervalSince1970),
        @"model": stringSysctl(@"hw.model"), @"chip": stringSysctl(@"machdep.cpu.brand_string"),
        @"physical_cores": numberSysctl(@"hw.physicalcpu"), @"logical_cores": numberSysctl(@"hw.logicalcpu"),
        @"perflevels_reported": n, @"perflevels": tiers, @"memory_bytes": @(info.physicalMemory),
        @"gpu": gpus, @"macos": info.operatingSystemVersionString,
        @"os_build": stringSysctl(@"kern.osversion"),
        @"free_disk_bytes": hasDisk ? @((uint64_t)fs.f_bavail * fs.f_bsize) : nullValue(),
        @"conditions": conditions()};
}
static double cpuPercent(uint64_t old, uint64_t now, double dt, double nsPerTick) {
    if (now < old || dt <= 0) return NAN;
    return 100.0 * (double)(now - old) * nsPerTick / (dt * 1e9);
}
static BOOL sameProcess(NSDictionary *a, NSDictionary *b) {
    return a && b && [a[@"start_ticks"] isEqual:b[@"start_ticks"]];
}
static id finiteNumber(double value) { return isfinite(value) ? @(value) : nullValue(); }
static NSDictionary *processes(void) {
    int bytes = proc_listallpids(NULL, 0);
    if (bytes <= 0) return @{};
    // proc_listallpids(NULL,0) returns a PID count, not a byte length.
    NSMutableData *storage = [NSMutableData dataWithLength:((size_t)bytes + 128) * sizeof(pid_t)];
    pid_t *pids = storage.mutableBytes;
    int count = proc_listallpids(pids, (int)storage.length);
    NSMutableDictionary *rows = [NSMutableDictionary dictionary];
    for (int i = 0; i < count; ++i) {
        char path[PROC_PIDPATHINFO_MAXSIZE] = {0};
        if (proc_pidpath(pids[i], path, sizeof(path)) <= 0) continue;
        NSString *exe = [NSString stringWithUTF8String:path];
        NSString *name = exe.lastPathComponent; NSString *role = nil;
        if ([name isEqual:@"limen-vmm"]) role = @"vmm";
        else if ([name isEqual:@"virgl_render_server"]) role = @"renderer";
        else if ([name isEqual:@"Limen"]) role = @"app";
        else if ([name isEqual:@"limen-vmm-service"]) role = @"service";
        else if ([name isEqual:@"limen-msc-compile-worker"]) role = @"converter";
        else if (pids[i] == getpid()) role = @"recorder";
        if (!role) continue;
        struct rusage_info_v0 usage = {0};
        if (proc_pid_rusage(pids[i], RUSAGE_INFO_V0, (rusage_info_t *)&usage)) continue;
        struct proc_taskinfo task = {0};
        int gotTask = proc_pidinfo(pids[i], PROC_PIDTASKINFO, 0, &task, sizeof(task));
        rows[[NSString stringWithFormat:@"%d", pids[i]]] = @{@"pid": @(pids[i]), @"role": role,
            @"start_ticks": @(usage.ri_proc_start_abstime), @"user_ticks": @(usage.ri_user_time),
            @"kernel_ticks": @(usage.ri_system_time), @"footprint_bytes": @(usage.ri_phys_footprint),
            @"resident_bytes": @(usage.ri_resident_size), @"wired_bytes": @(usage.ri_wired_size),
            @"task_user_ticks": gotTask == sizeof(task) ? @(task.pti_total_user) : nullValue(),
            @"task_kernel_ticks": gotTask == sizeof(task) ? @(task.pti_total_system) : nullValue()};
    }
    return rows;
}
static BOOL writeJSON(FILE *file, id value) {
    NSData *json = [NSJSONSerialization dataWithJSONObject:value options:NSJSONWritingSortedKeys error:nil];
    if (!json) return NO;
    return fwrite(json.bytes, 1, json.length, file) == json.length && fputc('\n', file) != EOF && !fflush(file);
}
static int tests(void) {
    unsigned passed = 0;
#define CHECK(x) do { if (!(x)) { fprintf(stderr, "failed line %d\n", __LINE__); return 1; } ++passed; } while (0)
    CHECK(fabs(cpuPercent(0, 24000000, 1, 125.0/3) - 100) < 1e-9);
    CHECK(fabs(cpuPercent(5, 200000005, 2, 1) - 10) < 1e-9);
    CHECK(isnan(cpuPercent(10, 9, 1, 1)));
    CHECK(isnan(cpuPercent(0, 1, 0, 1)));
    CHECK(!sameProcess(nil, @{@"start_ticks": @1}));
    CHECK(!sameProcess(@{@"start_ticks": @1}, @{@"start_ticks": @2}));
    CHECK(sameProcess(@{@"start_ticks": @2}, @{@"start_ticks": @2}));
    CHECK([finiteNumber(NAN) isEqual:nullValue()]);
    fprintf(stdout, "%u tests passed\n", passed); return 0;
}
int main(int argc, const char **argv) {
    @autoreleasepool {
        if (argc == 2 && !strcmp(argv[1], "test")) return tests();
        if (argc >= 2 && argc <= 3 && !strcmp(argv[1], "probe")) {
            return writeJSON(stdout, probe(argc == 3 ? @(argv[2]) : NSHomeDirectory())) ? 0 : 1;
        }
        if (argc < 4 || argc > 5 || strcmp(argv[1], "record")) {
            fprintf(stderr, "Usage: limen-capacity probe [disk-directory]\n"
                "       limen-capacity record NEW-FILE SECONDS [INTERVAL=2]\n"); return 2;
        }
        char *end = NULL; double duration = strtod(argv[3], &end);
        if (!end || *end || !isfinite(duration) || duration < 1 || duration > 86400) return 2;
        double interval = 2;
        if (argc == 5) { interval = strtod(argv[4], &end); if (!end || *end) return 2; }
        if (!isfinite(interval) || interval < 0.25 || interval > 60) return 2;
        // Refuse overwriting an earlier recording. Only the requested new file is written.
        int fd = open(argv[2], O_WRONLY | O_CREAT | O_EXCL, 0600);
        if (fd < 0) { perror("recording file"); return 1; }
        FILE *file = fdopen(fd, "w"); if (!file) { close(fd); return 1; }
        signal(SIGINT, stopRecording); signal(SIGTERM, stopRecording);
        mach_timebase_info_data_t base; mach_timebase_info(&base);
        double nsPerTick = (double)base.numer / base.denom;
        if (!writeJSON(file, probe(NSHomeDirectory()))) { fclose(file); return 1; }
        NSDictionary *previous = nil; double prevTime = 0, start = monotonic();
        while (!stopped) {
            @autoreleasepool {
                double now = monotonic(), dt = now - prevTime;
                NSDictionary *current = processes(); NSMutableArray *rows = [NSMutableArray array];
                for (NSString *pid in current) {
                    NSDictionary *raw = current[pid], *old = previous[pid];
                    NSMutableDictionary *row = [raw mutableCopy];
                    BOOL valid = sameProcess(old, raw);
                    for (NSString *kind in @[@"user", @"kernel"]) {
                        NSString *ticks = [kind stringByAppendingString:@"_ticks"];
                        row[[kind stringByAppendingString:@"_cpu_percent"]] = valid ? finiteNumber(
                            cpuPercent([old[ticks] unsignedLongLongValue], [raw[ticks] unsignedLongLongValue], dt, nsPerTick)) : nullValue();
                    }
                    [rows addObject:row];
                }
                if (!writeJSON(file, @{@"kind": @"sample", @"elapsed_seconds": @(now-start),
                    @"interval_seconds": previous ? @(dt) : nullValue(), @"ns_per_tick": @(nsPerTick),
                    @"processes": rows, @"conditions": conditions()})) { fclose(file); return 1; }
                previous = current; prevTime = now;
                if (now - start >= duration) break;
                double until = MIN(duration - (now-start), interval);
                [NSThread sleepForTimeInterval:MAX(0, until - (monotonic()-now))];
            }
        }
        return fclose(file) ? 1 : 0;
    }
}

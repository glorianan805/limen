/* Local diagnostic for the i386 Wine/FEX exception and debug-register contract.
 * Build: i686-w64-mingw32-gcc -O0 -o fex_wow64_context.exe fex_wow64_context.c
 * Run in a disposable native ARM64 Proton prefix, without a debugger attached.
 * An execute-breakpoint failure is expected on FEX-2610 (upstream issue 5830).
 */
#include <windows.h>
#include <stdio.h>

static volatile LONG illegal_count, break_count, step_count, hardware_count;
static volatile LONG phase;

static LONG CALLBACK handle_exception(EXCEPTION_POINTERS *info)
{
    CONTEXT *ctx = info->ContextRecord;
    DWORD code = info->ExceptionRecord->ExceptionCode;
    printf("exception phase=%ld code=%08lx address=%p eip=%08lx eflags=%08lx "
           "context=%08lx dr0=%08lx dr6=%08lx dr7=%08lx\n",
           phase, code, info->ExceptionRecord->ExceptionAddress, ctx->Eip,
           ctx->EFlags, ctx->ContextFlags, ctx->Dr0, ctx->Dr6, ctx->Dr7);
    if (phase == 1 && code == EXCEPTION_ILLEGAL_INSTRUCTION) {
        ++illegal_count;
        ctx->Eip += 2;
    } else if (phase == 2 && code == EXCEPTION_BREAKPOINT) {
        ++break_count;
        /* Windows i386 reports the breakpoint instruction in both fields. */
        if (ctx->Eip != (DWORD)(ULONG_PTR)info->ExceptionRecord->ExceptionAddress)
            return EXCEPTION_CONTINUE_SEARCH;
        ctx->Eip += 1;
    } else if (phase == 3 && code == EXCEPTION_SINGLE_STEP) {
        ++step_count;
        ctx->EFlags &= ~0x100;
    } else if (phase == 4 && code == EXCEPTION_SINGLE_STEP) {
        ++hardware_count;
        ctx->EFlags |= 0x10000; /* RF resumes past an instruction breakpoint. */
        ctx->Dr7 = 0;
    } else {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    return EXCEPTION_CONTINUE_EXECUTION;
}

__attribute__((noinline)) static void target(void)
{
    __asm__ volatile("nop" ::: "memory");
}

int main(int argc, char **argv)
{
    CONTEXT ctx = {0};
    BOOL set_ok, get_ok;
    if (argc > 1 && !freopen(argv[1], "w", stdout))
        return 2;
    setvbuf(stdout, NULL, _IONBF, 0);
    AddVectoredExceptionHandler(1, handle_exception);
    phase = 1;
    __asm__ volatile("ud2");
    phase = 2;
    __asm__ volatile("int3");
    phase = 3;
    __asm__ volatile("pushfl; orl $0x100,(%%esp); popfl; nop" ::: "memory", "cc");
    phase = 4;
    ctx.ContextFlags = CONTEXT_DEBUG_REGISTERS;
    ctx.Dr0 = (DWORD)(ULONG_PTR)target;
    ctx.Dr7 = 1;
    set_ok = SetThreadContext(GetCurrentThread(), &ctx);
    ctx.Dr0 = ctx.Dr7 = 0;
    get_ok = GetThreadContext(GetCurrentThread(), &ctx);
    printf("debug-roundtrip set=%d get=%d flags=%08lx dr0=%08lx dr6=%08lx dr7=%08lx target=%p\n",
           set_ok, get_ok, ctx.ContextFlags, ctx.Dr0, ctx.Dr6, ctx.Dr7, target);
    target();
    ctx.ContextFlags = CONTEXT_DEBUG_REGISTERS;
    ctx.Dr0 = ctx.Dr7 = 0;
    SetThreadContext(GetCurrentThread(), &ctx);
    printf("result ud2=%ld int3=%ld tf=%ld hardware=%ld\n",
           illegal_count, break_count, step_count, hardware_count);
    return illegal_count != 1 || break_count != 1 || step_count != 1 || hardware_count != 1;
}

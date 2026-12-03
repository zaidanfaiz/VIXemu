#include "fex_shim.h"

#include <FEXCore/Core/Context.h>
#include <FEXCore/Core/CoreState.h>
#include <FEXCore/Core/HostFeatures.h>
#include <FEXCore/Core/SignalDelegator.h>
#include <FEXCore/Core/X86Enums.h>
#include <FEXCore/HLE/SyscallHandler.h>
#include <FEXCore/Config/Config.h>
#include <FEXCore/Debug/InternalThreadState.h>
#include <fcntl.h>
#include <signal.h>
#include <unistd.h>

#include <atomic>
#include <csetjmp>
#include <memory>
#include <mutex>
#include <optional>
#include <string>

#if defined(__ANDROID__)
// Defined with the crash logger at the bottom of this file; the sync-exception
// handler above needs them to report the trap that ends a guest thread.
static void vixemu_append_log(const char* text, int len);
static bool vixemu_guest_readable(uint64_t value);

/// A guest breakpoint the loader plants by overwriting one instruction with
/// `int3` plus NOPs: the trap reports the state in front of the instruction, and
/// the site becomes a NOP sled so execution resumes at the next instruction
/// boundary. This is how a check that fails inside guest code is observed
/// without a debugger; the instruction itself is skipped.
struct VixemuProbeEntry {
    uint64_t addr;
    uint64_t original;
    uint32_t len;
};
static VixemuProbeEntry g_probes[16];
static std::atomic<uint32_t> g_probe_count{0};

/// Plants a probe: `addr` was overwritten with `int3` followed by `len - 1`
/// NOPs, so stepping over the trap lands on the next real instruction without
/// rewinding RIP (rewinding re-enters a block FEX already translated).
extern "C" void vixemu_probe_add(uint64_t addr, uint64_t original, uint32_t len) {
    const uint32_t index = g_probe_count.fetch_add(1, std::memory_order_relaxed);
    if (index < 16) {
        g_probes[index].addr = addr;
        g_probes[index].original = original;
        g_probes[index].len = len;
    }
}
#endif

namespace {

thread_local sigjmp_buf* g_exit_jmp = nullptr;
thread_local int32_t g_exit_reason = VIXEMU_EXIT_THREAD_EXIT;
thread_local VixemuCpuContext* g_active_ctx = nullptr;
thread_local VixemuHleCallback g_active_cb = nullptr;
thread_local void* g_active_userdata = nullptr;
/// Import id of the last HLE call made on this thread, so a host fault inside
/// the trampoline page names the import instead of only the stub address.
thread_local uint32_t g_last_syscall = 0xFFFF'FFFFu;

void copy_state_to_ctx(const FEXCore::Core::CPUState& state, VixemuCpuContext* ctx) {
    ctx->rax = state.gregs[FEXCore::X86State::REG_RAX];
    ctx->rbx = state.gregs[FEXCore::X86State::REG_RBX];
    ctx->rcx = state.gregs[FEXCore::X86State::REG_RCX];
    ctx->rdx = state.gregs[FEXCore::X86State::REG_RDX];
    ctx->rsi = state.gregs[FEXCore::X86State::REG_RSI];
    ctx->rdi = state.gregs[FEXCore::X86State::REG_RDI];
    ctx->rbp = state.gregs[FEXCore::X86State::REG_RBP];
    ctx->rsp = state.gregs[FEXCore::X86State::REG_RSP];
    ctx->r8 = state.gregs[FEXCore::X86State::REG_R8];
    ctx->r9 = state.gregs[FEXCore::X86State::REG_R9];
    ctx->r10 = state.gregs[FEXCore::X86State::REG_R10];
    ctx->r11 = state.gregs[FEXCore::X86State::REG_R11];
    ctx->r12 = state.gregs[FEXCore::X86State::REG_R12];
    ctx->r13 = state.gregs[FEXCore::X86State::REG_R13];
    ctx->r14 = state.gregs[FEXCore::X86State::REG_R14];
    ctx->r15 = state.gregs[FEXCore::X86State::REG_R15];
    ctx->rip = state.rip;
    ctx->gs_base = state.gs_cached;
    ctx->fs_base = state.fs_cached;
}

class VixemuSignalDelegator final : public FEXCore::SignalDelegator {
public:
    ~VixemuSignalDelegator() override = default;
};

static void vixemu_sync_exception_handler(void* /*ctx*/, void* frame_ptr) {
    auto* frame = static_cast<FEXCore::Core::CpuStateFrame*>(frame_ptr);
    if (frame != nullptr) {
        const auto& fd_info = frame->SynchronousFaultData;
        const uint64_t rip = frame->State.rip;
        const uint64_t rsp = frame->State.gregs[FEXCore::X86State::REG_RSP];
        const uint64_t rax = frame->State.gregs[FEXCore::X86State::REG_RAX];
        uint8_t op0 = 0, op1 = 0, op2 = 0, op3 = 0;
        if (rip >= 0x10000) {
            const auto* p = reinterpret_cast<const uint8_t*>(rip);
            op0 = p[0]; op1 = p[1]; op2 = p[2]; op3 = p[3];
        }
        // The title's checked-failure path is `__debugbreak()`: a guest `int3`
        // reached when a call it expected to succeed reported failure. Stopping
        // there ends the run at the first check that fails, so the trap is
        // reported and stepped over; a thread that keeps trapping is still
        // stopped, after a bounded number of hits. FEX reports `rip` already
        // past the 1-byte breakpoint, so the byte behind it is checked too.
        const bool at_int3 = op0 == 0xCC
            || (rip > 0x10000 && *reinterpret_cast<const uint8_t*>(rip - 1) == 0xCC);
        if (fd_info.Signal == SIGTRAP && at_int3) {
            static std::atomic<uint32_t> stepped{0};
            const uint32_t hit = stepped.fetch_add(1, std::memory_order_relaxed);
            // A planted probe is single-shot: its byte is restored and RIP is
            // rewound so the original instruction still executes.
            const uint64_t trap_addr = op0 == 0xCC ? rip : rip - 1;
            uint64_t restored = 0;
            uint32_t restored_len = 0;
            bool is_probe = false;
            const uint32_t probe_count = g_probe_count.load(std::memory_order_relaxed);
            for (uint32_t i = 0; i < probe_count && i < 16; ++i) {
                if (g_probes[i].addr == trap_addr) {
                    restored = g_probes[i].original;
                    restored_len = g_probes[i].len;
                    g_probes[i].addr = 0;
                    is_probe = true;
                    break;
                }
            }
            if (hit < 64 || is_probe) {
                const uint64_t rbx = frame->State.gregs[FEXCore::X86State::REG_RBX];
                const uint64_t rcx = frame->State.gregs[FEXCore::X86State::REG_RCX];
                const uint64_t rdx = frame->State.gregs[FEXCore::X86State::REG_RDX];
                const uint64_t rsi = frame->State.gregs[FEXCore::X86State::REG_RSI];
                const uint64_t rdi = frame->State.gregs[FEXCore::X86State::REG_RDI];
                const uint64_t rbp = frame->State.gregs[FEXCore::X86State::REG_RBP];
                char trap[512];
                int tn = snprintf(trap, sizeof(trap),
                    "[GUEST %s] hit=%u rip=0x%llx rsp=0x%llx step=%u len=%u rax=0x%llx rbx=0x%llx rcx=0x%llx rdx=0x%llx rsi=0x%llx rdi=0x%llx rbp=0x%llx -> %s\n",
                    is_probe ? "PROBE" : "INT3",
                    hit,
                    static_cast<unsigned long long>(rip),
                    static_cast<unsigned long long>(rsp),
                    op0 == 0xCC ? 1u : 0u,
                    restored_len,
                    static_cast<unsigned long long>(rax),
                    static_cast<unsigned long long>(rbx),
                    static_cast<unsigned long long>(rcx),
                    static_cast<unsigned long long>(rdx),
                    static_cast<unsigned long long>(rsi),
                    static_cast<unsigned long long>(rdi),
                    static_cast<unsigned long long>(rbp),
                    is_probe ? "sled-skipped" : "stepped over");
                vixemu_append_log(trap, tn);
                // The failing check is a record comparison whose operands are
                // the objects behind these registers; dumping them names the
                // strings that differ instead of only the trap address.
                struct {
                    const char* name;
                    uint64_t value;
                } const dumps[] = {
                    {"rax", rax},
                    {"rbx", rbx},
                    {"rsi", rsi},
                    {"rdi", rdi},
                    {"rbp", rbp},
                    {"rsp", rsp},
                };
                for (const auto& d : dumps) {
                    if (!vixemu_guest_readable(d.value)) {
                        continue;
                    }
                    const auto* bytes = reinterpret_cast<const uint8_t*>(d.value);
                    char mem[512];
                    int mn = snprintf(mem, sizeof(mem), "[INT3 MEM] %s=0x%llx", d.name,
                        static_cast<unsigned long long>(d.value));
                    if (mn <= 0) {
                        continue;
                    }
                    for (int i = 0; i < 0x40 && mn + 4 < static_cast<int>(sizeof(mem)); ++i) {
                        mn += snprintf(mem + mn, sizeof(mem) - static_cast<size_t>(mn), " %02x", bytes[i]);
                    }
                    mn += snprintf(mem + mn, sizeof(mem) - static_cast<size_t>(mn), "\n");
                    vixemu_append_log(mem, mn);
                }
                if (is_probe) {
                    // The probed instruction is skipped for the rest of the run:
                    // leaving a solid NOP sled keeps every later entry into this
                    // address decodable, and no stale FEX block is re-entered.
                    uint8_t* patch = reinterpret_cast<uint8_t*>(trap_addr);
                    const uint32_t len = restored_len > 8 ? 8 : restored_len;
                    for (uint32_t b = 0; b < len; ++b) {
                        patch[b] = 0x90;
                    }
                    frame->State.rip = op0 == 0xCC ? rip + 1 : rip;
                } else if (op0 == 0xCC) {
                    frame->State.rip = rip + 1;
                }
                if (g_active_ctx != nullptr) {
                    copy_state_to_ctx(frame->State, g_active_ctx);
                }
                return;
            }
        }
        char buf[512];
        int n = snprintf(buf, sizeof(buf),
            "[GUEST SYNC EX] sig=%u trap=%u code=%u err=0x%x fault_addr=0x%llx rip=0x%llx rsp=0x%llx rax=0x%llx op=%02x %02x %02x %02x\n",
            static_cast<unsigned>(fd_info.Signal),
            static_cast<unsigned>(fd_info.TrapNo),
            static_cast<unsigned>(fd_info.si_code),
            static_cast<unsigned>(fd_info.err_code),
            static_cast<unsigned long long>(fd_info.FaultAddress),
            static_cast<unsigned long long>(rip),
            static_cast<unsigned long long>(rsp),
            static_cast<unsigned long long>(rax),
            op0, op1, op2, op3);
        if (n > 0) {
            int fd = open("/data/user/0/com.victory.android/files/victory/vixemu.log", O_WRONLY | O_CREAT | O_APPEND, 0644);
            if (fd >= 0) {
                (void)write(fd, buf, static_cast<size_t>(n));
                close(fd);
            }
        }
        if (g_active_ctx != nullptr) {
            copy_state_to_ctx(frame->State, g_active_ctx);
        }
    }
    g_exit_reason = VIXEMU_EXIT_FAULT;
    if (g_exit_jmp != nullptr) {
        sigjmp_buf* jmp = g_exit_jmp;
        g_exit_jmp = nullptr;
        siglongjmp(*jmp, 3);
    }
}

class VixemuSyscallHandler final : public FEXCore::HLE::SyscallHandler {
public:
    ~VixemuSyscallHandler() override = default;

    void HandleSyscall(FEXCore::Core::CpuStateFrame* Frame) override {
        if (Frame == nullptr || g_active_ctx == nullptr) {
            return;
        }
        copy_state_to_ctx(Frame->State, g_active_ctx);
        // x86-64 `syscall` clobbers rcx (return RIP) and r11 (RFLAGS); the stub
        // saves Win64 Arg 1 (`rcx`) in `r10` and passes the import ID in `eax`.
        g_active_ctx->rcx = Frame->State.gregs[FEXCore::X86State::REG_R10];
        const uint32_t import_id = static_cast<uint32_t>(Frame->State.gregs[FEXCore::X86State::REG_RAX]);
        g_last_syscall = import_id;
        const uint64_t rip_in = Frame->State.rip;

        int32_t action = VIXEMU_EXIT_THREAD_EXIT;
        if (g_active_cb != nullptr) {
            action = g_active_cb(g_active_userdata, import_id, g_active_ctx);
        }

        Frame->State.gregs[FEXCore::X86State::REG_RAX] = g_active_ctx->rax;
        // Advance guest RIP past the 2-byte `syscall` (`0F 05`) onto `ret` (`C3`).
        Frame->State.rip += 2;
        // A stub whose resumption lands anywhere but its own `ret` runs the next
        // import's id instead, so the entry and exit RIP of the first calls and
        // of the query-performance stub are recorded.
        {
            static std::atomic<uint32_t> logged{0};
            const uint32_t n = logged.fetch_add(1, std::memory_order_relaxed);
            if (n < 24 || (import_id == 21 && n < 40)) {
                char sbuf[256];
                int sn = snprintf(sbuf, sizeof(sbuf),
                    "[SYSCALL] n=%u id=0x%x rip_in=0x%llx rip_out=0x%llx rax_in=0x%llx rax_out=0x%llx\n",
                    n, import_id,
                    static_cast<unsigned long long>(rip_in),
                    static_cast<unsigned long long>(Frame->State.rip),
                    static_cast<unsigned long long>(g_active_ctx->rcx),
                    static_cast<unsigned long long>(g_active_ctx->rax));
                if (sn > 0) {
                    int fd = open("/data/user/0/com.victory.android/files/victory/vixemu.log", O_WRONLY | O_CREAT | O_APPEND, 0644);
                    if (fd >= 0) {
                        (void)write(fd, sbuf, static_cast<size_t>(sn));
                        close(fd);
                    }
                }
            }
        }

        if (action == VIXEMU_EXIT_THREAD_EXIT || action == VIXEMU_EXIT_FAULT) {
            g_exit_reason = action;
            if (g_exit_jmp != nullptr) {
                siglongjmp(*g_exit_jmp, 1);
            }
        }
    }

    FEXCore::HLE::ExecutableRangeInfo QueryGuestExecutableRange(
        FEXCore::Core::InternalThreadState*,
        uint64_t Address
    ) override {
        return FEXCore::HLE::ExecutableRangeInfo{
            .Base = Address & ~4095ULL,
            .Size = 4096,
            .Writable = false,
        };
    }

    std::optional<FEXCore::ExecutableFileSectionInfo> LookupExecutableFileSection(
        FEXCore::Core::InternalThreadState*,
        uint64_t
    ) override {
        return std::nullopt;
    }
};

} // namespace

struct VixemuFexHandle {
    uint32_t page_size = 4096;
    bool multiblock = true;
    std::string cache_dir;
    FEXCore::Core::CPUState::gdt_segment gdt[32]{};
    FEXCore::Core::CPUState::gdt_segment ldt[32]{};
    std::unique_ptr<VixemuSignalDelegator> signal_delegator;
    std::unique_ptr<VixemuSyscallHandler> syscall_handler;
    std::mutex thread_mu;
    fextl::unique_ptr<FEXCore::Context::Context> ctx;
};

extern "C" {

VixemuFexHandle* vixemu_fex_create(uint32_t page_size, int32_t multiblock, const char* cache_dir) {
    if (page_size != 4096) {
        return nullptr;
    }
    auto* h = new VixemuFexHandle();
    h->page_size = page_size;
    h->multiblock = (multiblock != 0);
    if (cache_dir != nullptr) {
        h->cache_dir = cache_dir;
    }

    FEXCore::Config::Initialize();
    FEXCore::Config::Set(FEXCore::Config::CONFIG_IS64BIT_MODE, "1");
    FEXCore::Config::Set(FEXCore::Config::CONFIG_MULTIBLOCK, h->multiblock ? "1" : "0");
    FEXCore::Config::Set(FEXCore::Config::CONFIG_TSOENABLED, "1");
    FEXCore::Config::Set(FEXCore::Config::CONFIG_DISABLETELEMETRY, "1");

    FEXCore::HostFeatures features{};
    features.ProcessFeatures.HostType = FEXCore::HostFeatures::HostTypeEnum::Linux;
    features.ProcessFeatures.Is64BitMode = 1;
    features.DCacheLineLog2 = 4; // 64-byte cache line
    features.SupportsAtomics = 1;
    features.SupportsCRC = 1;
    features.SupportsAES = 1;
    features.SupportsPMULL_128Bit = 1;
    features.SupportsSHA = 1;
    features.SupportsFlagM = 1;
    features.SupportsFlagM2 = 1;
    features.SupportsAVXInst = 1; // Required for Xbox Scarlett / Series X binaries (AVX/AVX2 via NEON)

    h->signal_delegator = std::make_unique<VixemuSignalDelegator>();
    h->syscall_handler = std::make_unique<VixemuSyscallHandler>();
    h->ctx = FEXCore::Context::Context::CreateNewContext(features);
    if (!h->ctx) {
        delete h;
        return nullptr;
    }
    h->ctx->SetSignalDelegator(h->signal_delegator.get());
    h->ctx->SetSyscallHandler(h->syscall_handler.get());
    // Populate standard x86-64 user-mode GDT descriptors so FEXCore::Frontend::Decoder
    // reads a valid CS descriptor with L=1 (64-bit mode) instead of dereferencing nullptr.
    // GDT[6] -> selector 0x33 (Win64 64-bit user code segment)
    h->gdt[6].L = 1;
    h->gdt[6].P = 1;
    h->gdt[6].S = 1;
    h->gdt[6].DPL = 3;
    h->gdt[6].Type = 0xB;
    h->gdt[6].G = 1;
    // GDT[5] -> selector 0x2B (flat user data segment)
    h->gdt[5].D = 1;
    h->gdt[5].P = 1;
    h->gdt[5].S = 1;
    h->gdt[5].DPL = 3;
    h->gdt[5].Type = 0x3;
    h->gdt[5].G = 1;

    if (!h->ctx->InitCore()) {
        delete h;
        return nullptr;
    }
    return h;
}

int32_t vixemu_fex_run_with_hle(
    VixemuFexHandle* handle,
    VixemuCpuContext* ctx,
    VixemuHleCallback cb,
    void* userdata
) {
    if (handle == nullptr || !handle->ctx || ctx == nullptr) {
        return VIXEMU_EXIT_FAULT;
    }

    FEXCore::Core::CPUState state{};
    state.rip = ctx->rip;
    state.gregs[FEXCore::X86State::REG_RAX] = ctx->rax;
    state.gregs[FEXCore::X86State::REG_RBX] = ctx->rbx;
    state.gregs[FEXCore::X86State::REG_RCX] = ctx->rcx;
    state.gregs[FEXCore::X86State::REG_RDX] = ctx->rdx;
    state.gregs[FEXCore::X86State::REG_RSI] = ctx->rsi;
    state.gregs[FEXCore::X86State::REG_RDI] = ctx->rdi;
    state.gregs[FEXCore::X86State::REG_RBP] = ctx->rbp;
    state.gregs[FEXCore::X86State::REG_RSP] = ctx->rsp;
    state.gregs[FEXCore::X86State::REG_R8] = ctx->r8;
    state.gregs[FEXCore::X86State::REG_R9] = ctx->r9;
    state.gregs[FEXCore::X86State::REG_R10] = ctx->r10;
    state.gregs[FEXCore::X86State::REG_R11] = ctx->r11;
    state.gregs[FEXCore::X86State::REG_R12] = ctx->r12;
    state.gregs[FEXCore::X86State::REG_R13] = ctx->r13;
    state.gregs[FEXCore::X86State::REG_R14] = ctx->r14;
    state.gregs[FEXCore::X86State::REG_R15] = ctx->r15;
    state.gs_cached = ctx->gs_base;
    state.fs_cached = ctx->fs_base;
    state.segment_arrays[0] = handle->gdt;
    state.segment_arrays[1] = handle->ldt;
    state.cs_idx = (6 << 3) | 3; // 0x33 (64-bit CS, L=1)
    state.ds_idx = (5 << 3) | 3; // 0x2B
    state.es_idx = (5 << 3) | 3;
    state.ss_idx = (5 << 3) | 3;
    state.fs_idx = (5 << 3) | 3;
    state.gs_idx = (5 << 3) | 3;
    state.mxcsr = 0x1F80;

    // FEXCore's ARM64 JIT pushes/pops return predictions via `callret_sp` (x25)
    // on every x86 CALL/RET (`stp x21, x0, [x25, #-16]!`). Provide a dedicated
    // 128 KiB per-thread call-return stack so CALL instructions never fault at 0x0 - 16.
    auto callret_stack = std::make_unique<uint8_t[]>(128 * 1024);
    uintptr_t callret_top = reinterpret_cast<uintptr_t>(callret_stack.get()) + (128 * 1024);
    state.callret_sp = static_cast<uint64_t>(callret_top & ~15ULL);

    FEXCore::Core::InternalThreadState* thread = nullptr;
    {
        std::lock_guard<std::mutex> lock(handle->thread_mu);
        thread = handle->ctx->CreateThread(&state);
    }
    if (thread == nullptr) {
        return VIXEMU_EXIT_FAULT;
    }
    thread->CurrentFrame->Pointers.SynchronousExceptionHandler =
        reinterpret_cast<uint64_t>(&vixemu_sync_exception_handler);

    sigjmp_buf jmp_buf;
    g_exit_jmp = &jmp_buf;
    g_exit_reason = VIXEMU_EXIT_THREAD_EXIT;
    g_active_ctx = ctx;
    g_active_cb = cb;
    g_active_userdata = userdata;

    if (sigsetjmp(jmp_buf, 1) == 0) {
        handle->ctx->ExecuteThread(thread);
    }

    int32_t result = g_exit_reason;
    g_exit_jmp = nullptr;
    g_active_ctx = nullptr;
    g_active_cb = nullptr;
    g_active_userdata = nullptr;

    {
        std::lock_guard<std::mutex> lock(handle->thread_mu);
        handle->ctx->DestroyThread(thread);
    }
    return result;
}

int32_t vixemu_fex_run(VixemuFexHandle* handle, VixemuCpuContext* ctx) {
    return vixemu_fex_run_with_hle(handle, ctx, nullptr, nullptr);
}

void vixemu_fex_destroy(VixemuFexHandle* handle) {
    if (handle == nullptr) {
        return;
    }
    handle->ctx.reset();
    handle->syscall_handler.reset();
    handle->signal_delegator.reset();
    delete handle;
}

}

#if defined(__aarch64__)
extern "C" void __clear_cache(void* start, void* end) {
    uint64_t ctr_el0 = 0;
    __asm__ __volatile__("mrs %0, ctr_el0" : "=r"(ctr_el0));
    const uintptr_t dcache_line = 4ULL << ((ctr_el0 >> 16) & 0xF);
    const uintptr_t icache_line = 4ULL << (ctr_el0 & 0xF);
    uintptr_t s = reinterpret_cast<uintptr_t>(start);
    uintptr_t e = reinterpret_cast<uintptr_t>(end);
    for (uintptr_t addr = s & ~(dcache_line - 1); addr < e; addr += dcache_line) {
        __asm__ __volatile__("dc cvau, %0" : : "r"(addr) : "memory");
    }
    __asm__ __volatile__("dsb ish" : : : "memory");
    for (uintptr_t addr = s & ~(icache_line - 1); addr < e; addr += icache_line) {
        __asm__ __volatile__("ic ivau, %0" : : "r"(addr) : "memory");
    }
    __asm__ __volatile__("dsb ish" : : : "memory");
    __asm__ __volatile__("isb" : : : "memory");
}
#endif

#if defined(__ANDROID__)
#include <atomic>
#include <csignal>
#include <cstdio>
#include <cstring>
#include <dlfcn.h>
#include <fcntl.h>
#include <sys/mman.h>
#include <ucontext.h>
#include <unistd.h>

static std::atomic<int> g_native_crash_seen{0};

static void vixemu_append_log(const char* text, int len) {
    if (text == nullptr || len <= 0) {
        return;
    }
    int fd = open("/data/user/0/com.victory.android/files/victory/vixemu.log", O_WRONLY | O_CREAT | O_APPEND, 0644);
    if (fd >= 0) {
        (void)write(fd, text, static_cast<size_t>(len));
        close(fd);
    }
}

/// A guest pointer is a host pointer in this backend, so a dump can read it
/// directly - but it can also be an unmapped or null value, and faulting inside
/// the fault handler would lose the very state being reported. Only addresses
/// whose page the kernel reports as mapped are dereferenced.
static bool vixemu_guest_readable(uint64_t value) {
    static const long page = sysconf(_SC_PAGESIZE);
    if (value < 0x10000 || page <= 0) {
        return false;
    }
    const uintptr_t page_mask = static_cast<uintptr_t>(page) - 1;
    const uintptr_t first = static_cast<uintptr_t>(value) & ~page_mask;
    const uintptr_t last = static_cast<uintptr_t>(value + 0x40) & ~page_mask;
    unsigned char vec = 0;
    if (mincore(reinterpret_cast<void*>(first), static_cast<size_t>(page), &vec) != 0) {
        return false;
    }
    if (last != first) {
        if (mincore(reinterpret_cast<void*>(last), static_cast<size_t>(page), &vec) != 0) {
            return false;
        }
    }
    return true;
}

static void vixemu_crash_handler(int sig, siginfo_t* info, void* uctx) {
#if defined(__aarch64__)
    // FEXCore TSO emits ARM64 STLR/LDAR/LDAPR instructions, which trap with SIGBUS
    // (BUS_ADRALN) on unaligned accesses (or 16-byte-crossing accesses even with LSE2).
    // Emulate the unaligned access with full memory barriers and advance PC by 4.
    if (sig == SIGBUS && g_exit_jmp != nullptr && uctx != nullptr) {
        auto& mc = reinterpret_cast<ucontext_t*>(uctx)->uc_mcontext;
        const uint64_t bus_pc = static_cast<uint64_t>(mc.pc);
        if (bus_pc >= 0x1000 && (bus_pc & 3) == 0) {
            const uint32_t insn = *reinterpret_cast<const uint32_t*>(bus_pc);
            const uint32_t op = insn & 0x3FFFFC00U;
            const bool is_stlr = (op == 0x089FFC00U);
            const bool is_ldar = (op == 0x08DFFC00U) || (op == 0x38BFFC00U);
            if (is_stlr || is_ldar) {
                const uint32_t size_bits = (insn >> 30) & 3U;
                const size_t nbytes = static_cast<size_t>(1U) << size_bits;
                const uint32_t rn = (insn >> 5) & 31U;
                const uint32_t rt = insn & 31U;
                const uint64_t ea = (rn == 31U)
                    ? static_cast<uint64_t>(mc.sp)
                    : static_cast<uint64_t>(mc.regs[rn]);
                if (ea >= 0x10000) {
                    if (is_stlr) {
                        const uint64_t val = (rt == 31U) ? 0ULL : static_cast<uint64_t>(mc.regs[rt]);
                        __atomic_thread_fence(__ATOMIC_SEQ_CST);
                        std::memcpy(reinterpret_cast<void*>(ea), &val, nbytes);
                        __atomic_thread_fence(__ATOMIC_SEQ_CST);
                    } else {
                        uint64_t val = 0;
                        __atomic_thread_fence(__ATOMIC_SEQ_CST);
                        std::memcpy(&val, reinterpret_cast<const void*>(ea), nbytes);
                        __atomic_thread_fence(__ATOMIC_SEQ_CST);
                        if (rt != 31U) {
                            mc.regs[rt] = val;
                        }
                    }
                    mc.pc = bus_pc + 4;
                    return;
                }
            }
        }
    }
#endif
    uint64_t pc = 0;
#if defined(__aarch64__)
    if (uctx != nullptr) {
        pc = static_cast<uint64_t>(reinterpret_cast<ucontext_t*>(uctx)->uc_mcontext.pc);
    }
#endif
    uint64_t addr = info ? reinterpret_cast<uint64_t>(info->si_addr) : 0;
    Dl_info dli{};
    const char* sym = (pc && dladdr(reinterpret_cast<void*>(pc), &dli) && dli.dli_sname) ? dli.dli_sname : "unknown";

    // If this fault happened while running guest code inside FEXCore, log it ONCE
    // and cleanly unwind back to Rust via siglongjmp instead of crashing or looping.
    if (g_exit_jmp != nullptr) {
        uint64_t grip = g_active_ctx ? g_active_ctx->rip : 0;
        uint64_t grsp = g_active_ctx ? g_active_ctx->rsp : 0;
        uint32_t insn = 0;
        uint64_t x0 = 0, x1 = 0, x2 = 0, x3 = 0, x4 = 0, x5 = 0, x6 = 0, x7 = 0, x8 = 0, x28 = 0, lr = 0, sp = 0, frame_rip = 0;
        uint64_t pc_off = (dli.dli_fbase && pc >= reinterpret_cast<uintptr_t>(dli.dli_fbase))
            ? (pc - reinterpret_cast<uintptr_t>(dli.dli_fbase)) : 0;
        const char* pc_dso = dli.dli_fname ? dli.dli_fname : "anon";
        uint64_t lr_off = 0;
        const char* lr_dso = "anon";
#if defined(__aarch64__)
        if (uctx != nullptr) {
            const auto& mc = reinterpret_cast<ucontext_t*>(uctx)->uc_mcontext;
            x0 = static_cast<uint64_t>(mc.regs[0]);
            x1 = static_cast<uint64_t>(mc.regs[1]);
            x2 = static_cast<uint64_t>(mc.regs[2]);
            x3 = static_cast<uint64_t>(mc.regs[3]);
            x4 = static_cast<uint64_t>(mc.regs[4]);
            x5 = static_cast<uint64_t>(mc.regs[5]);
            x6 = static_cast<uint64_t>(mc.regs[6]);
            x7 = static_cast<uint64_t>(mc.regs[7]);
            x8 = static_cast<uint64_t>(mc.regs[8]);
            x28 = static_cast<uint64_t>(mc.regs[28]);
            if (x28 >= 0x10000) {
                frame_rip = reinterpret_cast<const FEXCore::Core::CpuStateFrame*>(x28)->State.rip;
            }
            lr = static_cast<uint64_t>(mc.regs[30]);
            sp = static_cast<uint64_t>(mc.sp);
            if (pc >= 0x1000 && (pc & 3) == 0) {
                insn = *reinterpret_cast<const uint32_t*>(pc);
            }
            Dl_info lr_dli{};
            if (lr && dladdr(reinterpret_cast<void*>(lr), &lr_dli)) {
                if (lr_dli.dli_fname) lr_dso = lr_dli.dli_fname;
                if (lr_dli.dli_fbase && lr >= reinterpret_cast<uintptr_t>(lr_dli.dli_fbase)) {
                    lr_off = lr - reinterpret_cast<uintptr_t>(lr_dli.dli_fbase);
                }
            }
        }
#endif
        char buf[1024];
        int n = snprintf(buf, sizeof(buf),
            "[GUEST FAULT] sig=%d pc=0x%llx (%s+0x%llx) insn=0x%08x addr=0x%llx guest_rip=0x%llx frame_rip=0x%llx guest_rsp=0x%llx lastsys=0x%x\n"
            "[GUEST REGS] x0=0x%llx x1=0x%llx x2=0x%llx x3=0x%llx x4=0x%llx x5=0x%llx x6=0x%llx x7=0x%llx x8=0x%llx x28=0x%llx lr=%s+0x%llx\n",
            sig,
            static_cast<unsigned long long>(pc),
            pc_dso,
            static_cast<unsigned long long>(pc_off),
            insn,
            static_cast<unsigned long long>(addr),
            static_cast<unsigned long long>(grip),
            static_cast<unsigned long long>(frame_rip),
            static_cast<unsigned long long>(grsp),
            g_last_syscall,
            static_cast<unsigned long long>(x0),
            static_cast<unsigned long long>(x1),
            static_cast<unsigned long long>(x2),
            static_cast<unsigned long long>(x3),
            static_cast<unsigned long long>(x4),
            static_cast<unsigned long long>(x5),
            static_cast<unsigned long long>(x6),
            static_cast<unsigned long long>(x7),
            static_cast<unsigned long long>(x8),
            static_cast<unsigned long long>(x28),
            lr_dso,
            static_cast<unsigned long long>(lr_off));
        if (n > 0) {
            int fd = open("/data/user/0/com.victory.android/files/victory/vixemu.log", O_WRONLY | O_CREAT | O_APPEND, 0644);
            if (fd >= 0) {
                (void)write(fd, buf, static_cast<size_t>(n));
                close(fd);
            }
        }
        g_exit_reason = VIXEMU_EXIT_FAULT;
        sigjmp_buf* jmp = g_exit_jmp;
        g_exit_jmp = nullptr;
        siglongjmp(*jmp, 2);
    }

    // Non-guest native crash: log once and terminate cleanly so ART sigchain cannot loop.
    if (g_native_crash_seen.fetch_add(1) == 0) {
        char buf[512];
        int n = snprintf(buf, sizeof(buf),
            "[NATIVE CRASH] sig=%d pc=0x%llx addr=0x%llx sym=%s\n",
            sig,
            static_cast<unsigned long long>(pc),
            static_cast<unsigned long long>(addr),
            sym);
        if (n > 0) {
            int fd = open("/data/user/0/com.victory.android/files/victory/vixemu.log", O_WRONLY | O_CREAT | O_APPEND, 0644);
            if (fd >= 0) {
                (void)write(fd, buf, static_cast<size_t>(n));
                close(fd);
            }
        }
    }
    _exit(128 + sig);
}

__attribute__((constructor(101)))
static void vixemu_install_crash_logger() {
    struct sigaction sa{};
    sa.sa_sigaction = vixemu_crash_handler;
    sa.sa_flags = SA_SIGINFO | SA_ONSTACK;
    sigemptyset(&sa.sa_mask);
    sigaction(SIGSEGV, &sa, nullptr);
    sigaction(SIGILL, &sa, nullptr);
    sigaction(SIGBUS, &sa, nullptr);
    sigaction(SIGABRT, &sa, nullptr);
    sigaction(SIGFPE, &sa, nullptr);
}
#endif

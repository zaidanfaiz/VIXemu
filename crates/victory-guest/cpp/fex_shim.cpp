#include "fex_shim.h"

#include <FEXCore/Core/Context.h>
#include <FEXCore/Core/CoreState.h>
#include <FEXCore/Core/HostFeatures.h>
#include <FEXCore/Core/X86Enums.h>
#include <FEXCore/Config/Config.h>

#include <memory>
#include <string>

struct VixemuFexHandle {
    uint32_t page_size = 4096;
    bool multiblock = true;
    std::string cache_dir;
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

    FEXCore::HostFeatures features{};
    features.ProcessFeatures.HostType = FEXCore::HostFeatures::HostTypeEnum::Linux;
    features.ProcessFeatures.Is64BitMode = 1;
    features.SupportsAtomics = 1;
    features.SupportsCRC = 1;

    h->ctx = FEXCore::Context::Context::CreateNewContext(features);
    if (!h->ctx || !h->ctx->InitCore()) {
        delete h;
        return nullptr;
    }
    return h;
}

int32_t vixemu_fex_run(VixemuFexHandle* handle, VixemuCpuContext* ctx) {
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

    auto* thread = handle->ctx->CreateThread(&state);
    if (thread == nullptr) {
        return VIXEMU_EXIT_FAULT;
    }
    handle->ctx->ExecuteThread(thread);
    handle->ctx->DestroyThread(thread);
    return VIXEMU_EXIT_THREAD_EXIT;
}

void vixemu_fex_destroy(VixemuFexHandle* handle) {
    if (handle == nullptr) {
        return;
    }
    handle->ctx.reset();
    delete handle;
}

}

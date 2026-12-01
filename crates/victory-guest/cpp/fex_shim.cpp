#include "fex_shim.h"

#include <FEXCore/Core/Context.h>
#include <FEXCore/Core/CoreState.h>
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
    FEXCore::Context::InitializeStaticTables(FEXCore::Context::MODE_64BIT);
    h->ctx = FEXCore::Context::Context::CreateNewContext();
    if (!h->ctx) {
        delete h;
        return nullptr;
    }
    h->ctx->InitializeContext();
    return h;
}

int32_t vixemu_fex_run(VixemuFexHandle* handle, VixemuCpuContext* ctx) {
    if (handle == nullptr || !handle->ctx || ctx == nullptr) {
        return VIXEMU_EXIT_FAULT;
    }
    auto* thread = handle->ctx->CreateThread(ctx->rip, ctx->rsp);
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

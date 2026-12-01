#pragma once

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct VixemuFexHandle VixemuFexHandle;

typedef struct VixemuCpuContext {
    uint64_t rax;
    uint64_t rbx;
    uint64_t rcx;
    uint64_t rdx;
    uint64_t rsi;
    uint64_t rdi;
    uint64_t rbp;
    uint64_t rsp;
    uint64_t r8;
    uint64_t r9;
    uint64_t r10;
    uint64_t r11;
    uint64_t r12;
    uint64_t r13;
    uint64_t r14;
    uint64_t r15;
    uint64_t rip;
    uint64_t rflags;
    uint64_t gs_base;
    uint64_t fs_base;
    uint64_t exit_addr;
    uint64_t exit_code;
} VixemuCpuContext;

enum VixemuFexExit {
    VIXEMU_EXIT_HLE_CALL = 0,
    VIXEMU_EXIT_SYSCALL = 1,
    VIXEMU_EXIT_FAULT = 2,
    VIXEMU_EXIT_THREAD_EXIT = 3,
    VIXEMU_EXIT_NOT_ATTACHED = 4,
};

typedef int32_t (*VixemuHleCallback)(void* userdata, uint32_t import_id, VixemuCpuContext* ctx);

VixemuFexHandle* vixemu_fex_create(uint32_t page_size, int32_t multiblock, const char* cache_dir);
int32_t vixemu_fex_run(VixemuFexHandle* handle, VixemuCpuContext* ctx);
int32_t vixemu_fex_run_with_hle(
    VixemuFexHandle* handle,
    VixemuCpuContext* ctx,
    VixemuHleCallback cb,
    void* userdata
);
void vixemu_fex_destroy(VixemuFexHandle* handle);

#ifdef __cplusplus
}
#endif

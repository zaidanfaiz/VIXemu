//! FEXCore in-process JIT configuration, CPU context, and execution hook.
//!
//! FEXCore (`BUILD_FEXCORE_ONLY`) translates x86-64 guest blocks to ARM64
//! inside the Android process and requires a 4 KiB kernel page size (such as
//! the POCO F7 Ultra's 4 KiB kernel). When `VICTORY_FEXCORE_DIR` points at a
//! built `libFEXCore.a` + `libvixemu_fex_shim.a`, [`create_backend`] returns
//! [`NativeFexBackend`]; otherwise it falls back cleanly to [`StubFexBackend`].

use std::path::PathBuf;

use anyhow::{Result, bail};

use crate::trampoline::Win64Args;

/// Mandatory kernel page size required by FEXCore.
pub const REQUIRED_PAGE_SIZE: usize = 4096;

/// FEXCore runtime configuration validated before starting guest execution.
#[derive(Clone, Debug)]
pub struct FexConfig {
    pub host_page_size: usize,
    pub multiblock: bool,
    pub code_cache_dir: PathBuf,
}

impl FexConfig {
    pub fn validate(&self) -> Result<()> {
        if self.host_page_size != REQUIRED_PAGE_SIZE {
            bail!(
                "FEXCore requires a {REQUIRED_PAGE_SIZE}-byte kernel page size; host reported {}",
                self.host_page_size
            );
        }
        Ok(())
    }
}

/// Architectural x86-64 register state passed across the FEXCore JIT boundary.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CpuContext {
    pub rax: u64,
    pub rbx: u64,
    pub rcx: u64,
    pub rdx: u64,
    pub rsi: u64,
    pub rdi: u64,
    pub rbp: u64,
    pub rsp: u64,
    pub r8: u64,
    pub r9: u64,
    pub r10: u64,
    pub r11: u64,
    pub r12: u64,
    pub r13: u64,
    pub r14: u64,
    pub r15: u64,
    pub rip: u64,
    pub rflags: u64,
    pub gs_base: u64,
    pub fs_base: u64,
    pub exit_addr: u64,
    pub exit_code: u64,
}

impl CpuContext {
    pub fn win64_args(&self) -> Win64Args {
        Win64Args {
            rcx: self.rcx,
            rdx: self.rdx,
            r8: self.r8,
            r9: self.r9,
            rsp: self.rsp,
        }
    }
}

/// Reason a FEXCore execution slice returned control to the Rust host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitReason {
    /// Guest jumped into an import trampoline VA (`TrampolineTable`).
    HleCall { stub_va: u64, args: Win64Args },
    /// Guest executed a syscall instruction.
    Syscall { number: u64 },
    /// Guest triggered a memory or illegal-instruction fault.
    Fault { addr: u64, rip: u64 },
    /// Guest thread exited cleanly.
    ThreadExit { code: u32 },
    /// Native `libFEXCore.a` backend is not linked yet.
    NotAttached,
}

/// Action returned by an HLE trap handler to FEXCore.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HleStep {
    /// Resume guest execution after writing `CpuContext::rax`.
    Continue,
    /// Stop guest execution with `code`.
    Exit(u32),
}

/// Trait implemented by the native FEXCore C++ FFI bridge (and test doubles).
pub trait JitBackend: Send + Sync {
    fn name(&self) -> &'static str;
    fn run_until_exit(&mut self, ctx: &mut CpuContext) -> Result<ExitReason>;
    fn run_with_hle(
        &mut self,
        ctx: &mut CpuContext,
        on_hle: &mut dyn FnMut(u32, &mut CpuContext) -> HleStep,
    ) -> Result<ExitReason> {
        self.run_thread_with_hle(ctx, on_hle)
    }
    /// Executes one guest thread concurrently on the calling OS thread.
    fn run_thread_with_hle(
        &self,
        ctx: &mut CpuContext,
        on_hle: &mut dyn FnMut(u32, &mut CpuContext) -> HleStep,
    ) -> Result<ExitReason> {
        let _ = (ctx, on_hle);
        Ok(ExitReason::NotAttached)
    }
}

/// Default backend used until `libFEXCore.a` is built and linked via CMake.
pub struct StubFexBackend {
    config: FexConfig,
}

impl StubFexBackend {
    pub fn new(config: FexConfig) -> Result<Self> {
        config.validate()?;
        Ok(Self { config })
    }

    pub fn config(&self) -> &FexConfig {
        &self.config
    }
}

impl JitBackend for StubFexBackend {
    fn name(&self) -> &'static str {
        "fexcore-stub"
    }

    fn run_until_exit(&mut self, _ctx: &mut CpuContext) -> Result<ExitReason> {
        Ok(ExitReason::NotAttached)
    }
}

#[cfg(victory_fexcore)]
mod native {
    use std::ffi::{CString, c_char, c_void};
    use std::ptr::NonNull;

    use anyhow::{Result, bail};

    use super::{CpuContext, ExitReason, FexConfig, HleStep, JitBackend};

    #[repr(C)]
    struct VixemuFexHandle {
        _private: [u8; 0],
    }

    type VixemuHleCallback =
        unsafe extern "C" fn(userdata: *mut c_void, import_id: u32, ctx: *mut CpuContext) -> i32;

    unsafe extern "C" {
        fn vixemu_fex_create(
            page_size: u32,
            multiblock: i32,
            cache_dir: *const c_char,
        ) -> *mut VixemuFexHandle;
        fn vixemu_fex_run(handle: *mut VixemuFexHandle, ctx: *mut CpuContext) -> i32;
        fn vixemu_fex_run_with_hle(
            handle: *mut VixemuFexHandle,
            ctx: *mut CpuContext,
            cb: Option<VixemuHleCallback>,
            userdata: *mut c_void,
        ) -> i32;
        fn vixemu_fex_destroy(handle: *mut VixemuFexHandle);
        fn vixemu_probe_add(addr: u64, original: u64, len: u32);
    }

    struct CallbackBox<'a> {
        func: &'a mut dyn FnMut(u32, &mut CpuContext) -> HleStep,
    }

    unsafe extern "C" fn hle_trampoline(
        userdata: *mut c_void,
        import_id: u32,
        ctx: *mut CpuContext,
    ) -> i32 {
        if userdata.is_null() || ctx.is_null() {
            return 2; // VIXEMU_EXIT_FAULT
        }
        let cb = unsafe { &mut *(userdata as *mut CallbackBox<'_>) };
        let cpu = unsafe { &mut *ctx };
        match (cb.func)(import_id, cpu) {
            HleStep::Continue => 0, // VIXEMU_EXIT_HLE_CALL (resume)
            HleStep::Exit(code) => {
                cpu.exit_code = u64::from(code);
                3 // VIXEMU_EXIT_THREAD_EXIT
            }
        }
    }

    /// Live FEXCore JIT backend backed by `libFEXCore.a` + `libvixemu_fex_shim.a`.
    pub struct NativeFexBackend {
        handle: NonNull<VixemuFexHandle>,
    }

    // SAFETY: `FEXCore::Context` supports concurrent `CreateThread` /
    // `ExecuteThread` / `DestroyThread` across OS threads, and `fex_shim.cpp`
    // stores all per-execution jump buffers and callbacks in `thread_local`.
    unsafe impl Send for NativeFexBackend {}
    unsafe impl Sync for NativeFexBackend {}

    impl NativeFexBackend {
        pub fn new(config: FexConfig) -> Result<Self> {
            config.validate()?;
            let cache_cstr = CString::new(config.code_cache_dir.to_string_lossy().as_bytes())?;
            let raw = unsafe {
                vixemu_fex_create(
                    config.host_page_size as u32,
                    i32::from(config.multiblock),
                    cache_cstr.as_ptr(),
                )
            };
            let Some(handle) = NonNull::new(raw) else {
                bail!("vixemu_fex_create returned null");
            };
            Ok(Self { handle })
        }
    }

    fn decode_exit(code: i32, ctx: &CpuContext) -> ExitReason {
        match code {
            0 => ExitReason::HleCall {
                stub_va: ctx.exit_addr,
                args: ctx.win64_args(),
            },
            1 => ExitReason::Syscall {
                number: ctx.exit_code,
            },
            2 => ExitReason::Fault {
                addr: ctx.exit_addr,
                rip: ctx.rip,
            },
            3 => ExitReason::ThreadExit {
                code: ctx.exit_code as u32,
            },
            _ => ExitReason::NotAttached,
        }
    }

    impl JitBackend for NativeFexBackend {
        fn name(&self) -> &'static str {
            "fexcore-native"
        }

        fn run_until_exit(&mut self, ctx: &mut CpuContext) -> Result<ExitReason> {
            let code = unsafe { vixemu_fex_run(self.handle.as_ptr(), ctx as *mut CpuContext) };
            Ok(decode_exit(code, ctx))
        }

        fn run_thread_with_hle(
            &self,
            ctx: &mut CpuContext,
            on_hle: &mut dyn FnMut(u32, &mut CpuContext) -> HleStep,
        ) -> Result<ExitReason> {
            let mut boxed = CallbackBox { func: on_hle };
            let code = unsafe {
                vixemu_fex_run_with_hle(
                    self.handle.as_ptr(),
                    ctx as *mut CpuContext,
                    Some(hle_trampoline),
                    (&mut boxed as *mut CallbackBox<'_>).cast::<c_void>(),
                )
            };
            Ok(decode_exit(code, ctx))
        }
    }

    impl Drop for NativeFexBackend {
        fn drop(&mut self) {
            unsafe { vixemu_fex_destroy(self.handle.as_ptr()) };
        }
    }

    /// Registers a probe with the shim. The caller has already overwritten the
    /// instruction at `addr` with `int3` plus `len - 1` NOPs; `original` packs the
    /// bytes it replaced (little-endian), and the trap turns the site into NOPs
    /// so the instruction is skipped once it has been reported.
    pub fn register_probe(addr: u64, original: u64, len: u32) {
        unsafe { vixemu_probe_add(addr, original, len) };
    }
}

#[cfg(victory_fexcore)]
pub use native::NativeFexBackend;

/// Registers a single-shot guest breakpoint with the native shim. A stub build
/// has no guest code to patch, so the registration is dropped there.
pub fn register_probe(addr: u64, original: u64, len: u32) {
    #[cfg(victory_fexcore)]
    native::register_probe(addr, original, len);
    #[cfg(not(victory_fexcore))]
    let _ = (addr, original, len);
}

/// Returns whether native `libFEXCore.a` was linked into this build.
pub const fn has_native_fexcore() -> bool {
    cfg!(victory_fexcore)
}

/// Creates the active [`JitBackend`]: [`NativeFexBackend`] when `libFEXCore.a`
/// is linked, or [`StubFexBackend`] otherwise.
pub fn create_backend(config: FexConfig) -> Result<Box<dyn JitBackend>> {
    #[cfg(victory_fexcore)]
    {
        Ok(Box::new(NativeFexBackend::new(config)?))
    }
    #[cfg(not(victory_fexcore))]
    {
        Ok(Box::new(StubFexBackend::new(config)?))
    }
}

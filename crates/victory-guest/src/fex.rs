//! FEXCore in-process JIT configuration, CPU context, and execution hook.
//!
//! FEXCore (`BUILD_FEXCORE_ONLY`) translates x86-64 guest blocks to ARM64
//! inside the Android process and requires a 4 KiB kernel page size (such as
//! the POCO F7 Ultra's 4 KiB kernel). This module defines the exact boundary
//! between `victory-guest` and the native C++ FEXCore library once linked.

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

/// Trait implemented by the native FEXCore C++ FFI bridge (and test doubles).
pub trait JitBackend {
    fn name(&self) -> &'static str;
    fn run_until_exit(&mut self, ctx: &mut CpuContext) -> Result<ExitReason>;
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

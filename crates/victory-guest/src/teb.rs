//! Per-thread x86-64 Windows/Xbox TEB, TLS, and stack layout for Android guest threads.

use std::collections::HashMap;

use anyhow::{Result, bail};
use victory_hle::android_mem::{PAGE_SIZE, Protect, VirtualMemory};

/// Maximum concurrent guest threads managed under mobile memory discipline.
pub const MAX_GUEST_THREADS: usize = 32;

/// Default guest thread stack size (1 MiB, 4 KiB aligned).
pub const DEFAULT_STACK_BYTES: u64 = 1024 * 1024;

/// Key Win64 TEB offsets relative to `GS` base.
pub struct TebOffsets;

impl TebOffsets {
    pub const STACK_BASE: u64 = 0x08;
    pub const STACK_LIMIT: u64 = 0x10;
    pub const SELF_PTR: u64 = 0x30;
    pub const PROCESS_ID: u64 = 0x40;
    pub const THREAD_ID: u64 = 0x48;
    pub const TLS_ARRAY_PTR: u64 = 0x58;
    pub const PEB_PTR: u64 = 0x60;
}

/// Allocated memory layout for one x86-64 guest thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GuestThread {
    pub tid: u32,
    pub teb_va: u64,
    pub tls_va: u64,
    pub stack_base: u64,
    pub stack_limit: u64,
    pub initial_rsp: u64,
}

/// Tracks active guest threads and frees their stacks/TEBs cleanly on exit.
pub struct ThreadPool {
    next_tid: u32,
    threads: HashMap<u32, GuestThread>,
}

impl Default for ThreadPool {
    fn default() -> Self {
        Self {
            next_tid: 1,
            threads: HashMap::new(),
        }
    }
}

impl ThreadPool {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn active_count(&self) -> usize {
        self.threads.len()
    }

    /// Allocates a 4 KiB TEB page, 4 KiB static TLS page, and a 16-byte aligned
    /// stack with Win64 shadow space inside `vm`.
    pub fn spawn(&mut self, vm: &mut VirtualMemory, stack_bytes: u64) -> Result<GuestThread> {
        if self.threads.len() >= MAX_GUEST_THREADS {
            bail!("guest thread limit reached ({MAX_GUEST_THREADS})");
        }
        let stack_size = stack_bytes.max(PAGE_SIZE * 4);
        let stack_limit = vm.reserve(None, stack_size, Protect::ReadWrite)?;
        vm.commit(stack_limit, stack_size, Protect::ReadWrite)?;
        let stack_base = stack_limit + stack_size;
        // 16-byte aligned top minus 8-byte synthetic return slot and 32-byte Win64 shadow space.
        let initial_rsp = (stack_base - 0x28) & !0xFu64;

        let teb_va = vm.reserve(None, PAGE_SIZE, Protect::ReadWrite)?;
        vm.commit(teb_va, PAGE_SIZE, Protect::ReadWrite)?;

        // 64 KiB static TLS region: [0..0x100] holds module TLS slot pointers (`tls_va[i]`),
        // and each module gets a 4 KiB zero-initialized TLS block starting at `tls_va + 0x1000`.
        let tls_va = vm.reserve(None, PAGE_SIZE * 16, Protect::ReadWrite)?;
        vm.commit(tls_va, PAGE_SIZE * 16, Protect::ReadWrite)?;
        for slot in 0..15u64 {
            vm.write_u64(tls_va + slot * 8, tls_va + (slot + 1) * PAGE_SIZE)?;
        }

        let peb_va = vm.reserve(None, PAGE_SIZE, Protect::ReadWrite)?;
        vm.commit(peb_va, PAGE_SIZE, Protect::ReadWrite)?;

        let tid = self.next_tid;
        self.next_tid = self
            .next_tid
            .checked_add(1)
            .ok_or_else(|| anyhow::anyhow!("guest thread ID overflow"))?;

        // Populate Win64 NT_TIB / TEB fields in guest memory so `gs:[0x30]`
        // (self-pointer), stack bounds, and thread ID work natively in FEXCore.
        vm.write_u64(teb_va + TebOffsets::STACK_BASE, stack_base)?;
        vm.write_u64(teb_va + TebOffsets::STACK_LIMIT, stack_limit)?;
        vm.write_u64(teb_va + TebOffsets::SELF_PTR, teb_va)?;
        vm.write_u64(teb_va + TebOffsets::PROCESS_ID, 0x1000)?;
        vm.write_u64(teb_va + TebOffsets::THREAD_ID, u64::from(tid))?;
        vm.write_u64(teb_va + TebOffsets::TLS_ARRAY_PTR, tls_va)?;
        vm.write_u64(teb_va + TebOffsets::PEB_PTR, peb_va)?;

        let thread = GuestThread {
            tid,
            teb_va,
            tls_va,
            stack_base,
            stack_limit,
            initial_rsp,
        };
        self.threads.insert(tid, thread);
        Ok(thread)
    }

    /// Releases a thread's TEB, TLS, and stack back to `vm`.
    pub fn exit(&mut self, tid: u32, vm: &mut VirtualMemory) -> Result<()> {
        let Some(t) = self.threads.remove(&tid) else {
            bail!("unknown guest thread id {tid}");
        };
        vm.release(t.tls_va)?;
        vm.release(t.teb_va)?;
        vm.release(t.stack_limit)?;
        Ok(())
    }

    pub fn get(&self, tid: u32) -> Option<&GuestThread> {
        self.threads.get(&tid)
    }
}

//! Win64 ABI import trampoline table bridging guest x86-64 calls to HLE.

use std::collections::HashMap;

use anyhow::{Result, bail};
use victory_hle::android_mem::{PAGE_SIZE, Protect, VirtualMemory};

/// Each guest import trampoline occupies 16 bytes in the stub page.
pub const STUB_STRIDE: u64 = 16;

/// Win64 fastcall register arguments captured at an HLE call boundary.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Win64Args {
    pub rcx: u64,
    pub rdx: u64,
    pub r8: u64,
    pub r9: u64,
    /// Guest `rsp` at entry; stack argument 5 lives at `rsp + 0x28`
    /// (past the 8-byte return address and 32-byte Win64 shadow space).
    pub rsp: u64,
}

impl Win64Args {
    /// Guest VA of stack parameter `index` (0 = 5th argument, at `rsp + 0x28`).
    pub fn stack_arg_va(&self, index: u64) -> Option<u64> {
        self.rsp.checked_add(0x28)?.checked_add(index.checked_mul(8)?)
    }
}

/// One registered import trampoline entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrampolineEntry {
    pub stub_va: u64,
    pub dll: String,
    pub symbol: String,
    pub implemented: bool,
}

/// Allocates non-null 16-byte guest trampoline addresses inside a committed
/// executable page so every IAT slot resolves cleanly without `0x0`.
pub struct TrampolineTable {
    page_base: u64,
    capacity: usize,
    by_va: HashMap<u64, TrampolineEntry>,
    by_name: HashMap<(String, String), u64>,
}

impl TrampolineTable {
    /// Reserves and commits `pages` 4 KiB pages for import trampolines.
    pub fn new(vm: &mut VirtualMemory, pages: u64) -> Result<Self> {
        if pages == 0 {
            bail!("trampoline table needs at least one 4 KiB page");
        }
        let size = pages
            .checked_mul(PAGE_SIZE)
            .ok_or_else(|| anyhow::anyhow!("trampoline table size overflow"))?;
        let base = vm.reserve(None, size, Protect::ExecuteRead)?;
        vm.commit(base, size, Protect::ExecuteRead)?;
        let capacity = (size / STUB_STRIDE) as usize;
        Ok(Self {
            page_base: base,
            capacity,
            by_va: HashMap::new(),
            by_name: HashMap::new(),
        })
    }

    pub fn base(&self) -> u64 {
        self.page_base
    }

    pub fn len(&self) -> usize {
        self.by_va.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_va.is_empty()
    }

    /// Registers `(dll, symbol)` and returns its non-null guest trampoline VA.
    pub fn register(&mut self, dll: &str, symbol: &str, implemented: bool) -> Result<u64> {
        let key = (dll.to_ascii_lowercase(), symbol.to_owned());
        if let Some(&existing) = self.by_name.get(&key) {
            return Ok(existing);
        }
        let idx = self.by_va.len();
        if idx >= self.capacity {
            bail!(
                "trampoline table full ({} entries); allocate more pages",
                self.capacity
            );
        }
        let stub_va = self.page_base + (idx as u64) * STUB_STRIDE;
        let entry = TrampolineEntry {
            stub_va,
            dll: dll.to_owned(),
            symbol: symbol.to_owned(),
            implemented,
        };
        self.by_va.insert(stub_va, entry);
        self.by_name.insert(key, stub_va);
        Ok(stub_va)
    }

    pub fn lookup(&self, stub_va: u64) -> Option<&TrampolineEntry> {
        self.by_va.get(&stub_va)
    }
}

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
    pub id: u32,
    pub stub_va: u64,
    pub dll: String,
    pub symbol: String,
    pub implemented: bool,
}

/// Encodes a 16-byte x86-64 HLE trap stub:
/// `mov r10, rcx; mov eax, <id>; syscall; ret; nop*5`.
///
/// x86-64 `syscall` overwrites `rcx` (with return RIP) and `r11` (with RFLAGS),
/// so we preserve Win64 Arg 1 (`rcx`) in volatile `r10` and pass the import ID
/// in `eax` (which HLE overwrites with the return value before `ret`).
pub fn encode_stub(id: u32) -> [u8; 16] {
    let b = id.to_le_bytes();
    [
        0x49, 0x89, 0xCA, // mov r10, rcx
        0xB8, b[0], b[1], b[2], b[3], // mov eax, id
        0x0F, 0x05, // syscall
        0xC3, // ret
        0x90, 0x90, 0x90, 0x90, 0x90,
    ]
}

/// Allocates non-null 16-byte guest trampoline addresses inside a committed
/// executable page so every IAT slot resolves cleanly without `0x0`.
pub struct TrampolineTable {
    page_base: u64,
    capacity: usize,
    entries: Vec<TrampolineEntry>,
    by_va: HashMap<u64, usize>,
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
        let base = vm.reserve(None, size, Protect::ReadWrite)?;
        vm.commit(base, size, Protect::ReadWrite)?;
        let capacity = (size / STUB_STRIDE) as usize;
        Ok(Self {
            page_base: base,
            capacity,
            entries: Vec::new(),
            by_va: HashMap::new(),
            by_name: HashMap::new(),
        })
    }

    pub fn base(&self) -> u64 {
        self.page_base
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Registers `(dll, symbol)` and returns its non-null guest trampoline VA.
    pub fn register(&mut self, dll: &str, symbol: &str, implemented: bool) -> Result<u64> {
        let key = (dll.to_ascii_lowercase(), symbol.to_owned());
        if let Some(&existing) = self.by_name.get(&key) {
            return Ok(existing);
        }
        let idx = self.entries.len();
        if idx >= self.capacity {
            bail!(
                "trampoline table full ({} entries); allocate more pages",
                self.capacity
            );
        }
        let stub_va = self.page_base + (idx as u64) * STUB_STRIDE;
        let entry = TrampolineEntry {
            id: idx as u32,
            stub_va,
            dll: dll.to_owned(),
            symbol: symbol.to_owned(),
            implemented,
        };
        self.entries.push(entry);
        self.by_va.insert(stub_va, idx);
        self.by_name.insert(key, stub_va);
        Ok(stub_va)
    }

    /// Writes executable x86-64 trap stubs into guest memory for all registered
    /// entries and switches the stub page to `ExecuteRead`.
    pub fn emit_stubs(&self, vm: &mut VirtualMemory) -> Result<()> {
        for entry in &self.entries {
            let code = encode_stub(entry.id);
            vm.write_bytes(entry.stub_va, &code)?;
        }
        let _ = vm.protect(self.page_base, Protect::ExecuteRead)?;
        Ok(())
    }

    pub fn lookup(&self, stub_va: u64) -> Option<&TrampolineEntry> {
        let &idx = self.by_va.get(&stub_va)?;
        self.entries.get(idx)
    }

    pub fn lookup_by_id(&self, id: u32) -> Option<&TrampolineEntry> {
        self.entries.get(id as usize)
    }

    pub fn lookup_va(&self, dll: &str, symbol: &str) -> Option<u64> {
        let key = (dll.to_ascii_lowercase(), symbol.to_owned());
        self.by_name.get(&key).copied()
    }
}

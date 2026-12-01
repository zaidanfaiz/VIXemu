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

fn encode_jump_stub(target_va: u64) -> [u8; 16] {
    let b = target_va.to_le_bytes();
    [
        0x48, 0xB8, b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], // mov rax, target_va
        0xFF, 0xE0, // jmp rax
        0x90, 0x90, 0x90, 0x90,
    ]
}

/// Allocates non-null 16-byte guest trampoline addresses inside a committed
/// executable page so every IAT slot resolves cleanly without `0x0`.
pub struct TrampolineTable {
    page_base: u64,
    helper_base: u64,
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
        let stub_bytes = pages
            .checked_add(1)
            .and_then(|p| p.checked_mul(PAGE_SIZE))
            .ok_or_else(|| anyhow::anyhow!("trampoline table size overflow"))?;
        let total_size = stub_bytes
            .checked_add(PAGE_SIZE)
            .ok_or_else(|| anyhow::anyhow!("trampoline table size overflow"))?;
        let base = vm.reserve(None, total_size, Protect::ExecuteReadWrite)?;
        vm.commit(base, total_size, Protect::ExecuteReadWrite)?;
        let capacity = (stub_bytes / STUB_STRIDE) as usize;
        Ok(Self {
            page_base: base,
            helper_base: base + stub_bytes,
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

    /// Writes executable x86-64 trap stubs (plus native CRT `_initterm` /
    /// `_initterm_e` helpers) into guest memory and marks the pages executable.
    pub fn emit_stubs(&self, vm: &mut VirtualMemory) -> Result<()> {
        let initterm_va = self.helper_base;
        let initterm_e_va = self.helper_base + 0x80;

        // Native x86-64 `_initterm(rcx=start, rdx=end)`
        const INITTERM_CODE: [u8; 42] = [
            0x53,                   // push rbx
            0x56,                   // push rsi
            0x48, 0x83, 0xEC, 0x28, // sub rsp, 0x28
            0x48, 0x89, 0xCB,       // mov rbx, rcx
            0x48, 0x89, 0xD6,       // mov rsi, rdx
            0x48, 0x39, 0xF3,       // cmp rbx, rsi
            0x73, 0x10,             // jae +0x10
            0x48, 0x8B, 0x03,       // mov rax, [rbx]
            0x48, 0x83, 0xC3, 0x08, // add rbx, 8
            0x48, 0x85, 0xC0,       // test rax, rax
            0x74, 0xEF,             // jz -0x11
            0xFF, 0xD0,             // call rax
            0xEB, 0xEB,             // jmp -0x15
            0x31, 0xC0,             // xor eax, eax
            0x48, 0x83, 0xC4, 0x28, // add rsp, 0x28
            0x5E,                   // pop rsi
            0x5B,                   // pop rbx
            0xC3,                   // ret
        ];
        // Native x86-64 `_initterm_e(rcx=start, rdx=end)`
        const INITTERM_E_CODE: [u8; 46] = [
            0x53,                   // push rbx
            0x56,                   // push rsi
            0x48, 0x83, 0xEC, 0x28, // sub rsp, 0x28
            0x48, 0x89, 0xCB,       // mov rbx, rcx
            0x48, 0x89, 0xD6,       // mov rsi, rdx
            0x48, 0x39, 0xF3,       // cmp rbx, rsi
            0x73, 0x14,             // jae +0x14
            0x48, 0x8B, 0x03,       // mov rax, [rbx]
            0x48, 0x83, 0xC3, 0x08, // add rbx, 8
            0x48, 0x85, 0xC0,       // test rax, rax
            0x74, 0xEF,             // jz -0x11
            0xFF, 0xD0,             // call rax
            0x85, 0xC0,             // test eax, eax
            0x75, 0x04,             // jnz +0x04
            0xEB, 0xE7,             // jmp -0x19
            0x31, 0xC0,             // xor eax, eax
            0x48, 0x83, 0xC4, 0x28, // add rsp, 0x28
            0x5E,                   // pop rsi
            0x5B,                   // pop rbx
            0xC3,                   // ret
        ];
        vm.write_bytes(initterm_va, &INITTERM_CODE)?;
        vm.write_bytes(initterm_e_va, &INITTERM_E_CODE)?;

        for entry in &self.entries {
            let code = match entry.symbol.as_str() {
                "_initterm" => encode_jump_stub(initterm_va),
                "_initterm_e" => encode_jump_stub(initterm_e_va),
                _ => encode_stub(entry.id),
            };
            vm.write_bytes(entry.stub_va, &code)?;
        }
        let _ = vm.protect(self.page_base, Protect::ExecuteReadWrite)?;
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

    /// Resolves an existing trampoline by `(dll, symbol)` or symbol name, or
    /// dynamically emits a new 16-byte x86-64 HLE stub for `GetProcAddress`.
    pub fn get_or_insert(&mut self, dll: &str, symbol: &str, vm: &mut VirtualMemory) -> Option<u64> {
        if let Some(va) = self.lookup_va(dll, symbol) {
            return Some(va);
        }
        if let Some(existing) = self.entries.iter().find(|e| e.symbol == symbol) {
            return Some(existing.stub_va);
        }
        let va = self.register(dll, symbol, true).ok()?;
        let id = self.entries.len() as u32 - 1;
        let code = encode_stub(id);
        vm.write_bytes(va, &code).ok()?;
        Some(va)
    }
}

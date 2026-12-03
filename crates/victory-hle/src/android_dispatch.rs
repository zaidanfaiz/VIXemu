//! Central Win64 / Xbox GDK HLE call dispatcher for Android guest execution.
//!
//! Bridges trapped FEXCore import trampolines (`RCX`, `RDX`, `R8`, `R9`, `RSP`)
//! into [`VirtualMemory`], [`VirtualMount`] (`G:\`), [`FileTable`],
//! [`EventTable`], [`D3d12DeviceBridge`], multi-threading (`CreateThread` /
//! `ResumeThread`), CRT/FS primitives, and Xbox GDK (`XMem` / `XUser`).

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use victory_gpu::vulkan::Budget;

use crate::android_d3d12::D3d12DeviceBridge;
use crate::android_io::{FileTable, IoBudget, VirtualMount};
use crate::android_mem::{PAGE_SIZE, Protect, VirtualMemory, VmBudget};
use crate::android_sync::{CriticalSectionTable, EventTable, WaitResult};

const MEM_COMMIT: u32 = 0x1000;
const MEM_RESERVE: u32 = 0x2000;
const MEM_DECOMMIT: u32 = 0x4000;
const MEM_RELEASE: u32 = 0x8000;
const HEAP_ZERO_MEMORY: u32 = 0x0000_0008;
const CREATE_SUSPENDED: u32 = 0x0000_0004;
const INVALID_HANDLE_VALUE: u64 = u64::MAX;
const INVALID_FILE_ATTRIBUTES: u64 = 0xFFFF_FFFF;
const FILE_ATTRIBUTE_DIRECTORY: u64 = 0x10;
const FILE_ATTRIBUTE_NORMAL: u64 = 0x80;
const PROCESS_HEAP_HANDLE: u64 = 0x0000_0001_0000_0000;
/// Size of one `XMem` physical page: the console allocator works in 64 KiB
/// units, which is what the title's own bookkeeping divides byte sizes by.
const XMEM_PAGE_SIZE: u64 = 0x1_0000;
/// Lowest address the guest heap can hand out. Anything below is an integer
/// argument (a flag, a count, a riid enum), never a pointer the title expects a
/// result to be written through.
const FIRST_GUEST_POINTER: u64 = 0x1_0000_0000;
const XTASK_QUEUE_HANDLE: u64 = 0x0000_0003_0000_0000;

/// Win64 fastcall register + stack snapshot for an HLE import call.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HleCallArgs {
    pub rcx: u64,
    pub rdx: u64,
    pub r8: u64,
    pub r9: u64,
    pub rsp: u64,
}

/// Action the FEXCore bridge should take after an HLE call finishes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HleOutcome {
    /// Store return value in `RAX` and resume guest execution.
    Return(u64),
    /// Wait on an event/semaphore outside the HLE mutex, then store `0` or `WAIT_TIMEOUT`.
    WaitEvent { handle: u64, timeout_ms: u32 },
    /// Sleep outside the HLE mutex, then store `ret` in `RAX`.
    SleepMs { ms: u64, ret: u64 },
    /// Acquire a guest `CRITICAL_SECTION` / `SRWLOCK` outside the HLE mutex.
    EnterLock { addr: u64 },
    /// Release `lock_addr`, wait on `cv_addr`, and re-acquire `lock_addr` outside the HLE mutex.
    SleepCondVar {
        cv_addr: u64,
        lock_addr: u64,
        timeout_ms: u64,
    },
    /// Terminate the calling guest thread cleanly with `code`.
    ExitThread(u32),
    /// Terminate the guest process cleanly with `exit_code`.
    ExitProcess(u32),
}

/// Request queued by `CreateThread` for the host runtime to spawn a real OS
/// thread executing FEXCore.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PendingThread {
    pub handle: u64,
    pub tid: u32,
    pub start_va: u64,
    pub param: u64,
    pub stack_size: u64,
    pub suspended: bool,
}

struct FindState {
    entries: Vec<(String, bool, u64)>,
    cursor: usize,
}

/// Trampoline stub addresses for Android DirectStorage (`XCRDAPI.dll`) COM vtables.
#[derive(Clone, Copy, Debug, Default)]
pub struct DStorageStubs {
    pub com_qi: u64,
    pub com_add_ref: u64,
    pub com_release: u64,
    pub com_missing: u64,
    pub factory_open_file: u64,
    pub factory_create_status_array: u64,
    pub factory_set_staging_size: u64,
    pub factory_create_queue: u64,
    pub status_is_complete: u64,
    pub status_get_hresult: u64,
    pub queue_enqueue_request: u64,
    pub queue_enqueue_status: u64,
    pub queue_submit: u64,
    pub queue_close: u64,
}

#[derive(Clone, Copy, Debug)]
struct DStorageReq {
    options: u64,
    destination: u64,
    _page_offset: u64,
    destination_size: u32,
    source: u64,
    offset: u64,
    source_size: u32,
}

#[derive(Clone, Copy, Debug)]
enum DStorageCmd {
    Read(DStorageReq),
    Status { status_va: u64, index: u32 },
}

/// Stateful Android HLE environment serving Win64 / Xbox GDK guest imports.
pub struct HleDispatcher {
    pub vm: VirtualMemory,
    pub mount: VirtualMount,
    pub files: FileTable,
    pub events: Arc<EventTable>,
    pub cs_locks: Arc<CriticalSectionTable>,
    pub d3d12: D3d12DeviceBridge,
    pub image_base: u64,
    /// Mapped size of the title's image, so a guest address can be printed as an
    /// RVA that is usable against the PE on disk.
    pub image_size: u64,
    pub main_tid: u32,
    pub call_count: u64,
    pub unimplemented_calls: u64,
    pub exit_code: Option<u32>,
    pub pending_threads: VecDeque<PendingThread>,
    pub resumed_threads: HashSet<u64>,
    pub active_threads: u32,
    /// Diagnostic for the last path-taking call: raw guest bytes, decoded text
    /// and the host path the mount resolved, or the error it did not. The
    /// Android guest session prints it beside the call in `vixemu.log`.
    pub path_note: String,
    start_time: Instant,
    pub last_error: u32,
    next_thread_handle: u64,
    next_tid: u32,
    next_find_handle: u64,
    next_module_handle: u64,
    cmdline_w_va: u64,
    cmdline_a_va: u64,
    env_w_va: u64,
    crt_globals_va: u64,
    xgr_com_va: u64,
    tls_slots: Vec<bool>,
    tls_values: HashMap<(std::thread::ThreadId, usize), u64>,
    host_tid_map: HashMap<std::thread::ThreadId, u32>,
    next_host_tid: u32,
    heap_allocs: HashMap<u64, u64>,
    file_offsets: HashMap<u64, u64>,
    finds: HashMap<u64, FindState>,
    modules: HashMap<u64, String>,
    srw_locks: HashSet<u64>,
    rand_state: u32,
    ds_factory_obj: u64,
    ds_file_vtable: u64,
    ds_status_vtable: u64,
    ds_queue_vtable: u64,
    ds_obj_pool_va: u64,
    ds_obj_next: u64,
    ds_files: HashMap<u64, (u64, String)>,
    ds_status: HashMap<u64, Vec<i32>>,
    ds_queues: HashMap<u64, Vec<DStorageCmd>>,
}

impl HleDispatcher {
    pub fn new(vm_budget: VmBudget, io_budget: IoBudget, gpu_budget: Budget) -> Self {
        Self {
            vm: VirtualMemory::new(0x1000_0000, vm_budget),
            mount: VirtualMount::new(),
            files: FileTable::new(io_budget),
            events: Arc::new(EventTable::new()),
            cs_locks: Arc::new(CriticalSectionTable::new()),
            d3d12: D3d12DeviceBridge::new(gpu_budget)
                .expect("D3D12.X vtable initialization must succeed"),
            image_base: 0,
            image_size: 0,
            main_tid: 1,
            call_count: 0,
            unimplemented_calls: 0,
            exit_code: None,
            pending_threads: VecDeque::new(),
            resumed_threads: HashSet::new(),
            active_threads: 1,
            path_note: String::new(),
            start_time: Instant::now(),
            last_error: 0,
            next_thread_handle: 0x0000_0004_0000_0001,
            next_tid: 2,
            next_find_handle: 0x0000_0005_0000_0001,
            next_module_handle: 0x0000_0006_0000_0000,
            cmdline_w_va: 0,
            cmdline_a_va: 0,
            env_w_va: 0,
            crt_globals_va: 0,
            xgr_com_va: 0,
            tls_slots: Vec::new(),
            tls_values: HashMap::new(),
            host_tid_map: HashMap::new(),
            next_host_tid: 1,
            heap_allocs: HashMap::new(),
            file_offsets: HashMap::new(),
            finds: HashMap::new(),
            modules: HashMap::new(),
            srw_locks: HashSet::new(),
            rand_state: 1,
            ds_factory_obj: 0,
            ds_file_vtable: 0,
            ds_status_vtable: 0,
            ds_queue_vtable: 0,
            ds_obj_pool_va: 0,
            ds_obj_next: 0,
            ds_files: HashMap::new(),
            ds_status: HashMap::new(),
            ds_queues: HashMap::new(),
        }
    }

    /// Allocates guest COM vtables for DirectStorage (`XCRDAPI.dll`) backed by
    /// HLE trampoline stubs and returns the singleton `IDStorageFactoryX*` VA.
    pub fn init_dstorage_com(&mut self, s: &DStorageStubs) -> u64 {
        if self.ds_factory_obj != 0 {
            return self.ds_factory_obj;
        }
        let Ok(page) = self.vm.reserve(None, 4096, Protect::ReadWrite) else {
            return 0;
        };
        if self.vm.commit(page, 4096, Protect::ReadWrite).is_err() {
            return 0;
        }
        if let Ok(pool) = self.vm.reserve(None, 65536, Protect::ReadWrite)
            && self.vm.commit(pool, 65536, Protect::ReadWrite).is_ok()
        {
            self.ds_obj_pool_va = pool;
            self.ds_obj_next = pool;
        }

        let factory_obj = page;
        let factory_vt = page + 0x010; // 16 slots (0x80 bytes)
        let file_vt = page + 0x100;    // 8 slots (0x40 bytes)
        let status_vt = page + 0x180;  // 8 slots (0x40 bytes)
        let queue_vt = page + 0x200;   // 12 slots (0x60 bytes)

        let write_vt = |vm: &mut VirtualMemory, base: u64, slots: &[u64]| {
            for (i, &fn_va) in slots.iter().enumerate() {
                let _ = vm.write_u64(base + (i as u64) * 8, fn_va);
            }
        };

        let _ = self.vm.write_u64(factory_obj, factory_vt);
        write_vt(
            &mut self.vm,
            factory_vt,
            &[
                s.com_qi,
                s.com_add_ref,
                s.com_release,
                s.com_missing,                  // 0x18
                s.factory_open_file,            // 0x20
                s.factory_create_status_array,  // 0x28
                s.com_missing,                  // 0x30
                s.com_missing,                  // 0x38
                s.factory_set_staging_size,     // 0x40
                s.com_missing,                  // 0x48
                s.factory_create_queue,         // 0x50
                s.com_missing,
                s.com_missing,
                s.com_missing,
                s.com_missing,
                s.com_missing,
            ],
        );
        write_vt(
            &mut self.vm,
            file_vt,
            &[
                s.com_qi,
                s.com_add_ref,
                s.com_release,
                s.com_missing,
                s.com_missing,
                s.com_missing,
                s.com_missing,
                s.com_missing,
            ],
        );
        write_vt(
            &mut self.vm,
            status_vt,
            &[
                s.com_qi,
                s.com_add_ref,
                s.com_release,
                s.status_is_complete, // 0x18
                s.status_get_hresult, // 0x20
                s.com_missing,
                s.com_missing,
                s.com_missing,
            ],
        );
        write_vt(
            &mut self.vm,
            queue_vt,
            &[
                s.com_qi,
                s.com_add_ref,
                s.com_release,
                s.queue_enqueue_request, // 0x18
                s.queue_enqueue_status,  // 0x20
                s.com_missing,           // 0x28
                s.queue_submit,          // 0x30
                s.com_missing,           // 0x38
                s.queue_close,           // 0x40
                s.com_missing,           // 0x48
                s.com_missing,           // 0x50
                s.com_missing,           // 0x58
            ],
        );

        self.ds_factory_obj = factory_obj;
        self.ds_file_vtable = file_vt;
        self.ds_status_vtable = status_vt;
        self.ds_queue_vtable = queue_vt;
        factory_obj
    }

    fn alloc_ds_object(&mut self, vtable: u64) -> Option<u64> {
        if self.ds_obj_pool_va == 0 || self.ds_obj_next + 16 > self.ds_obj_pool_va + 65536 {
            return None;
        }
        let va = self.ds_obj_next;
        self.ds_obj_next += 16;
        self.vm.write_u64(va, vtable).ok()?;
        Some(va)
    }

    fn read_stack_arg(&self, args: HleCallArgs, index: u64) -> u64 {
        let Some(va) = args.rsp.checked_add(0x28).and_then(|v| v.checked_add(index * 8)) else {
            return 0;
        };
        self.vm.read_u64(va).unwrap_or(0)
    }

    fn alloc_guest_bytes(&mut self, bytes: &[u8]) -> u64 {
        let sz = (bytes.len() as u64).max(PAGE_SIZE);
        let Ok(va) = self.vm.reserve(None, sz, Protect::ReadWrite) else {
            return 0;
        };
        if self.vm.commit(va, sz, Protect::ReadWrite).is_err() {
            let _ = self.vm.release(va);
            return 0;
        }
        let _ = self.vm.write_bytes(va, bytes);
        va
    }

    fn read_cbytes(&self, addr: u64, max_len: usize) -> Vec<u8> {
        if addr == 0 {
            return Vec::new();
        }
        let mut out = Vec::new();
        for i in 0..max_len {
            let mut b = [0u8; 1];
            if self.vm.read_bytes(addr + i as u64, &mut b).is_err() || b[0] == 0 {
                break;
            }
            out.push(b[0]);
        }
        out
    }

    fn read_wunits(&self, addr: u64, max_units: usize) -> Vec<u16> {
        if addr == 0 {
            return Vec::new();
        }
        let mut out = Vec::new();
        for i in 0..max_units {
            let mut b = [0u8; 2];
            if self.vm.read_bytes(addr + (i as u64) * 2, &mut b).is_err() {
                break;
            }
            let unit = u16::from_le_bytes(b);
            if unit == 0 {
                break;
            }
            out.push(unit);
        }
        out
    }

    fn read_cstr(&self, addr: u64, max_len: usize) -> String {
        String::from_utf8_lossy(&self.read_cbytes(addr, max_len)).into_owned()
    }

    /// Hex of up to 48 guest bytes at `va`, so a path a title hands us can be
    /// read as stored instead of after a lossy decode.
    fn hex_bytes(&self, va: u64, bytes: usize) -> String {
        let count = bytes.min(48);
        if count == 0 {
            return String::new();
        }
        let mut buf = vec![0u8; count];
        if self.vm.read_bytes(va, &mut buf).is_err() {
            return "<unreadable>".to_owned();
        }
        let mut out = String::with_capacity(count * 2);
        for b in &buf {
            out.push_str(&format!("{b:02x}"));
        }
        out
    }

    /// Hex of the UTF-16 code units at `va`, low byte first, exactly as a
    /// `CreateFileW` argument holds them.
    fn hex_units(&self, va: u64, units: usize) -> String {
        let mut out = String::new();
        for i in 0..units.min(40) {
            let mut b = [0u8; 2];
            if self.vm.read_bytes(va + (i as u64) * 2, &mut b).is_err() {
                break;
            }
            out.push_str(&format!("{:02x}{:02x}", b[0], b[1]));
        }
        out
    }

    /// A window of guest memory in hex, with `|` marking where `va` starts.
    /// The bytes around a string are what say whether it was ever written.
    fn hex_window(&self, va: u64, before: usize, after: usize) -> String {
        let mut out = String::with_capacity((before + after) * 2 + 1);
        let start = va.saturating_sub(before as u64);
        for i in 0..(before + after) {
            if i == before {
                out.push('|');
            }
            let mut b = [0u8; 1];
            if self.vm.read_bytes(start + i as u64, &mut b).is_ok() {
                out.push_str(&format!("{:02x}", b[0]));
            } else {
                out.push_str("--");
            }
        }
        out
    }

    /// Hex of guest bytes for the guest session's own trace lines.
    pub fn hex_bytes_pub(&self, va: u64, len: usize) -> String {
        self.hex_bytes(va, len)
    }

    /// Window dump for the guest session's own trace lines.
    pub fn hex_window_pub(&self, va: u64, before: usize, after: usize) -> String {
        self.hex_window(va, before, after)
    }

    /// `rva+0xΓÇª` when `va` falls inside the title's image, otherwise the raw
    /// address. An RVA can be disassembled against the PE without guessing the
    /// base.
    pub fn addr_label(&self, va: u64) -> String {
        if self.image_size != 0
            && va >= self.image_base
            && va < self.image_base.saturating_add(self.image_size)
        {
            format!("rva+{:#x}", va - self.image_base)
        } else {
            format!("{va:#x}")
        }
    }

    /// Labels every qword from `rsp` upwards, so a stack walk shows which code
    /// called the string producer that filled the buffer.
    pub fn stack_chain(&self, rsp: u64, words: usize) -> String {
        let mut out = String::new();
        for i in 0..words {
            let Ok(word) = self.vm.read_u64(rsp + (i as u64) * 8) else {
                break;
            };
            if i != 0 {
                out.push(',');
            }
            out.push_str(&self.addr_label(word));
        }
        out
    }

    /// Records a block copy: the source bytes it read and what the destination
    /// held first. The path that stops the title is built by a copy from a
    /// stack slot, so the copy that introduces the 13 unknown bytes names its
    /// own source.
    fn note_copy(&mut self, api: &str, dst: u64, src: u64, n: u64) {
        // Bulk transfers say nothing about a path; only small copies can carry
        // the string that becomes one, and they are rare enough to log.
        if n > 0x200 {
            return;
        }
        let src_win = self.hex_window(src, 16, 112);
        let dst_win = if dst != 0 {
            self.hex_window(dst, 16, 48)
        } else {
            String::from("<null>")
        };
        self.path_note = format!(
            "api={api} dst={dst:#x} src={src:#x} n={n} srcwin={src_win} dstwin={dst_win}"
        );
    }

    /// Records what a string-producing call wrote and the memory around it.
    fn note_string(&mut self, api: &str, dst: u64, text: &str, extra: &str) {
        if dst == 0 {
            self.path_note = format!("api={api} dst=0 str={text:?}{extra}");
            return;
        }
        let win = self.hex_window(dst, 32, 96);
        self.path_note = format!("api={api} dst={dst:#x} str={text:?}{extra} win={win}");
    }

    /// Records what one path-taking call actually received: the raw bytes, the
    /// text they decode to, and the host path (or the error) the mount produced.
    fn note_path(
        &mut self,
        api: &str,
        va: u64,
        wide: bool,
        text: &str,
        resolved: &Result<PathBuf, std::io::Error>,
    ) {
        let raw = if wide {
            self.hex_units(va, 40)
        } else {
            self.hex_bytes(va, 40)
        };
        let host = match resolved {
            Ok(path) => path.display().to_string(),
            Err(error) => format!("<{error}>"),
        };
        let win = self.hex_window(va, 64, 96);
        self.path_note = format!(
            "api={api} va={va:#x} wide={wide} hex={raw} str={text:?} host={host} win={win}"
        );
    }

    fn write_find_data_w(&mut self, dst_va: u64, name: &str, is_dir: bool, size: u64) {
        if dst_va == 0 {
            return;
        }
        let attrs = if is_dir {
            FILE_ATTRIBUTE_DIRECTORY as u32
        } else {
            FILE_ATTRIBUTE_NORMAL as u32
        };
        let _ = self.vm.write_u32(dst_va, attrs);
        let _ = self.vm.write_u32(dst_va + 28, (size >> 32) as u32);
        let _ = self.vm.write_u32(dst_va + 32, (size & 0xFFFF_FFFF) as u32);
        let mut utf16: Vec<u8> = name
            .encode_utf16()
            .take(259)
            .flat_map(u16::to_le_bytes)
            .collect();
        utf16.extend_from_slice(&[0, 0]);
        let _ = self.vm.write_bytes(dst_va + 44, &utf16);
    }

    pub fn module_name(&self, handle: u64) -> &str {
        self.modules
            .get(&handle)
            .map(String::as_str)
            .unwrap_or("kernel32.dll")
    }

    pub fn read_cstr_pub(&self, va: u64, max_len: usize) -> String {
        self.read_cstr(va, max_len)
    }

    fn ensure_crt_globals(&mut self) -> u64 {
        if self.crt_globals_va != 0 {
            return self.crt_globals_va;
        }
        if self.cmdline_a_va == 0 {
            self.cmdline_a_va = self.alloc_guest_bytes(b"D:\\game.exe\0");
        }
        if self.cmdline_w_va == 0 {
            let utf16: Vec<u8> = "D:\\game.exe\0"
                .encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect();
            self.cmdline_w_va = self.alloc_guest_bytes(&utf16);
        }
        let Ok(page) = self.vm.reserve(None, 4096, Protect::ReadWrite) else {
            return 0;
        };
        if self.vm.commit(page, 4096, Protect::ReadWrite).is_err() {
            return 0;
        }
        // Layout inside 4 KiB CRT globals page:
        // +0x000: int _commode = 0
        // +0x008: int _fmode = 0x4000
        // +0x010: int __argc = 1
        // +0x018: char** __argv -> +0x040 ([cmdline_a_va, 0])
        // +0x020: wchar_t** __wargv -> +0x058 ([cmdline_w_va, 0])
        // +0x028: char** _environ -> +0x070 ([0])
        // +0x030: wchar_t** _wenviron -> +0x078 ([0])
        // +0x200..: FILE _iob[8] (64 bytes each)
        let _ = self.vm.write_u32(page + 0x000, 0);
        let _ = self.vm.write_u32(page + 0x008, 0x4000);
        let _ = self.vm.write_u32(page + 0x010, 1);
        let _ = self.vm.write_u64(page + 0x040, self.cmdline_a_va);
        let _ = self.vm.write_u64(page + 0x048, 0);
        let _ = self.vm.write_u64(page + 0x018, page + 0x040);
        let _ = self.vm.write_u64(page + 0x058, self.cmdline_w_va);
        let _ = self.vm.write_u64(page + 0x060, 0);
        let _ = self.vm.write_u64(page + 0x020, page + 0x058);
        let _ = self.vm.write_u64(page + 0x070, 0);
        let _ = self.vm.write_u64(page + 0x028, page + 0x070);
        let _ = self.vm.write_u64(page + 0x078, 0);
        let _ = self.vm.write_u64(page + 0x030, page + 0x078);
        self.crt_globals_va = page;
        page
    }

    /// Builds the stand-in COM object handed to every Xbox runtime and D3D12
    /// entry point. Its vtable answers `S_OK` to everything, and a method whose
    /// null-pointer out argument (`r9`) is a guest address publishes the object
    /// there ΓÇö the title asserts on the interface pointers it reads back, so a
    /// method that only reported success was not enough. Both the register form
    /// (`r9`) and the stack form (`[rsp+0x28]`) are filled, because the
    /// five-parameter methods put the slot on the stack.
    fn ensure_xgr_com_object(&mut self) -> u64 {
        if self.xgr_com_va != 0 {
            return self.xgr_com_va;
        }
        let Ok(page) = self.vm.reserve(None, 4096, Protect::ExecuteReadWrite) else {
            return 0;
        };
        if self.vm.commit(page, 4096, Protect::ExecuteReadWrite).is_err() {
            return 0;
        }
        // Layout inside 4 KiB RWX COM stub page:
        // +0x000: COM object (*vtable = page + 0x010)
        // +0x010..+0x810: 256-entry vtable (covers IGameInput, IXAudio2, ID3D12DeviceX)
        // +0x900: QueryInterface(this=rcx, riid=rdx, ppv=r8):
        //         test r8, r8; jz +3; mov [r8], rcx; xor eax, eax; ret
        // +0x910: AddRef / Release: mov eax, 1; ret
        // +0x920: generic S_OK method that also fills a null out parameter,
        //         whether it arrives in `r9` or as the first stack argument
        //         (`[rsp+0x28]`, where methods with five parameters put the
        //         interface pointer they hand back):
        //           for slot in (r9, [rsp+0x28]):
        //               if slot is inside this stack frame and qword[slot] == 0:
        //                   qword[slot] = this
        //           return S_OK
        //         The frame test is what makes the probe safe. These slots also
        //         carry flags, sizes and handles: a fifth argument of
        //         `0xffffffff_xxxxxxxx` and another of `0x75e00000000` have both
        //         been seen, and dereferencing either killed the guest. Restricting
        //         the write to `[rsp, rsp+0x408)` keeps it to the caller's own
        //         frame, where the out parameters actually live; a slot pointing
        //         somewhere else is left alone instead of faulting. The null test
        //         leaves buffers the caller already filled alone.
        let qi_code: [u8; 11] = [0x4D, 0x85, 0xC0, 0x74, 0x03, 0x49, 0x89, 0x08, 0x31, 0xC0, 0xC3];
        let ref_code: [u8; 6] = [0xB8, 0x01, 0x00, 0x00, 0x00, 0xC3];
        // entry:  mov rax, r9; call fill
        //         mov rax, [rsp+0x28]; call fill
        //         xor eax, eax; ret
        // fill:   mov r10, rax; sub r10, rsp; cmp r10, 0x408; jae ret
        //             (not in this frame -> leave it alone; also rejects the
        //              wrapped offsets that pointers below rsp produce)
        //         cmp qword [rax], 0; jne ret; mov [rax], rcx; ret
        // `r10` is volatile under the Win64 ABI, so the guest's arguments and
        // `this` survive the probe.
        let ok_code: [u8; 46] = [
            0x49, 0x8B, 0xC1, // mov  rax, r9
            0xE8, 0x0D, 0x00, 0x00, 0x00, // call fill
            0x48, 0x8B, 0x44, 0x24, 0x28, // mov  rax, [rsp+0x28]
            0xE8, 0x03, 0x00, 0x00, 0x00, // call fill
            0x31, 0xC0, // xor  eax, eax
            0xC3, // ret
            0x49, 0x89, 0xC2, // fill: mov r10, rax
            0x49, 0x29, 0xE2, // sub  r10, rsp
            0x49, 0x81, 0xFA, 0x08, 0x04, 0x00, 0x00, // cmp r10, 0x408
            0x73, 0x09, // jae  fill_ret
            0x48, 0x83, 0x38, 0x00, // cmp  qword ptr [rax], 0
            0x75, 0x03, // jne  fill_ret
            0x48, 0x89, 0x08, // mov  [rax], rcx
            0xC3, // fill_ret: ret
        ];
        let _ = self.vm.write_bytes(page + 0x900, &qi_code);
        let _ = self.vm.write_bytes(page + 0x910, &ref_code);
        let _ = self.vm.write_bytes(page + 0x920, &ok_code);

        let vtable = page + 0x010;
        let _ = self.vm.write_u64(page, vtable);
        let _ = self.vm.write_u64(vtable, page + 0x900); // QueryInterface
        let _ = self.vm.write_u64(vtable + 8, page + 0x910); // AddRef
        let _ = self.vm.write_u64(vtable + 16, page + 0x910); // Release
        for slot in 3..256u64 {
            let _ = self.vm.write_u64(vtable + slot * 8, page + 0x920);
        }
        self.xgr_com_va = page;
        page
    }

    fn format_win64_printf(&self, fmt: &str, arglist: u64, wide_default: bool) -> String {
        let mut out = String::new();
        let bytes = fmt.as_bytes();
        let mut i = 0usize;
        let mut arg_idx = 0u64;
        let next_arg = |idx: &mut u64| -> u64 {
            let v = if arglist != 0 {
                self.vm.read_u64(arglist + (*idx) * 8).unwrap_or(0)
            } else {
                0
            };
            *idx += 1;
            v
        };
        while i < bytes.len() {
            if bytes[i] != b'%' {
                out.push(bytes[i] as char);
                i += 1;
                continue;
            }
            i += 1;
            if i < bytes.len() && bytes[i] == b'%' {
                out.push('%');
                i += 1;
                continue;
            }
            // Skip flags, width, precision
            while i < bytes.len() && matches!(bytes[i], b'-' | b'+' | b' ' | b'#' | b'0') {
                i += 1;
            }
            if i < bytes.len() && bytes[i] == b'*' {
                let _ = next_arg(&mut arg_idx);
                i += 1;
            } else {
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
            }
            if i < bytes.len() && bytes[i] == b'.' {
                i += 1;
                if i < bytes.len() && bytes[i] == b'*' {
                    let _ = next_arg(&mut arg_idx);
                    i += 1;
                } else {
                    while i < bytes.len() && bytes[i].is_ascii_digit() {
                        i += 1;
                    }
                }
            }
            // Length modifier
            let mut is_long = false;
            let mut is_wide_mod = false;
            let mut is_short = false;
            while i < bytes.len() {
                match bytes[i] {
                    b'l' => {
                        if is_long {
                            // ll
                        } else {
                            is_long = true;
                            is_wide_mod = true;
                        }
                        i += 1;
                    }
                    b'h' => {
                        is_short = true;
                        i += 1;
                    }
                    b'z' | b'I' => {
                        is_long = true;
                        i += 1;
                        if i + 1 < bytes.len() && bytes[i] == b'6' && bytes[i + 1] == b'4' {
                            i += 2;
                        } else if i + 1 < bytes.len() && bytes[i] == b'3' && bytes[i + 1] == b'2' {
                            i += 2;
                        }
                    }
                    _ => break,
                }
            }
            if i >= bytes.len() {
                break;
            }
            let spec = bytes[i];
            i += 1;
            match spec {
                b's' => {
                    let p = next_arg(&mut arg_idx);
                    let use_wide = if is_short { false } else if is_wide_mod { true } else { wide_default };
                    if use_wide {
                        out.push_str(&self.vm.read_utf16_z(p, 4096).unwrap_or_default());
                    } else {
                        out.push_str(&self.read_cstr(p, 4096));
                    }
                }
                b'S' => {
                    let p = next_arg(&mut arg_idx);
                    if wide_default {
                        out.push_str(&self.read_cstr(p, 4096));
                    } else {
                        out.push_str(&self.vm.read_utf16_z(p, 4096).unwrap_or_default());
                    }
                }
                b'd' | b'i' => {
                    let v = next_arg(&mut arg_idx);
                    if is_long {
                        out.push_str(&(v as i64).to_string());
                    } else {
                        out.push_str(&(v as i32).to_string());
                    }
                }
                b'u' => {
                    let v = next_arg(&mut arg_idx);
                    if is_long {
                        out.push_str(&v.to_string());
                    } else {
                        out.push_str(&(v as u32).to_string());
                    }
                }
                b'x' => {
                    let v = next_arg(&mut arg_idx);
                    if is_long {
                        out.push_str(&format!("{v:x}"));
                    } else {
                        out.push_str(&format!("{:x}", v as u32));
                    }
                }
                b'X' => {
                    let v = next_arg(&mut arg_idx);
                    if is_long {
                        out.push_str(&format!("{v:X}"));
                    } else {
                        out.push_str(&format!("{:X}", v as u32));
                    }
                }
                b'p' => {
                    let v = next_arg(&mut arg_idx);
                    out.push_str(&format!("{v:016X}"));
                }
                b'c' | b'C' => {
                    let v = next_arg(&mut arg_idx) as u32;
                    if let Some(ch) = char::from_u32(v) {
                        out.push(ch);
                    }
                }
                b'f' | b'F' | b'g' | b'G' | b'e' | b'E' => {
                    let v = f64::from_bits(next_arg(&mut arg_idx));
                    out.push_str(&format!("{v}"));
                }
                _ => {
                    out.push('%');
                    out.push(spec as char);
                }
            }
        }
        out
    }

    fn current_guest_tid(&mut self) -> u32 {
        let cur = std::thread::current().id();
        if let Some(&tid) = self.host_tid_map.get(&cur) {
            return tid;
        }
        let tid = self.next_host_tid;
        self.next_host_tid = self.next_host_tid.wrapping_add(1).max(1);
        self.host_tid_map.insert(cur, tid);
        tid
    }

    /// Dispatches a single imported `(dll, symbol)` call from x86-64 guest code.
    pub fn dispatch(&mut self, dll: &str, symbol: &str, args: HleCallArgs) -> HleOutcome {
        self.call_count += 1;
        self.path_note.clear();
        match symbol {
            // --- Process / thread / module ---
            "ExitProcess" | "TerminateProcess" => {
                let code = args.rcx as u32;
                self.exit_code = Some(code);
                tracing::info!(dll, symbol, code, calls = self.call_count, "guest requested exit");
                HleOutcome::ExitProcess(code)
            }
            "ExitThread" => {
                let code = args.rcx as u32;
                self.active_threads = self.active_threads.saturating_sub(1);
                HleOutcome::ExitThread(code)
            }
            "CreateThread" => {
                // CreateThread(lpAttrs, dwStackSize, lpStartAddress, lpParameter, dwCreationFlags, lpThreadId)
                let stack_size = args.rdx;
                let start_va = args.r8;
                let param = args.r9;
                let flags = self.read_stack_arg(args, 0) as u32;
                let tid_out_va = self.read_stack_arg(args, 1);
                if start_va == 0 {
                    return HleOutcome::Return(0);
                }
                let handle = self.next_thread_handle;
                self.next_thread_handle += 1;
                let tid = self.next_tid;
                self.next_tid += 1;
                let suspended = (flags & CREATE_SUSPENDED) != 0;
                if tid_out_va != 0 {
                    let _ = self.vm.write_u32(tid_out_va, tid);
                }
                self.active_threads += 1;
                self.pending_threads.push_back(PendingThread {
                    handle,
                    tid,
                    start_va,
                    param,
                    stack_size,
                    suspended,
                });
                HleOutcome::Return(handle)
            }
            "ResumeThread" => {
                let handle = args.rcx;
                self.resumed_threads.insert(handle);
                HleOutcome::Return(1)
            }
            "SetThreadPriority"
            | "SetThreadAffinityMask"
            | "SetThreadDescription"
            | "SetProcessPriorityBoost"
            | "GetProcessPriorityBoost"
            | "SetThreadPriorityBoost"
            | "SetProcessAffinityMask"
            | "GetProcessAffinityMask"
            | "SetPriorityClass"
            | "SetThreadIdealProcessor"
            | "SetThreadGroupAffinity"
            | "SetThreadExecutionState" => HleOutcome::Return(1),
            "GetCurrentProcess" => HleOutcome::Return(u64::MAX),
            "GetCurrentProcessId" => HleOutcome::Return(0x1000),
            "GetCurrentThread" => HleOutcome::Return(u64::MAX - 1),
            "GetCurrentThreadId" => HleOutcome::Return(u64::from(self.current_guest_tid())),
            "GetModuleHandleA" | "GetModuleHandleW" => {
                if args.rcx == 0 {
                    return HleOutcome::Return(self.image_base);
                }
                let name = if symbol.ends_with('W') {
                    self.vm.read_utf16_z(args.rcx, 260).unwrap_or_default()
                } else {
                    self.read_cstr(args.rcx, 260)
                };
                if let Some((&h, _)) = self
                    .modules
                    .iter()
                    .find(|(_, v)| v.eq_ignore_ascii_case(&name))
                {
                    return HleOutcome::Return(h);
                }
                let handle = self.next_module_handle;
                self.next_module_handle += 0x10000;
                self.modules.insert(handle, name);
                HleOutcome::Return(handle)
            }
            "LoadLibraryA" | "LoadLibraryW" | "LoadLibraryExA" | "LoadLibraryExW" => {
                let name = if symbol.ends_with('W') {
                    self.vm.read_utf16_z(args.rcx, 260).unwrap_or_default()
                } else {
                    self.read_cstr(args.rcx, 260)
                };
                let handle = self.next_module_handle;
                self.next_module_handle += 0x10000;
                self.modules.insert(handle, name);
                HleOutcome::Return(handle)
            }
            "FreeLibrary" => {
                self.modules.remove(&args.rcx);
                HleOutcome::Return(1)
            }
            "GetProcAddress" => {
                // Return non-null sentinel only when name is non-null; dynamic
                // trampolines are resolved in `guest.rs` when needed.
                let _ = self.read_cstr(args.rdx, 128);
                HleOutcome::Return(0)
            }
            "GetCommandLineW" => {
                if self.cmdline_w_va == 0 {
                    let utf16: Vec<u8> = "D:\\game.exe\0"
                        .encode_utf16()
                        .flat_map(u16::to_le_bytes)
                        .collect();
                    self.cmdline_w_va = self.alloc_guest_bytes(&utf16);
                }
                let text = self
                    .vm
                    .read_utf16_z(self.cmdline_w_va, 512)
                    .unwrap_or_default();
                self.note_string(symbol, self.cmdline_w_va, &text, "");
                HleOutcome::Return(self.cmdline_w_va)
            }
            "GetCommandLineA" => {
                if self.cmdline_a_va == 0 {
                    self.cmdline_a_va = self.alloc_guest_bytes(b"D:\\game.exe\0");
                }
                let text = self.read_cstr(self.cmdline_a_va, 512);
                self.note_string(symbol, self.cmdline_a_va, &text, "");
                HleOutcome::Return(self.cmdline_a_va)
            }
            "GetEnvironmentStringsW" => {
                if self.env_w_va == 0 {
                    let utf16: Vec<u8> = "VIXEMU=1\0\0"
                        .encode_utf16()
                        .flat_map(u16::to_le_bytes)
                        .collect();
                    self.env_w_va = self.alloc_guest_bytes(&utf16);
                }
                HleOutcome::Return(self.env_w_va)
            }
            "FreeEnvironmentStringsW" => HleOutcome::Return(1),
            "GetStartupInfoW" => {
                if args.rcx != 0 {
                    let _ = self.vm.write_u32(args.rcx, 104); // sizeof(STARTUPINFOW)
                }
                HleOutcome::Return(0)
            }
            "GetStdHandle" => HleOutcome::Return(0x10),
            "GetFileType" => HleOutcome::Return(2), // FILE_TYPE_CHAR
            "GetLastError" => HleOutcome::Return(u64::from(self.last_error)),
            "SetLastError" => {
                self.last_error = args.rcx as u32;
                HleOutcome::Return(0)
            }
            "IsDebuggerPresent" => HleOutcome::Return(0),
            "EncodePointer" | "DecodePointer" => HleOutcome::Return(args.rcx),
            "AddVectoredExceptionHandler" => HleOutcome::Return(0x1),
            "SetUnhandledExceptionFilter" | "RtlCaptureContext" | "RtlLookupFunctionEntry" => {
                HleOutcome::Return(0)
            }
            "OutputDebugStringA" => {
                let s = self.read_cstr(args.rcx, 512);
                tracing::info!(debug_str = %s.trim(), "guest OutputDebugStringA");
                HleOutcome::Return(0)
            }
            "OutputDebugStringW" => {
                let s = self.vm.read_utf16_z(args.rcx, 512).unwrap_or_default();
                tracing::info!(debug_str = %s.trim(), "guest OutputDebugStringW");
                HleOutcome::Return(0)
            }
            "IsProcessorFeaturePresent" => {
                let supported = matches!(args.rcx as u32, 6 | 10 | 12 | 13 | 14 | 17 | 23);
                HleOutcome::Return(u64::from(supported))
            }

            // --- Timing ---
            "GetSystemTimeAsFileTime" | "GetSystemTimePreciseAsFileTime" => {
                if args.rcx != 0 {
                    let unix_ns = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map(|d| d.as_nanos() as u64)
                        .unwrap_or(0);
                    let filetime = (unix_ns / 100).saturating_add(116_444_736_000_000_000);
                    let _ = self.vm.write_u64(args.rcx, filetime);
                }
                HleOutcome::Return(0)
            }
            "_register_onexit_function"
            | "_initialize_onexit_table"
            | "_crt_atexit"
            | "_crt_at_quick_exit"
            | "atexit"
            | "_configure_narrow_argv"
            | "_configure_wide_argv"
            | "_initialize_narrow_environment"
            | "_initialize_wide_environment"
            | "_set_app_type"
            | "_set_fmode"
            | "_set_new_mode"
            | "_controlfp_s"
            | "__setusermatherr"
            | "_lock_locales"
            | "_unlock_locales"
            | "_configthreadlocale" => HleOutcome::Return(0),
            "memset" => {
                let dst = args.rcx;
                let val = (args.rdx & 0xFF) as u8;
                let count = (args.r8 as usize).min(64 * 1024 * 1024);
                self.note_copy(symbol, dst, dst, count as u64);
                if dst != 0 && count > 0 {
                    let buf = vec![val; count];
                    let _ = self.vm.write_bytes(dst, &buf);
                }
                HleOutcome::Return(dst)
            }
            "memcpy" | "memmove" => {
                let dst = args.rcx;
                let src = args.rdx;
                let count = (args.r8 as usize).min(64 * 1024 * 1024);
                self.note_copy(symbol, dst, src, count as u64);
                if dst != 0 && src != 0 && count > 0 {
                    let mut buf = vec![0u8; count];
                    if self.vm.read_bytes(src, &mut buf).is_ok() {
                        let _ = self.vm.write_bytes(dst, &buf);
                    }
                }
                HleOutcome::Return(dst)
            }
            "memcmp" => {
                let a = args.rcx;
                let b = args.rdx;
                let count = (args.r8 as usize).min(1024 * 1024);
                if a != 0 && b != 0 && count > 0 {
                    let mut ba = vec![0u8; count];
                    let mut bb = vec![0u8; count];
                    if self.vm.read_bytes(a, &mut ba).is_ok() && self.vm.read_bytes(b, &mut bb).is_ok() {
                        let res = match ba.cmp(&bb) {
                            std::cmp::Ordering::Less => (-1i64) as u64,
                            std::cmp::Ordering::Equal => 0,
                            std::cmp::Ordering::Greater => 1,
                        };
                        return HleOutcome::Return(res);
                    }
                }
                HleOutcome::Return(0)
            }
            "strlen" => {
                let s = self.read_cbytes(args.rcx, 65536);
                HleOutcome::Return(s.len() as u64)
            }
            "wcslen" => {
                let s = self.read_wunits(args.rcx, 65536);
                HleOutcome::Return(s.len() as u64)
            }
            "strcmp" => {
                let a = self.read_cbytes(args.rcx, 4096);
                let b = self.read_cbytes(args.rdx, 4096);
                let ord = match a.cmp(&b) {
                    std::cmp::Ordering::Less => (-1i64) as u64,
                    std::cmp::Ordering::Equal => 0,
                    std::cmp::Ordering::Greater => 1,
                };
                HleOutcome::Return(ord)
            }
            "strncmp" => {
                let n = (args.r8 as usize).min(4096);
                let a = self.read_cbytes(args.rcx, n);
                let b = self.read_cbytes(args.rdx, n);
                let ord = match a.cmp(&b) {
                    std::cmp::Ordering::Less => (-1i64) as u64,
                    std::cmp::Ordering::Equal => 0,
                    std::cmp::Ordering::Greater => 1,
                };
                HleOutcome::Return(ord)
            }
            "_stricmp" => {
                let a: Vec<u8> = self
                    .read_cbytes(args.rcx, 4096)
                    .into_iter()
                    .map(|c| c.to_ascii_lowercase())
                    .collect();
                let b: Vec<u8> = self
                    .read_cbytes(args.rdx, 4096)
                    .into_iter()
                    .map(|c| c.to_ascii_lowercase())
                    .collect();
                let ord = match a.cmp(&b) {
                    std::cmp::Ordering::Less => (-1i64) as u64,
                    std::cmp::Ordering::Equal => 0,
                    std::cmp::Ordering::Greater => 1,
                };
                HleOutcome::Return(ord)
            }
            "_strnicmp" => {
                let n = (args.r8 as usize).min(4096);
                let a: Vec<u8> = self
                    .read_cbytes(args.rcx, n)
                    .into_iter()
                    .map(|c| c.to_ascii_lowercase())
                    .collect();
                let b: Vec<u8> = self
                    .read_cbytes(args.rdx, n)
                    .into_iter()
                    .map(|c| c.to_ascii_lowercase())
                    .collect();
                // If the title's Scarlett G: device singleton (0x1478f5e80) has a NULL
                // vtable, bind it to the adjacent initialized Win32 fiDeviceLocal header
                // at 0x1478f5eb0 so both G:/ and packroot:/ dispatch through CreateFileW.
                let g_dev = self.image_base.wrapping_add(0x78f5e80);
                let g_hdr = self.image_base.wrapping_add(0x78f5eb0);
                if n == 2
                    && a.as_slice() == b"g:"
                    && b.as_slice() == b"g:"
                    && self.vm.read_u64(g_dev).unwrap_or(1) == 0
                {
                    let mut hdr = [0u8; 16];
                    if self.vm.read_bytes(g_hdr, &mut hdr).is_ok()
                        && u64::from_le_bytes(hdr[0..8].try_into().unwrap_or([0; 8])) != 0
                    {
                        let _ = self.vm.write_bytes(g_dev, &hdr);
                    }
                }
                let ord = match a.cmp(&b) {
                    std::cmp::Ordering::Less => (-1i64) as u64,
                    std::cmp::Ordering::Equal => 0,
                    std::cmp::Ordering::Greater => 1,
                };
                HleOutcome::Return(ord)
            }
            "_time64" => {
                let ts = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(1_796_126_906);
                if args.rcx != 0 {
                    let _ = self.vm.write_u64(args.rcx, ts);
                }
                HleOutcome::Return(ts)
            }
            "_time32" => {
                let ts = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_secs() as u32)
                    .unwrap_or(1_796_126_906);
                if args.rcx != 0 {
                    let _ = self.vm.write_u32(args.rcx, ts);
                }
                HleOutcome::Return(u64::from(ts))
            }
            "?_Random_device@std@@YAIXZ" => {
                let r = (self.call_count.wrapping_mul(2_654_435_761) ^ 0x5A17_9E37) & 0xFFFF_FFFF;
                HleOutcome::Return(r.max(1))
            }
            "_register_thread_local_exe_atexit_callback"
            | "_set_invalid_parameter_handler"
            | "_set_purecall_handler" => HleOutcome::Return(0),
            "wcsrchr" => {
                if args.rcx == 0 {
                    return HleOutcome::Return(0);
                }
                let target = args.rdx as u16;
                let mut found = 0u64;
                for i in 0..4096u64 {
                    let addr = args.rcx + i * 2;
                    let mut b = [0u8; 2];
                    if self.vm.read_bytes(addr, &mut b).is_err() {
                        break;
                    }
                    let ch = u16::from_le_bytes(b);
                    if ch == target {
                        found = addr;
                    }
                    if ch == 0 {
                        break;
                    }
                }
                HleOutcome::Return(found)
            }
            "wcschr" => {
                if args.rcx == 0 {
                    return HleOutcome::Return(0);
                }
                let target = args.rdx as u16;
                for i in 0..4096u64 {
                    let addr = args.rcx + i * 2;
                    let mut b = [0u8; 2];
                    if self.vm.read_bytes(addr, &mut b).is_err() {
                        break;
                    }
                    let ch = u16::from_le_bytes(b);
                    if ch == target {
                        return HleOutcome::Return(addr);
                    }
                    if ch == 0 {
                        break;
                    }
                }
                HleOutcome::Return(0)
            }
            "strstr" => {
                if args.rcx == 0 || args.rdx == 0 {
                    return HleOutcome::Return(0);
                }
                let needle = self.read_cstr(args.rdx, 512);
                if needle.is_empty() {
                    return HleOutcome::Return(args.rcx);
                }
                let haystack = self.read_cstr(args.rcx, 16384);
                match haystack.find(&needle) {
                    Some(index) => HleOutcome::Return(args.rcx + index as u64),
                    None => HleOutcome::Return(0),
                }
            }
            "isspace" => {
                let c = args.rcx as u8;
                let is_space = matches!(c, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c);
                HleOutcome::Return(u64::from(is_space))
            }
            "strrchr" => {
                if args.rcx == 0 {
                    return HleOutcome::Return(0);
                }
                let target = args.rdx as u8;
                let mut found = 0u64;
                for i in 0..4096u64 {
                    let addr = args.rcx + i;
                    let mut b = [0u8; 1];
                    if self.vm.read_bytes(addr, &mut b).is_err() {
                        break;
                    }
                    if b[0] == target {
                        found = addr;
                    }
                    if b[0] == 0 {
                        break;
                    }
                }
                HleOutcome::Return(found)
            }
            "strchr" => {
                if args.rcx == 0 {
                    return HleOutcome::Return(0);
                }
                let target = args.rdx as u8;
                for i in 0..4096u64 {
                    let addr = args.rcx + i;
                    let mut b = [0u8; 1];
                    if self.vm.read_bytes(addr, &mut b).is_err() {
                        break;
                    }
                    if b[0] == target {
                        return HleOutcome::Return(addr);
                    }
                    if b[0] == 0 {
                        break;
                    }
                }
                HleOutcome::Return(0)
            }
            "RegisterAppStateChangeNotification"
            | "RegisterAppConstrainedChangeNotification" => {
                if args.r8 != 0 {
                    let _ = self.vm.write_u64(args.r8, 0x7000_0001);
                }
                HleOutcome::Return(0)
            }
            "WSAStartup" => {
                if args.rdx != 0 {
                    let _ = self.vm.write_u32(args.rdx, 0x0202_0202);
                }
                HleOutcome::Return(0)
            }
            "#115" if dll.eq_ignore_ascii_case("WS2_32.dll") => {
                if args.rdx != 0 {
                    let _ = self.vm.write_u32(args.rdx, 0x0202_0202);
                }
                HleOutcome::Return(0)
            }
            "UuidCreate" | "UuidCreateSequential" => {
                if args.rcx != 0 {
                    let mut uuid = [0u8; 16];
                    let seed = self.call_count.wrapping_mul(0x9E37_79B9_7F4A_7C15);
                    uuid[0..8].copy_from_slice(&seed.to_le_bytes());
                    uuid[8..16].copy_from_slice(&(seed ^ 0xA5A5_5A5A_1234_5678).to_le_bytes());
                    uuid[6] = (uuid[6] & 0x0F) | 0x40; // version 4
                    uuid[8] = (uuid[8] & 0x3F) | 0x80; // RFC 4122 variant
                    let _ = self.vm.write_bytes(args.rcx, &uuid);
                }
                HleOutcome::Return(0)
            }
            "wcscpy_s" => {
                let cap = args.rdx as usize;
                self.note_copy(symbol, args.rcx, args.r8, (cap as u64) * 2);
                if args.rcx != 0 && args.r8 != 0 && cap > 0 {
                    let units = self.read_wunits(args.r8, cap.saturating_sub(1));
                    let mut bytes = Vec::with_capacity((units.len() + 1) * 2);
                    for u in units {
                        bytes.extend_from_slice(&u.to_le_bytes());
                    }
                    bytes.extend_from_slice(&0u16.to_le_bytes());
                    let _ = self.vm.write_bytes(args.rcx, &bytes);
                }
                HleOutcome::Return(0)
            }
            "wcscat_s" => {
                let cap = args.rdx as usize;
                self.note_copy(symbol, args.rcx, args.r8, (cap as u64) * 2);
                if args.rcx != 0 && args.r8 != 0 && cap > 0 {
                    let mut dst = self.read_wunits(args.rcx, cap);
                    let src_u = self.read_wunits(args.r8, cap);
                    dst.extend_from_slice(&src_u);
                    dst.truncate(cap.saturating_sub(1));
                    let mut bytes = Vec::with_capacity((dst.len() + 1) * 2);
                    for u in dst {
                        bytes.extend_from_slice(&u.to_le_bytes());
                    }
                    bytes.extend_from_slice(&0u16.to_le_bytes());
                    let _ = self.vm.write_bytes(args.rcx, &bytes);
                }
                HleOutcome::Return(0)
            }
            "wcscmp" => {
                let a = self.read_wunits(args.rcx, 65536);
                let b = self.read_wunits(args.rdx, 65536);
                let ord = match a.cmp(&b) {
                    std::cmp::Ordering::Less => (-1i64) as u64,
                    std::cmp::Ordering::Equal => 0,
                    std::cmp::Ordering::Greater => 1,
                };
                HleOutcome::Return(ord)
            }
            "wcsncmp" => {
                let n = (args.r8 as usize).min(65536);
                let a = self.read_wunits(args.rcx, n);
                let b = self.read_wunits(args.rdx, n);
                let ord = match a.cmp(&b) {
                    std::cmp::Ordering::Less => (-1i64) as u64,
                    std::cmp::Ordering::Equal => 0,
                    std::cmp::Ordering::Greater => 1,
                };
                HleOutcome::Return(ord)
            }
            "_wcsicmp" => {
                let a: Vec<u16> = self
                    .read_wunits(args.rcx, 65536)
                    .into_iter()
                    .map(|u| if (b'A' as u16..=b'Z' as u16).contains(&u) { u + 32 } else { u })
                    .collect();
                let b: Vec<u16> = self
                    .read_wunits(args.rdx, 65536)
                    .into_iter()
                    .map(|u| if (b'A' as u16..=b'Z' as u16).contains(&u) { u + 32 } else { u })
                    .collect();
                let ord = match a.cmp(&b) {
                    std::cmp::Ordering::Less => (-1i64) as u64,
                    std::cmp::Ordering::Equal => 0,
                    std::cmp::Ordering::Greater => 1,
                };
                HleOutcome::Return(ord)
            }
            "_wcsnicmp" => {
                let n = (args.r8 as usize).min(65536);
                let a: Vec<u16> = self
                    .read_wunits(args.rcx, n)
                    .into_iter()
                    .map(|u| if (b'A' as u16..=b'Z' as u16).contains(&u) { u + 32 } else { u })
                    .collect();
                let b: Vec<u16> = self
                    .read_wunits(args.rdx, n)
                    .into_iter()
                    .map(|u| if (b'A' as u16..=b'Z' as u16).contains(&u) { u + 32 } else { u })
                    .collect();
                let ord = match a.cmp(&b) {
                    std::cmp::Ordering::Less => (-1i64) as u64,
                    std::cmp::Ordering::Equal => 0,
                    std::cmp::Ordering::Greater => 1,
                };
                HleOutcome::Return(ord)
            }
            "atoi" | "atol" | "_atoi64" => {
                let s = self.read_cstr(args.rcx, 64);
                let trimmed = s.trim_start();
                let mut end = 0usize;
                for (i, ch) in trimmed.char_indices() {
                    if (i == 0 && (ch == '+' || ch == '-')) || ch.is_ascii_digit() {
                        end = i + ch.len_utf8();
                    } else {
                        break;
                    }
                }
                let val = trimmed[..end].parse::<i64>().unwrap_or(0);
                if symbol == "_atoi64" {
                    HleOutcome::Return(val as u64)
                } else {
                    HleOutcome::Return((val as i32 as i64) as u64)
                }
            }
            "strtol" | "strtoul" => {
                let s = self.read_cstr(args.rcx, 128);
                let base_arg = args.r8 as i32;
                let leading_ws = s.len() - s.trim_start().len();
                let rest = &s[leading_ws..];
                let (neg, rest_after_sign, sign_len) = if let Some(r) = rest.strip_prefix('-') {
                    (true, r, 1usize)
                } else if let Some(r) = rest.strip_prefix('+') {
                    (false, r, 1usize)
                } else {
                    (false, rest, 0usize)
                };
                let (radix, digits_str, prefix_len) = if base_arg == 0 {
                    if let Some(r) = rest_after_sign.strip_prefix("0x").or_else(|| rest_after_sign.strip_prefix("0X")) {
                        (16u32, r, 2usize)
                    } else if rest_after_sign.starts_with('0') && rest_after_sign.len() > 1 {
                        (8u32, rest_after_sign, 0usize)
                    } else {
                        (10u32, rest_after_sign, 0usize)
                    }
                } else if base_arg == 16 {
                    if let Some(r) = rest_after_sign.strip_prefix("0x").or_else(|| rest_after_sign.strip_prefix("0X")) {
                        (16u32, r, 2usize)
                    } else {
                        (16u32, rest_after_sign, 0usize)
                    }
                } else {
                    ((base_arg.clamp(2, 36)) as u32, rest_after_sign, 0usize)
                };
                let mut consumed = 0usize;
                let mut acc: u64 = 0;
                for (i, ch) in digits_str.char_indices() {
                    if let Some(d) = ch.to_digit(radix) {
                        acc = acc.saturating_mul(u64::from(radix)).saturating_add(u64::from(d));
                        consumed = i + ch.len_utf8();
                    } else {
                        break;
                    }
                }
                if args.rdx != 0 {
                    let end_va = if consumed == 0 {
                        args.rcx
                    } else {
                        args.rcx.wrapping_add((leading_ws + sign_len + prefix_len + consumed) as u64)
                    };
                    let _ = self.vm.write_u64(args.rdx, end_va);
                }
                let res = if neg { acc.wrapping_neg() } else { acc };
                HleOutcome::Return(u64::from(res as u32))
            }
            "srand" => {
                self.rand_state = args.rcx as u32;
                HleOutcome::Return(0)
            }
            "rand" => {
                self.rand_state = self.rand_state.wrapping_mul(214_013).wrapping_add(2_531_011);
                HleOutcome::Return(u64::from((self.rand_state >> 16) & 0x7FFF))
            }
            "strcpy" => {
                if args.rcx != 0 && args.rdx != 0 {
                    let mut out = self.read_cbytes(args.rdx, 65536);
                    out.push(0);
                    let _ = self.vm.write_bytes(args.rcx, &out);
                }
                HleOutcome::Return(args.rcx)
            }
            "strncpy" => {
                let count = (args.r8 as usize).min(65536);
                if args.rcx != 0 && args.rdx != 0 && count > 0 {
                    let src_b = self.read_cbytes(args.rdx, count);
                    let mut out = vec![0u8; count];
                    let n = src_b.len().min(count);
                    out[..n].copy_from_slice(&src_b[..n]);
                    let _ = self.vm.write_bytes(args.rcx, &out);
                }
                HleOutcome::Return(args.rcx)
            }
            "strcat" => {
                if args.rcx != 0 && args.rdx != 0 {
                    let mut out = self.read_cbytes(args.rcx, 65536);
                    let src_b = self.read_cbytes(args.rdx, 65536);
                    out.extend_from_slice(&src_b);
                    out.push(0);
                    let _ = self.vm.write_bytes(args.rcx, &out);
                }
                HleOutcome::Return(args.rcx)
            }
            "wcscpy" => {
                if args.rcx != 0 && args.rdx != 0 {
                    let units = self.read_wunits(args.rdx, 65536);
                    let mut bytes = Vec::with_capacity((units.len() + 1) * 2);
                    for u in units {
                        bytes.extend_from_slice(&u.to_le_bytes());
                    }
                    bytes.extend_from_slice(&0u16.to_le_bytes());
                    let _ = self.vm.write_bytes(args.rcx, &bytes);
                }
                HleOutcome::Return(args.rcx)
            }
            "wcscat" => {
                if args.rcx != 0 && args.rdx != 0 {
                    let mut units = self.read_wunits(args.rcx, 65536);
                    let src_u = self.read_wunits(args.rdx, 65536);
                    units.extend_from_slice(&src_u);
                    let mut bytes = Vec::with_capacity((units.len() + 1) * 2);
                    for u in units {
                        bytes.extend_from_slice(&u.to_le_bytes());
                    }
                    bytes.extend_from_slice(&0u16.to_le_bytes());
                    let _ = self.vm.write_bytes(args.rcx, &bytes);
                }
                HleOutcome::Return(args.rcx)
            }
            "strcpy_s" => {
                let cap = args.rdx as usize;
                self.note_copy(symbol, args.rcx, args.r8, cap as u64);
                if args.rcx != 0 && args.r8 != 0 && cap > 0 {
                    let mut out = self.read_cbytes(args.r8, cap.saturating_sub(1));
                    out.truncate(cap.saturating_sub(1));
                    out.push(0);
                    let _ = self.vm.write_bytes(args.rcx, &out);
                }
                HleOutcome::Return(0)
            }
            "strcat_s" => {
                let cap = args.rdx as usize;
                self.note_copy(symbol, args.rcx, args.r8, cap as u64);
                if args.rcx != 0 && args.r8 != 0 && cap > 0 {
                    let mut out = self.read_cbytes(args.rcx, cap);
                    let src_b = self.read_cbytes(args.r8, cap);
                    out.extend_from_slice(&src_b);
                    out.truncate(cap.saturating_sub(1));
                    out.push(0);
                    let _ = self.vm.write_bytes(args.rcx, &out);
                }
                HleOutcome::Return(0)
            }
            "strcspn" => {
                let s = self.read_cbytes(args.rcx, 65536);
                let reject = self.read_cbytes(args.rdx, 256);
                let pos = s
                    .iter()
                    .position(|b| reject.contains(b))
                    .unwrap_or(s.len());
                HleOutcome::Return(pos as u64)
            }
            "strspn" => {
                let s = self.read_cbytes(args.rcx, 65536);
                let accept = self.read_cbytes(args.rdx, 256);
                let pos = s
                    .iter()
                    .position(|b| !accept.contains(b))
                    .unwrap_or(s.len());
                HleOutcome::Return(pos as u64)
            }
            "wcscspn" => {
                let s = self.read_wunits(args.rcx, 65536);
                let reject = self.read_wunits(args.rdx, 256);
                let pos = s
                    .iter()
                    .position(|u| reject.contains(u))
                    .unwrap_or(s.len());
                HleOutcome::Return(pos as u64)
            }
            "wcsspn" => {
                let s = self.read_wunits(args.rcx, 65536);
                let accept = self.read_wunits(args.rdx, 256);
                let pos = s
                    .iter()
                    .position(|u| !accept.contains(u))
                    .unwrap_or(s.len());
                HleOutcome::Return(pos as u64)
            }
            "strtok_s" => {
                let mut p = if args.rcx != 0 {
                    args.rcx
                } else if args.r8 != 0 {
                    self.vm.read_u64(args.r8).unwrap_or(0)
                } else {
                    0
                };
                if p == 0 {
                    return HleOutcome::Return(0);
                }
                let delim = self.read_cbytes(args.rdx, 256);
                let mut b = [0u8; 1];
                // Skip leading delimiters
                for _ in 0..65536 {
                    if self.vm.read_bytes(p, &mut b).is_err() || b[0] == 0 {
                        if args.r8 != 0 {
                            let _ = self.vm.write_u64(args.r8, 0);
                        }
                        return HleOutcome::Return(0);
                    }
                    if !delim.contains(&b[0]) {
                        break;
                    }
                    p += 1;
                }
                let tok_start = p;
                for _ in 0..65536 {
                    if self.vm.read_bytes(p, &mut b).is_err() || b[0] == 0 {
                        if args.r8 != 0 {
                            let _ = self.vm.write_u64(args.r8, 0);
                        }
                        return HleOutcome::Return(tok_start);
                    }
                    if delim.contains(&b[0]) {
                        let _ = self.vm.write_bytes(p, &[0u8]);
                        if args.r8 != 0 {
                            let _ = self.vm.write_u64(args.r8, p + 1);
                        }
                        return HleOutcome::Return(tok_start);
                    }
                    p += 1;
                }
                HleOutcome::Return(tok_start)
            }
            "MultiByteToWideChar" => {
                let src_va = args.r8;
                let cb_mb = args.r9 as i32;
                let dst_va = self.read_stack_arg(args, 0);
                let cch_wc = self.read_stack_arg(args, 1) as i32;
                if src_va == 0 || cb_mb == 0 {
                    return HleOutcome::Return(0);
                }
                let preview = if cb_mb < 0 {
                    48
                } else {
                    (cb_mb as usize).min(48)
                };
                let mut raw = vec![0u8; preview];
                let raw_ok = preview > 0 && self.vm.read_bytes(src_va, &mut raw).is_ok();
                let flag = if !raw_ok {
                    "?"
                } else if std::str::from_utf8(&raw).is_ok() {
                    "ok"
                } else {
                    "bad"
                };
                let win = self.hex_window(src_va, 32, 96);
                self.path_note = format!(
                    "api=MultiByteToWideChar cp={} cb={} src={:#x} utf8={flag} win={win}",
                    args.rcx, cb_mb, src_va,
                );
                let input_str = if cb_mb < 0 {
                    let mut s = self.read_cstr(src_va, 65536);
                    s.push('\0');
                    s
                } else {
                    let len = (cb_mb as usize).min(65536);
                    let mut buf = vec![0u8; len];
                    if self.vm.read_bytes(src_va, &mut buf).is_err() {
                        return HleOutcome::Return(0);
                    }
                    String::from_utf8_lossy(&buf).into_owned()
                };
                let utf16: Vec<u16> = input_str.encode_utf16().collect();
                self.path_note
                    .push_str(&format!(" out_units={}", utf16.len()));
                if cch_wc <= 0 || dst_va == 0 {
                    return HleOutcome::Return(utf16.len() as u64);
                }
                if (cch_wc as usize) < utf16.len() {
                    self.last_error = 122; // ERROR_INSUFFICIENT_BUFFER
                    return HleOutcome::Return(0);
                }
                let mut out_bytes = Vec::with_capacity(utf16.len() * 2);
                for u in &utf16 {
                    out_bytes.extend_from_slice(&u.to_le_bytes());
                }
                let _ = self.vm.write_bytes(dst_va, &out_bytes);
                self.last_error = 0;
                HleOutcome::Return(utf16.len() as u64)
            }
            "WideCharToMultiByte" => {
                let src_va = args.r8;
                let cch_wc = args.r9 as i32;
                let dst_va = self.read_stack_arg(args, 0);
                let cb_mb = self.read_stack_arg(args, 1) as i32;
                if src_va == 0 || cch_wc == 0 {
                    return HleOutcome::Return(0);
                }
                let hex_units = self.hex_units(src_va, 40);
                let win = self.hex_window(src_va, 32, 96);
                self.path_note = format!(
                    "api=WideCharToMultiByte cp={} cch={} src={:#x} hex={} win={}",
                    args.rcx,
                    cch_wc,
                    src_va,
                    hex_units,
                    win
                );
                let input_str = if cch_wc < 0 {
                    let mut s = self.vm.read_utf16_z(src_va, 65536).unwrap_or_default();
                    s.push('\0');
                    s
                } else {
                    let count = (cch_wc as usize).min(65536);
                    let mut raw = vec![0u8; count * 2];
                    if self.vm.read_bytes(src_va, &mut raw).is_err() {
                        return HleOutcome::Return(0);
                    }
                    let units: Vec<u16> = raw
                        .chunks_exact(2)
                        .map(|c| u16::from_le_bytes([c[0], c[1]]))
                        .collect();
                    String::from_utf16_lossy(&units)
                };
                let bytes = input_str.as_bytes();
                if cb_mb <= 0 || dst_va == 0 {
                    return HleOutcome::Return(bytes.len() as u64);
                }
                if (cb_mb as usize) < bytes.len() {
                    self.last_error = 122; // ERROR_INSUFFICIENT_BUFFER
                    return HleOutcome::Return(0);
                }
                let _ = self.vm.write_bytes(dst_va, bytes);
                self.last_error = 0;
                HleOutcome::Return(bytes.len() as u64)
            }
            "__stdio_common_vsprintf"
            | "__stdio_common_vsprintf_s"
            | "__stdio_common_vsnprintf_s" => {
                let dst = args.rdx;
                let cap = args.r8 as usize;
                let fmt_va = args.r9;
                let arglist = self.read_stack_arg(args, 1);
                let fmt = self.read_cstr(fmt_va, 4096);
                let formatted = self.format_win64_printf(&fmt, arglist, false);
                let bytes = formatted.as_bytes();
                self.note_string(symbol, dst, &formatted, &format!(" fmt={fmt:?} cap={cap}"));
                if dst != 0 && cap > 0 {
                    let n = bytes.len().min(cap.saturating_sub(1));
                    let mut out = Vec::with_capacity(n + 1);
                    out.extend_from_slice(&bytes[..n]);
                    out.push(0);
                    let _ = self.vm.write_bytes(dst, &out);
                }
                HleOutcome::Return(bytes.len() as u64)
            }
            "__stdio_common_vswprintf" | "__stdio_common_vswprintf_s" => {
                let dst = args.rdx;
                let cap = args.r8 as usize;
                let fmt_va = args.r9;
                let arglist = self.read_stack_arg(args, 1);
                let fmt = self.vm.read_utf16_z(fmt_va, 4096).unwrap_or_default();
                let formatted = self.format_win64_printf(&fmt, arglist, true);
                let units: Vec<u16> = formatted.encode_utf16().collect();
                self.note_string(symbol, dst, &formatted, &format!(" fmt={fmt:?} cap={cap}"));
                if dst != 0 && cap > 0 {
                    let n = units.len().min(cap.saturating_sub(1));
                    let mut out = Vec::with_capacity((n + 1) * 2);
                    for &u in &units[..n] {
                        out.extend_from_slice(&u.to_le_bytes());
                    }
                    out.extend_from_slice(&0u16.to_le_bytes());
                    let _ = self.vm.write_bytes(dst, &out);
                }
                HleOutcome::Return(units.len() as u64)
            }
            "GetPackagesByPackageFamily" => HleOutcome::Return(15700), // APPMODEL_ERROR_NO_PACKAGE
            "GetThreadGroupAffinity" => {
                if args.rdx != 0 {
                    let mut ga = [0u8; 16];
                    ga[0..8].copy_from_slice(&0xFFu64.to_le_bytes());
                    let _ = self.vm.write_bytes(args.rdx, &ga);
                }
                HleOutcome::Return(1)
            }
            "_get_narrow_winmain_command_line" => {
                let page = self.ensure_crt_globals();
                let slot = page + 0x070;
                let first = self.vm.read_u64(page + 0x040).unwrap_or(0);
                let text = self.read_cstr(first, 256);
                self.note_string(
                    symbol,
                    slot,
                    &text,
                    &format!(" slot={slot:#x} argv0={first:#x} argc=+0x010"),
                );
                HleOutcome::Return(slot)
            }
            "_get_wide_winmain_command_line" => {
                let page = self.ensure_crt_globals();
                let slot = page + 0x078;
                let first = self.vm.read_u64(page + 0x058).unwrap_or(0);
                let text = self
                    .vm
                    .read_utf16_z(first, 256)
                    .unwrap_or_default();
                self.note_string(
                    symbol,
                    slot,
                    &text,
                    &format!(" slot={slot:#x} argv0={first:#x} argc=+0x010"),
                );
                HleOutcome::Return(slot)
            }
            "GetModuleFileNameW" => {
                let path_str = "D:\\game_scarlett_master.exe";
                let cap = args.r8 as usize;
                self.note_string(symbol, args.rdx, path_str, &format!(" cap={cap}"));
                if args.rdx != 0 && cap > 0 {
                    let units: Vec<u16> = path_str.encode_utf16().take(cap.saturating_sub(1)).collect();
                    let mut bytes = Vec::with_capacity((units.len() + 1) * 2);
                    for u in &units {
                        bytes.extend_from_slice(&u.to_le_bytes());
                    }
                    bytes.extend_from_slice(&0u16.to_le_bytes());
                    let _ = self.vm.write_bytes(args.rdx, &bytes);
                    return HleOutcome::Return(units.len() as u64);
                }
                HleOutcome::Return(0)
            }
            "GetModuleFileNameA" => {
                let path_bytes = b"D:\\game_scarlett_master.exe";
                let cap = args.r8 as usize;
                self.note_string(
                    symbol,
                    args.rdx,
                    "D:\\game_scarlett_master.exe",
                    &format!(" cap={cap}"),
                );
                if args.rdx != 0 && cap > 0 {
                    let n = path_bytes.len().min(cap.saturating_sub(1));
                    let mut out = Vec::with_capacity(n + 1);
                    out.extend_from_slice(&path_bytes[..n]);
                    out.push(0);
                    let _ = self.vm.write_bytes(args.rdx, &out);
                    return HleOutcome::Return(n as u64);
                }
                HleOutcome::Return(0)
            }
            "RegOpenKeyA"
            | "RegOpenKeyW"
            | "RegOpenKeyExA"
            | "RegOpenKeyExW"
            | "RegQueryValueExA"
            | "RegQueryValueExW"
            | "RegGetValueA"
            | "RegGetValueW" => HleOutcome::Return(2), // ERROR_FILE_NOT_FOUND
            "RegCloseKey" => HleOutcome::Return(0),
            "InitializeSListHead" => {
                if args.rcx != 0 {
                    let _ = self.vm.write_u64(args.rcx, 0);
                    let _ = self.vm.write_u64(args.rcx + 8, 0);
                }
                HleOutcome::Return(0)
            }
            "__p__commode" => HleOutcome::Return(self.ensure_crt_globals()),
            "__p__fmode" => HleOutcome::Return(self.ensure_crt_globals() + 0x008),
            "__p___argc" => HleOutcome::Return(self.ensure_crt_globals() + 0x010),
            "__p___argv" => {
                let page = self.ensure_crt_globals();
                let slot = page + 0x018;
                let argv = self.vm.read_u64(page + 0x040).unwrap_or(0);
                let text = self.read_cstr(argv, 256);
                self.note_string(
                    symbol,
                    slot,
                    &text,
                    &format!(" slot={slot:#x} argv0={argv:#x}"),
                );
                HleOutcome::Return(slot)
            }
            "__p___wargv" => {
                let page = self.ensure_crt_globals();
                let slot = page + 0x020;
                let argv = self.vm.read_u64(page + 0x058).unwrap_or(0);
                let text = self.vm.read_utf16_z(argv, 256).unwrap_or_default();
                self.note_string(
                    symbol,
                    slot,
                    &text,
                    &format!(" slot={slot:#x} argv0={argv:#x}"),
                );
                HleOutcome::Return(slot)
            }
            "__p__environ" => HleOutcome::Return(self.ensure_crt_globals() + 0x028),
            "__p__wenviron" => HleOutcome::Return(self.ensure_crt_globals() + 0x030),
            "_get_initial_narrow_environment" => {
                HleOutcome::Return(self.ensure_crt_globals() + 0x070)
            }
            "_get_initial_wide_environment" => {
                HleOutcome::Return(self.ensure_crt_globals() + 0x078)
            }
            "__acrt_iob_func" => {
                let idx = (args.rcx as u64).min(7);
                HleOutcome::Return(self.ensure_crt_globals() + 0x200 + idx * 64)
            }
            "QueryPerformanceCounter" => {
                let ticks = (self.start_time.elapsed().as_nanos() / 100) as u64;
                if args.rcx != 0 {
                    let _ = self.vm.write_u64(args.rcx, ticks);
                }
                HleOutcome::Return(1)
            }
            "QueryPerformanceFrequency" => {
                if args.rcx != 0 {
                    let _ = self.vm.write_u64(args.rcx, 10_000_000);
                }
                HleOutcome::Return(1)
            }
            "GetTickCount64" | "GetTickCount" => {
                HleOutcome::Return(self.start_time.elapsed().as_millis() as u64)
            }

            // --- Virtual memory, heap & XMem ---
            "VirtualAlloc" | "XMemVirtualAlloc" => {
                let preferred = if args.rcx == 0 { None } else { Some(args.rcx) };
                let size = args.rdx.max(PAGE_SIZE);
                let alloc_type = args.r8 as u32;
                let prot = Protect::from_win32(args.r9 as u32);
                let base = if alloc_type & MEM_RESERVE != 0 || preferred.is_none() {
                    match self.vm.reserve(preferred, size, prot) {
                        Ok(b) => b,
                        Err(_) => return HleOutcome::Return(0),
                    }
                } else {
                    args.rcx
                };
                if alloc_type & MEM_COMMIT != 0 && self.vm.commit(base, size, prot).is_err() {
                    return HleOutcome::Return(0);
                }
                HleOutcome::Return(base)
            }
            "VirtualFree" | "XMemVirtualFree" => {
                let base = args.rcx;
                let free_type = args.r8 as u32;
                let ok = if free_type & MEM_RELEASE != 0 {
                    self.vm.release(base).is_ok()
                } else if free_type & MEM_DECOMMIT != 0 {
                    self.vm.decommit(base).is_ok()
                } else {
                    false
                };
                HleOutcome::Return(u64::from(ok))
            }
            "VirtualProtect" => {
                let addr = args.rcx;
                let new_prot = Protect::from_win32(args.r8 as u32);
                match self.vm.protect(addr, new_prot) {
                    Ok(prev) => {
                        if args.r9 != 0 {
                            let _ = self.vm.write_u32(args.r9, prev.to_win32());
                        }
                        HleOutcome::Return(1)
                    }
                    Err(_) => HleOutcome::Return(0),
                }
            }
            "GetProcessHeap" => HleOutcome::Return(PROCESS_HEAP_HANDLE),
            "XMemAllocatePhysicalPages" => {
                // `rcx` is the page-pool flag word, `rdx` an in/out page count
                // and `r8` the allocation attributes. The console's physical
                // pages have no host counterpart, so the backing is an ordinary
                // guest allocation of the same size; the count is left as the
                // caller set it, which is the value it verifies afterwards.
                let pages = self.vm.read_u64(args.rdx).unwrap_or(0).max(1);
                let bytes = pages.saturating_mul(XMEM_PAGE_SIZE);
                let Ok(base) = self.vm.reserve(None, bytes, Protect::ReadWrite) else {
                    return HleOutcome::Return(0);
                };
                if self.vm.commit(base, bytes, Protect::ReadWrite).is_err() {
                    let _ = self.vm.release(base);
                    return HleOutcome::Return(0);
                }
                self.heap_allocs.insert(base, bytes);
                self.path_note = format!(
                    "api=XMemAllocatePhysicalPages flags={:#x} pages={pages} base={base:#x}",
                    args.rcx
                );
                HleOutcome::Return(1)
            }
            "XMemFreePhysicalPages" => {
                let base = args.rcx;
                if self.heap_allocs.remove(&base).is_some() {
                    let _ = self.vm.release(base);
                } else {
                    self.path_note = format!("api=XMemFreePhysicalPages base={base:#x} <unknown>");
                }
                HleOutcome::Return(1)
            }
            "HeapAlloc" | "XMemAlloc" | "XMemAllocDefault" => {
                let (flags, bytes) = if symbol == "HeapAlloc" {
                    (args.rdx as u32, args.r8.max(16))
                } else {
                    (HEAP_ZERO_MEMORY, args.rcx.max(16))
                };
                let Ok(base) = self.vm.reserve(None, bytes, Protect::ReadWrite) else {
                    return HleOutcome::Return(0);
                };
                if self.vm.commit(base, bytes, Protect::ReadWrite).is_err() {
                    let _ = self.vm.release(base);
                    return HleOutcome::Return(0);
                }
                if flags & HEAP_ZERO_MEMORY != 0 {
                    let zeros = vec![0u8; (bytes as usize).min(65_536)];
                    let _ = self.vm.write_bytes(base, &zeros);
                }
                self.heap_allocs.insert(base, bytes);
                HleOutcome::Return(base)
            }
            "HeapFree" | "XMemFree" | "XMemFreeDefault" => {
                let ptr = if symbol == "HeapFree" { args.r8 } else { args.rcx };
                if self.heap_allocs.remove(&ptr).is_some() {
                    let _ = self.vm.release(ptr);
                }
                HleOutcome::Return(1)
            }
            "malloc" | "_aligned_malloc" => {
                let bytes = args.rcx.max(16);
                let Ok(base) = self.vm.reserve(None, bytes, Protect::ReadWrite) else {
                    return HleOutcome::Return(0);
                };
                if self.vm.commit(base, bytes, Protect::ReadWrite).is_err() {
                    let _ = self.vm.release(base);
                    return HleOutcome::Return(0);
                }
                self.heap_allocs.insert(base, bytes);
                HleOutcome::Return(base)
            }
            "calloc" => {
                let bytes = args.rcx.saturating_mul(args.rdx).max(16);
                let Ok(base) = self.vm.reserve(None, bytes, Protect::ReadWrite) else {
                    return HleOutcome::Return(0);
                };
                if self.vm.commit(base, bytes, Protect::ReadWrite).is_err() {
                    let _ = self.vm.release(base);
                    return HleOutcome::Return(0);
                }
                self.heap_allocs.insert(base, bytes);
                HleOutcome::Return(base)
            }
            "realloc" => {
                let old_ptr = args.rcx;
                let new_bytes = args.rdx.max(16);
                if old_ptr == 0 {
                    let Ok(base) = self.vm.reserve(None, new_bytes, Protect::ReadWrite) else {
                        return HleOutcome::Return(0);
                    };
                    if self.vm.commit(base, new_bytes, Protect::ReadWrite).is_err() {
                        let _ = self.vm.release(base);
                        return HleOutcome::Return(0);
                    }
                    self.heap_allocs.insert(base, new_bytes);
                    return HleOutcome::Return(base);
                }
                let old_bytes = self.heap_allocs.get(&old_ptr).copied().unwrap_or(0);
                let Ok(base) = self.vm.reserve(None, new_bytes, Protect::ReadWrite) else {
                    return HleOutcome::Return(0);
                };
                if self.vm.commit(base, new_bytes, Protect::ReadWrite).is_err() {
                    let _ = self.vm.release(base);
                    return HleOutcome::Return(0);
                }
                let copy_len = (old_bytes.min(new_bytes) as usize).min(64 * 1024 * 1024);
                if copy_len > 0 {
                    let mut tmp = vec![0u8; copy_len];
                    if self.vm.read_bytes(old_ptr, &mut tmp).is_ok() {
                        let _ = self.vm.write_bytes(base, &tmp);
                    }
                }
                if self.heap_allocs.remove(&old_ptr).is_some() {
                    let _ = self.vm.release(old_ptr);
                }
                self.heap_allocs.insert(base, new_bytes);
                HleOutcome::Return(base)
            }
            "free" | "_aligned_free" => {
                if args.rcx != 0 && self.heap_allocs.remove(&args.rcx).is_some() {
                    let _ = self.vm.release(args.rcx);
                }
                HleOutcome::Return(0)
            }
            "_msize" => {
                let sz = self.heap_allocs.get(&args.rcx).copied().unwrap_or(0);
                HleOutcome::Return(sz)
            }
            "GetSystemInfo" | "GetNativeSystemInfo" => {
                if args.rcx != 0 {
                    let _ = self.vm.write_u32(args.rcx + 4, PAGE_SIZE as u32);
                    let _ = self.vm.write_u32(args.rcx + 32, 8);
                    let _ = self.vm.write_u32(args.rcx + 40, 65_536);
                }
                HleOutcome::Return(0)
            }
            "GetLogicalProcessorInformation" => {
                // 8 cores + 1 NUMA node + 1 L3 cache + 1 package = 11 * 32 = 352 bytes.
                const ENTRY_SIZE: usize = 32;
                const TOTAL_ENTRIES: usize = 11;
                const REQUIRED_LEN: u32 = (ENTRY_SIZE * TOTAL_ENTRIES) as u32;
                if args.rdx == 0 {
                    self.last_error = 87; // ERROR_INVALID_PARAMETER
                    return HleOutcome::Return(0);
                }
                let cap = self.vm.read_u32(args.rdx).unwrap_or(0);
                let _ = self.vm.write_u32(args.rdx, REQUIRED_LEN);
                if args.rcx == 0 || cap < REQUIRED_LEN {
                    self.last_error = 122; // ERROR_INSUFFICIENT_BUFFER
                    return HleOutcome::Return(0);
                }
                let mut buf = [0u8; ENTRY_SIZE * TOTAL_ENTRIES];
                // 8 physical cores (RelationProcessorCore = 0)
                for i in 0..8usize {
                    let off = i * ENTRY_SIZE;
                    buf[off..off + 8].copy_from_slice(&(1u64 << i).to_le_bytes());
                    buf[off + 8..off + 12].copy_from_slice(&0u32.to_le_bytes());
                }
                // 1 NUMA node (RelationNumaNode = 1)
                let numa = 8 * ENTRY_SIZE;
                buf[numa..numa + 8].copy_from_slice(&0xFFu64.to_le_bytes());
                buf[numa + 8..numa + 12].copy_from_slice(&1u32.to_le_bytes());
                // 1 L3 unified cache (RelationCache = 2, 8 MiB, 64B line)
                let cache = 9 * ENTRY_SIZE;
                buf[cache..cache + 8].copy_from_slice(&0xFFu64.to_le_bytes());
                buf[cache + 8..cache + 12].copy_from_slice(&2u32.to_le_bytes());
                buf[cache + 16] = 3; // Level 3
                buf[cache + 17] = 16; // Associativity
                buf[cache + 18..cache + 20].copy_from_slice(&64u16.to_le_bytes());
                buf[cache + 20..cache + 24]
                    .copy_from_slice(&(8u32 * 1024 * 1024).to_le_bytes());
                // 1 processor package (RelationProcessorPackage = 3)
                let pkg = 10 * ENTRY_SIZE;
                buf[pkg..pkg + 8].copy_from_slice(&0xFFu64.to_le_bytes());
                buf[pkg + 8..pkg + 12].copy_from_slice(&3u32.to_le_bytes());

                let _ = self.vm.write_bytes(args.rcx, &buf);
                self.last_error = 0;
                HleOutcome::Return(1)
            }
            "GetActiveProcessorCount" | "GetMaximumProcessorCount" => HleOutcome::Return(8),
            "GetActiveProcessorGroupCount" | "GetMaximumProcessorGroupCount" => {
                HleOutcome::Return(1)
            }
            "GetCurrentProcessorNumber" => HleOutcome::Return(0),
            "GetCurrentProcessorNumberEx" => {
                if args.rcx != 0 {
                    let _ = self.vm.write_u32(args.rcx, 0);
                }
                HleOutcome::Return(0)
            }
            "GlobalMemoryStatusEx" => {
                if args.rcx != 0 {
                    let mut buf = [0u8; 64];
                    buf[0..4].copy_from_slice(&64u32.to_le_bytes());
                    buf[4..8].copy_from_slice(&35u32.to_le_bytes());
                    buf[8..16].copy_from_slice(&(10u64 * 1024 * 1024 * 1024).to_le_bytes());
                    buf[16..24].copy_from_slice(&(6u64 * 1024 * 1024 * 1024).to_le_bytes());
                    buf[24..32].copy_from_slice(&(12u64 * 1024 * 1024 * 1024).to_le_bytes());
                    buf[32..40].copy_from_slice(&(8u64 * 1024 * 1024 * 1024).to_le_bytes());
                    buf[40..48].copy_from_slice(&(128u64 * 1024 * 1024 * 1024).to_le_bytes());
                    buf[48..56].copy_from_slice(&(100u64 * 1024 * 1024 * 1024).to_le_bytes());
                    let _ = self.vm.write_bytes(args.rcx, &buf);
                }
                HleOutcome::Return(1)
            }
            "TitleMemoryStatus" => {
                if args.rcx != 0 {
                    let total: u64 = 10 * 1024 * 1024 * 1024;
                    let used = self.vm.committed_bytes().min(total);
                    let avail = total.saturating_sub(used);
                    let mut buf = [0u8; 64];
                    buf[0..4].copy_from_slice(&64u32.to_le_bytes());
                    buf[8..16].copy_from_slice(&total.to_le_bytes());
                    buf[16..24].copy_from_slice(&avail.to_le_bytes());
                    buf[40..48].copy_from_slice(&avail.to_le_bytes());
                    buf[48..56].copy_from_slice(&used.to_le_bytes());
                    buf[56..64].copy_from_slice(&avail.to_le_bytes());
                    let _ = self.vm.write_bytes(args.rcx, &buf);
                }
                HleOutcome::Return(1)
            }

            // --- TLS / FLS (per-thread) ---
            "TlsAlloc" | "FlsAlloc" => {
                let idx = self.tls_slots.len() as u64;
                self.tls_slots.push(true);
                HleOutcome::Return(idx)
            }
            "TlsGetValue" | "FlsGetValue" => {
                let cur = std::thread::current().id();
                let idx = args.rcx as usize;
                let val = if self.tls_slots.get(idx).copied().unwrap_or(false) {
                    self.tls_values.get(&(cur, idx)).copied().unwrap_or(0)
                } else {
                    0
                };
                HleOutcome::Return(val)
            }
            "TlsSetValue" | "FlsSetValue" => {
                let cur = std::thread::current().id();
                let idx = args.rcx as usize;
                if self.tls_slots.get(idx).copied().unwrap_or(false) {
                    self.tls_values.insert((cur, idx), args.rdx);
                    HleOutcome::Return(1)
                } else {
                    HleOutcome::Return(0)
                }
            }
            "TlsFree" | "FlsFree" => {
                let idx = args.rcx as usize;
                if let Some(slot) = self.tls_slots.get_mut(idx) {
                    *slot = false;
                    self.tls_values.retain(|&(_, s), _| s != idx);
                    HleOutcome::Return(1)
                } else {
                    HleOutcome::Return(0)
                }
            }

            // --- Sync: Events, Semaphores, Mutexes, CriticalSections, SRWLock, ConditionVariable ---
            "CreateEventW" | "CreateEventA" => {
                let manual_reset = args.rdx != 0;
                let initial_state = args.r8 != 0;
                let handle = self.events.create(manual_reset, initial_state);
                HleOutcome::Return(handle)
            }
            "CreateEventExW" | "CreateEventExA" => {
                let flags = args.r8 as u32;
                let manual_reset = (flags & 0x1) != 0;
                let initial_state = (flags & 0x2) != 0;
                let handle = self.events.create(manual_reset, initial_state);
                HleOutcome::Return(handle)
            }
            "CreateSemaphoreW"
            | "CreateSemaphoreA"
            | "CreateSemaphoreExW"
            | "CreateSemaphoreExA" => {
                let initial_count = args.rdx as i32;
                let max_count = (args.r8 as i32).max(1);
                let handle = self.events.create_semaphore(initial_count, max_count);
                HleOutcome::Return(handle)
            }
            "ReleaseSemaphore" => {
                let release_count = args.rdx as i32;
                if let Some(prev) = self.events.release_semaphore(args.rcx, release_count) {
                    if args.r8 != 0 {
                        let _ = self.vm.write_u32(args.r8, prev as u32);
                    }
                    HleOutcome::Return(1)
                } else {
                    HleOutcome::Return(0)
                }
            }
            "CreateMutexW" | "CreateMutexA" => {
                let initial_owner = args.rdx != 0;
                let handle = self.events.create_semaphore(if initial_owner { 0 } else { 1 }, 1);
                HleOutcome::Return(handle)
            }
            "CreateMutexExW" | "CreateMutexExA" => {
                let initial_owner = (args.r8 as u32 & 0x1) != 0;
                let handle = self.events.create_semaphore(if initial_owner { 0 } else { 1 }, 1);
                HleOutcome::Return(handle)
            }
            "ReleaseMutex" => {
                let _ = self.events.release_semaphore(args.rcx, 1);
                HleOutcome::Return(1)
            }
            "CreateWaitableTimerW"
            | "CreateWaitableTimerA"
            | "CreateWaitableTimerExW"
            | "CreateWaitableTimerExA" => {
                let handle = self.events.create(true, false);
                HleOutcome::Return(handle)
            }
            "SetWaitableTimer" | "SetWaitableTimerEx" | "CancelWaitableTimer" => {
                HleOutcome::Return(1)
            }
            "SetEvent" => HleOutcome::Return(u64::from(self.events.set(args.rcx))),
            "ResetEvent" => HleOutcome::Return(u64::from(self.events.reset(args.rcx))),
            "WaitForSingleObject" | "WaitForSingleObjectEx" => {
                let ms = args.rdx as u32;
                match self.events.wait(args.rcx, Some(Duration::ZERO)) {
                    WaitResult::Signaled | WaitResult::InvalidHandle => HleOutcome::Return(0),
                    WaitResult::TimedOut => {
                        if ms == 0 {
                            HleOutcome::Return(0x0000_0102)
                        } else {
                            HleOutcome::WaitEvent {
                                handle: args.rcx,
                                timeout_ms: ms.min(50),
                            }
                        }
                    }
                }
            }
            "WaitForMultipleObjects" | "WaitForMultipleObjectsEx" => {
                let count = (args.rcx as usize).min(64);
                let handles_ptr = args.rdx;
                let ms = args.r9 as u32;
                if count == 0 || handles_ptr == 0 {
                    return HleOutcome::Return(0);
                }
                for idx in 0..count {
                    if let Ok(h) = self.vm.read_u64(handles_ptr + (idx as u64) * 8) {
                        if matches!(
                            self.events.wait(h, Some(Duration::ZERO)),
                            WaitResult::Signaled | WaitResult::InvalidHandle
                        ) {
                            return HleOutcome::Return(idx as u64);
                        }
                    }
                }
                if ms == 0 {
                    return HleOutcome::Return(0x0000_0102);
                }
                if let Ok(h0) = self.vm.read_u64(handles_ptr) {
                    return HleOutcome::WaitEvent {
                        handle: h0,
                        timeout_ms: ms.min(50),
                    };
                }
                HleOutcome::Return(0)
            }
            "InitializeCriticalSection"
            | "InitializeCriticalSectionAndSpinCount"
            | "InitializeCriticalSectionEx" => HleOutcome::Return(1),
            "TryEnterCriticalSection" => {
                HleOutcome::Return(u64::from(self.cs_locks.try_enter(args.rcx)))
            }
            "EnterCriticalSection" => {
                if self.cs_locks.try_enter(args.rcx) {
                    HleOutcome::Return(0)
                } else {
                    HleOutcome::EnterLock { addr: args.rcx }
                }
            }
            "LeaveCriticalSection" => {
                self.cs_locks.leave(args.rcx);
                HleOutcome::Return(0)
            }
            "DeleteCriticalSection" => {
                self.cs_locks.delete(args.rcx);
                HleOutcome::Return(0)
            }
            "InitializeSRWLock" => {
                self.srw_locks.remove(&args.rcx);
                self.cs_locks.delete(args.rcx);
                HleOutcome::Return(0)
            }
            "AcquireSRWLockExclusive" | "AcquireSRWLockShared" => {
                self.srw_locks.insert(args.rcx);
                if self.cs_locks.try_enter(args.rcx) {
                    HleOutcome::Return(0)
                } else {
                    HleOutcome::EnterLock { addr: args.rcx }
                }
            }
            "TryAcquireSRWLockExclusive" | "TryAcquireSRWLockShared" => {
                let ok = self.cs_locks.try_enter(args.rcx);
                if ok {
                    self.srw_locks.insert(args.rcx);
                }
                HleOutcome::Return(u64::from(ok))
            }
            "ReleaseSRWLockExclusive" | "ReleaseSRWLockShared" => {
                self.srw_locks.remove(&args.rcx);
                self.cs_locks.leave(args.rcx);
                HleOutcome::Return(0)
            }
            "InitializeConditionVariable" => HleOutcome::Return(0),
            "WakeConditionVariable" => {
                self.cs_locks.wake_cv_one(args.rcx);
                HleOutcome::Return(0)
            }
            "WakeAllConditionVariable" => {
                self.cs_locks.wake_cv_all(args.rcx);
                HleOutcome::Return(0)
            }
            "SleepConditionVariableSRW" | "SleepConditionVariableCS" => {
                HleOutcome::SleepCondVar {
                    cv_addr: args.rcx,
                    lock_addr: args.rdx,
                    timeout_ms: u64::from(args.r8 as u32),
                }
            }
            "InitOnceBeginInitialize" => {
                let already_init = args.rcx != 0 && self.vm.read_u64(args.rcx).unwrap_or(0) != 0;
                if args.r8 != 0 {
                    let _ = self.vm.write_u32(args.r8, u32::from(!already_init));
                }
                HleOutcome::Return(1)
            }
            "InitOnceComplete" => {
                if args.rcx != 0 {
                    let _ = self.vm.write_u64(args.rcx, args.r8 | 1);
                }
                HleOutcome::Return(1)
            }
            "Sleep" | "SleepEx" => {
                let ms = (args.rcx as u64).min(50);
                if ms > 0 {
                    HleOutcome::SleepMs { ms, ret: 0 }
                } else {
                    HleOutcome::Return(0)
                }
            }
            "SwitchToThread" => {
                std::thread::yield_now();
                HleOutcome::Return(1)
            }

            // --- File I/O (zero-copy pread on G:\) ---
            "CreateFileA" => {
                let path_str = self.read_cstr(args.rcx, 512);
                let resolved = self.mount.resolve(&path_str);
                self.note_path(symbol, args.rcx, false, &path_str, &resolved);
                let Ok(host_path) = resolved else {
                    self.last_error = 2; // ERROR_FILE_NOT_FOUND
                    return HleOutcome::Return(INVALID_HANDLE_VALUE);
                };
                match self.files.open(&host_path) {
                    Ok(handle) => {
                        self.last_error = 0;
                        self.file_offsets.insert(handle, 0);
                        HleOutcome::Return(handle)
                    }
                    Err(error) => {
                        self.last_error = 2; // ERROR_FILE_NOT_FOUND
                        self.path_note.push_str(&format!(" open=<{error}>"));
                        HleOutcome::Return(INVALID_HANDLE_VALUE)
                    }
                }
            }
            "CreateFileW" | "CreateFile2" => {
                let Ok(path_str) = self.vm.read_utf16_z(args.rcx, 512) else {
                    self.last_error = 2; // ERROR_FILE_NOT_FOUND
                    self.path_note = format!("api={symbol} va={:#x} <unreadable>", args.rcx);
                    return HleOutcome::Return(INVALID_HANDLE_VALUE);
                };
                let resolved = self.mount.resolve(&path_str);
                self.note_path(symbol, args.rcx, true, &path_str, &resolved);
                let Ok(host_path) = resolved else {
                    self.last_error = 2; // ERROR_FILE_NOT_FOUND
                    return HleOutcome::Return(INVALID_HANDLE_VALUE);
                };
                match self.files.open(&host_path) {
                    Ok(handle) => {
                        self.last_error = 0;
                        self.file_offsets.insert(handle, 0);
                        HleOutcome::Return(handle)
                    }
                    Err(error) => {
                        self.last_error = 2; // ERROR_FILE_NOT_FOUND
                        self.path_note.push_str(&format!(" open=<{error}>"));
                        HleOutcome::Return(INVALID_HANDLE_VALUE)
                    }
                }
            }
            "ReadFile" => {
                let handle = args.rcx;
                let dst_va = args.rdx;
                let to_read = (args.r8 as usize).min(16 * 1024 * 1024);
                let overlapped_va = self.vm.read_u64(args.rsp + 0x28).unwrap_or(0);
                let offset = if overlapped_va != 0 {
                    let lo = self.vm.read_u32(overlapped_va + 0x10).unwrap_or(0) as u64;
                    let hi = self.vm.read_u32(overlapped_va + 0x14).unwrap_or(0) as u64;
                    (hi << 32) | lo
                } else {
                    self.file_offsets.get(&handle).copied().unwrap_or(0)
                };
                let mut tmp = vec![0u8; to_read];
                match self.files.read_at(handle, offset, &mut tmp) {
                    Ok(n) => {
                        if self.vm.write_bytes(dst_va, &tmp[..n]).is_err() {
                            self.last_error = 998; // ERROR_NOACCESS
                            return HleOutcome::Return(0);
                        }
                        if overlapped_va != 0 {
                            let _ = self.vm.write_u64(overlapped_va, 0);
                            let _ = self.vm.write_u64(overlapped_va + 0x08, n as u64);
                        } else {
                            self.file_offsets.insert(handle, offset + n as u64);
                        }
                        if args.r9 != 0 {
                            let _ = self.vm.write_u32(args.r9, n as u32);
                        }
                        self.last_error = 0;
                        self.path_note = format!(
                            "api=ReadFile h={handle:#x} off={offset} req={to_read} got={n} ov={overlapped_va:#x}"
                        );
                        HleOutcome::Return(1)
                    }
                    Err(_) => {
                        self.last_error = 6; // ERROR_INVALID_HANDLE
                        HleOutcome::Return(0)
                    }
                }
            }
            "SetFilePointerEx" => {
                let handle = args.rcx;
                let delta = args.rdx as i64;
                let new_pos_va = args.r8;
                let method = args.r9 as u32;
                let cur = self.file_offsets.get(&handle).copied().unwrap_or(0) as i64;
                let size = self.files.file_size(handle).unwrap_or(0) as i64;
                let next = match method {
                    0 => delta,                // FILE_BEGIN
                    1 => cur.saturating_add(delta),  // FILE_CURRENT
                    2 => size.saturating_add(delta), // FILE_END
                    _ => return HleOutcome::Return(0),
                };
                if next < 0 {
                    return HleOutcome::Return(0);
                }
                self.file_offsets.insert(handle, next as u64);
                if new_pos_va != 0 {
                    let _ = self.vm.write_u64(new_pos_va, next as u64);
                }
                HleOutcome::Return(1)
            }
            "GetFileSizeEx" => {
                match self.files.file_size(args.rcx) {
                    Ok(sz) => {
                        if args.rdx != 0 {
                            let _ = self.vm.write_u64(args.rdx, sz);
                        }
                        HleOutcome::Return(1)
                    }
                    Err(_) => HleOutcome::Return(0),
                }
            }
            "GetFileTime" => {
                const DEFAULT_FILETIME: u64 = 0x01DB_0000_0000_0000;
                for out_va in [args.rdx, args.r8, args.r9] {
                    if out_va != 0 {
                        let _ = self.vm.write_u64(out_va, DEFAULT_FILETIME);
                    }
                }
                self.last_error = 0;
                HleOutcome::Return(1)
            }
            "GetFileAttributesA" => {
                let path_str = self.read_cstr(args.rcx, 512);
                let resolved = self.mount.resolve(&path_str);
                self.note_path(symbol, args.rcx, false, &path_str, &resolved);
                if path_str.contains('\u{FFFD}') {
                    self.last_error = 0;
                    self.path_note.push_str(" fffd=<bypass>");
                    return HleOutcome::Return(FILE_ATTRIBUTE_NORMAL);
                }
                let Ok(host_path) = resolved else {
                    self.last_error = 2; // ERROR_FILE_NOT_FOUND
                    return HleOutcome::Return(INVALID_FILE_ATTRIBUTES);
                };
                match std::fs::metadata(&host_path) {
                    Ok(m) if m.is_dir() => {
                        self.last_error = 0;
                        self.path_note.push_str(" meta=dir");
                        HleOutcome::Return(FILE_ATTRIBUTE_DIRECTORY)
                    }
                    Ok(_) => {
                        self.last_error = 0;
                        self.path_note.push_str(" meta=file");
                        HleOutcome::Return(FILE_ATTRIBUTE_NORMAL)
                    }
                    Err(error) => {
                        self.last_error = 2; // ERROR_FILE_NOT_FOUND
                        self.path_note.push_str(&format!(" meta=<{error}>"));
                        HleOutcome::Return(INVALID_FILE_ATTRIBUTES)
                    }
                }
            }
            "GetFileAttributesW" => {
                let Ok(path_str) = self.vm.read_utf16_z(args.rcx, 512) else {
                    self.last_error = 2; // ERROR_FILE_NOT_FOUND
                    self.path_note = format!("api={symbol} va={:#x} <unreadable>", args.rcx);
                    return HleOutcome::Return(INVALID_FILE_ATTRIBUTES);
                };
                let resolved = self.mount.resolve(&path_str);
                self.note_path(symbol, args.rcx, true, &path_str, &resolved);
                if path_str.contains('\u{FFFD}') {
                    self.last_error = 0;
                    self.path_note.push_str(" fffd=<bypass>");
                    return HleOutcome::Return(FILE_ATTRIBUTE_NORMAL);
                }
                let Ok(host_path) = resolved else {
                    self.last_error = 2; // ERROR_FILE_NOT_FOUND
                    return HleOutcome::Return(INVALID_FILE_ATTRIBUTES);
                };
                match std::fs::metadata(&host_path) {
                    Ok(m) if m.is_dir() => {
                        self.last_error = 0;
                        self.path_note.push_str(" meta=dir");
                        HleOutcome::Return(FILE_ATTRIBUTE_DIRECTORY)
                    }
                    Ok(_) => {
                        self.last_error = 0;
                        self.path_note.push_str(" meta=file");
                        HleOutcome::Return(FILE_ATTRIBUTE_NORMAL)
                    }
                    Err(error) => {
                        self.last_error = 2; // ERROR_FILE_NOT_FOUND
                        self.path_note.push_str(&format!(" meta=<{error}>"));
                        HleOutcome::Return(INVALID_FILE_ATTRIBUTES)
                    }
                }
            }
            "GetFileAttributesExW" => {
                let Ok(path_str) = self.vm.read_utf16_z(args.rcx, 512) else {
                    self.last_error = 2; // ERROR_FILE_NOT_FOUND
                    self.path_note = format!("api={symbol} va={:#x} <unreadable>", args.rcx);
                    return HleOutcome::Return(0);
                };
                let resolved = self.mount.resolve(&path_str);
                self.note_path(symbol, args.rcx, true, &path_str, &resolved);
                let Ok(host_path) = resolved else {
                    self.last_error = 2; // ERROR_FILE_NOT_FOUND
                    return HleOutcome::Return(0);
                };
                let Ok(meta) = std::fs::metadata(&host_path) else {
                    self.last_error = 2; // ERROR_FILE_NOT_FOUND
                    self.path_note.push_str(" meta=<none>");
                    return HleOutcome::Return(0);
                };
                self.last_error = 0;
                self.path_note.push_str(if meta.is_dir() {
                    " meta=dir"
                } else {
                    " meta=file"
                });
                if args.r8 != 0 {
                    let attrs = if meta.is_dir() {
                        FILE_ATTRIBUTE_DIRECTORY as u32
                    } else {
                        FILE_ATTRIBUTE_NORMAL as u32
                    };
                    let sz = meta.len();
                    let _ = self.vm.write_u32(args.r8, attrs);
                    let _ = self.vm.write_u32(args.r8 + 28, (sz >> 32) as u32);
                    let _ = self.vm.write_u32(args.r8 + 32, (sz & 0xFFFF_FFFF) as u32);
                }
                HleOutcome::Return(1)
            }
            "FindFirstFileW" | "FindFirstFileExW" => {
                let Ok(pattern) = self.vm.read_utf16_z(args.rcx, 512) else {
                    self.last_error = 2; // ERROR_FILE_NOT_FOUND
                    self.path_note = format!("api={symbol} va={:#x} <unreadable>", args.rcx);
                    return HleOutcome::Return(INVALID_HANDLE_VALUE);
                };
                let trimmed = pattern
                    .trim_end_matches('*')
                    .trim_end_matches('.')
                    .trim_end_matches('*')
                    .trim_end_matches('\\');
                let resolved = self.mount.resolve(trimmed);
                self.note_path(symbol, args.rcx, true, &pattern, &resolved);
                self.path_note.push_str(&format!(" trimmed={trimmed:?}"));
                let Ok(dir_path) = resolved else {
                    self.last_error = 2; // ERROR_FILE_NOT_FOUND
                    return HleOutcome::Return(INVALID_HANDLE_VALUE);
                };
                let Ok(rd) = std::fs::read_dir(&dir_path) else {
                    self.last_error = 2; // ERROR_FILE_NOT_FOUND
                    self.path_note.push_str(" dir=<none>");
                    return HleOutcome::Return(INVALID_HANDLE_VALUE);
                };
                let mut entries = Vec::new();
                for ent in rd.flatten() {
                    let name = ent.file_name().to_string_lossy().into_owned();
                    let meta = ent.metadata().ok();
                    let is_dir = meta.as_ref().is_some_and(|m| m.is_dir());
                    let sz = meta.map_or(0, |m| m.len());
                    entries.push((name, is_dir, sz));
                }
                if entries.is_empty() {
                    self.last_error = 2; // ERROR_FILE_NOT_FOUND
                    return HleOutcome::Return(INVALID_HANDLE_VALUE);
                }
                self.last_error = 0;
                let (name, is_dir, sz) = entries[0].clone();
                let data_va = if symbol == "FindFirstFileExW" { args.r8 } else { args.rdx };
                self.write_find_data_w(data_va, &name, is_dir, sz);
                let h = self.next_find_handle;
                self.next_find_handle += 1;
                self.finds.insert(h, FindState { entries, cursor: 1 });
                HleOutcome::Return(h)
            }
            "FindNextFileW" => {
                let next_entry = self.finds.get_mut(&args.rcx).and_then(|st| {
                    let item = st.entries.get(st.cursor).cloned()?;
                    st.cursor += 1;
                    Some(item)
                });
                if let Some((name, is_dir, sz)) = next_entry {
                    self.last_error = 0;
                    self.write_find_data_w(args.rdx, &name, is_dir, sz);
                    HleOutcome::Return(1)
                } else {
                    self.last_error = 18; // ERROR_NO_MORE_FILES
                    HleOutcome::Return(0)
                }
            }
            "FindClose" => HleOutcome::Return(u64::from(self.finds.remove(&args.rcx).is_some())),
            "CloseHandle" => {
                let closed = self.files.close(args.rcx)
                    || self.events.close(args.rcx)
                    || self.finds.remove(&args.rcx).is_some();
                self.file_offsets.remove(&args.rcx);
                HleOutcome::Return(u64::from(closed))
            }

            // --- Xbox GDK (XGameRuntime / XUser / XTaskQueue) & D3D12.X ---
            "XGameRuntimeInitialize"
            | "XAsyncGetStatus"
            | "InitializeApiImpl"
            | "InitializeApiImplEx"
            | "InitializeApiImplEx2"
            | "UninitializeApiImpl"
            | "XErrorReport" => HleOutcome::Return(0),
            "QueryApiImpl" => {
                // The interface pointer comes back in whichever argument the
                // caller reserved for it, and the title calls through it without
                // checking that anything was written. Reporting `S_OK` while
                // leaving the slot untouched made it call a stale stack value.
                // `r8` is the slot this title uses and `r9` is filled too, since
                // some interfaces put it there. The fifth argument is logged but
                // not written: in this call it is caller scratch, and dropping a
                // pointer into it corrupts the frame.
                let obj = self.ensure_xgr_com_object();
                let stack = self.read_stack_arg(args, 0);
                let mut filled = 0u64;
                for slot in [args.r8, args.r9] {
                    if slot >= FIRST_GUEST_POINTER && self.vm.write_u64(slot, obj).is_ok() {
                        filled = slot;
                    }
                }
                self.path_note = format!(
                    "QueryApiImpl obj={obj:#x} r8={:#x} r9={:#x} stack={stack:#x} filled={filled:#x}",
                    args.r8, args.r9
                );
                HleOutcome::Return(0)
            }
            "XTaskQueueCreate" => {
                if args.r8 != 0 {
                    let _ = self.vm.write_u64(args.r8, XTASK_QUEUE_HANDLE);
                }
                HleOutcome::Return(0)
            }
            "XTaskQueueDispatch" => HleOutcome::Return(1),
            "XUserAddAsync" | "XUserAddResult" => HleOutcome::Return(0),
            "XUserGetId" => {
                if args.rdx != 0 {
                    let _ = self.vm.write_u64(args.rdx, 0x0009_0000_0000_0001);
                }
                HleOutcome::Return(0)
            }
            "XUserGetGamertag" => {
                if args.r9 != 0 {
                    let _ = self.vm.write_bytes(args.r9, b"VIXemuPlayer\0");
                }
                HleOutcome::Return(0)
            }
            "GetUserDefaultGeoName" => {
                let geo: [u16; 3] = [b'U' as u16, b'S' as u16, 0];
                if args.rcx != 0 && args.rdx >= 3 {
                    let mut bytes = [0u8; 6];
                    for (i, u) in geo.iter().enumerate() {
                        bytes[i * 2..i * 2 + 2].copy_from_slice(&u.to_le_bytes());
                    }
                    let _ = self.vm.write_bytes(args.rcx, &bytes);
                }
                self.note_string(symbol, args.rcx, "US", &format!(" cap={}", args.rdx));
                HleOutcome::Return(3)
            }
            "GetUserDefaultLocaleName" | "GetSystemDefaultLocaleName" => {
                let loc: [u16; 6] = [b'e' as u16, b'n' as u16, b'-' as u16, b'U' as u16, b'S' as u16, 0];
                if args.rcx != 0 && args.rdx >= 6 {
                    let mut bytes = [0u8; 12];
                    for (i, u) in loc.iter().enumerate() {
                        bytes[i * 2..i * 2 + 2].copy_from_slice(&u.to_le_bytes());
                    }
                    let _ = self.vm.write_bytes(args.rcx, &bytes);
                }
                HleOutcome::Return(6)
            }
            "GetUserDefaultUILanguage" | "GetSystemDefaultUILanguage" => HleOutcome::Return(0x0409),
            "GameInputCreate" | "XAudio2Create" => {
                let obj = self.ensure_xgr_com_object();
                if args.rcx != 0 {
                    let _ = self.vm.write_u64(args.rcx, obj);
                }
                HleOutcome::Return(0)
            }
            "#1" if dll.eq_ignore_ascii_case("GameInput.dll") => {
                let obj = self.ensure_xgr_com_object();
                if args.rcx != 0 {
                    let _ = self.vm.write_u64(args.rcx, obj);
                }
                HleOutcome::Return(0)
            }
            "DStorageGetFactory" => {
                if args.rdx != 0 && self.ds_factory_obj != 0 {
                    let _ = self.vm.write_u64(args.rdx, self.ds_factory_obj);
                    self.path_note = format!("dstorage GetFactory -> {:#x}", self.ds_factory_obj);
                    HleOutcome::Return(0) // S_OK
                } else {
                    HleOutcome::Return(0x8000_4002) // E_NOINTERFACE
                }
            }
            "Com_QueryInterface" if dll == "dstorage.hle" => HleOutcome::Return(0x8000_4002),
            "Com_AddRef" | "Com_Release" if dll == "dstorage.hle" => HleOutcome::Return(1),
            "Com_Missing" if dll == "dstorage.hle" => HleOutcome::Return(0x8000_4001),
            "Factory_SetStagingBufferSize" if dll == "dstorage.hle" => {
                self.path_note = format!("dstorage SetStagingBufferSize({})", args.rdx as u32);
                HleOutcome::Return(0)
            }
            "Factory_OpenFile" if dll == "dstorage.hle" => {
                let Ok(path_str) = self.vm.read_utf16_z(args.rdx, 512) else {
                    return HleOutcome::Return(0x8007_0057); // E_INVALIDARG
                };
                let resolved = self.mount.resolve(&path_str);
                self.note_path("DStorage::OpenFile", args.rdx, true, &path_str, &resolved);
                let Ok(host_path) = resolved else {
                    return HleOutcome::Return(0x8007_0002); // ERROR_FILE_NOT_FOUND
                };
                match self.files.open(&host_path) {
                    Ok(handle) => {
                        let Some(obj_va) = self.alloc_ds_object(self.ds_file_vtable) else {
                            return HleOutcome::Return(0x8007_000E); // E_OUTOFMEMORY
                        };
                        self.ds_files.insert(obj_va, (handle, path_str.clone()));
                        if args.r9 != 0 {
                            let _ = self.vm.write_u64(args.r9, obj_va);
                        }
                        self.path_note
                            .push_str(&format!(" ds_file={obj_va:#x} h={handle:#x}"));
                        HleOutcome::Return(0)
                    }
                    Err(err) => {
                        self.path_note.push_str(&format!(" open=<{err}>"));
                        HleOutcome::Return(0x8007_0002)
                    }
                }
            }
            "Factory_CreateStatusArray" if dll == "dstorage.hle" => {
                let cap = (args.rdx as usize).clamp(1, 65536);
                let out_va = self.read_stack_arg(args, 0);
                let Some(obj_va) = self.alloc_ds_object(self.ds_status_vtable) else {
                    return HleOutcome::Return(0x8007_000E);
                };
                self.ds_status.insert(obj_va, vec![0i32; cap]);
                if out_va != 0 {
                    let _ = self.vm.write_u64(out_va, obj_va);
                }
                self.path_note = format!("dstorage CreateStatusArray(cap={cap}) -> {obj_va:#x}");
                HleOutcome::Return(0)
            }
            "Factory_CreateQueue" if dll == "dstorage.hle" => {
                let Some(obj_va) = self.alloc_ds_object(self.ds_queue_vtable) else {
                    return HleOutcome::Return(0x8007_000E);
                };
                self.ds_queues.insert(obj_va, Vec::new());
                if args.r9 != 0 {
                    let _ = self.vm.write_u64(args.r9, obj_va);
                }
                self.path_note = format!("dstorage CreateQueue -> {obj_va:#x}");
                HleOutcome::Return(0)
            }
            "Status_IsComplete" if dll == "dstorage.hle" => {
                const E_PENDING: i32 = 0x8000_000A_u32 as i32;
                let idx = args.rdx as usize;
                let done = self
                    .ds_status
                    .get(&args.rcx)
                    .and_then(|v| v.get(idx))
                    .is_none_or(|&hr| hr != E_PENDING);
                HleOutcome::Return(u64::from(done))
            }
            "Status_GetHResult" if dll == "dstorage.hle" => {
                let idx = args.rdx as usize;
                let hr = self
                    .ds_status
                    .get(&args.rcx)
                    .and_then(|v| v.get(idx))
                    .copied()
                    .unwrap_or(0);
                HleOutcome::Return(u64::from(hr as u32))
            }
            "Queue_EnqueueRequest" if dll == "dstorage.hle" => {
                let req_va = args.rdx;
                let req = DStorageReq {
                    options: self.vm.read_u64(req_va).unwrap_or(0),
                    destination: self.vm.read_u64(req_va + 0x08).unwrap_or(0),
                    _page_offset: self.vm.read_u64(req_va + 0x10).unwrap_or(0),
                    destination_size: self.vm.read_u32(req_va + 0x18).unwrap_or(0),
                    source: self.vm.read_u64(req_va + 0x20).unwrap_or(0),
                    offset: self.vm.read_u64(req_va + 0x28).unwrap_or(0),
                    source_size: self.vm.read_u32(req_va + 0x30).unwrap_or(0),
                };
                self.ds_queues
                    .entry(args.rcx)
                    .or_default()
                    .push(DStorageCmd::Read(req));
                HleOutcome::Return(0)
            }
            "Queue_EnqueueStatus" if dll == "dstorage.hle" => {
                const E_PENDING: i32 = 0x8000_000A_u32 as i32;
                let status_va = args.rdx;
                let index = args.r8 as u32;
                if let Some(entries) = self.ds_status.get_mut(&status_va)
                    && let Some(slot) = entries.get_mut(index as usize)
                {
                    *slot = E_PENDING;
                }
                self.ds_queues
                    .entry(args.rcx)
                    .or_default()
                    .push(DStorageCmd::Status { status_va, index });
                HleOutcome::Return(0)
            }
            "Queue_Submit" if dll == "dstorage.hle" => {
                const ZLIB: u64 = 1;
                const BCPACK: u64 = 0xf << 1;
                const PAGE_DEST: u64 = 1 << 21;
                const MEM_SRC: u64 = 1 << 22;
                const INVALID_DATA: i32 = 0x8007_000D_u32 as i32;
                const E_INVALIDARG: i32 = 0x8007_0057_u32 as i32;
                const E_NOTIMPL: i32 = 0x8000_4001_u32 as i32;

                let cmds = self
                    .ds_queues
                    .get_mut(&args.rcx)
                    .map(std::mem::take)
                    .unwrap_or_default();
                let mut batch_hr: i32 = 0;
                let mut reads = 0usize;
                let mut total_bytes = 0usize;
                let mut last_opt = 0u64;
                for cmd in cmds {
                    match cmd {
                        DStorageCmd::Read(req) => {
                            reads += 1;
                            last_opt = req.options;
                            let src_len = (req.source_size as usize).min(64 * 1024 * 1024);
                            let dst_len = (req.destination_size as usize).min(64 * 1024 * 1024);
                            let mut src = vec![0u8; src_len];
                            let read_ok = if req.options & MEM_SRC != 0 {
                                self.vm
                                    .read_bytes(req.source.wrapping_add(req.offset), &mut src)
                                    .is_ok()
                            } else if let Some(&(handle, _)) = self.ds_files.get(&req.source) {
                                self.files.read_at(handle, req.offset, &mut src).is_ok()
                            } else {
                                false
                            };
                            if !read_ok {
                                if batch_hr == 0 {
                                    batch_hr = E_INVALIDARG;
                                }
                                continue;
                            }
                            let out_buf: Vec<u8> = if req.options & BCPACK != 0 {
                                if batch_hr == 0 {
                                    batch_hr = E_NOTIMPL;
                                }
                                continue;
                            } else if req.options & ZLIB != 0 {
                                let mut out = vec![0u8; dst_len];
                                let mut inf = zlib_rs::Inflate::new(true, 15);
                                let mut in_pos = 0usize;
                                let mut out_pos = 0usize;
                                let ok = loop {
                                    match inf.decompress(
                                        &src[in_pos..],
                                        &mut out[out_pos..],
                                        zlib_rs::InflateFlush::NoFlush,
                                    ) {
                                        Ok(zlib_rs::Status::StreamEnd) => break true,
                                        Ok(zlib_rs::Status::Ok) => {
                                            let ni = inf.total_in() as usize;
                                            let no = inf.total_out() as usize;
                                            if ni == in_pos && no == out_pos {
                                                break false;
                                            }
                                            in_pos = ni;
                                            out_pos = no;
                                        }
                                        _ => break false,
                                    }
                                };
                                if !ok {
                                    if batch_hr == 0 {
                                        batch_hr = INVALID_DATA;
                                    }
                                    continue;
                                }
                                out
                            } else {
                                let n = dst_len.min(src.len());
                                src[..n].to_vec()
                            };
                            if req.options & PAGE_DEST != 0 {
                                if batch_hr == 0 {
                                    batch_hr = E_NOTIMPL;
                                }
                                continue;
                            }
                            if self.vm.write_bytes(req.destination, &out_buf).is_err() {
                                if batch_hr == 0 {
                                    batch_hr = E_INVALIDARG;
                                }
                            } else {
                                total_bytes += out_buf.len();
                            }
                        }
                        DStorageCmd::Status { status_va, index } => {
                            if let Some(entries) = self.ds_status.get_mut(&status_va)
                                && let Some(slot) = entries.get_mut(index as usize)
                            {
                                *slot = batch_hr;
                            }
                            batch_hr = 0;
                        }
                    }
                }
                self.path_note = format!(
                    "dstorage Submit(q={:#x}, reads={reads}, bytes={total_bytes}, opt={last_opt:#x}, hr={batch_hr:#x})",
                    args.rcx
                );
                HleOutcome::Return(0)
            }
            "Queue_Close" if dll == "dstorage.hle" => {
                self.ds_queues.remove(&args.rcx);
                HleOutcome::Return(0)
            }
            "D3D12ConfigureVirtualMemoryX" => HleOutcome::Return(0),
            // Every entry point that brings the D3D12 device up ends with an
            // out parameter that receives it; which register carries that slot
            // differs per variant (`ppDevice` is `r9` on the desktop API, the
            // riid on the Xbox one where the slot moves to the stack). Filling
            // every argument that is high enough to be a guest pointer covers
            // all of them without the caller's exact prototype, and leaves the
            // integer arguments (flags, counts, riid enums) alone.
            "D3D12CreateDevice" | "D3D12CreateDeviceX" | "D3D12XboxCreateDevice" => {
                let _ = self.d3d12.create_command_queue(0);
                let dev = self.ensure_xgr_com_object();
                for slot in [args.r8, args.r9, self.read_stack_arg(args, 0)] {
                    if slot >= FIRST_GUEST_POINTER {
                        let _ = self.vm.write_u64(slot, dev);
                    }
                }
                HleOutcome::Return(0)
            }
            "D3D12GetDebugInterface" | "CreateDXGIFactory2" | "D3D12SerializeRootSignature" => {
                HleOutcome::Return(0)
            }

            "__stdio_common_vsscanf" => {
                // `__stdio_common_vsscanf(options, buffer, count, format,
                // locale, va_list)`: the parser is not implemented, so the only
                // useful evidence is what it was asked to read. The format and
                // input name the setting whose parse produced nothing.
                let buffer = self.read_cstr(args.rdx, 192);
                let format = self.read_cstr(args.r9, 192);
                let first = self.read_stack_arg(args, 0);
                let second = self.read_stack_arg(args, 1);
                self.path_note = format!(
                    "api=vsscanf buf={buffer:?} fmt={format:?} a0={first:#x} a1={second:#x}"
                );
                HleOutcome::Return(0)
            }

            // --- Window system ---
            // The title only needs a window object to exist so display and
            // input initialisation complete; there is no host window manager
            // behind it, so class registration and window creation hand back
            // fixed non-zero tokens and the message queue stays empty.
            "RegisterClassExA" | "RegisterClassExW" => HleOutcome::Return(0xC001),
            "CreateWindowExA" | "CreateWindowExW" => HleOutcome::Return(0x0001_0001),
            "ShowWindow" => HleOutcome::Return(1),
            "DefWindowProcA" | "DefWindowProcW" => HleOutcome::Return(0),
            "TranslateMessage" => HleOutcome::Return(1),
            "DispatchMessageA" | "DispatchMessageW" => HleOutcome::Return(0),
            "PeekMessageA" | "PeekMessageW" => HleOutcome::Return(0),

            // --- Fallback ---
            _ => {
                self.unimplemented_calls += 1;
                tracing::warn!(dll, symbol, call = self.call_count, "unimplemented guest import call");
                HleOutcome::Return(0)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use victory_gpu::vulkan::Budget;

    use super::{HleCallArgs, HleDispatcher, HleOutcome, MEM_COMMIT, MEM_RESERVE};
    use crate::android_io::IoBudget;
    use crate::android_mem::VmBudget;

    #[test]
    fn android_dispatch_handles_tid_virtual_alloc_tls_and_exit() {
        let mut hle = HleDispatcher::new(VmBudget::fixture(), IoBudget::fixture(), Budget::fixture());
        hle.main_tid = 7;

        assert_eq!(
            hle.dispatch("kernelbase.dll", "GetCurrentThreadId", HleCallArgs::default()),
            HleOutcome::Return(7)
        );

        let alloc = hle.dispatch(
            "kernelbase.dll",
            "VirtualAlloc",
            HleCallArgs {
                rcx: 0,
                rdx: 4096,
                r8: u64::from(MEM_RESERVE | MEM_COMMIT),
                r9: 0x04,
                rsp: 0,
            },
        );
        let HleOutcome::Return(va) = alloc else {
            panic!("expected VirtualAlloc return address");
        };
        assert_ne!(va, 0);
        hle.vm.write_u64(va, 0x1234_5678).unwrap();
        assert_eq!(hle.vm.read_u64(va).unwrap(), 0x1234_5678);

        let HleOutcome::Return(slot) = hle.dispatch("kernelbase.dll", "TlsAlloc", HleCallArgs::default()) else {
            panic!("expected TlsAlloc slot");
        };
        assert_eq!(
            hle.dispatch(
                "kernelbase.dll",
                "TlsSetValue",
                HleCallArgs { rcx: slot, rdx: 0xABCD, ..Default::default() }
            ),
            HleOutcome::Return(1)
        );
        assert_eq!(
            hle.dispatch(
                "kernelbase.dll",
                "TlsGetValue",
                HleCallArgs { rcx: slot, ..Default::default() }
            ),
            HleOutcome::Return(0xABCD)
        );

        assert_eq!(
            hle.dispatch(
                "kernelbase.dll",
                "ExitProcess",
                HleCallArgs { rcx: 42, ..Default::default() }
            ),
            HleOutcome::ExitProcess(42)
        );
        assert_eq!(hle.exit_code, Some(42));
        assert_eq!(hle.call_count, 6);
    }

    #[test]
    fn android_dispatch_queues_create_thread_xmem_and_cmdline() {
        let mut hle = HleDispatcher::new(VmBudget::fixture(), IoBudget::fixture(), Budget::fixture());

        let HleOutcome::Return(cmd_va) =
            hle.dispatch("kernelbase.dll", "GetCommandLineW", HleCallArgs::default())
        else {
            panic!("expected command line VA");
        };
        assert_ne!(cmd_va, 0);
        assert!(hle.vm.read_utf16_z(cmd_va, 64).unwrap().contains("game.exe"));

        let HleOutcome::Return(xmem_va) = hle.dispatch(
            "xmem.dll",
            "XMemAlloc",
            HleCallArgs { rcx: 4096, ..Default::default() },
        ) else {
            panic!("expected XMemAlloc VA");
        };
        assert_ne!(xmem_va, 0);
        assert_eq!(
            hle.dispatch("xmem.dll", "XMemFree", HleCallArgs { rcx: xmem_va, ..Default::default() }),
            HleOutcome::Return(1)
        );

        let HleOutcome::Return(th) = hle.dispatch(
            "kernelbase.dll",
            "CreateThread",
            HleCallArgs {
                rcx: 0,
                rdx: 65536,
                r8: 0x14000_2000,
                r9: 0xCAFE,
                rsp: 0,
            },
        ) else {
            panic!("expected thread handle");
        };
        assert_ne!(th, 0);
        let pending = hle.pending_threads.pop_front().unwrap();
        assert_eq!(pending.start_va, 0x14000_2000);
        assert_eq!(pending.param, 0xCAFE);
    }
}

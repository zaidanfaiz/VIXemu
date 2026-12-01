//! Central Win64 / Xbox GDK HLE call dispatcher for Android guest execution.
//!
//! Bridges trapped FEXCore import trampolines (`RCX`, `RDX`, `R8`, `R9`, `RSP`)
//! into [`VirtualMemory`], [`VirtualMount`] (`G:\`), [`FileTable`],
//! [`EventTable`], and [`D3d12DeviceBridge`].

use std::collections::HashMap;
use std::time::{Duration, Instant};

use victory_gpu::vulkan::Budget;

use crate::android_d3d12::D3d12DeviceBridge;
use crate::android_io::{FileTable, IoBudget, VirtualMount};
use crate::android_mem::{PAGE_SIZE, Protect, VirtualMemory, VmBudget};
use crate::android_sync::{EventTable, WaitResult};

const MEM_COMMIT: u32 = 0x1000;
const MEM_RESERVE: u32 = 0x2000;
const MEM_DECOMMIT: u32 = 0x4000;
const MEM_RELEASE: u32 = 0x8000;
const HEAP_ZERO_MEMORY: u32 = 0x0000_0008;
const INVALID_HANDLE_VALUE: u64 = u64::MAX;
const PROCESS_HEAP_HANDLE: u64 = 0x0000_0001_0000_0000;
const D3D12_DEVICE_HANDLE: u64 = 0x0000_0002_0000_0000;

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
    /// Terminate the guest cleanly with `exit_code`.
    ExitProcess(u32),
}

/// Stateful Android HLE environment serving Win64 / Xbox GDK guest imports.
pub struct HleDispatcher {
    pub vm: VirtualMemory,
    pub mount: VirtualMount,
    pub files: FileTable,
    pub events: EventTable,
    pub d3d12: D3d12DeviceBridge,
    pub image_base: u64,
    pub main_tid: u32,
    pub call_count: u64,
    pub unimplemented_calls: u64,
    pub exit_code: Option<u32>,
    start_time: Instant,
    last_error: u32,
    tls_slots: Vec<Option<u64>>,
    heap_allocs: HashMap<u64, u64>,
    file_offsets: HashMap<u64, u64>,
}

impl HleDispatcher {
    pub fn new(vm_budget: VmBudget, io_budget: IoBudget, gpu_budget: Budget) -> Self {
        Self {
            vm: VirtualMemory::new(0x1000_0000, vm_budget),
            mount: VirtualMount::new(),
            files: FileTable::new(io_budget),
            events: EventTable::new(),
            d3d12: D3d12DeviceBridge::new(gpu_budget)
                .expect("D3D12.X vtable initialization must succeed"),
            image_base: 0,
            main_tid: 1,
            call_count: 0,
            unimplemented_calls: 0,
            exit_code: None,
            start_time: Instant::now(),
            last_error: 0,
            tls_slots: Vec::new(),
            heap_allocs: HashMap::new(),
            file_offsets: HashMap::new(),
        }
    }

    /// Dispatches a single imported `(dll, symbol)` call from x86-64 guest code.
    pub fn dispatch(&mut self, dll: &str, symbol: &str, args: HleCallArgs) -> HleOutcome {
        self.call_count += 1;
        match symbol {
            // --- Process / thread / module ---
            "ExitProcess" | "TerminateProcess" => {
                let code = args.rcx as u32;
                self.exit_code = Some(code);
                tracing::info!(dll, symbol, code, calls = self.call_count, "guest requested exit");
                HleOutcome::ExitProcess(code)
            }
            "GetCurrentProcess" => HleOutcome::Return(u64::MAX),
            "GetCurrentProcessId" => HleOutcome::Return(0x1000),
            "GetCurrentThread" => HleOutcome::Return(u64::MAX - 1),
            "GetCurrentThreadId" => HleOutcome::Return(u64::from(self.main_tid)),
            "GetModuleHandleA" | "GetModuleHandleW" => {
                if args.rcx == 0 {
                    HleOutcome::Return(self.image_base)
                } else {
                    HleOutcome::Return(self.image_base)
                }
            }
            "GetLastError" => HleOutcome::Return(u64::from(self.last_error)),
            "SetLastError" => {
                self.last_error = args.rcx as u32;
                HleOutcome::Return(0)
            }
            "IsProcessorFeaturePresent" => {
                // SSE, SSE2, SSE3, CMPXCHG16B, XMMI64, RDTSC
                let supported = matches!(args.rcx as u32, 6 | 10 | 12 | 13 | 14 | 17 | 23);
                HleOutcome::Return(u64::from(supported))
            }

            // --- Timing ---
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

            // --- Virtual memory & heap ---
            "VirtualAlloc" => {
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
            "VirtualFree" => {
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
            "HeapAlloc" => {
                let flags = args.rdx as u32;
                let bytes = args.r8.max(16);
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
            "HeapFree" => {
                let ptr = args.r8;
                if self.heap_allocs.remove(&ptr).is_some() {
                    let _ = self.vm.release(ptr);
                    HleOutcome::Return(1)
                } else {
                    HleOutcome::Return(1)
                }
            }
            "GetSystemInfo" => {
                if args.rcx != 0 {
                    // SYSTEM_INFO: dwPageSize @ +4, dwNumberOfProcessors @ +32, dwAllocationGranularity @ +40
                    let _ = self.vm.write_u32(args.rcx + 4, PAGE_SIZE as u32);
                    let _ = self.vm.write_u32(args.rcx + 32, 8);
                    let _ = self.vm.write_u32(args.rcx + 40, 65_536);
                }
                HleOutcome::Return(0)
            }

            // --- TLS ---
            "TlsAlloc" => {
                let idx = self.tls_slots.len() as u64;
                self.tls_slots.push(Some(0));
                HleOutcome::Return(idx)
            }
            "TlsGetValue" => {
                let val = self
                    .tls_slots
                    .get(args.rcx as usize)
                    .and_then(|s| *s)
                    .unwrap_or(0);
                HleOutcome::Return(val)
            }
            "TlsSetValue" => {
                if let Some(slot) = self.tls_slots.get_mut(args.rcx as usize) {
                    *slot = Some(args.rdx);
                    HleOutcome::Return(1)
                } else {
                    HleOutcome::Return(0)
                }
            }
            "TlsFree" => {
                if let Some(slot) = self.tls_slots.get_mut(args.rcx as usize) {
                    *slot = None;
                    HleOutcome::Return(1)
                } else {
                    HleOutcome::Return(0)
                }
            }

            // --- Sync ---
            "CreateEventW" | "CreateEventA" => {
                let manual_reset = args.rdx != 0;
                let initial_state = args.r8 != 0;
                let handle = self.events.create(manual_reset, initial_state);
                HleOutcome::Return(handle)
            }
            "SetEvent" => HleOutcome::Return(u64::from(self.events.set(args.rcx))),
            "ResetEvent" => HleOutcome::Return(u64::from(self.events.reset(args.rcx))),
            "WaitForSingleObject" => {
                let ms = args.rdx as u32;
                let timeout = if ms == u32::MAX {
                    Some(Duration::from_millis(50))
                } else {
                    Some(Duration::from_millis(u64::from(ms).min(50)))
                };
                let code = match self.events.wait(args.rcx, timeout) {
                    WaitResult::Signaled => 0,
                    WaitResult::TimedOut => 0x0000_0102,
                    WaitResult::InvalidHandle => 0xFFFF_FFFF,
                };
                HleOutcome::Return(code)
            }
            "InitializeCriticalSection"
            | "InitializeCriticalSectionAndSpinCount"
            | "InitializeCriticalSectionEx" => HleOutcome::Return(1),
            "EnterCriticalSection" | "LeaveCriticalSection" | "DeleteCriticalSection" => {
                HleOutcome::Return(0)
            }
            "Sleep" => {
                let ms = (args.rcx as u64).min(50);
                if ms > 0 {
                    std::thread::sleep(Duration::from_millis(ms));
                }
                HleOutcome::Return(0)
            }

            // --- File I/O (zero-copy pread on G:\) ---
            "CreateFileW" => {
                let Ok(path_str) = self.vm.read_utf16_z(args.rcx, 512) else {
                    return HleOutcome::Return(INVALID_HANDLE_VALUE);
                };
                let Ok(host_path) = self.mount.resolve(&path_str) else {
                    return HleOutcome::Return(INVALID_HANDLE_VALUE);
                };
                match self.files.open(&host_path) {
                    Ok(handle) => {
                        self.file_offsets.insert(handle, 0);
                        HleOutcome::Return(handle)
                    }
                    Err(_) => HleOutcome::Return(INVALID_HANDLE_VALUE),
                }
            }
            "ReadFile" => {
                let handle = args.rcx;
                let dst_va = args.rdx;
                let to_read = (args.r8 as usize).min(1024 * 1024);
                let offset = self.file_offsets.get(&handle).copied().unwrap_or(0);
                let mut tmp = vec![0u8; to_read];
                match self.files.read_at(handle, offset, &mut tmp) {
                    Ok(n) => {
                        if self.vm.write_bytes(dst_va, &tmp[..n]).is_err() {
                            return HleOutcome::Return(0);
                        }
                        self.file_offsets.insert(handle, offset + n as u64);
                        if args.r9 != 0 {
                            let _ = self.vm.write_u32(args.r9, n as u32);
                        }
                        HleOutcome::Return(1)
                    }
                    Err(_) => HleOutcome::Return(0),
                }
            }
            "CloseHandle" => {
                let closed = self.files.close(args.rcx) || self.events.close(args.rcx);
                self.file_offsets.remove(&args.rcx);
                HleOutcome::Return(u64::from(closed))
            }

            // --- Xbox GDK & D3D12.X ---
            "XGameRuntimeInitialize" => HleOutcome::Return(0),
            "D3D12CreateDevice" | "D3D12CreateDeviceX" => {
                if args.r9 != 0 {
                    let _ = self.vm.write_u64(args.r9, D3D12_DEVICE_HANDLE);
                }
                HleOutcome::Return(0)
            }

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
}

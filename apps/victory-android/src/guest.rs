//! Connects `victory-guest` and `victory_hle::android_d3d12` into the Android host.
//!
//! Reads `launcher.cfg` (or auto-scans `<files>/victory/titles/*.exe`),
//! validates the 4 KiB FEXCore page requirement, parses the selected PE32+
//! executable (bounded to 256 MiB so multi-GB archives are never buffered),
//! maps it into 4 KiB guest virtual memory, binds non-null import trampolines,
//! spawns the main thread TEB/TLS, and audits the D3D12.X COM vtables.

use std::fs;
use std::path::{Path, PathBuf};

use victory_gpu::vulkan::Budget;
use victory_guest::{
    DEFAULT_STACK_BYTES, FexConfig, REQUIRED_PAGE_SIZE, StubFexBackend, ThreadPool,
    TrampolineTable, map_image,
};
use victory_hle::android_d3d12::D3d12DeviceBridge;
use victory_hle::android_mem::{VirtualMemory, VmBudget};
use victory_pe::ImageInfo;

/// Upper safety ceiling for reading a PE executable into `ImageInfo::parse`.
const MAX_EXE_BYTES: u64 = 256 * 1024 * 1024;

/// Summary of the guest probe executed on startup.
pub struct GuestSession {
    pub status_tag: String,
    pub _vm: VirtualMemory,
    pub _trampolines: Option<TrampolineTable>,
    pub _threads: ThreadPool,
    pub _d3d12: D3d12DeviceBridge,
    pub _jit: Option<StubFexBackend>,
}

impl GuestSession {
    /// Probes the selected `.exe` from `config_path` (or auto-detects the first
    /// `.exe` inside `titles_dir`) and prepares the guest VM, trampolines,
    /// main thread TEB, and D3D12.X bridge.
    pub fn probe(config_path: &Path, titles_dir: &Path, cache_dir: &Path) -> Self {
        let (selected_exe, driver) = read_launcher_cfg(config_path);
        tracing::info!(driver = %driver, "launcher GPU driver selection");

        let exe_path = selected_exe
            .filter(|p| p.is_file())
            .or_else(|| find_first_exe(titles_dir));

        let mut vm = VirtualMemory::new(0x1000_0000, VmBudget::phone());
        let mut threads = ThreadPool::new();
        let d3d12 = D3d12DeviceBridge::new(Budget::phone())
            .expect("D3D12.X vtable initialization must succeed");
        let vtables_ok = d3d12.audit_vtables().iter().all(|a| a.is_safe());

        let fex_cfg = FexConfig {
            host_page_size: REQUIRED_PAGE_SIZE,
            multiblock: true,
            code_cache_dir: cache_dir.join("fex-cache"),
        };
        let jit = StubFexBackend::new(fex_cfg).ok();

        let Some(path) = exe_path else {
            tracing::info!(
                dir = %titles_dir.display(),
                d3d12_vtables_safe = vtables_ok,
                "no title .exe found; running Vulkan + HUD host mode"
            );
            return Self {
                status_tag: "EXE:NONE".into(),
                _vm: vm,
                _trampolines: None,
                _threads: threads,
                _d3d12: d3d12,
                _jit: jit,
            };
        };

        let file_name = path
            .file_name()
            .map_or_else(|| "TITLE.EXE".into(), |n| n.to_string_lossy().into_owned());

        let meta = match fs::metadata(&path) {
            Ok(m) => m,
            Err(err) => {
                tracing::warn!(exe = %file_name, %err, "cannot stat title executable");
                return Self {
                    status_tag: "EXE:ERR".into(),
                    _vm: vm,
                    _trampolines: None,
                    _threads: threads,
                    _d3d12: d3d12,
                    _jit: jit,
                };
            }
        };
        if meta.len() > MAX_EXE_BYTES {
            tracing::warn!(
                exe = %file_name,
                bytes = meta.len(),
                "title executable exceeds mobile PE cap; refusing full read"
            );
            return Self {
                status_tag: "EXE:TOOBIG".into(),
                _vm: vm,
                _trampolines: None,
                _threads: threads,
                _d3d12: d3d12,
                _jit: jit,
            };
        }

        let bytes = match fs::read(&path) {
            Ok(b) => b,
            Err(err) => {
                tracing::warn!(exe = %file_name, %err, "failed reading title executable");
                return Self {
                    status_tag: "EXE:READERR".into(),
                    _vm: vm,
                    _trampolines: None,
                    _threads: threads,
                    _d3d12: d3d12,
                    _jit: jit,
                };
            }
        };

        let info = match ImageInfo::parse(&bytes) {
            Ok(i) => i,
            Err(err) => {
                tracing::warn!(exe = %file_name, %err, "file is not a valid x86-64 PE32+ image");
                return Self {
                    status_tag: "EXE:BADPE".into(),
                    _vm: vm,
                    _trampolines: None,
                    _threads: threads,
                    _d3d12: d3d12,
                    _jit: jit,
                };
            }
        };

        match map_image(&info, &mut vm) {
            Ok(mapped) => {
                let pages = ((mapped.import_slots.len() as u64 * 16) / 4096 + 1).max(1);
                let mut tramps = TrampolineTable::new(&mut vm, pages).ok();
                if let Some(table) = tramps.as_mut() {
                    for slot in &mapped.import_slots {
                        let _ = table.register(&slot.dll, &slot.symbol, false);
                    }
                }
                let main_thread = threads.spawn(&mut vm, DEFAULT_STACK_BYTES).ok();
                tracing::info!(
                    exe = %file_name,
                    base = format_args!("{:#x}", mapped.base),
                    entry = format_args!("{:#x}", mapped.entry_va),
                    sections = mapped.sections.len(),
                    imports = mapped.import_slots.len(),
                    tid = main_thread.map(|t| t.tid).unwrap_or(0),
                    d3d12_vtables_safe = vtables_ok,
                    "guest PE32+ mapped and ready for FEXCore JIT"
                );
                Self {
                    status_tag: format!("EXE:{} OK", file_name),
                    _vm: vm,
                    _trampolines: tramps,
                    _threads: threads,
                    _d3d12: d3d12,
                    _jit: jit,
                }
            }
            Err(err) => {
                tracing::warn!(exe = %file_name, error = format!("{err:#}"), "failed mapping PE32+ into guest VM");
                Self {
                    status_tag: "EXE:MAPERR".into(),
                    _vm: vm,
                    _trampolines: None,
                    _threads: threads,
                    _d3d12: d3d12,
                    _jit: jit,
                }
            }
        }
    }
}

fn read_launcher_cfg(path: &Path) -> (Option<PathBuf>, String) {
    let mut exe = None;
    let mut driver = "System Adreno Vulkan (Default)".to_owned();
    let Ok(text) = fs::read_to_string(path) else {
        return (exe, driver);
    };
    for line in text.lines() {
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let v = v.trim();
        match k.trim() {
            "exe" if !v.is_empty() => exe = Some(PathBuf::from(v)),
            "driver" if !v.is_empty() => driver = v.to_owned(),
            _ => {}
        }
    }
    (exe, driver)
}

fn find_first_exe(dir: &Path) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    let mut exes: Vec<PathBuf> = entries
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
        })
        .collect();
    exes.sort();
    exes.into_iter().next()
}

//! Connects `victory-guest`, `victory_hle::android_io::VirtualMount`, and
//! `victory_hle::android_d3d12` into the Android host.
//!
//! Reads `launcher.cfg` (`game_dir`, `exe`, `driver`), mounts the entire game
//! folder as virtual console drive `G:\` (zero-copy `pread` access to assets),
//! maps the PE32+ executable into 4 KiB guest virtual memory, binds non-null
//! Win64 import trampolines, spawns the main thread TEB/TLS, and runs the
//! initial `JitBackend` entry handshake.

use std::fs;
use std::path::{Path, PathBuf};

use victory_gpu::vulkan::Budget;
use victory_guest::{
    CpuContext, DEFAULT_STACK_BYTES, ExitReason, FexConfig, JitBackend, REQUIRED_PAGE_SIZE,
    ThreadPool, TrampolineTable, create_backend, has_native_fexcore, map_image,
};
use victory_hle::android_d3d12::D3d12DeviceBridge;
use victory_hle::android_io::VirtualMount;
use victory_hle::android_mem::{VirtualMemory, VmBudget};
use victory_pe::ImageInfo;

/// Upper safety ceiling for reading a PE executable into `ImageInfo::parse`.
const MAX_EXE_BYTES: u64 = 256 * 1024 * 1024;

/// Summary of the guest session booted from `launcher.cfg`.
pub struct GuestSession {
    pub status_tag: String,
    pub _mount: VirtualMount,
    pub _vm: VirtualMemory,
    pub _trampolines: Option<TrampolineTable>,
    pub _threads: ThreadPool,
    pub _d3d12: D3d12DeviceBridge,
    pub _jit: Option<Box<dyn JitBackend>>,
}

impl GuestSession {
    pub fn probe(config_path: &Path, titles_dir: &Path, cache_dir: &Path) -> Self {
        let (game_dir, selected_exe, driver) = read_launcher_cfg(config_path);
        tracing::info!(driver = %driver, "launcher GPU driver selection");

        let mut mount = VirtualMount::new();
        if let Some(dir) = &game_dir
            && dir.is_dir()
        {
            mount.mount('G', dir.clone());
            tracing::info!(drive = "G:", root = %dir.display(), "mounted zero-copy game folder");
        }

        let exe_path = selected_exe
            .filter(|p| p.is_file())
            .or_else(|| game_dir.as_deref().and_then(find_first_exe))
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
        tracing::info!(native_fexcore = has_native_fexcore(), "initializing JIT backend");
        let mut jit = create_backend(fex_cfg).ok();

        let Some(path) = exe_path else {
            tracing::info!(
                dir = %titles_dir.display(),
                d3d12_vtables_safe = vtables_ok,
                "no title .exe found; running Vulkan + HUD host mode"
            );
            return Self {
                status_tag: "EXE:NONE".into(),
                _mount: mount,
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
                    _mount: mount,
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
                _mount: mount,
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
                    _mount: mount,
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
                    _mount: mount,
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
                let mut ctx = CpuContext {
                    rip: mapped.entry_va,
                    rsp: main_thread.map(|t| t.initial_rsp).unwrap_or(0),
                    gs_base: main_thread.map(|t| t.teb_va).unwrap_or(0),
                    ..CpuContext::default()
                };
                let jit_status = match jit.as_mut().map(|j| j.run_until_exit(&mut ctx)) {
                    Some(Ok(ExitReason::NotAttached)) => "FEX_STUB",
                    Some(Ok(_)) => "RUNNING",
                    _ => "NO_JIT",
                };
                tracing::info!(
                    exe = %file_name,
                    base = format_args!("{:#x}", mapped.base),
                    entry = format_args!("{:#x}", mapped.entry_va),
                    sections = mapped.sections.len(),
                    imports = mapped.import_slots.len(),
                    tid = main_thread.map(|t| t.tid).unwrap_or(0),
                    d3d12_vtables_safe = vtables_ok,
                    jit = jit_status,
                    "guest PE32+ mapped and handed to JIT boundary"
                );
                Self {
                    status_tag: format!("EXE:{} {}", file_name, jit_status),
                    _mount: mount,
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
                    _mount: mount,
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

fn read_launcher_cfg(path: &Path) -> (Option<PathBuf>, Option<PathBuf>, String) {
    let mut game_dir = None;
    let mut exe = None;
    let mut driver = "System Adreno Vulkan (Default)".to_owned();
    let Ok(text) = fs::read_to_string(path) else {
        return (game_dir, exe, driver);
    };
    for line in text.lines() {
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let v = v.trim();
        match k.trim() {
            "game_dir" if !v.is_empty() => game_dir = Some(PathBuf::from(v)),
            "exe" if !v.is_empty() => exe = Some(PathBuf::from(v)),
            "driver" if !v.is_empty() => driver = v.to_owned(),
            _ => {}
        }
    }
    (game_dir, exe, driver)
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

//! Connects `victory-guest`, `victory_hle::android_dispatch::HleDispatcher`,
//! and FEXCore into the Android host with real multi-threaded guest execution.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use victory_gpu::vulkan::Budget;
use victory_guest::{
    CpuContext, DEFAULT_STACK_BYTES, ExitReason, FexConfig, HleStep, JitBackend,
    REQUIRED_PAGE_SIZE, ThreadPool, TrampolineTable, build_selftest_pe, create_backend,
    has_native_fexcore, load_image_bytes, load_tls_template, map_image, register_probe,
};
use victory_hle::android_dispatch::{DStorageStubs, HleCallArgs, HleDispatcher, HleOutcome, PendingThread};
use victory_hle::android_sync::WaitResult;
use victory_hle::android_io::IoBudget;
use victory_hle::android_mem::VmBudget;
use victory_pe::ImageInfo;

/// Upper safety ceiling for reading a PE executable into `ImageInfo::parse`.
const MAX_EXE_BYTES: u64 = 256 * 1024 * 1024;
static POST_GI_TRACE: AtomicU32 = AtomicU32::new(0);
/// Conversions traced after startup, so the path's source bytes are visible
/// without turning every `MultiByteToWideChar` into a log line.
static CONV_TRACE: AtomicU32 = AtomicU32::new(160);
/// String-producing calls traced after startup, so what the guest's own
/// strings contain can be compared with what our formatters wrote.
static STR_TRACE: AtomicU32 = AtomicU32::new(0);
/// Block copies traced after startup: the path that stops the title is built
/// by a copy, so the copy that introduces the unknown bytes names its source.
static MEM_TRACE: AtomicU32 = AtomicU32::new(0);
/// String reads traced late in startup, with the caller's return address and
/// the bytes just before it: the write that appends the path's tail happens
/// between two of these calls with no import in between, so it is inline and
/// only the code at that call site can name its source.
static RET_TRACE: AtomicU32 = AtomicU32::new(0);
static READ_TRACE: AtomicU32 = AtomicU32::new(32);
static DS_SUBMIT_TRACE: AtomicU32 = AtomicU32::new(40);
static LAST_HB_SECS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static LAST_HB_CALLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static WATCH_39F6: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static WATCH_LOG: std::sync::OnceLock<Mutex<Vec<String>>> = std::sync::OnceLock::new();
static SEEN_WINMAIN: std::sync::OnceLock<Mutex<HashSet<u32>>> = std::sync::OnceLock::new();

/// Parsed launcher settings from `victory/launcher.cfg`.
pub struct LauncherCfg {
    pub game_dir: Option<PathBuf>,
    pub exe: Option<PathBuf>,
    pub driver: String,
    pub driver_so: Option<PathBuf>,
    pub multiblock: bool,
    pub gamepad: crate::gamepad::GamepadConfig,
}

/// Reads `victory/launcher.cfg` written by `LauncherActivity`.
pub fn read_launcher_cfg(path: &Path) -> LauncherCfg {
    let mut cfg = LauncherCfg {
        game_dir: None,
        exe: None,
        driver: "System Adreno Vulkan".to_owned(),
        driver_so: None,
        multiblock: true,
        gamepad: crate::gamepad::GamepadConfig::default(),
    };
    let Ok(text) = fs::read_to_string(path) else {
        return cfg;
    };
    for line in text.lines() {
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let v = v.trim();
        match k.trim() {
            "game_dir" if !v.is_empty() => cfg.game_dir = Some(PathBuf::from(v)),
            "exe" if !v.is_empty() => cfg.exe = Some(PathBuf::from(v)),
            "driver" if !v.is_empty() => cfg.driver = v.to_owned(),
            "driver_so" if !v.is_empty() => cfg.driver_so = Some(PathBuf::from(v)),
            "multiblock" => cfg.multiblock = !v.eq_ignore_ascii_case("false"),
            "gamepad_enabled" => cfg.gamepad.enabled = !v.eq_ignore_ascii_case("false"),
            "hud_enabled" => cfg.gamepad.show_hud = !v.eq_ignore_ascii_case("false"),
            "gamepad_opacity" => {
                if let Ok(pct) = v.parse::<f32>() {
                    cfg.gamepad.opacity = (pct / 100.0).clamp(0.20, 1.0);
                }
            }
            "gamepad_scale" => {
                if let Ok(pct) = v.parse::<f32>() {
                    cfg.gamepad.scale = (pct / 100.0).clamp(0.75, 1.30);
                }
            }
            _ => {}
        }
    }
    cfg
}

/// Live handle to the background guest execution worker thread.
pub struct GuestSession {
    pub status_tag: String,
    live_status: Arc<Mutex<String>>,
    _worker: Option<thread::JoinHandle<()>>,
}

impl GuestSession {
    pub fn probe(config_path: &Path, titles_dir: &Path, cache_dir: &Path, log_path: &Path) -> Self {
        let cfg = read_launcher_cfg(config_path);
        append_log(
            log_path,
            &format!(
                "=== VIXemu session start (native_fexcore={}, multiblock={}, driver={}) ===",
                has_native_fexcore(),
                cfg.multiblock,
                cfg.driver
            ),
        );

        let exe_path = cfg
            .exe
            .filter(|p| p.is_file())
            .or_else(|| cfg.game_dir.as_deref().and_then(find_first_exe))
            .or_else(|| find_first_exe(titles_dir));

        let (label, pe_bytes) = match exe_path {
            Some(path) => {
                let name = path
                    .file_name()
                    .map_or_else(|| "TITLE.EXE".into(), |n| n.to_string_lossy().into_owned());
                append_log(log_path, &format!("Selected executable: {}", path.display()));
                match fs::metadata(&path) {
                    Ok(m) if m.len() <= MAX_EXE_BYTES => match fs::read(&path) {
                        Ok(b) => (name, b),
                        Err(err) => {
                            append_log(log_path, &format!("Failed reading {name}: {err}"));
                            return Self::idle("EXE:READERR");
                        }
                    },
                    Ok(m) => {
                        append_log(log_path, &format!("{name} exceeds PE cap ({} B)", m.len()));
                        return Self::idle("EXE:TOOBIG");
                    }
                    Err(err) => {
                        append_log(log_path, &format!("Cannot stat {name}: {err}"));
                        return Self::idle("EXE:ERR");
                    }
                }
            }
            None if has_native_fexcore() => {
                append_log(log_path, "No game .exe selected; running built-in x86-64 self-test");
                ("SELFTEST".into(), build_selftest_pe())
            }
            None => {
                append_log(log_path, "No game .exe found; running Vulkan host mode");
                return Self::idle("EXE:NONE");
            }
        };

        let initial_tag = format!("{label}:STARTING");
        let live_status = Arc::new(Mutex::new(initial_tag.clone()));
        let status_clone = Arc::clone(&live_status);
        let cache_dir = cache_dir.to_path_buf();
        let log_path = log_path.to_path_buf();
        let game_dir = cfg.game_dir;
        let multiblock = cfg.multiblock;

        let worker = thread::Builder::new()
            .name("vixemu-guest".into())
            .spawn(move || {
                run_guest_main(
                    &label,
                    &pe_bytes,
                    game_dir,
                    &cache_dir,
                    &log_path,
                    multiblock,
                    &status_clone,
                );
            })
            .ok();

        Self {
            status_tag: initial_tag,
            live_status,
            _worker: worker,
        }
    }

    pub fn current_status(&self) -> String {
        self.live_status
            .lock()
            .map(|s| s.clone())
            .unwrap_or_else(|_| self.status_tag.clone())
    }

    fn idle(tag: &str) -> Self {
        Self {
            status_tag: tag.to_owned(),
            live_status: Arc::new(Mutex::new(tag.to_owned())),
            _worker: None,
        }
    }
}

fn append_log(log_path: &Path, line: &str) {
    // One handle for the run: opening, appending and closing per line costs a
    // syscall pair on every printed line, and the log is the hot path when a
    // milestone turns tracing on.
    static FILE: Mutex<Option<(PathBuf, std::fs::File)>> = Mutex::new(None);
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let Ok(mut slot) = FILE.lock() else {
        return;
    };
    if slot.as_ref().map_or(true, |(path, _)| path != log_path) {
        if let Some(parent) = log_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        match OpenOptions::new().create(true).append(true).open(log_path) {
            Ok(file) => *slot = Some((log_path.to_path_buf(), file)),
            Err(_) => return,
        }
    }
    if let Some((_, file)) = slot.as_mut() {
        let _ = writeln!(file, "[{secs}] {line}");
    }
}

fn set_status(slot: &Arc<Mutex<String>>, text: String) {
    if let Ok(mut guard) = slot.lock() {
        *guard = text;
    }
}

#[allow(clippy::too_many_arguments)]
fn dispatch_hle_and_spawn_threads(
    label: &str,
    import_id: u32,
    cpu: &mut CpuContext,
    hle_arc: &Arc<Mutex<HleDispatcher>>,
    tramps: &Arc<Mutex<TrampolineTable>>,
    threads: &Arc<Mutex<ThreadPool>>,
    jit: &Arc<dyn JitBackend>,
    log_path: &Arc<PathBuf>,
    status: &Arc<Mutex<String>>,
    seen_unimpl: &Arc<Mutex<HashSet<u32>>>,
    stop_flag: &Arc<AtomicBool>,
) -> HleStep {
    if stop_flag.load(Ordering::Relaxed) {
        return HleStep::Exit(0);
    }
    let Some(entry) = tramps
        .lock()
        .ok()
        .and_then(|t| t.lookup_by_id(import_id).cloned())
    else {
        append_log(
            log_path,
            &format!("FAULT: unknown trampoline id={import_id} rip={:#x}", cpu.rip),
        );
        return HleStep::Exit(1);
    };

    let args = HleCallArgs {
        rcx: cpu.rcx,
        rdx: cpu.rdx,
        r8: cpu.r8,
        r9: cpu.r9,
        rsp: cpu.rsp,
    };

    let (res, spawned, call_count, active_threads, events_arc, cs_arc) = {
        let Ok(mut hle) = hle_arc.lock() else {
            return HleStep::Exit(1);
        };
        let prev_unimpl = hle.unimplemented_calls;
        let res = if entry.symbol == "GetProcAddress" && args.rdx > 0xFFFF {
            hle.call_count += 1;
            let dll = hle.module_name(args.rcx).to_owned();
            let sym = hle.read_cstr_pub(args.rdx, 128);
            let va = tramps
                .lock()
                .ok()
                .and_then(|mut t| t.get_or_insert(&dll, &sym, &mut hle.vm))
                .unwrap_or(0);
            append_log(
                log_path,
                &format!("[GPA] #{} GetProcAddress({}, {}) -> {:#x}", hle.call_count, dll, sym, va),
            );
            HleOutcome::Return(va)
        } else {
            hle.dispatch(&entry.dll, &entry.symbol, args)
        };
        let watch_va = hle.image_base.wrapping_add(0x74539f6);
        if hle.call_count < 45_000
            && let Ok(cur) = hle.vm.read_u64(watch_va)
        {
            let prev = WATCH_39F6.swap(cur, Ordering::Relaxed);
            if cur != prev {
                let mut b = [0u8; 32];
                let hex = if hle.vm.read_bytes(watch_va, &mut b).is_ok() {
                    b.iter().map(|x| format!("{x:02x}")).collect::<String>()
                } else {
                    String::new()
                };
                let line = format!(
                    "[WATCH39F6] #{} {}!{} changed {prev:#x} -> {cur:#x} bytes={hex} chain={}",
                    hle.call_count,
                    entry.dll,
                    entry.symbol,
                    hle.stack_chain(cpu.rsp, 40),
                );
                if let Ok(mut v) = WATCH_LOG.get_or_init(|| Mutex::new(Vec::new())).lock()
                    && v.len() < 16
                {
                    v.push(line.clone());
                    let text_lo = hle.image_base;
                    let text_hi = hle.image_base.wrapping_add(0x5c0_0000);
                    let mut dumped = 0usize;
                    for idx in 56u64..96u64 {
                        if let Ok(slot) = hle.vm.read_u64(cpu.rsp.wrapping_add(idx * 8))
                            && slot > text_lo + 0x1000
                            && slot < text_hi
                        {
                            let start = slot.saturating_sub(0x100);
                            let mut code = [0u8; 256];
                            if hle.vm.read_bytes(start, &mut code).is_ok() {
                                let chex: String = code.iter().map(|x| format!("{x:02x}")).collect();
                                v.push(format!(
                                    "[WATCHCODE] slot={idx} ret=rva+{:#x} from=rva+{:#x}: {chex}",
                                    slot - hle.image_base,
                                    start - hle.image_base,
                                ));
                                dumped += 1;
                                if dumped >= 2 {
                                    break;
                                }
                            }
                        }
                    }
                }
                append_log(log_path, &line);
            }
        }
        let is_unimpl = hle.unimplemented_calls > prev_unimpl;
        let first_unimpl = is_unimpl
            && seen_unimpl
                .lock()
                .map(|mut s| s.insert(import_id))
                .unwrap_or(false);
        let is_milestone = matches!(
            entry.symbol.as_str(),
            "CreateFileW"
                | "CreateFileA"
                | "CreateFile2"
                | "DStorageGetFactory"
                | "Factory_OpenFile"
                | "Factory_CreateQueue"
                | "Factory_CreateStatusArray"
                | "Factory_SetStagingBufferSize"
                | "D3D12CreateDevice"
                | "D3D12CreateDeviceX"
                | "D3D12ConfigureVirtualMemoryX"
                | "GameInputCreate"
                | "XAudio2Create"
                | "XGameRuntimeInitialize"
                | "XTaskQueueCreate"
                | "XUserAddAsync"
        ) || (entry.symbol == "#1" && entry.dll.eq_ignore_ascii_case("GameInput.dll"));
        if (entry.symbol == "#1" && entry.dll.eq_ignore_ascii_case("GameInput.dll"))
            || entry.symbol == "GameInputCreate"
        {
            POST_GI_TRACE.store(250, Ordering::Relaxed);
        }
        let traced = POST_GI_TRACE
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_sub(1))
            .is_ok();
        // The heartbeat needs a wall clock, and a clock read on every import
        // call is pure overhead: sample it once every 256 calls instead.
        let now_secs = if hle.call_count % 256 == 0 {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0)
        } else {
            0
        };
        let heartbeat = now_secs != 0
            && hle.call_count > 36_000
            && now_secs.saturating_sub(LAST_HB_SECS.load(Ordering::Relaxed)) >= 2
            && LAST_HB_SECS
                .compare_exchange(
                    LAST_HB_SECS.load(Ordering::Relaxed),
                    now_secs,
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                )
                .is_ok();
        let rate = if heartbeat {
            let prev = LAST_HB_CALLS.swap(hle.call_count, Ordering::Relaxed);
            hle.call_count.saturating_sub(prev) / 2
        } else {
            0
        };
        let first_winmain = hle.call_count >= 36_100
            && hle.call_count < 120_000
            && SEEN_WINMAIN
                .get_or_init(|| Mutex::new(HashSet::new()))
                .lock()
                .map(|mut s| s.insert(import_id))
                .unwrap_or(false);
        // Path-taking calls always print: the open that stops the session is one
        // of them, and the bytes it received are what the next patch needs.
        let conv = matches!(
            entry.symbol.as_str(),
            "MultiByteToWideChar" | "WideCharToMultiByte"
        );
        let conv_trace = conv
            && hle.call_count > 36_100
            && CONV_TRACE
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_sub(1))
                .is_ok();
        let read_trace = (entry.symbol == "ReadFile"
            && READ_TRACE
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_sub(1))
                .is_ok())
            || (entry.dll == "dstorage.hle"
                && entry.symbol == "Queue_Submit"
                && DS_SUBMIT_TRACE
                    .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_sub(1))
                    .is_ok());
        let path_api = conv_trace
            || read_trace
            || matches!(
                entry.symbol.as_str(),
                "CreateFileA"
                    | "CreateFileW"
                    | "CreateFile2"
                    | "GetFileAttributesA"
                    | "GetFileAttributesW"
                    | "GetFileAttributesExW"
                    | "FindFirstFileW"
                    | "FindFirstFileExW"
            );
        let str_api = matches!(
            entry.symbol.as_str(),
            "__stdio_common_vsprintf"
                | "__stdio_common_vsprintf_s"
                | "__stdio_common_vsnprintf_s"
                | "__stdio_common_vswprintf"
                | "__stdio_common_vswprintf_s"
                | "GetModuleFileNameA"
                | "GetModuleFileNameW"
                | "GetUserDefaultGeoName"
                | "GetCommandLineA"
                | "GetCommandLineW"
                | "_get_narrow_winmain_command_line"
                | "_get_wide_winmain_command_line"
                | "__p___argv"
                | "__p___wargv"
        );
        let str_trace = str_api
            && hle.call_count > 36_000
            && STR_TRACE
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_sub(1))
                .is_ok();
        let mem_api = matches!(
            entry.symbol.as_str(),
            "memset"
                | "memcpy"
                | "memmove"
                | "strcpy_s"
                | "strcat_s"
                | "wcscpy_s"
                | "wcscat_s"
        );
        let mem_trace = mem_api
            && hle.call_count > 36_000
            && !hle.path_note.is_empty()
            && MEM_TRACE
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_sub(1))
                .is_ok();
        // Late-startup string reads, with the caller's code: the bogus tail is
        // written between two of these calls with no import in between.
        let ret_api = matches!(
            entry.symbol.as_str(),
            "strlen"
                | "wcslen"
                | "strchr"
                | "strrchr"
                | "strncmp"
                | "_strnicmp"
                | "strcmp"
                | "_stricmp"
        );
        let ret_trace = ret_api
            && hle.call_count > 39_300
            && RET_TRACE
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_sub(1))
                .is_ok();
        // The shader-cache verify reads a record and compares it with the
        // object's own keys; the compare that fails is why the worker asserts.
        // Only compares made inside that verifier are printed.
        let cache_cmp = matches!(
            entry.symbol.as_str(),
            "strcmp" | "strncmp" | "memcmp" | "strcpy" | "memcpy"
        ) && {
            let mut ra = [0u8; 8];
            hle.vm.read_bytes(cpu.rsp, &mut ra).is_ok() && {
                let rva = u64::from_le_bytes(ra).wrapping_sub(hle.image_base);
                (0x248_f3f0..0x248_f500).contains(&rva)
            }
        };
        let noted = path_api || str_trace || mem_trace || ret_trace || cache_cmp;
        if hle.call_count <= 64 || first_unimpl || first_winmain || traced || noted || heartbeat || (is_milestone && hle.call_count <= 200_000) {
            let tag = if is_unimpl {
                "UNIMPL"
            } else if is_milestone && hle.call_count > 64 {
                "MILESTONE"
            } else if path_api {
                "PATH"
            } else if cache_cmp {
                "CACHE"
            } else if str_trace {
                "STR"
            } else if mem_trace {
                "MEM"
            } else if ret_trace {
                "RET"
            } else if traced && hle.call_count > 64 {
                "TRACE"
            } else if first_winmain {
                "WINMAIN"
            } else if heartbeat {
                "HB"
            } else {
                "HLE"
            };
            let extra = if cache_cmp {
                let a = hle.read_cstr_pub(args.rcx, 96);
                let b = hle.read_cstr_pub(args.rdx, 96);
                format!(
                    " a={a:?} b={b:?} n={} ahex={} bhex={}",
                    args.r8,
                    hle.hex_bytes_pub(args.rcx, 16),
                    hle.hex_bytes_pub(args.rdx, 16)
                )
            } else if heartbeat {
                format!(" rate={rate}/s")
            } else if traced
                && matches!(entry.symbol.as_str(), "_strnicmp" | "strncmp" | "strcmp" | "_stricmp")
            {
                let s1 = hle.read_cstr_pub(args.rcx, 64);
                let s2 = hle.read_cstr_pub(args.rdx, 64);
                let hex = hle.hex_bytes_pub(args.rcx, 48);
                format!(" s1={s1:?} s2={s2:?} n={} s1hex={hex}", args.r8)
            } else if ret_trace {
                let mut ra = [0u8; 8];
                let ret_va = if hle.vm.read_bytes(cpu.rsp, &mut ra).is_ok() {
                    u64::from_le_bytes(ra)
                } else {
                    0
                };
                let code = if ret_va > 0xc0 {
                    hle.hex_window_pub(ret_va - 0xc0, 0xc0, 0)
                } else {
                    String::new()
                };
                let locals = hle.hex_window_pub(cpu.rsp + 8, 0, 64);
                // The append is a strcat_s into the path buffer whose source
                // string lives in the caller's frame, so each frame slot that
                // holds a readable pointer is shown with the bytes it points at.
                let mut ptrs = String::new();
                for i in 0..10u64 {
                    let mut q = [0u8; 8];
                    if hle.vm.read_bytes(cpu.rsp + 8 + i * 8, &mut q).is_err() {
                        break;
                    }
                    let v = u64::from_le_bytes(q);
                    if v <= 0x1_0000 {
                        continue;
                    }
                    let peek = hle.hex_bytes_pub(v, 16);
                    if peek.is_empty() || peek.starts_with('<') {
                        continue;
                    }
                    ptrs.push_str(&format!(" p{i}={v:#x}:{peek}"));
                }
                format!(
                    " ret={} code={code} locals={locals} ptrs={ptrs} buf={}",
                    hle.addr_label(ret_va),
                    hle.hex_bytes_pub(args.rcx, 32)
                )
            } else if noted {
                let stack_bytes = if mem_trace && !path_api && !str_trace {
                    32
                } else {
                    128
                };
                let stack = hle.hex_window_pub(cpu.rsp, 0, stack_bytes);
                let chain = hle.stack_chain(cpu.rsp, 16);
                format!(
                    " rip={} rsp={:#x} chain={chain} {} stack={stack}",
                    hle.addr_label(cpu.rip),
                    cpu.rsp,
                    hle.path_note
                )
            } else if entry.symbol == "__stdio_common_vsscanf" && !hle.path_note.is_empty() {
                format!(" {}", hle.path_note)
            } else if entry.symbol == "QueryApiImpl" && args.rcx != 0 {
                let mut g = [0u8; 16];
                if hle.vm.read_bytes(args.rcx, &mut g).is_ok() {
                    let d1 = u32::from_le_bytes([g[0], g[1], g[2], g[3]]);
                    let d2 = u16::from_le_bytes([g[4], g[5]]);
                    let d3 = u16::from_le_bytes([g[6], g[7]]);
                    format!(
                        " clsid={d1:08x}-{d2:04x}-{d3:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
                        g[8], g[9], g[10], g[11], g[12], g[13], g[14], g[15]
                    )
                } else {
                    String::new()
                }
            } else {
                String::new()
            };
            append_log(
                log_path,
                &format!(
                    "[{tag}] #{} {}!{}(rcx={:#x}, rdx={:#x}) -> {:?}{extra}",
                    hle.call_count, entry.dll, entry.symbol, args.rcx, args.rdx, res
                ),
            );
        }
        let mut newly_queued = Vec::new();
        while let Some(pt) = hle.pending_threads.pop_front() {
            newly_queued.push(pt);
        }
        (res, newly_queued, hle.call_count, hle.active_threads, Arc::clone(&hle.events), Arc::clone(&hle.cs_locks))
    };

    if call_count <= 32 || (call_count <= 1024 && call_count % 32 == 0) || call_count % 512 == 0 {
        set_status(status, format!("{label}:RUN CALLS:{call_count} TH:{active_threads}"));
    }

    for pt in spawned {
        spawn_guest_worker_thread(
            label.to_owned(),
            pt,
            Arc::clone(hle_arc),
            Arc::clone(tramps),
            Arc::clone(threads),
            Arc::clone(jit),
            Arc::clone(log_path),
            Arc::clone(status),
            Arc::clone(seen_unimpl),
            Arc::clone(stop_flag),
        );
    }

    match res {
        HleOutcome::Return(val) => {
            cpu.rax = val;
            HleStep::Continue
        }
        HleOutcome::WaitEvent { handle, timeout_ms } => {
            let code = match events_arc.wait(handle, Some(Duration::from_millis(u64::from(timeout_ms)))) {
                WaitResult::Signaled | WaitResult::InvalidHandle => 0,
                WaitResult::TimedOut => 0x0000_0102,
            };
            cpu.rax = code;
            HleStep::Continue
        }
        HleOutcome::SleepMs { ms, ret } => {
            thread::sleep(Duration::from_millis(ms));
            cpu.rax = ret;
            HleStep::Continue
        }
        HleOutcome::EnterLock { addr } => {
            cs_arc.enter(addr);
            cpu.rax = 0;
            HleStep::Continue
        }
        HleOutcome::SleepCondVar {
            cv_addr,
            lock_addr,
            timeout_ms,
        } => {
            let ok = cs_arc.sleep_cv(cv_addr, lock_addr, timeout_ms);
            if !ok {
                if let Ok(mut hle) = hle_arc.lock() {
                    hle.last_error = 1460; // ERROR_TIMEOUT
                }
                cpu.rax = 0;
            } else {
                cpu.rax = 1;
            }
            HleStep::Continue
        }
        HleOutcome::ExitThread(code) | HleOutcome::ExitProcess(code) => HleStep::Exit(code),
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_guest_worker_thread(
    label: String,
    pt: PendingThread,
    hle_arc: Arc<Mutex<HleDispatcher>>,
    tramps: Arc<Mutex<TrampolineTable>>,
    threads: Arc<Mutex<ThreadPool>>,
    jit: Arc<dyn JitBackend>,
    log_path: Arc<PathBuf>,
    status: Arc<Mutex<String>>,
    seen_unimpl: Arc<Mutex<HashSet<u32>>>,
    stop_flag: Arc<AtomicBool>,
) {
    let _ = thread::Builder::new()
        .name(format!("vixemu-t{}", pt.tid))
        .spawn(move || {
            // Respect CREATE_SUSPENDED until ResumeThread marks handle active.
            if pt.suspended {
                for _ in 0..200 {
                    let resumed = hle_arc
                        .lock()
                        .map(|h| h.resumed_threads.contains(&pt.handle))
                        .unwrap_or(true);
                    if resumed {
                        break;
                    }
                    thread::sleep(Duration::from_millis(5));
                }
            }
            let stack_bytes = pt.stack_size.max(DEFAULT_STACK_BYTES);
            let spawned = {
                let Ok(mut hle) = hle_arc.lock() else { return };
                let Ok(mut tp) = threads.lock() else { return };
                tp.spawn(&mut hle.vm, stack_bytes).ok()
            };
            let Some(gt) = spawned else {
                append_log(&log_path, &format!("[THREAD] Failed allocating stack/TEB for tid={}", pt.tid));
                return;
            };
            append_log(
                &log_path,
                &format!(
                    "[THREAD] Started guest worker tid={} entry={:#x} param={:#x}",
                    gt.tid, pt.start_va, pt.param
                ),
            );
            let mut ctx = CpuContext {
                rip: pt.start_va,
                rcx: pt.param,
                rsp: gt.initial_rsp,
                gs_base: gt.teb_va,
                ..CpuContext::default()
            };
            let worker_outcome = jit.run_thread_with_hle(&mut ctx, &mut |id, c| {
                dispatch_hle_and_spawn_threads(
                    &label, id, c, &hle_arc, &tramps, &threads, &jit, &log_path, &status, &seen_unimpl, &stop_flag,
                )
            });
            if let Ok(ExitReason::Fault { addr, rip }) = worker_outcome {
                if let Ok(hle) = hle_arc.lock() {
                    let line = format!(
                        "[WORKER FAULT] tid={} addr={:#x} rip={} rsp={:#x} rax={:#x} rcx={:#x} rdx={:#x} r8={:#x} r9={:#x} chain={}",
                        gt.tid,
                        addr,
                        hle.addr_label(rip),
                        ctx.rsp,
                        ctx.rax,
                        ctx.rcx,
                        ctx.rdx,
                        ctx.r8,
                        ctx.r9,
                        hle.stack_chain(ctx.rsp, 16),
                    );
                    append_log(&log_path, &line);
                    let start = rip.saturating_sub(0x40);
                    let mut code = [0u8; 96];
                    if rip >= 0x1_0000 && hle.vm.read_bytes(start, &mut code).is_ok() {
                        let hex: String = code.iter().map(|b| format!("{b:02x}")).collect();
                        append_log(
                            &log_path,
                            &format!(
                                "[WORKER DUMP] tid={} from={} (fault_off=+0x40): {hex}",
                                gt.tid,
                                hle.addr_label(start),
                            ),
                        );
                    }
                }
            }
            if let (Ok(mut hle), Ok(mut tp)) = (hle_arc.lock(), threads.lock()) {
                let _ = tp.exit(gt.tid, &mut hle.vm);
            }
        });
}

fn run_guest_main(
    label: &str,
    pe_bytes: &[u8],
    game_dir: Option<PathBuf>,
    cache_dir: &Path,
    log_path: &Path,
    multiblock: bool,
    status: &Arc<Mutex<String>>,
) {
    let info = match ImageInfo::parse(pe_bytes) {
        Ok(i) => i,
        Err(err) => {
            append_log(log_path, &format!("{label}: invalid x86-64 PE32+: {err}"));
            set_status(status, format!("{label}:BADPE"));
            return;
        }
    };

    let mut hle = HleDispatcher::new(VmBudget::phone(), IoBudget::phone(), Budget::phone());
    if let Some(dir) = &game_dir
        && dir.is_dir()
    {
        for drv in ['G', 'D', 'T', 'C'] {
            hle.mount.mount(drv, dir.clone());
        }
        append_log(log_path, &format!("Mounted G:/D:/T:/C: -> {} (zero-copy pread)", dir.display()));
    }

    let mapped = match map_image(&info, &mut hle.vm) {
        Ok(m) => m,
        Err(err) => {
            append_log(log_path, &format!("{label}: failed mapping PE32+: {err:#}"));
            set_status(status, format!("{label}:MAPERR"));
            return;
        }
    };
    hle.image_base = mapped.base;
    hle.image_size = mapped.size;

    let pages = ((mapped.import_slots.len() as u64 * 16) / 4096 + 2).max(2);
    let mut tramps = match TrampolineTable::new(&mut hle.vm, pages) {
        Ok(t) => t,
        Err(err) => {
            append_log(log_path, &format!("{label}: failed allocating trampolines: {err:#}"));
            set_status(status, format!("{label}:TRAMPERR"));
            return;
        }
    };
    for slot in &mapped.import_slots {
        let _ = tramps.register(&slot.dll, &slot.symbol, true);
    }
    if let Err(err) = tramps.emit_stubs(&mut hle.vm) {
        append_log(log_path, &format!("{label}: failed emitting stubs: {err:#}"));
        set_status(status, format!("{label}:STUBERR"));
        return;
    }
    let mut ds_stub = |sym: &str| tramps.get_or_insert("dstorage.hle", sym, &mut hle.vm).unwrap_or(0);
    let ds_stubs = DStorageStubs {
        com_qi: ds_stub("Com_QueryInterface"),
        com_add_ref: ds_stub("Com_AddRef"),
        com_release: ds_stub("Com_Release"),
        com_missing: ds_stub("Com_Missing"),
        factory_open_file: ds_stub("Factory_OpenFile"),
        factory_create_status_array: ds_stub("Factory_CreateStatusArray"),
        factory_set_staging_size: ds_stub("Factory_SetStagingBufferSize"),
        factory_create_queue: ds_stub("Factory_CreateQueue"),
        status_is_complete: ds_stub("Status_IsComplete"),
        status_get_hresult: ds_stub("Status_GetHResult"),
        queue_enqueue_request: ds_stub("Queue_EnqueueRequest"),
        queue_enqueue_status: ds_stub("Queue_EnqueueStatus"),
        queue_submit: ds_stub("Queue_Submit"),
        queue_close: ds_stub("Queue_Close"),
    };
    let ds_factory_va = hle.init_dstorage_com(&ds_stubs);
    append_log(log_path, &format!("[PREINIT] dstorage_factory={ds_factory_va:#x}"));

    let (relocs, patched) = match load_image_bytes(pe_bytes, &mapped, &mut hle.vm, &tramps) {
        Ok(counts) => counts,
        Err(err) => {
            append_log(log_path, &format!("{label}: failed loading PE bytes: {err:#}"));
            set_status(status, format!("{label}:LOADERR"));
            return;
        }
    };

    // The shader-database check reports only `-1` and then breaks, so what it
    // compared is only visible in front of the instructions that consume it.
    // Each probe runs once, before the verifier has been evaluated for real.
    {
        const CHECK_PROBES: &[(u64, usize, &str)] = &[
            (0x248f425, 3, "record-node"),
            (0x248f43e, 2, "record-vs-key"),
            (0x248f46b, 4, "record-stamp"),
            (0x248f47c, 8, "no-record"),
        ];
        for (rva, len, label) in CHECK_PROBES {
            let va = hle.image_base.wrapping_add(*rva);
            let mut original = [0u8; 8];
            if hle.vm.read_bytes(va, &mut original[..*len]).is_err() || original[0] == 0xCC {
                continue;
            }
            // `int3` followed by NOPs keeps the following code decodable: the
            // trap is stepped over onto the sled, which lands on the next
            // instruction, so the probe never re-enters a translated block.
            let mut sled = vec![0x90u8; *len];
            sled[0] = 0xCC;
            if hle.vm.write_bytes(va, &sled).is_ok() {
                register_probe(va, u64::from_le_bytes(original), *len as u32);
                append_log(
                    log_path,
                    &format!("[PROBE] {label} @rva+{rva:#x} original={:#04x} len={len}", original[0]),
                );
            }
        }
    }

    // Boot workaround: the title compares a stored shader-cache record with
    // its own build key and `__debugbreak()`s when they differ, which is an
    // unrecoverable stop in a console build. The check's result is forced to
    // success so the rest of start-up can be exercised; the probes above still
    // report what the record actually contains.
    {
        const INIT_RESULT_PATCH: (u64, [u8; 3]) = (0x248dc46, [0x31, 0xf6, 0x90]);
        let va = hle.image_base.wrapping_add(INIT_RESULT_PATCH.0);
        let mut original = [0u8; 3];
        if hle.vm.read_bytes(va, &mut original).is_ok()
            && original == [0x48, 0x89, 0xc6]
            && hle.vm.write_bytes(va, &INIT_RESULT_PATCH.1).is_ok()
        {
            append_log(log_path, "[BYPASS] shader-cache init result forced to success");
        }
    }

    {
        if let Ok(mut v) = WATCH_LOG.get_or_init(|| Mutex::new(Vec::new())).lock() {
            v.clear();
        }
        let watch_va = hle.image_base.wrapping_add(0x74539f6);
        let pre_va = hle.image_base.wrapping_add(0x74539e0);
        WATCH_39F6.store(hle.vm.read_u64(watch_va).unwrap_or(0), Ordering::Relaxed);
        let mut pre = [0u8; 64];
        if hle.vm.read_bytes(pre_va, &mut pre).is_ok() {
            let hex: String = pre.iter().map(|b| format!("{b:02x}")).collect();
            let line = format!("[PREINIT] global_39e0@{pre_va:#x}: {hex}");
            if let Ok(mut v) = WATCH_LOG.get_or_init(|| Mutex::new(Vec::new())).lock() {
                v.push(line.clone());
            }
            append_log(log_path, &line);
        }
        // Reset per-run trace budgets.
        READ_TRACE.store(32, Ordering::Relaxed);
        DS_SUBMIT_TRACE.store(40, Ordering::Relaxed);
        if let Some(dir) = &game_dir
            && let Ok(rd) = fs::read_dir(dir)
        {
            let mut names: Vec<String> = rd
                .flatten()
                .map(|e| {
                    let n = e.file_name().to_string_lossy().into_owned();
                    let sz = e.metadata().map(|m| if m.is_dir() { "DIR".to_owned() } else { format!("{}B", m.len()) }).unwrap_or_default();
                    format!("{n}({sz})")
                })
                .collect();
            names.sort();
            names.truncate(40);
            let line = format!("[GAMEDIR] {}", names.join(", "));
            if let Ok(mut v) = WATCH_LOG.get_or_init(|| Mutex::new(Vec::new())).lock() {
                v.push(line.clone());
            }
            append_log(log_path, &line);
        }
    }

    let mut threads = ThreadPool::new();
    match load_tls_template(&mapped, &mut hle.vm) {
        Ok(Some(mut tls)) => {
            let raw_len = tls.template.raw_data.len();
            let raw_epoch = if raw_len >= 8 {
                u32::from_le_bytes(tls.template.raw_data[4..8].try_into().unwrap_or([0; 4]))
            } else {
                0
            };
            let mut epoch_fallback = false;
            if raw_epoch == 0 {
                if tls.template.raw_data.len() < 8 {
                    tls.template.raw_data.resize(8, 0);
                }
                // MSVC `_Init_thread_epoch` at [tls_block + 0x4] must start at INT_MIN
                // (0x8000_0000) so C++11 magic-static guards (`$TSS0 == 0`) run once.
                tls.template.raw_data[4..8].copy_from_slice(&0x8000_0000u32.to_le_bytes());
                epoch_fallback = true;
            }
            let head_len = tls.template.raw_data.len().min(32);
            let head_hex: String = tls.template.raw_data[..head_len]
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            let mut cbs = Vec::new();
            if tls.callbacks_va != 0 {
                for i in 0..8u64 {
                    if let Ok(cb) = hle.vm.read_u64(tls.callbacks_va + i * 8) {
                        if cb == 0 {
                            break;
                        }
                        cbs.push(format!("{:#x}", cb.wrapping_sub(mapped.base)));
                    } else {
                        break;
                    }
                }
            }
            let line = format!(
                "[PREINIT] tls_dir={:#x} raw_len={} zero_fill={} index_va={:#x} cbs=[{}] raw_epoch={:#x} fallback={} head={head_hex}",
                tls.directory_va,
                raw_len,
                tls.zero_fill,
                tls.index_va,
                cbs.join(","),
                raw_epoch,
                epoch_fallback,
            );
            if let Ok(mut v) = WATCH_LOG.get_or_init(|| Mutex::new(Vec::new())).lock() {
                v.push(line.clone());
            }
            append_log(log_path, &line);
            threads.set_tls_template(tls.template);
        }
        Ok(None) => {
            append_log(log_path, "[PREINIT] tls_dir=none");
        }
        Err(err) => {
            append_log(log_path, &format!("[PREINIT] tls_dir load error: {err:#}"));
        }
    }
    let main_thread = match threads.spawn(&mut hle.vm, DEFAULT_STACK_BYTES) {
        Ok(t) => t,
        Err(err) => {
            append_log(log_path, &format!("{label}: failed spawning main thread: {err:#}"));
            set_status(status, format!("{label}:THREADERR"));
            return;
        }
    };
    hle.main_tid = main_thread.tid;

    let fex_cfg = FexConfig {
        host_page_size: REQUIRED_PAGE_SIZE,
        multiblock,
        code_cache_dir: cache_dir.join("fex-cache"),
    };
    let jit_box = match create_backend(fex_cfg) {
        Ok(j) => j,
        Err(err) => {
            append_log(log_path, &format!("{label}: failed creating JIT backend: {err:#}"));
            set_status(status, format!("{label}:NOJIT"));
            return;
        }
    };
    let jit: Arc<dyn JitBackend> = Arc::from(jit_box);
    let hle_arc = Arc::new(Mutex::new(hle));
    let tramps_arc = Arc::new(Mutex::new(tramps));
    let threads_arc = Arc::new(Mutex::new(threads));
    let log_arc = Arc::new(log_path.to_path_buf());
    let seen_unimpl = Arc::new(Mutex::new(HashSet::new()));
    let stop_flag = Arc::new(AtomicBool::new(false));

    let mut ctx = CpuContext {
        rip: mapped.entry_va,
        rsp: main_thread.initial_rsp,
        gs_base: main_thread.teb_va,
        ..CpuContext::default()
    };

    append_log(
        log_path,
        &format!(
            "Launching {label} on {} | base={:#x} entry={:#x} rsp={:#x} teb={:#x} relocs={} iat={}",
            jit.name(),
            mapped.base,
            mapped.entry_va,
            main_thread.initial_rsp,
            main_thread.teb_va,
            relocs,
            patched
        ),
    );
    set_status(status, format!("{label}:RUN CALLS:0 TH:1"));

    let outcome = jit.run_thread_with_hle(&mut ctx, &mut |id, c| {
        dispatch_hle_and_spawn_threads(
            label, id, c, &hle_arc, &tramps_arc, &threads_arc, &jit, &log_arc, status, &seen_unimpl, &stop_flag,
        )
    });
    stop_flag.store(true, Ordering::Relaxed);

    let (calls, unimpl) = hle_arc
        .lock()
        .map(|h| (h.call_count, h.unimplemented_calls))
        .unwrap_or((0, 0));

    let final_tag = match outcome {
        Ok(ExitReason::ThreadExit { code }) => format!("{label}:OK CALLS:{calls} EXIT:{code}"),
        Ok(ExitReason::NotAttached) => format!("{label}:FEX_STUB"),
        Ok(ExitReason::Fault { addr, rip }) => {
            let last_sym = tramps_arc
                .lock()
                .ok()
                .and_then(|t| t.lookup(rip & !0xFu64).map(|e| format!("{}!{}", e.dll, e.symbol)))
                .unwrap_or_else(|| "guest".to_owned());
            append_log(
                log_path,
                &format!("Guest fault at addr={addr:#x} rip={rip:#x} (last_hle={last_sym})"),
            );
            if let Ok(hle) = hle_arc.lock() {
                let dump_va = |tag: &str, va: u64| {
                    let mut buf = [0u8; 64];
                    if va >= 0x1_0000 && hle.vm.read_bytes(va, &mut buf).is_ok() {
                        let hex: String = buf.iter().map(|b| format!("{b:02x}")).collect();
                        append_log(log_path, &format!("[DUMP] {tag}@{va:#x}: {hex}"));
                    }
                };
                let label = |va: u64| hle.addr_label(va);
                append_log(
                    log_path,
                    &format!(
                        "[FAULTREGS] rip={} rsp={:#x} rax={} rbx={} rcx={} rdx={} rsi={} rdi={} rbp={} r8={} r9={} r10={} r11={} r12={} r13={} r14={} r15={} chain={}",
                        label(ctx.rip),
                        ctx.rsp,
                        hle.addr_label(ctx.rax),
                        hle.addr_label(ctx.rbx),
                        hle.addr_label(ctx.rcx),
                        hle.addr_label(ctx.rdx),
                        hle.addr_label(ctx.rsi),
                        hle.addr_label(ctx.rdi),
                        hle.addr_label(ctx.rbp),
                        hle.addr_label(ctx.r8),
                        hle.addr_label(ctx.r9),
                        hle.addr_label(ctx.r10),
                        hle.addr_label(ctx.r11),
                        hle.addr_label(ctx.r12),
                        hle.addr_label(ctx.r13),
                        hle.addr_label(ctx.r14),
                        hle.addr_label(ctx.r15),
                        hle.stack_chain(ctx.rsp, 24),
                    ),
                );
                if let Ok(ret_va) = hle.vm.read_u64(ctx.rsp.saturating_sub(8)) {
                    dump_va("ret_m8", ret_va);
                }
                if let Ok(ret_va0) = hle.vm.read_u64(ctx.rsp) {
                    dump_va("ret_0", ret_va0);
                }
                let base = hle.image_base;
                dump_va("worker_478", base.wrapping_add(0x4ffe1b0));
                dump_va("global_e80", base.wrapping_add(0x78f5e80));
                dump_va("post_39e0", base.wrapping_add(0x74539e0));
                dump_va("caller_eb20", base.wrapping_add(0x56eb20));
                dump_va("caller_eb60", base.wrapping_add(0x56eb60));
                dump_va("cfw_8250", base.wrapping_add(0x28c8250));
            }
            format!("{label}:FAULT CALLS:{calls}")
        }
        Ok(other) => format!("{label}:{other:?} CALLS:{calls}"),
        Err(err) => {
            append_log(log_path, &format!("JIT error: {err:#}"));
            format!("{label}:JITERR")
        }
    };

    if let Ok(v) = WATCH_LOG.get_or_init(|| Mutex::new(Vec::new())).lock() {
        for line in v.iter() {
            append_log(log_path, &format!("[TAIL] {line}"));
        }
    }
    append_log(
        log_path,
        &format!("Finished: {final_tag} (total_calls={calls}, unimplemented={unimpl})"),
    );
    set_status(status, final_tag);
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

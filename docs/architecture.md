# Architecture

VIXemu has two hosts over the same portable crates: the original Windows front
end, and the Android APK. They share formats, shader analysis and the GDK
surface; they differ in how guest code is executed and how a frame reaches the
screen.

```
 Windows host                                  Android host
 ────────────                                  ────────────
 user's files (outside repo)                   user's files (outside repo)
        │                                              │
        ├─► victory-pipeline + victory-game            ├─► victory-pipeline + victory-game
        │   (victory-formats, victory-shader)          │   (victory-formats, victory-shader)
        │            │                                 │            │
        │            ▼                                 │            ▼
        │   cache_dir: converted data                  │   cache_dir: converted data
        │            │                                 │            │
 game executable      │                        game executable        │
        │            │                                 │            │
        ▼            │                                 ▼            │
 victory-loader      │                        victory-guest          │
 prepare, map, bind  │                        parse PE32+, mmap 4 KiB│
        │            │                        TEB/TLS/trampolines    │
        │ imports    │                                 │ imports    │
        ▼            │                                 ▼            │
 victory-hle ────────┘                        victory-hle             │
   host Windows calls                           android_dispatch      │
        │ D3D12.X                                     │ D3D12.X      │
        ▼                                             ▼              │
 victory-gpu ─► host D3D12                    victory-gpu ─► Vulkan   │
        │                                             │              │
        │ shaders at pipeline creation                │ shaders at pipeline creation
        ▼                                             ▼              │
 victory-shader ◄─► cache_dir                 victory-shader ◄─► cache_dir
```

On Windows the title's own x86-64 image runs natively, the host's loader binds
its imports to either our HLE or the host's DLLs, and `victory-gpu` performs the
console's D3D12.X objects on host D3D12. On Android the image is x86-64 inside
FEXCore, `victory-guest` lays it out in a 4 KiB guest address space, and
`victory-hle::android_dispatch` answers the imports itself; there is no host
Win32 or D3D12 to pass a call to. The Vulkan backend compiles and draws the
title's shaders, but the guest's command stream is not yet routed into it.

Shaders are translated when the title creates a pipeline, from the bytes it
passes, wherever it loaded them from (executable, archive, memory). Converting
them ahead of time from files is only a warm-up (and, on Android, how the
title's containers get into `<app files>/victory/shaders`).

## Crates

| Crate | Role |
|-------|------|
| `victory-core` | config, asset-policy guard, logging |
| `victory-pe` | read-only PE32+ and import-library analysis; shared by the Windows loader and the Android mapper |
| `victory-loader` | Windows: prepare, map, bind and start the title image |
| `victory-guest` | Android: 4 KiB PE mapping, Win64 trampolines, TEB/TLS/threads, FEXCore JIT bridge, self-test PE |
| `victory-hle` | console API implementations; Windows modules plus the Android dispatcher, memory, I/O, sync, vtable guard and D3D12.X bridge |
| `victory-gpu` | D3D12.X objects, command lists and GPU memory → host D3D12 (Windows) or Vulkan (Android) |
| `victory-shader` | Xbox shader containers → host shaders |
| `victory-formats` | the GPU's texture layouts (sizes, tiling, detiling), BCPack, audio codecs |
| `victory-pipeline` | converter trait, content-addressed cache |
| `victory-game` | the title-specific formats, build identities, hooks |
| `apps/victory` | Windows command-line front end |
| `apps/victory-android` | the Android native host: boot, Vulkan renderer, guest session, HUD, gamepad |
| `android/` | Gradle project and the Java launcher |
| `xtask` | asset-policy check, git hooks |
| `tests/fixtures/hle-probe` | a stand-in "title" (our own code) for loader tests |

Everything except `victory-game` is platform-level and can be tested with any
Xbox Series title.

## Import resolution

On **Windows**, for every `dll!function` the title imports, in order:

1. our implementation in `victory-hle::modules` (always wins);
2. the host's own function, if `HostPolicy` allows that DLL;
3. an export of a DLL the title ships beside its executable, mapped like
   the executable (only DLLs neither of the above serves);
4. a generated stub that names the import when called (`--unimplemented trap`
   breaks into the debugger and aborts; `zero` logs once and returns 0).

`LoadLibrary*` of a console-only DLL we implement (e.g. `xgameruntime.dll`)
returns a pseudo handle; `GetProcAddress` on it finds our functions.
`LoadLibrary*` of a title DLL returns its mapped image, mapping it first if
nothing imports it. By name, as by import, a title gets only host DLLs
`HostPolicy` passes through, and `GetProcAddress` on one returns our override
where import binding would.
`QueryApiImpl` hands out our runtime objects by provider and interface id
(`victory-hle::modules::xgameruntime` lists the areas); online areas answer as
an offline console. Game saves are files under `VICTORY_DATA_DIR`.

Title storage is a drive on the console, and titles build paths on that.
`victory-hle::modules::files` binds every path-taking title import (kernel32 and
the C/C++ runtime) and rewrites paths on a virtual drive to the host folder
behind it; persistent local storage is one such drive over a folder under
`VICTORY_DATA_DIR`. Other paths reach the host unchanged.

An exe's code reaches its static TLS as slot 0; mapped as a DLL it gets another
slot, so the loader redirects those loads (`victory-loader::tls`).
`victory run --execute` installs a crash reporter that names faults as
`module+rva` and unwinds the faulting thread's stack
(`victory-loader::crash`).

On **Android** there is no host DLL table to fall through to. Every import is
bound to a generated ARM64 trampoline; the stub stops FEXCore and calls
`android_dispatch::dispatch(dll, symbol, args)`, which answers the call or logs
it once and returns 0. `GetProcAddress` resolves new names into the same
trampoline table at runtime. File paths go through the same virtual-drive idea,
but reads are positioned `pread` windows over the user's folder: `G:`, `D:`,
`T:` and `C:` all mount on the selected game directory, and no archive is
copied into app storage.

`victory census` shows the Windows classification without running anything (it
does not map title DLLs; `victory run` without `--execute` does).

## Shaders

`victory_shader::ir::build` turns a native program into SSA, one
instruction per machine instruction. `victory_shader::structure` then
removes EXEC: lane masks become per-lane booleans, wave-wide mask tests
become per-lane branches, and vector instructions keep a guard only where
a lane can reach them with its EXEC bit clear. `victory_shader::resource`
traces each descriptor and scalar memory address to the root parameter it
comes from (table, heap, root descriptor or constant). A descriptor a
waterfall loop reads from the first lane (`v_readfirstlane_b32`) is traced
to the per-lane load or choice that gives each lane its own (a mask's
`v_cndmask_b32`, or an if/else whose arms each set it: traced on the paths
the lanes take, from structurisation), and accessed with a non-uniform heap
index in one pass. `victory translate`
runs every shader it finds (containers, SGD5 files) through these and
lists what they cannot handle yet.

`victory-shader` emits DXIL for the Windows D3D12 path. Android cannot consume
DXIL, so `victory-dxil` translates it to SPIR-V in process (`dxil-spirv`) and
the Vulkan backend builds pipelines from the result. The Android host also
accepts DXIL containers dropped into `<app files>/victory/shaders`, which is
how the title's clears reach the phone before its command stream does.
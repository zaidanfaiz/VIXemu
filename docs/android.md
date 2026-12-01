# Android on aarch64: what this port changes, and what is left

The desktop build runs an Xbox Series title by mapping its original x86-64
image into the process and letting the host's own Windows loader and D3D12
driver do the work. Android has neither an x86-64 CPU to run that image on nor
D3D12 to draw with, so the port splits into four layers: a Java launcher, a
native host, a guest CPU/JIT runtime, and an HLE that stands in for Windows and
the GDK. The first three are in the APK today; the fourth is the surface still
being filled in.

| Layer | State | Where |
|---|---|---|
| Launcher | **done** — game folder library, per-game `.exe`, driver picker, self-test, logs, HUD/gamepad settings | `android/app/src/main/java/com/victory/android/LauncherActivity.java` |
| Host | **done** — NativeActivity, Vulkan device and swap chain, frame loop, pipeline cache, HUD, virtual gamepad, custom Vulkan driver | `apps/victory-android` |
| Guest execution | **works for startup** — PE mapping, Win64 trampolines, TEB/TLS, guest threads and FEXCore JIT in process; reaches `WinMain` | `crates/victory-guest`, `victory-pe` |
| HLE | **partial** — Win32/UCRT/CRT, virtual memory, sync, streaming files, GDK startup objects and guarded `D3D12.X` creation stubs | `crates/victory-hle/src/android_*` |
| Graphics | **partial** — the Vulkan backend translates and draws the title's shaders from a host plan; the title's `D3D12.X` command stream is not connected to it | `victory-gpu/src/vulkan`, `victory-hle/src/android_d3d12.rs` |
| Desktop path | unchanged — `victory-loader` maps the image natively on Windows and `victory-gpu` uses host D3D12 | `crates/victory-loader`, `apps/victory` |

Two facts shape everything below. FEXCore requires **4 KiB kernel pages**, so a
16 KiB-page device cannot run a title at all. And the HLE is not a port of the
Windows modules: Android has no Win32 to pass calls through to, so
`android_dispatch.rs` implements the import surface itself.

## One-time setup

Android Studio's SDK Manager installs the SDK, NDK (side by side, r27 or newer)
and a JDK 17+. Without Android Studio, `sdkmanager` is enough:

```bash
sdkmanager "platforms;android-35" "build-tools;35.0.0" "platform-tools" "ndk;27.2.12479018"
```

Then, once per checkout:

```bash
rustup target add aarch64-linux-android
```

`.cargo/config.toml` already names the linker and the 16 KB page-size flags for
`aarch64-linux-android`; `scripts/android/env.ps1` and `scripts/android/env.sh`
put the NDK's `clang` on `PATH` and set `CC_…`/`AR_…` for crates with C code.

## Build

FEXCore is not vendored. The script clones FEX-Emu, cross-compiles
`BUILD_FEXCORE_ONLY` for `arm64-v8a` with Ninja, compiles
`crates/victory-guest/cpp/fex_shim.cpp` against it, and copies every static
archive into an output directory outside the repository:

```powershell
.\scripts\build-fexcore-android.ps1 `
    -Ndk C:\path\to\android-ndk-r27c `
    -FexSourceDir D:\src\FEX `
    -BuildDir D:\src\fex-android-build `
    -OutDir D:\src\fex-android-out

$env:VICTORY_FEXCORE_DIR = 'D:\src\fex-android-out'
```

`victory-guest/build.rs` looks for `libFEXCore.a` and
`libvixemu_fex_shim.a` there and links every other archive it finds, so a
missing or partial directory is a warning and a stub build, not a broken link.
The stub backend still lets the Vulkan host and the self-test run; a title
reports `FEX_STUB`.

Then build and package the app:

```powershell
.\scripts\build-android.ps1 -Assemble
.\scripts\build-android.ps1 -Assemble -Install     # and adb install -r
```

Linux and macOS:

```bash
scripts/build-android.sh --assemble
scripts/build-android.sh --assemble --install
```

What the script does, and what can be run by hand:

```bash
# 1. the native library
cargo build --release -p victory-android --target aarch64-linux-android

# 2. stage it next to the manifest
cp target/aarch64-linux-android/release/libvictory_android.so \
   android/app/src/main/jniLibs/arm64-v8a/

# 3. the APK
cd android && ./gradlew assembleDebug        # or assembleRelease
```

After staging, the script checks what a device would check:

* every `LOAD` segment is 16 KB aligned (Android 15 / Play Store);
* `android_main` and `ANativeActivity_onCreate` are exported (a stripped
  library without the latter makes `NativeActivity` crash);
* no unresolved `FEXCore`, `vixemu_fex_`, `fmt`, `XXH` or `cephes` symbols
  (a `dlopen` failure on the phone otherwise);
* `libc++_shared.so` is staged only when the ELF says it is `NEEDED`.

Signing a release build is environmental, so no key material lives here:

```powershell
$env:VICTORY_KEYSTORE          = 'C:\Users\me\victory.jks'
$env:VICTORY_KEYSTORE_PASSWORD = '…'
$env:VICTORY_KEY_ALIAS         = 'victory'
$env:VICTORY_KEY_PASSWORD      = '…'
.\scripts\build-android.ps1 -Assemble -Release
```

## Checking the port without an APK

The whole workspace type-checks for `aarch64-linux-android` except the Windows
command line front end, which is not part of the app: its `translate --validate`
loads `dxil.dll` and its `--pipelines` creates D3D12 pipelines, and neither has
a meaning on a phone.

```bash
cargo check --workspace --exclude victory --target aarch64-linux-android
```

## The launcher

`LauncherActivity` is the app's real entry point. It is Java, and deliberately
does no execution or rendering: it selects and remembers what the native side
should open.

1. **Games.** A game folder is added through the system picker or by a path; it
   is scanned for `.exe` files, shown with a cover if one is found, and
   remembered in `SharedPreferences`. Multiple folders and per-folder games are
   a list, not one slot.
2. **Launch.** The selected folder and `.exe`, the driver choice, the FEXCore
   multiblock flag and the gamepad/HUD options are written to
   `<files>/victory/launcher.cfg`, then `android.app.NativeActivity` starts.
3. **Self-Test.** Starts the native activity without a game. The host runs a
   built-in x86-64 PE through `victory-guest` (imports, trampolines, TEB/TLS,
   HLE dispatch) and the Vulkan frame loop, so the plumbing is diagnosable
   without a dump.
4. **Settings.** System Adreno Vulkan or an imported Turnip `.so`/`.zip`;
   multiblock; gamepad on/off, HUD on/off, opacity and scale; log viewer and
   export.
5. **About.** Device model, Android API, kernel page size, Vulkan version,
   active driver and the size of the log.

The page size line is not decoration: a 16 KiB-page device will start the app
and draw the host frame, but FEXCore refuses to start a title.

## What the native app does

There is no Kotlin, but there is Java for the launcher; everything below it is
`libvictory_android.so`. `boot.rs` installs the environment before any crate
reads it, starts the logcat logger and the in-app log, and reports the layers.
Then `android_main`:

1. creates the Vulkan instance, the `VK_KHR_android_surface` on the activity's
   `ANativeWindow`, the device, the swap chain and the render pass;
2. publishes the phone's subgroup size to `victory-shader`
   (`set_host_max_wave`), because the translator's wave-size assumption is a
   desktop default otherwise;
3. loads and saves a Vulkan pipeline cache under the cache directory, which is
   the Android counterpart of `victory warm`'s cache;
4. loads the title's containers from `<files>/victory/shaders` if present, and
   builds the fill and, when the image has one, the four-target pass;
5. uploads the texture / synthetic vertex texel buffer and creates the HUD and
   virtual-gamepad overlay;
6. starts `GuestSession`, which reads `launcher.cfg`, picks a title folder,
   mounts it and runs the guest on its own thread;
7. draws every frame, updates the HUD from the guest's live status, rebuilds
   the swap chain on a real resize, and writes a line when something cannot be
   drawn.

Input is read even while nothing consumes it: Android stops delivering
`InputAvailable` until the queue is drained. The virtual gamepad translates
touch/key events into a gamepad state that is drawn on the HUD; the title's own
GameInput path is HLE, not wired to this state yet. The EXIT button (or Back)
returns to the launcher.

A custom Turnip driver is loaded with `ash::Entry::load_from` when selected; if
it fails, the host logs the error and falls back to the system Vulkan loader
rather than failing the launch.

## Guest execution

`victory-guest` is the Android counterpart of `victory-loader`. It does not use
the Windows PE loader; it lays the image out itself in a 4 KiB guest address
space:

* `victory-pe` parses PE32+ (machine, sections, imports, TLS, relocations).
* `pe_map.rs` reserves and commits the image at its preferred base (or the
  first free 64 KiB-aligned range), copies sections, applies `DIR64`
  relocations and returns every IAT slot that needs a trampoline.
* `trampoline.rs` emits per-import ARM64 stubs. Each stub carries an import id;
  the FEXCore shim stops on it and calls back into Rust, which dispatches to the
  Android HLE and writes `rax` before resuming. `GetProcAddress` adds a symbol
  to the same table at runtime.
* `teb.rs` allocates each guest thread's stack, TEB, 64 KiB TLS region and PEB,
  fills the Win64 TEB fields (`gs:[0x30]` self pointer, stack bounds, TID, TLS
  array, PEB), and caps the pool at 32 threads.
* `fex.rs` configures FEXCore: 64-bit mode, optional multiblock, AVX/AVX2 via
  NEON, a 128 KiB call/return stack, x86-64 GDT descriptors, and a synchronous
  exception handler. A guest fault returns `addr` and `rip` instead of taking
  the process down.
* `guest.rs` in the app owns the session: it reads `launcher.cfg`, finds the
  `.exe`, mounts `G:`, `D:`, `T:` and `C:` on that folder, maps the image,
  emits trampolines, spawns the main thread, starts the JIT, and turns every
  `CreateThread` into a real host thread with its own TEB and FEXCore state.

The main thread and every worker run FEXCore concurrently; `CreateThread` /
`ResumeThread` / `ExitThread` are HLE calls, and the worker waits for
`CREATE_SUSPENDED` to be cleared before it starts translating. When the main
thread exits, the stop flag is set and workers stop on their next HLE call.

The runtime log carries the executable, base, entry, stack and TEB addresses,
relocation/IAT counts, thread starts, a heartbeat after the startup threshold,
the first call through every unimplemented import, startup milestones
(`CreateFile*`, `GameInputCreate`, `D3D12CreateDevice*`, `XAudio2Create`,
`XGameRuntimeInitialize`, `XTaskQueueCreate`, `XUserAddAsync`), and on a fault
the 64-byte register context plus the last HLE import.

## The HLE surface

`android_dispatch.rs` is a single import dispatcher because Android has no
`LoadLibrary`/`GetProcAddress` to hand a call to Windows for. Its coverage, by
area:

| Area | What is answered |
|---|---|
| Process / thread / module | `ExitProcess`, `ExitThread`, `CreateThread`, `ResumeThread`, priorities and affinity, `GetCurrent*`, `GetModuleHandle*`, `LoadLibrary*`, `FreeLibrary`, `GetCommandLine*`, `GetModuleFileName*` |
| Timing | `Sleep`, `SwitchToThread`, tick/time, `GetSystemTimeAsFileTime`, CRT `_time*` |
| CRT / UCRT | `str*`, `wcs*`, `_str*`, `mem*`, `v*printf`/`v*sprintf` formatting, `strtok_s`, `_stricmp`/`_strnicmp`, multibyte/wide conversion, heap wrappers, UCRT global page (`__p__commode`, `__p__fmode`, `__p___argc`, `__p___argv`, `__p___wargv`, `__p__environ`, `__p__wenviron`) |
| Virtual memory | `VirtualAlloc`/`VirtualFree`/`VirtualProtect`, `XMem*`, over a bounded 4 KiB `VirtualMemory`; region backing is real `mmap`/`mprotect` on Android |
| Sync | events, semaphores, mutexes, critical sections (recursive), SRW locks, condition variables, `WaitForSingleObject*`, `WaitForMultipleObjects`; waits and sleeps release the HLE mutex |
| Files | `CreateFile*`, `ReadFile`/`WriteFile`, `SetFilePointer`, `GetFileSize*`, `GetFileAttributes*`, `FindFirstFile*`/`FindNextFile*`, `DeleteFile*`, `CreateDirectory*`; virtual drives resolve to a host folder and reads use positioned `pread` with an explicit window budget |
| GDK / Xbox | `XGameRuntimeInitialize`, `XTaskQueue*`, `XUser*`, `XGame*`, `QueryApiImpl`, `GameInputCreate`, `XAudio2Create`, `XErrorReport`, `GetPackagesByPackageFamily`, registry calls return `ERROR_FILE_NOT_FOUND` |
| D3D12.X | `D3D12CreateDevice`, `D3D12CreateDeviceX`, `D3D12ConfigureVirtualMemoryX`, debug/factory/serialise stubs; the device is a guarded COM object, and a queue is created in `android_d3d12.rs` |
| Fallback | logs the import once and returns 0; the count is in the final status and the log |

Two mechanisms keep the guest from dying silently. `android_vtable.rs` builds
every COM/vtable through `VtableGuard`: null targets are rejected, unbound
slots become diagnostic stubs, and the table is audited before export. The
dispatcher also special-cases `GetProcAddress` and reports each newly resolved
symbol, because a null IAT entry is otherwise a jump to zero with no name.

What is **not** implemented is the graphics surface: the D3D12.X objects are
metadata and stubs, not a live device. `android_d3d12.rs` has the shape of the
bridge — device, queue, descriptor heap, fence and committed buffer handles,
with an optional `vulkan::Executor` attached — but the dispatcher currently
only creates a queue and returns the generic guarded object. No
`CreateCommittedResource`, PSO, descriptor write or command list from the guest
reaches Vulkan yet. A few startup probes are also specific to the test title:
the `G:` device singleton and `fiDeviceLocal` header are read at fixed guest
addresses in `android_dispatch.rs`, and are marked as such there.

## DXIL to SPIR-V

`victory-shader` turns the console's machine code into DXIL, which is what a
D3D12 host wants and no phone driver accepts. `crates/victory-dxil` closes that
gap with Valve's `dxil-spirv`, the converter Proton runs: one function,
`translate(container) -> Translation`, over the C API, with the C++ built by
CMake for whatever target Cargo is building. The phone runs it in-process;
nothing is translated at build time.

Two host tools come with it, both handled by `scripts/android/env.ps1`:

- **CMake and Ninja.** `dxil-spirv-sys` configures and builds the C++ through
  CMake, and the Visual Studio generator cannot target Android, so the Android
  build runs Ninja (`python -m pip install cmake ninja`).
- **libclang.** The bindings come from bindgen; `env.ps1` finds `libclang` under
  `LIBCLANG_PATH`, an LLVM install, or the Python `clang` package
  (`python -m pip install libclang`).

Three things it cost, worth knowing before touching it again:

- **libc++ instead of libstdc++.** `dxil-spirv-sys` asks every non-Windows link
  for `-lstdc++`, which the NDK does not have. `victory-dxil`'s build script
  gives the link a private directory holding an empty `libstdc++.a` for that
  request and the NDK's `libc++_static.a` and `libc++abi.a` beside it. The
  directory has to be private: the NDK keeps `libc.a` next to those archives,
  the linker searches `-L` before its own sysroot, and pointing at the NDK's
  library directory makes `-lc` resolve to static bionic. That links a second
  copy of libc into the app, whose aux vector is null inside a shared library,
  and the process segfaults in `getauxval` during load before any Rust runs.
- **`shaderDrawParameters`.** A translated vertex stage reads `gl_VertexIndex`
  and `gl_BaseVertex` (D3D's `SV_VertexID` excludes the base vertex), so its
  module carries the `DrawParameters` capability and the device must have the
  feature enabled at creation. `create_device` queries and enables it, and the
  host falls back to the WGSL path on a device that does not have it.
- **The entry point is renamed.** The module's `OpEntryPoint` says `main`
  whatever the DXIL function was called, so naming the pipeline stage after the
  DXIL name fails pipeline creation with nothing more useful than
  `VK_ERROR_UNKNOWN`. `Translation::entry` is read back out of the emitted
  module for that reason.

What it proves on the phone (Galaxy S25 Ultra, Adreno 830): both stages
translate on the first frame, the pipeline builds, and the result presents at 62
fps with the glow the HLSL describes — centre pixel `(182, 26, 217)`,
quarter-point `(144, 21, 171)`, corner `(8, 1, 10)`.

### On this title's own shaders

The dump at hand is the Xbox build. Every `DXIL` part in the executable carries
the Xbox program header, an `XDAT` table, an `XBCH` blob, and where the bitcode
would be the four bytes `NOBC`: the bitcode is stripped and only the native GCN
program is left. That does not block the pipeline — `victory translate` emits
DXIL from the native code, and `victory-dxil` converts that — it only means the
work starts one step earlier:

```powershell
# the title's programs into DXIL, one container each
$env:VICTORY_EMIT_DUMP = 'C:\scratch\dxil'
cargo run --release -p victory -- translate 'D:\GTA6\GTAVI.exe' --list
```

Of the twelve programs in that image, eleven are pixel shaders that read
`SV_Position` and one `float4` varying and write one to four `float4` colours,
binding no resources: they are the engine's render-target clear and copy
shaders. Win32 got 12 emitted, 0 validated (validation needs `dxil.dll` and
D3D12) and all twelve then translated to SPIR-V. The twelfth program is the
vertex stage, and its shape is different — see below.

Drop a container into the app's own directory and the host draws with it:

```bash
adb shell run-as com.victory.android mkdir -p files/victory/shaders
adb shell "run-as com.victory.android sh -c 'cat > files/victory/shaders/title.dxil'" < clear.dxil
```

`apps/victory-android/src/title.rs` takes the first pixel container whose
interface it can feed — a pixel stage, one `float4` colour at location 0 (up to
four for the multi-target clear), no bound resources, and at most one `float4`
varying at location 1 — and the first vertex container that reads its vertices
from a `Buffer` SRV. Both translate on the phone.

When both are present, the fill is drawn with the title's **vertex and pixel**
stages together: the vertex stage runs the title's own fetch from a uniform
texel buffer fed with synthetic vertices, and the pixel stage writes the
frame's clear colour. Without a title vertex container, the host's full-screen
triangle feeds the pixel stage instead. The multi-target clear still uses the
host vertex stage; its pixel stage and four attachments are the title's.

Anything else — a shader that binds textures, a mesh shader — is reported and
skipped, and the host falls back to the shader it ships with. Making those work
is pipeline state and resource binding, not translation.

### Descriptors, and the first texture

The backend's second layer is the one every textured draw needs, and it is
built from the shader's point of view rather than from a hand-written binding
table: `vulkan::reflect` parses the SPIR-V `victory-dxil` emitted, walks each
`OpVariable` through its pointer to the type behind it, and reports the set,
the slot and what kind of descriptor it wants. `vulkan::descriptor` builds the
set layouts from the union over both stages, and the pool from what those
layouts reserve.

Two details cost real time and are worth keeping:

- An array's length operand in `OpTypeArray` is the **id of a constant**, not
  the number. Read as a number it becomes whatever id the compiler happened to
  assign, so a 16-entry bindless table lays out as 6 descriptors and the write
  goes out of bounds later. `Types::length` resolves it through `OpConstant`.
- A runtime array binds as a table with no length at all. Vulkan still wants a
  number, so reflection reports it as unbounded and the layout reserves
  `UNBOUNDED_CAP` (64) — which is also how the title's own descriptor heaps
  arrive, so they describe correctly instead of collapsing to one descriptor.

`vulkan::image` is the resource side: a host-visible staging buffer, a
`TRANSFER_DST | SAMPLED` image, one submit with an `UNDEFINED ->
TRANSFER_DST_OPTIMAL` barrier around the copy and a
`TRANSFER_DST_OPTIMAL -> SHADER_READ_ONLY_OPTIMAL` barrier after it, then the
view and a linear sampler. The host runs the whole path at startup and draws
its result over the title's clear every frame, so the phone proves it:

```
V/victory: victory_android::render: uploaded a sampleable image format=R8G8B8A8_UNORM extent=256x256 texels=65536
V/victory: victory_android: Vulkan host ready width=3120 height=1440
V/victory: victory_android::render: presenting frames=603 fps=60.2 extent=3120x1440 queue=0
```

If a driver refuses any of it, the host logs `the textured draw is off` and
draws the title's clear alone: the frame is never held hostage by the
scaffolding.

### Pipeline state, from a description

A pipeline's shader half comes from the translator; its other half is fixed
state, and a title records that in its PSO description. `vulkan::pipeline`'s
`State` is that description in the form Vulkan wants, and it is built from
D3D12's own numbers rather than from a state the host invented:

- per colour target: format, blend factors and operations for colour and alpha,
  and the write mask;
- the rasterizer: fill mode, cull mode, front face, depth clip;
- the depth test: enable, write, compare;
- topology, primitive restart, and the sample count.

Two translations are worth spelling out because both are silent when wrong.
The front face **flips** (a console's clip space has y up and Vulkan's has it
down, and the host keeps the flip rather than a negative viewport height), so a
PSO that leaves `FrontCounterClockwise` at false becomes
`VK_FRONT_FACE_COUNTER_CLOCKWISE`. And blending is **forced off on integer
targets**: a title leaves `BlendEnable` on over an `R8_UINT` target, both APIs
refuse it at pipeline creation, and taking the description literally loses the
draw. Each target keeps its own blend state for that reason, which is also what
a four-target pass needs.

The host proves the state reaches the driver instead of only compiling: its
textured draw is built from a described state (`SRC_ALPHA` over
`INV_SRC_ALPHA`) with the shader writing 60% alpha, and the captured frame's
tile colour is `(156, 136, 93)` — 60% of the tile's `(242, 174, 11)` over 40% of
the title's `(26, 79, 217)` fill to within a unit per channel. An unblended
pipeline would have written the raw texel.

What `State` cannot express yet is vertex input attributes. This title's vertex
program declares none: its inputs are `gl_VertexIndex`, `gl_InstanceIndex` and
`gl_BaseVertex`, and its vertices arrive through a `Buffer` SRV — an
`OpTypeImage` with `Dim = Buffer`, which Vulkan binds as a *uniform texel
buffer*, not an image. That is why reflection distinguishes
[`Kind::SampledTexelBuffer`] from a 2D image (`Dim = Buffer` versus `Dim = 2D`)
and `vulkan::image::Texels` can hold and bind one. A title that uses real
vertex attributes still needs the attribute path; this one does not.

### The title's own multi-target clear

`PS_ClearMulti4` — the one program of the twelve whose four colour outputs the
host refused — now has somewhere to write. The host builds a render pass with
four `R8G8B8A8_UNORM` attachments, a framebuffer over their views, and the
pipeline's `State` says four targets; the pass clears them, draws the title's
shader over all four, and leaves them in `SHADER_READ_ONLY_OPTIMAL` for the fill
that samples the first one. A frame is therefore two passes: the title's
multi-target clear into attachments of its own, then the title's one-target
clear as the fill with the multi-target result drawn over it.

```
the title's shader runs shader=title-multi4.dxil stage=Pixel varying=true colours=4 words=334
the title's multi-target clear has a pass colours=4 format=R8G8B8A8_UNORM extent=3120x1440
presenting frames=306 fps=61.1 extent=3120x1440 queue=0
```

One thing a phone taught here: the first attempt crashed inside
`vkCmdPipelineBarrier` in the Adreno driver. The barriers were fine; they were
being recorded **before** `vkBeginCommandBuffer`, because the offscreen pass had
been wired in ahead of the function that begins recording. A driver that reads
barriers from a command buffer that is not recording faults on a null, which is
what the tombstone's `fault addr 0xbc` in `qglinternal::vkCmdPipelineBarrier`
was saying.

## What the remaining work takes

### 1. Finishing the startup surface

The guest reaches `WinMain`, then works through the title's own startup: the
`G:` file device, a device virtual table, and path probes. The latest changes
on this edge are a case-insensitive virtual file system, `CreateFile2` /
`FindFirstFileExW`, `GetFileAttributesW`, `strcspn`/`strspn`, and binding the
null `G:` vtable to an adjacent initialised Win32 `fiDeviceLocal` header. The
fault dump (64-byte context at the fault site) is what makes the next one
tractable. This is title-specific reverse engineering at the import/vtable
boundary, not a missing CPU feature.

### 2. A live `D3D12.X` bridge

`android_d3d12.rs` is the right shape but not yet the path. The dispatcher
returns a guarded COM object for `D3D12CreateDevice*` and creates a queue; the
guest's `CreateCommittedResource`, descriptor heap, PSO, root signature, fence,
command allocator, command list and `ExecuteCommandLists` calls still have to
land on `vulkan::Executor` and beat against the same `VtableGuard` rules. That
is the largest single piece between "the title runs" and "the title draws".

### 3. Command lists and descriptor heaps

`victory-gpu::list`'s put-pointer protocol has to land on `VkCommandBuffer`, and
each console heap has to become one update-after-bind descriptor set addressed
by the 2^n-slot index its shaders use. Resource states and barriers then come
from the title's own stream instead of the host's two passes. Without this the
Vulkan backend can draw a host plan, but cannot execute a recorded frame.

### 4. The rest of the platform

Audio (`XAudio2` creation is a stub, no mixer), networking, archives at scale,
guest SEH unwinding, real queries/timing on the GPU, and input from the
launcher's virtual gamepad into GameInput. None of them is a blocker for the
first frame; all of them are blockers for a playable title.

## Snapdragon 8 Elite (Adreno 830) notes

- **Tile-based deferred rendering.** The render pass above clears with
  `LOAD_OP_CLEAR` and stores, which is the cheap case. When real frames arrive,
  avoid mid-pass render target switches, and prefer `DONT_CARE` where the
  contents are overwritten.
- **Subgroup size.** Adreno 830 reports a subgroup size the shader translator
  has to know about; the host publishes it at startup. `victory-shader`'s
  `VICTORY_HOST_WAVE` exists for the desktop path for the same reason.
- **Descriptor and buffer churn.** Mobile drivers recompile when descriptor
  layouts change. `victory warm` and the pipeline cache matter more here than
  on a desktop card.
- **16 KB pages.** Android 15 devices can use 16 KB pages; the linker flags in
  `.cargo/config.toml` and the check in the build script keep the library
  loadable, and `android:extractNativeLibs="false"` keeps it mapped from the
  APK rather than copied. FEXCore still needs the **kernel** page size to be
  4 KiB; the ELF alignment and the guest page size are separate constraints.
- **Thermals and pacing.** `FIFO` present (what the host asks for) keeps the
  app at the panel rate with the fewest frames in flight; three swap chain
  images is the ceiling, because every extra image is memory the title cannot
  have on a phone.
- **Validation layers.** They do not ship on retail devices. Test with the
  desktop Vulkan build of the same code where possible, and treat a clean
  logcat on the phone as the only proof that counts.

## Where to plug the next layer in

`apps/victory-android/src/render.rs` owns the device, the swap chain, the
pipeline and the frame loop. `apps/victory-android/src/guest.rs` owns the
session and the HLE callback. `crates/victory-hle/src/android_dispatch.rs` is
the import surface; `android_d3d12.rs` is the bridge that has to become a live
device; `crates/victory-guest` is the FEXCore/PE side. `boot.rs`'s
`report_layers` line should shrink as each layer lands. Nothing in the portable
crates has to change to get there.
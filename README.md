# VIXemu — an Xbox GDK compatibility layer for Android

An Android host, a Vulkan backend, an x86-64 guest runtime, and a high-level
emulation layer for titles built against the Microsoft GDK for Xbox, grown out
of the Android fork of [VIctory](https://github.com/Marvisak/VIctory). Four
pieces, in three states: the title's own x86-64 code now runs in the APK on
FEXCore, the GDK calls it makes on the way up are answered by our HLE, and the
shaders it ships translate and draw on the phone's Vulkan driver. What does not
exist yet is the bridge between the last two — the title's `D3D12.X` command
stream is not routed into the Vulkan backend — so the picture is still the
host's frame built from the title's shaders, not a frame the title asked for.

It does **not** reach a frame of the title yet. The guest maps, binds its
imports, starts its threads and reaches `WinMain`; it then works through the
title's startup surface - the `G:` file device, its virtual tables and the
first file probes - and stops there. The GPU half translates and draws the
title's shaders, but the backend is driven by a host plan rather than by the
title's command lists.

**This repository contains no game files, code or assets.** Shader containers
and the executable come from your own dump, on your own device, and only the
SPIR-V the translator derives from them is kept anywhere.

## What runs today

| Piece | Where it is |
| --- | --- |
| Android launcher | game-folder library, per-game `.exe`, hardware/vulkan readiness, driver picker, self-test, log viewer and export (`android/.../LauncherActivity.java`) |
| Native host | `NativeActivity`, Vulkan device and swap chain, frame loop, pipeline cache, in-game HUD, virtual gamepad, custom Vulkan driver loading (`apps/victory-android`) |
| x86-64 guest | FEXCore JIT in process, optional and linked from `VICTORY_FEXCORE_DIR`; PE mapping, Win64 trampolines, TEB/TLS, stacks, guest threads (`crates/victory-guest`) |
| HLE | Win32/UCRT/CRT, memory, synchronization, files, GDK startup objects and the first `D3D12.X` creation calls (`crates/victory-hle/src/android_*`) |
| Vulkan backend | DXIL → SPIR-V in process, reflection, descriptor layouts, pipeline state, textures, texel buffers, a four-target pass (`crates/victory-gpu/src/vulkan`) |
| D3D12.X → Vulkan | scaffolding only: device, queue, heap, fence and buffer objects exist behind `android_d3d12.rs`, but the guest still receives a guarded COM stub and no command list reaches Vulkan |

The launcher and the guest are reachable from the APK today. Selecting a title
in the launcher mounts its folder as `G:`, `D:`, `T:` and `C:`, then starts the
native activity; without a title the app offers a built-in x86-64 self-test.

## The Android host and launcher

`LauncherActivity` is the entry point. It is ordinary Java and owns only UI and
file selection; everything that executes or draws is in
`libvictory_android.so`.

* A game folder is picked once (SAF or direct path) and remembered. The
  launcher scans it for an `.exe`, shows the library and writes
  `<files>/victory/launcher.cfg` with the selected folder, executable, driver,
  multiblock setting and gamepad/HUD options.
* Settings select the system Adreno Vulkan driver or an imported Turnip
  `.so`/`.zip`, toggle FEXCore multiblock translation, the on-screen gamepad
  and the HUD, and export `vixemu.log` to Downloads.
* "Self-Test" starts the native activity without a title, so the Vulkan host,
  the guest plumbing and the log path can be checked without a dump.
* The About tab reports the device, Android API, kernel page size, Vulkan
  version and the active driver.

The native activity then installs `VICTORY_DATA_DIR`, `VICTORY_CACHE_DIR` and
`HOME` under the app's private directory, starts logcat logging, creates the
Vulkan device, and starts the guest session on a worker thread. The HUD shows
frame rate, frame time, extent, bindless/timeline support, the driver tag and
the live guest status (`TITLE.EXE:RUN CALLS:...`, a fault, or an exit code).

## The CPU half: FEXCore in process

The title is x86-64 machine code, and an ARM64 phone cannot execute it. The
execution side is [FEX-Emu](https://github.com/FEX-Emu/FEX)'s JIT (MIT), built
without its Linux frontend (`BUILD_FEXCORE_ONLY`) and linked into the APK
statically, with the console's platform supplied by this project instead of by
a kernel.

| | |
| --- | --- |
| x86-64 → ARM64 | FEXCore JIT in process, 64-bit mode, optional multiblock, 4 KiB pages |
| Guest images | PE32+ parsed by `victory-pe`, sections mapped at the preferred base into real `mmap`-backed 4 KiB guest memory, relocations applied, IAT patched |
| Imports | per-import ARM64 trampolines; `GetProcAddress` resolves new symbols at runtime through the same table |
| Threads | Win32 `CreateThread`/`ResumeThread`/`ExitThread` create real guest threads with per-thread TEB, TLS/FLS, stack, argument page and FEXCore call/return stack |
| Faults | FEXCore's synchronous-exception handler reports guest `addr`/`rip`, the last HLE import, the frame's return address and the register context in `vixemu.log` |
| Build switch | without `VICTORY_FEXCORE_DIR` the crate links `StubFexBackend`; the app still builds and the self-test/Vulkan host still run, but a title reports `FEX_STUB` |

The guest needs a 4 KiB kernel page size. A 16 KiB-page Android 15 device
cannot use this path, and the build validates the page size before starting
FEXCore.

## The GDK surface

The Android HLE is a separate dispatcher from the Windows one, because Android
has no Win32 to pass calls through to. It currently answers, at the import
boundary, the parts of startup a title reaches before it has a frame:

* process, thread, module and command-line calls; per-thread TIDs; TLS/FLS;
* the UCRT and CRT string/format/heap/time families, including the wide and
  `_s` variants the title's startup uses;
* `VirtualAlloc`/`VirtualProtect`/`VirtualFree` and the `XMem*` family over an
  explicit 4 KiB virtual-memory budget;
* events, semaphores, mutexes, critical sections, SRW locks and condition
  variables, with waits released outside the HLE lock;
* `CreateFile*`, `FindFirstFile*`, attributes, sizes and directory probes over
  a virtual drive table; reads are positioned `pread`, never whole-archive
  loads;
* the GDK startup objects: `XGameRuntimeInitialize`, `XTaskQueue*`, `XUser*`,
  `GameInputCreate`, `XAudio2Create`, `QueryApiImpl` and guarded COM/`D3D12.X`
  vtable stubs;
* `D3D12CreateDevice`/`D3D12CreateDeviceX` and
  `D3D12ConfigureVirtualMemoryX`, which return a non-null guarded object so
  startup continues.

`android_vtable.rs` wraps every COM table in a checked builder: a slot cannot
be bound to null, an unfilled slot becomes a diagnostic stub, and the table is
audited before it is exported. That is what turned "the guest jumps through a
null virtual-function slot with no log" into a named interface and slot.

What this surface does not do is run the title's graphics. The `D3D12.X`
objects are metadata and guarded stubs; the queue created in
`android_d3d12.rs` is not yet fed the guest's command lists, and no resource,
PSO or descriptor heap the title creates reaches Vulkan.

## The GPU half: the title's shaders, on the phone

Verified on a Galaxy S25 Ultra (`SM-S938W`), Android 17 / SDK 37, Adreno 830,
Vulkan 1.3.284, driver 512.800.64, 3120×1440:

| | |
| --- | --- |
| Vulkan device, swap chain, frame loop | 60–62 fps at 3120×1440, `FIFO` present, pipelined cache persisted |
| DXIL → SPIR-V translation | in process, `dxil-spirv` built into the APK, no PC in the loop |
| The title's shader programs | all 12 in the image translate; the one-target fill pairs its vertex and pixel stages, and the remaining pixel programs (including the four-target clear) build and draw with the host vertex stage |
| Its four-target clear | a four-attachment pass, then sampled back into the frame |
| Descriptor layouts | reflected out of each module's own SPIR-V, bindless and unbounded arrays included |
| Pipeline state | blend, rasterizer, depth, topology and samples translated from the console's D3D12 numbers |
| Textures | upload through a staging buffer, two barriers, a sampler, a reflected set |
| Vertex stage | its `Buffer` SRV binds as a uniform texel buffer fed with synthetic vertices, and draws with the title's pixel stage |

The host still chooses what to draw: the title's one-target and four-target
clear pixel shaders, a full-screen triangle and the synthetic vertex buffer.
Wiring the title's own command stream into that same backend is the missing
step, not a missing shader capability.

## Progress, by subsystem

Percentages are toward the first frame from the title's own command stream, not
toward a playable game; the distance from a frame to playable cannot be
estimated yet.

| Subsystem | Where it is |
| --- | --- |
| x86-64 → ARM64 execution | **70%** — JIT in process, the title's startup executes; instruction coverage and performance unmeasured |
| Guest ↔ host ABI bridge | **75%** — stubs, trampolines, TLS, threads, shadow space, fault attribution; no guest SEH unwinding |
| GDK / Win32 emulation on Android | **35%** — the startup surface above; `D3D12.X` device/queue creation only, no submission or resource path |
| Vulkan backend | **55%** standalone, **~15%** for this project — the title does not feed it yet |
| Loader and files | **45%** — PE mapping and zero-copy reads work; archives at scale, input and audio are not connected |
| Shader translation (DXIL → SPIR-V) | **25%** of the pipeline path — translation and host pipelines work; the title's PSOs and command lists do not reach them |
| D3D12.X → Vulkan bridge | **10%** — object scaffolding and vtable guards; no command lists, resources, barriers or presents |

Overall: **~8% toward the first frame.** The CPU half is no longer the gate;
the gate is the platform surface the executing title talks to.

## Status: a proof of concept

This is a proof of concept, published so the Android-side work is readable and
reusable. It is not a product and it is not on a schedule: it gets worked on
when its author has time, which means there is no roadmap, no support, and no
promise that a given bug gets fixed. Issues and pull requests are welcome, and
they may sit unanswered for a long while. Read it as a worked example of
running a console title's own code and shaders on a phone, not as a port that
is coming.

## Requirements

* An ARM64 Android phone with Vulkan 1.1+ — Adreno 800-series is what this was
  developed and tested against. **A 4 KiB kernel page size is required by
  FEXCore**; check the launcher's About tab or `getconf PAGE_SIZE`.
* Rust: the toolchain is pinned in `rust-toolchain.toml` with the
  `aarch64-linux-android` target (`rustup toolchain install` picks it up).
* The Android NDK (r27c is what this was built with), the Android SDK with
  build-tools/platform 35, and a JDK 17+.
* `cmake` and `ninja` on `PATH` — the DXIL translator and FEXCore are C++ and
  CMake builds them.
* `libclang`, because the translator's bindings are generated. `LIBCLANG_PATH`
  pointing at `clang/native` is enough; `scripts/android/env.ps1` finds the one
  Python's `libclang` wheel installs.
* Optional: a built FEXCore archive set, and a Turnip Vulkan driver if you want
  to override the system one.

## Build

FEXCore is not vendored. Build it once into a directory outside the repository:

```powershell
# clones FEX-Emu, builds BUILD_FEXCORE_ONLY for arm64-v8a into D:\src\fex-android-out
.\scripts\build-fexcore-android.ps1 -Ndk C:\path\to\android-ndk-r27c

# the app build links it when this variable is set
$env:VICTORY_FEXCORE_DIR = 'D:\src\fex-android-out'
```

Then build and package the host:

```powershell
# find the toolchain, build, package
.\scripts\build-android.ps1 -Assemble `
    -Ndk  C:\path\to\android-ndk-r27c `
    -Sdk  C:\path\to\sdk `
    -JavaHome C:\path\to\jdk-21

# and install it on the device adb sees
.\scripts\build-android.ps1 -Assemble -Install -Ndk ... -Sdk ... -JavaHome ...

# debug and trace logging in logcat and vixemu.log
.\scripts\build-android.ps1 -Assemble -Install -Diagnostics -Ndk ...
```

`-Ndk`, `-Sdk` and `-JavaHome` are optional when `ANDROID_NDK_HOME`,
`ANDROID_HOME` and `JAVA_HOME` already point at them. Without
`VICTORY_FEXCORE_DIR` the build still succeeds with the stub JIT backend, which
is useful for the Vulkan host but cannot run a title.

To build the library alone, without the APK:

```powershell
.\scripts\build-android.ps1 -Ndk ... -Sdk ... -JavaHome ...
```

## Install and run

```bash
adb install -r android/app/build/outputs/apk/debug/app-debug.apk
adb shell am start -n com.victory.android/.LauncherActivity
adb logcat -s victory:V
```

The app is `com.victory.android`: a Java launcher, the framework's
`NativeActivity`, and `libvictory_android.so` plus `libc++_shared.so` when the
FEXCore link needs it. In the launcher, add a game folder, pick the `.exe`, and
press play. "Self-Test" runs the built-in x86-64 PE instead, which checks the
guest loop without a dump.

The title's own shaders can still be dropped in, which is optional — without
them the host draws the shader it ships — but it is the point of the GPU half:

```bash
# one shader container per program, from your own dump
adb shell run-as com.victory.android mkdir -p files/victory/shaders

# a pixel stage, given as any .dxil container the translator takes
adb shell "run-as com.victory.android sh -c 'cat > files/victory/shaders/title.dxil'" < clear.dxil

# the four-target clear, if you have it
adb shell "run-as com.victory.android sh -c 'cat > files/victory/shaders/title-multi4.dxil'" < multi4.dxil

# the vertex stage that fetches from a Buffer SRV, if you have it
adb shell "run-as com.victory.android sh -c 'cat > files/victory/shaders/title-vs.dxil'" < vs.dxil
```

Containers come from `victory translate`, which writes the DXIL it emits for
each of the image's programs:

```powershell
$env:VICTORY_EMIT_DUMP = 'C:\scratch\dxil'
cargo run --release -p victory -- translate <path to your dump's executable> --list
```

The host takes the first vertex/pixel pair whose interface it can feed and
reports the rest, so a directory of them is fine. Nothing is uploaded anywhere.

## What you should see

Without a title: the launcher, then the host's frame — a flat fill in the
title's clear colour, pulsing slowly, with a brighter patch where the
four-target pass's output is sampled back into the frame, overlaid by the HUD
and the on-screen gamepad.

With a title: the launcher's play button mounts its folder and starts the guest.
The HUD status moves to `TITLE.EXE:RUN CALLS:<n>`, the log shows the imports,
threads, mounts and milestones, and a fault names the last HLE call and the
guest register context. The title's own frame is not drawn yet.

If a driver refuses part of the GPU path, the host stays up and says which part
is off (`the textured draw is off`, `the title's multi-target pass is off`) and
draws what remains.

## Logs from the device

Everything the native side logs goes to logcat and to
`<app files>/victory/vixemu.log`; the launcher's Settings tab shows the tail
and exports it to Downloads.

```
victory_android: Vulkan host ready width=3120 height=1440
victory_android::guest: === VIXemu session start (native_fexcore=true, multiblock=true, ...) ===
victory_android::guest: Mounted G:/D:/T:/C: -> /storage/.../Games/... (zero-copy pread)
victory_android::guest: Launching GTAVI.exe on fexcore-native | base=... entry=...
victory_android::guest: [THREAD] Started guest worker tid=...
victory_android::guest: Finished: GTAVI.exe:FAULT CALLS:... (total_calls=..., unimplemented=...)
victory_android::render: presenting frames=312 fps=62.2 extent=3120x1440 queue=0
```

The exact call count is in the status line; the guest traces the first calls,
every first-time unimplemented import, startup milestones and a heartbeat once
past the startup threshold. A fault is written with the 64-byte context at the
fault site.

## Tests

```
cargo test -p victory-gpu --lib vulkan::   33 passed
cargo test -p victory-gpu --lib            365 passed, 3 failed, 34 ignored
cargo test -p xtask                        6 passed
cargo check --workspace                    clean
cargo check --workspace --exclude victory --target aarch64-linux-android
                                           clean
cargo xtask policy --staged                every staged file ok
```

The Vulkan tests are the backend's: SPIR-V reflection (uniform buffers, image
and sampler pairs, bindless arrays with their lengths, unbounded runtime
arrays, texel buffers), the descriptor union and unbounded cap, the D3D12 →
Vulkan state translation (every blend factor and operation, all eight
comparison functions, write masks, the front-face flip, integer targets
refusing to blend, four targets becoming four blend attachments), the executor
and synchronization.

The 3 failures are against the Windows D3D12 host — a subsystem this fork does
not touch and cannot reach on Android. They fail on a machine with a D3D12
adapter and skip on one without.

## What is missing

In the order it is being built:

1. **The title's startup surface.** The guest runs to `WinMain` and then stops
   in its own startup: the `G:` file device, its virtual tables and the first
   path probes. Those are the imports and objects being filled in now.
2. **A real `D3D12.X` bridge.** Device, queue, heap and fence objects exist as
   metadata; the guest's `CreateCommittedResource`, PSO creation, descriptor
   writes and command-list recording have to land on `vulkan::Executor`.
3. **Command lists.** `list.rs`'s put-pointer protocol landing on
   `VkCommandBuffer`, which is when the backend stops drawing host passes and
   starts executing recorded ones.
4. **Descriptor heaps** as the title sees them: one update-after-bind set per
   heap, addressed by the 2^n-slot index its shaders use.
5. **Resource states and barriers** driven by the title's own command stream
   instead of this host's two passes.
6. **Archives at scale, audio, networking, guest SEH unwinding** and the parts
   of the GDK surface the title has not reached yet.

Everything up to 5 is the GPU half and is where this fork's work started. 1 is
where the CPU half currently is. On a 16 KiB-page device none of it can run at
all, because FEXCore needs 4 KiB pages.

## Layout

```
apps/victory-android/     the native host: boot, Vulkan renderer, title shaders,
                          guest session, virtual gamepad, HUD
android/                  the Gradle project and the Java launcher
crates/victory-guest/     FEXCore bridge, PE mapping, Win64 trampolines, TEB/TLS,
                          guest threads, self-test PE
crates/victory-hle/       console API: Windows modules plus the Android
                          dispatcher, memory, I/O, sync, vtables, D3D12.X bridge
crates/victory-gpu/vulkan backend: pipelines and PSO state, reflection and
                          descriptor layouts, images, texel buffers, executor
crates/victory-dxil/      DXIL → SPIR-V in process (dxil-spirv, built into the APK)
crates/victory-shader/    the console's shader model: DXIL emission and analysis
crates/victory-formats/   the title's container, texture and program formats
scripts/build-fexcore-android.ps1
                          builds FEXCore for arm64-v8a outside the tree
scripts/android/          toolchain discovery for the NDK/SDK/JDK builds
docs/android.md           what is built, what each missing layer takes, and why
```

The Windows front end (`apps/victory`), loader, and desktop D3D12 path are still
in the tree and still build; they are the reference this port is measured
against.

## Scope, and what this is not

* It runs titles built against the Microsoft GDK for Xbox, from files **you**
  supply. No game data, code, assets or keys are included, referenced or
  fetched, and none are needed to build or run anything here.
* No SDK material is used or distributed. Interface layouts, structure fields
  and enum values are established by reading the title's own calls at its
  import and virtual-call boundaries, and are written down as our own
  understanding of the contract — not copied from documentation or headers.
  A few offsets in the Android startup probes are specific to the title used
  for testing; they are marked in the code and are not a general ABI.
* There is no decryption here, and no dumping tooling: the layer expects files
  that are already readable on your device, and offers no path to making them
  so.
* It is not affiliated with, endorsed by, or connected to the platform vendor,
  and it is not a way to obtain anything you do not already own.

Contributions that break those four lines are not merged, and `cargo xtask
policy` is the machine that enforces the first one.

## Asset policy

The repository holds only source. `cargo xtask policy` is an allowlist — file
types, size limits, no binary signatures, no smuggled data — and it runs on
every commit through `.githooks/pre-commit` (`cargo xtask install-hooks`). Four
files are recorded exceptions with hashes and reasons, in
[docs/asset-policy.md](docs/asset-policy.md). Game data lives outside the tree,
never in it.

## Licence and lineage

GPL-3.0, the licence of the project this forks; see [LICENSE](LICENSE). A fork
of [VIctory](https://github.com/Marvisak/VIctory) by way of
[VIctory-7900XTX](https://github.com/avatarmanz/VIctory-7900XTX); the fork this
tree was taken from is no longer published. The Android host, the FEXCore
guest runtime, the Android HLE, the Vulkan backend and the DXIL translation
path are what this fork adds. Not affiliated with or endorsed by the platform
vendor or any title's developer or publisher; bring your own files.
# The APK shell

This is the packaging half of the Android host; the Rust code is in
`apps/victory-android`, and `docs/android.md` explains what the app does and
what is still missing before a title draws a frame.

The app has a Java launcher (`app/src/main/java/com/victory/android/LauncherActivity.java`)
for the game library, settings, driver picker, self-test and logs. The activity
it starts is the framework's `android.app.NativeActivity`, which loads
`lib/arm64-v8a/libvictory_android.so` and calls its `android_main`; everything
that executes guest code or talks to Vulkan is in that native library. The
launcher writes `<app files>/victory/launcher.cfg` and the native side reads it.

## Build

Gradle does not drive Cargo: the native library is built first and staged next
to this manifest.

```powershell
# from the repository root
.\scripts\build-android.ps1 -Assemble
```

```bash
scripts/build-android.sh --assemble
```

The title's x86-64 code is executed by FEXCore, which is not vendored. Build it
once, outside the repository, and point the app build at the result:

```powershell
.\scripts\build-fexcore-android.ps1 -Ndk C:\path\to\android-ndk-r27c
$env:VICTORY_FEXCORE_DIR = 'D:\src\fex-android-out'
```

Without `VICTORY_FEXCORE_DIR` the library links a stub JIT backend: the
launcher, the Vulkan host and the built-in self-test still run, but a title
stops immediately with `FEX_STUB`.

Opening this folder in Android Studio works too, once
`app/src/main/jniLibs/arm64-v8a/libvictory_android.so` exists; the Gradle build
stops with a message naming the script if it does not.

The shader translator and FEXCore are C++ built through CMake, so the host needs
two tools on `PATH` in addition to the NDK: `cmake` and `ninja`
(`python -m pip install cmake ninja`), plus `libclang` for the translator's
bindings (`python -m pip install libclang`). `scripts/android/env.ps1` finds
libclang and points CMake at the NDK; it stops with the install line if either
tool is missing.

## Run

The launcher is the activity with the MAIN/LAUNCHER intent, so install and open
the app rather than starting `NativeActivity` directly:

```bash
adb install -r app/build/outputs/apk/debug/app-debug.apk
adb shell am start -n com.victory.android/.LauncherActivity
```

Add a game folder, pick the `.exe`, and press play. "Self-Test" runs a built-in
x86-64 PE instead of a title and is the quickest check of the guest and Vulkan
paths.

## Signing

`assembleRelease` produces an unsigned APK unless a keystore is supplied:

```powershell
$env:VICTORY_KEYSTORE          = 'C:\Users\me\victory.jks'
$env:VICTORY_KEYSTORE_PASSWORD = '...'
$env:VICTORY_KEY_ALIAS         = 'victory'
$env:VICTORY_KEY_PASSWORD      = '...'
.\scripts\build-android.ps1 -Assemble -Release
```

Never commit a keystore or its passwords; `android/.gitignore` already excludes
`*.jks`, `*.keystore`, `local.properties` and build output.

## Logs

Everything goes to logcat and to the app's own `vixemu.log` under
`<app files>/victory/`; the launcher's Settings tab shows the tail and exports
it to Downloads.

```bash
adb logcat -s victory:V
```
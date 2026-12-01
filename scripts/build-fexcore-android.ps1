<#
.SYNOPSIS
    Clones and cross-compiles FEXCore (`BUILD_FEXCORE_ONLY=ON`) plus the VIXemu
    C-ABI shim for Android ARM64 (`aarch64-linux-android33`), keeping all FEX
    sources and build outputs outside the VIXemu repository.

.EXAMPLE
    .\scripts\build-fexcore-android.ps1
    $env:VICTORY_FEXCORE_DIR = 'D:\src\fex-android-out'
    .\scripts\build-android.ps1 -Assemble -Install -Diagnostics
#>
[CmdletBinding()]
param(
    [string]$FexSourceDir = 'D:\src\FEX',
    [string]$BuildDir = 'D:\src\fex-android-build',
    [string]$OutDir = 'D:\src\fex-android-out',
    [string]$Ndk,
    [string]$Api = '33'
)

$ErrorActionPreference = 'Stop'

. (Join-Path $PSScriptRoot 'android\env.ps1') -Ndk $Ndk -Api $Api

# Ensure gzip from Git for Windows is available for FEXCore's man-page build step.
$gitUsrBin = 'C:\Program Files\Git\usr\bin'
if ((Test-Path $gitUsrBin) -and ($env:Path -notlike "*$gitUsrBin*")) {
    $env:Path = "$gitUsrBin;$env:Path"
}

$root = Split-Path $PSScriptRoot -Parent
$shimDir = Join-Path $root 'crates\victory-guest\cpp'
$compatHeader = (Join-Path $shimDir 'android_atomic_ref_compat.h') -replace '\\', '/'

if (-not (Test-Path (Join-Path $FexSourceDir 'CMakeLists.txt'))) {
    Write-Host "Cloning FEX-Emu into $FexSourceDir ..."
    New-Item -ItemType Directory -Force -Path (Split-Path $FexSourceDir -Parent) | Out-Null
    & git clone --depth 1 --recurse-submodules --shallow-submodules https://github.com/FEX-Emu/FEX.git $FexSourceDir
    if ($LASTEXITCODE -ne 0) { throw "git clone FEX failed with exit code $LASTEXITCODE" }
}

# Automatically patch FEX CMakeLists for Android cross-compilation and skip desktop Qt Tools.
$rootCmake = Join-Path $FexSourceDir 'CMakeLists.txt'
$rootTxt = Get-Content $rootCmake -Raw
if ($rootTxt -match 'CMAKE_SYSTEM_NAME STREQUAL "Linux"' -and $rootTxt -notmatch 'CMAKE_SYSTEM_NAME STREQUAL "Android"') {
    $rootTxt = $rootTxt -replace 'CMAKE_SYSTEM_NAME STREQUAL "Linux"', '(CMAKE_SYSTEM_NAME STREQUAL "Linux" OR CMAKE_SYSTEM_NAME STREQUAL "Android")'
    Set-Content $rootCmake $rootTxt -NoNewline
}

$toolsCmake = Join-Path $FexSourceDir 'Source\Tools\CMakeLists.txt'
if (Test-Path $toolsCmake) {
    $toolsTxt = Get-Content $toolsCmake -Raw
    if ($toolsTxt -notmatch '^return\(\)') {
        Set-Content $toolsCmake ("return()`r`n" + $toolsTxt) -NoNewline
    }
}

$toolchain = Join-Path $env:ANDROID_NDK_HOME 'build\cmake\android.toolchain.cmake'
if (-not (Test-Path $toolchain)) {
    throw "Android NDK CMake toolchain not found at $toolchain"
}

New-Item -ItemType Directory -Force -Path $BuildDir | Out-Null
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

Write-Host "Configuring FEXCore (BUILD_FEXCORE_ONLY=ON) for arm64-v8a / android-$Api ..."
& cmake -S $FexSourceDir -B $BuildDir -G Ninja `
    "-DCMAKE_TOOLCHAIN_FILE=$toolchain" `
    "-DANDROID_ABI=arm64-v8a" `
    "-DANDROID_PLATFORM=android-$Api" `
    "-DANDROID_STL=c++_static" `
    "-DCMAKE_BUILD_TYPE=Release" `
    "-DBUILD_FEXCORE_ONLY=ON" `
    "-DBUILD_TESTS=OFF" `
    "-DBUILD_TESTING=OFF" `
    "-DTUNE_ARCH=armv8.2-a" `
    "-DTUNE_CPU=none" `
    "-DENABLE_LTO=OFF" `
    "-DENABLE_JEMALLOC=OFF" `
    "-DENABLE_JEMALLOC_GLIBC_ALLOC=OFF" `
    "-DENABLE_CLANG_THIN_LTO=OFF" `
    "-DCMAKE_DISABLE_FIND_PACKAGE_Qt5=ON" `
    "-DCMAKE_DISABLE_FIND_PACKAGE_Qt6=ON" `
    "-DCMAKE_CXX_FLAGS=-include $compatHeader"
if ($LASTEXITCODE -ne 0) { throw "CMake configure for FEXCore failed" }

Write-Host "Building FEXCore + FEXCore_Base + JemallocDummy + static deps ..."
& cmake --build $BuildDir --target FEXCore FEXCore_Base JemallocDummy fmt xxhash cephes_128bit --parallel
if ($LASTEXITCODE -ne 0) { throw "CMake build for FEXCore targets failed" }

# Collect all built static archives (libFEXCore.a, libFEXCore_Base.a, libJemallocDummy.a, libfmt.a, etc.).
$archives = Get-ChildItem -Path $BuildDir -Recurse -Filter '*.a' | Where-Object { $_.Length -gt 0 }
foreach ($a in $archives) {
    Copy-Item -Path $a.FullName -Destination (Join-Path $OutDir $a.Name) -Force
    Write-Host ("  archive: {0} ({1:N1} KB)" -f $a.Name, ($a.Length / 1KB))
}

# Compile the VIXemu C-ABI shim against FEXCore headers into libvixemu_fex_shim.a
$clangxx = Join-Path $env:VICTORY_NDK_BIN 'clang++.exe'
$ar = Join-Path $env:VICTORY_NDK_BIN 'llvm-ar.exe'
$shimObj = Join-Path $BuildDir 'vixemu_fex_shim.o'
$shimLib = Join-Path $OutDir 'libvixemu_fex_shim.a'

Write-Host "Compiling VIXemu FEXCore C-ABI shim ..."
& $clangxx "--target=aarch64-linux-android$Api" -std=c++20 -O2 -fPIC -fno-exceptions `
    "-DARCHITECTURE_arm64=1" `
    "-include" "$shimDir\android_atomic_ref_compat.h" `
    "-I$FexSourceDir\FEXCore\include" `
    "-I$FexSourceDir\External\fmt\include" `
    "-I$FexSourceDir\External\unordered_dense\include" `
    "-I$FexSourceDir\FEXHeaderUtils" `
    "-I$BuildDir\FEXCore\include" `
    "-I$BuildDir\include" `
    "-I$BuildDir\generated" `
    "-I$shimDir" `
    -c (Join-Path $shimDir 'fex_shim.cpp') `
    -o $shimObj
if ($LASTEXITCODE -ne 0) { throw "Compiling fex_shim.cpp failed" }

& $ar rcs $shimLib $shimObj
if ($LASTEXITCODE -ne 0) { throw "Archiving libvixemu_fex_shim.a failed" }

Write-Host ""
Write-Host "FEXCore Android build complete! Output directory: $OutDir"
Write-Host "Run this before building the VIXemu APK:"
Write-Host "    `$env:VICTORY_FEXCORE_DIR = '$OutDir'"
Write-Host "    .\scripts\build-android.ps1 -Assemble -Install -Diagnostics"

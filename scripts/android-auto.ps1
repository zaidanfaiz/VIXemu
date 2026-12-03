# Runs the VIXemu debug build on a connected device without touching the phone.
#
# The launcher UI is skipped entirely: the runtime activity is started directly,
# so a run is exactly one `am start`, one wait, one `am force-stop`, and one log
# pull. That is what makes a batch of ten runs cheaper than one manual run.
#
#   .\scripts\android-auto.ps1                 # install, run once for 45s
#   .\scripts\android-auto.ps1 -Runs 5 -Seconds 60
#   .\scripts\android-auto.ps1 -SkipInstall    # keep the installed build
#
# Requires adb on PATH or in %LOCALAPPDATA%\Android\Sdk\platform-tools.

param(
    [int]$Runs = 1,
    [int]$Seconds = 45,
    [string]$Package = 'com.victory.android',
    [string]$Activity = 'android.app.NativeActivity',
    [string]$Apk = (Join-Path $PSScriptRoot '..\android\app\build\outputs\apk\debug\app-debug.apk'),
    [string]$OutDir = (Join-Path $env:USERPROFILE 'Downloads\Mobile Devices'),
    [switch]$SkipInstall
)

$ErrorActionPreference = 'Stop'

function Find-Adb {
    $cmd = Get-Command adb -ErrorAction SilentlyContinue
    if ($cmd) { return $cmd.Source }
    foreach ($candidate in @(
            (Join-Path $env:LOCALAPPDATA 'Android\Sdk\platform-tools\adb.exe'),
            'C:\platform-tools\adb.exe')) {
        if (Test-Path $candidate) { return $candidate }
    }
    throw 'adb not found (PATH, %LOCALAPPDATA%\Android\Sdk\platform-tools, C:\platform-tools)'
}

# adb hands back raw bytes; going through cmd keeps the log byte-exact instead of
# letting PowerShell re-encode it on the way to disk.
function Invoke-AdbRaw([string]$Adb, [string]$Arguments, [string]$Destination) {
    $line = '"{0}" {1} > "{2}"' -f $Adb, $Arguments, $Destination
    cmd /c $line
    if ($LASTEXITCODE -ne 0) { throw "adb failed ($LASTEXITCODE): $Arguments" }
}

function Invoke-Adb([string]$Adb, [string[]]$Arguments) {
    $out = & $Adb @Arguments 2>&1
    if ($LASTEXITCODE -ne 0) { throw "adb $($Arguments -join ' ') failed: $out" }
    return $out
}

$adb = Find-Adb
$devices = (& $adb devices) | Where-Object { $_ -match "^(?<serial>\S+)\s+device$" }
if (-not $devices) {
    throw 'no device attached: enable USB debugging (or `adb connect <phone-ip>:5555`)'
}
$serial = if ($devices -is [array]) { $devices[0] -replace '\s+device$', '' } else { $devices -replace '\s+device$', '' }
Write-Output "device      $serial"
& $adb -s $serial shell getprop ro.product.model | ForEach-Object { Write-Output "model       $_" }

if (-not $SkipInstall) {
    if (-not (Test-Path $Apk)) { throw "apk not found: $Apk" }
    $sha = (Get-FileHash $Apk -Algorithm SHA256).Hash.Substring(0, 16)
    $size = (Get-Item $Apk).Length
    Write-Output "installing  $size B sha256:$sha..."
    $install = & $adb -s $serial install -r -g $Apk 2>&1
    if ($install -notmatch 'Success') { throw "install failed: $install" }
}

New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

$stamp = Get-Date -Format 'yyyyMMdd_HHmmss'
$results = @()

for ($run = 1; $run -le $Runs; $run++) {
    $name = "VIXemu_log_${stamp}_r$run.txt"
    $dest = Join-Path $OutDir $name
    Write-Output "run $run/$Runs  starting $Package/$Activity"

    & $adb -s $serial shell am force-stop $Package | Out-Null
    & $adb -s $serial shell run-as $Package rm -f files/victory/vixemu.log 2>&1 | Out-Null

    $started = & $adb -s $serial shell am start -W -n "$Package/$Activity" 2>&1
    if ($started -match 'Error') { throw "am start failed: $started" }

    Start-Sleep -Seconds $Seconds

    $alive = & $adb -s $serial shell pidof $Package 2>&1
    & $adb -s $serial shell am force-stop $Package | Out-Null
    Start-Sleep -Milliseconds 400

    Invoke-AdbRaw $adb "-s $serial exec-out run-as $Package cat files/victory/vixemu.log" $dest

    $text = if (Test-Path $dest) { Get-Content $dest -Raw } else { '' }
    $lines = if ($text) { ($text -split "`n").Count } else { 0 }
    $calls = if ($text -match 'CALLS:(\d+)') { [int]$Matches[1] } else { -1 }
    $faults = if ($text) { ([regex]::Matches($text, 'GUEST FAULT')).Count } else { 0 }
    $present = if ($text) { ([regex]::Matches($text, '\[GPU\] present')).Count } else { 0 }
    $faultLine = ''
    if ($text -match '(?m)^.*GUEST FAULT.*$') { $faultLine = $Matches[0].Trim() }
    if ($faultLine.Length -gt 180) { $faultLine = $faultLine.Substring(0, 180) }

    $verdict = if ($faults -gt 0) { 'FAULT' } elseif ($calls -lt 0) { 'NOLOG' } else { 'OK' }

    Write-Output ("run {0}: {1} calls={2} faults={3} present={4} alive={5} -> {6}" -f `
            $run, $verdict, $calls, $faults, $present, ([bool]($alive -match '\d')), $name)
    if ($faultLine) { Write-Output "    $faultLine" }

    $results += [pscustomobject]@{
        Run = $run; Verdict = $verdict; Calls = $calls; Faults = $faults
        Present = $present; Lines = $lines; Log = $dest
    }
}

Write-Output ''
$results | Format-Table -AutoSize | Out-String -Width 200 | Write-Output

<#
.SYNOPSIS
    NFR-4 startup benchmark harness for vima.exe (T8 / T9 / T10).

.DESCRIPTION
    Launches vima.exe with --log-startup-timings and --bench-auto-exit-ms,
    parses structured startup timing metrics from stdout/stderr, checks WebView2
    process count delta (verifying 0 spawned WebView2 processes when unused),
    computes median and p95 statistics, and compares against NFR-4 targets.

.PARAMETER ExePath
    Path to vima.exe. Defaults to .\target\release\vima.exe.

.PARAMETER TargetFile
    Path to the target file to open. If omitted, a small fixed UTF-8 test file
    is created in %TEMP% and cleaned up on exit.

.PARAMETER Runs
    Number of benchmark iterations. Defaults to 30 (warm runs).

.PARAMETER Clean
    If set, passes --clean to vima.exe.

.PARAMETER QuitAfterMs
    Milliseconds before vima.exe auto-exits via --bench-auto-exit-ms. Defaults to 1500.

.PARAMETER OutputJson
    Optional path to write raw run data, summary statistics, and environment metadata as JSON.
#>

[CmdletBinding()]
param(
    [string]$ExePath = ".\target\release\vima.exe",
    [string]$TargetFile = "",
    [ValidateRange(1, 10000)]
    [int]$Runs = 30,
    [switch]$Clean,
    [Alias("BenchAutoExitMs")]
    [ValidateRange(100, 60000)]
    [int]$QuitAfterMs = 1500,
    [string]$OutputJson = ""
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

function Get-WebView2Version {
    $clientGuid = "{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}"
    $regPaths = @(
        "HKLM:\SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\$clientGuid",
        "HKLM:\SOFTWARE\Microsoft\EdgeUpdate\Clients\$clientGuid",
        "HKCU:\SOFTWARE\Microsoft\EdgeUpdate\Clients\$clientGuid"
    )
    foreach ($path in $regPaths) {
        if (Test-Path $path) {
            $props = Get-ItemProperty -Path $path -ErrorAction SilentlyContinue
            if ($null -ne $props -and $props.PSObject.Properties["pv"] -and $props.pv) {
                return [string]$props.pv
            }
        }
    }
    return "unknown"
}

function Get-SystemDpi {
    try {
        if (-not ("VimaBench.NativeMethods" -as [type])) {
            Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
namespace VimaBench {
    public static class NativeMethods {
        [DllImport("user32.dll")]
        public static extern uint GetDpiForSystem();
    }
}
"@ -ErrorAction Stop
        }
        $dpi = [VimaBench.NativeMethods]::GetDpiForSystem()
        if ($dpi -gt 0) {
            return [int]$dpi
        }
    } catch {
        # Fallback to registry if P/Invoke is unavailable
    }

    try {
        $wm = Get-ItemProperty -Path "HKCU:\Control Panel\Desktop\WindowMetrics" -ErrorAction SilentlyContinue
        if ($null -ne $wm -and $wm.PSObject.Properties["AppliedDPI"] -and $wm.AppliedDPI) {
            return [int]$wm.AppliedDPI
        }
    } catch {
        # Ignore
    }
    return 96
}

function Get-NeovimVersion {
    try {
        $out = & nvim --version 2>$null | Select-Object -First 1
        if ($out) {
            return ([string]$out).Trim()
        }
    } catch {
        # Ignore
    }
    return "unknown"
}

function Get-EnvironmentMetadata {
    $os = Get-CimInstance -ClassName Win32_OperatingSystem -ErrorAction SilentlyContinue
    $cpu = Get-CimInstance -ClassName Win32_Processor -ErrorAction SilentlyContinue | Select-Object -First 1
    return [ordered]@{
        timestamp_utc   = (Get-Date).ToUniversalTime().ToString("o")
        os_caption      = if ($os) { $os.Caption.Trim() } else { "Windows" }
        os_version      = if ($os) { $os.Version } else { [System.Environment]::OSVersion.Version.ToString() }
        os_build        = if ($os) { [int]$os.BuildNumber } else { [System.Environment]::OSVersion.Version.Build }
        cpu             = if ($cpu) { $cpu.Name.Trim() } else { "unknown" }
        neovim_version  = Get-NeovimVersion
        webview2_version = Get-WebView2Version
        system_dpi      = Get-SystemDpi
    }
}

function Get-Median {
    param([double[]]$Values)
    $valid = @($Values | Where-Object { $null -ne $_ } | Sort-Object)
    if ($valid.Count -eq 0) { return $null }
    $mid = [int][Math]::Floor($valid.Count / 2)
    if ($valid.Count % 2 -eq 1) {
        return [Math]::Round($valid[$mid], 3)
    }
    return [Math]::Round(($valid[$mid - 1] + $valid[$mid]) / 2.0, 3)
}

function Get-Percentile95 {
    param([double[]]$Values)
    $valid = @($Values | Where-Object { $null -ne $_ } | Sort-Object)
    if ($valid.Count -eq 0) { return $null }
    $idx = [int][Math]::Ceiling(0.95 * $valid.Count) - 1
    if ($idx -lt 0) { $idx = 0 }
    if ($idx -ge $valid.Count) { $idx = $valid.Count - 1 }
    return [Math]::Round($valid[$idx], 3)
}

function Parse-StartupTimings {
    param([string[]]$Lines)

    $result = [ordered]@{
        hwnd_shown_ms  = $null
        attach_sent_ms = $null
        first_flush_ms = $null
        idle_presents  = $null
        first_present_ms = $null
        gpu_ready_ms   = $null
        nvim_spawned_ms = $null
        hw_gpu_ready_ms = $null
        raw_lines      = @()
    }
    # hw_gpu_ready_ms is only printed when `--gpu auto` promoted WARP to hardware.
    $keys = @("hwnd_shown_ms", "attach_sent_ms", "first_flush_ms", "idle_presents", "first_present_ms", "gpu_ready_ms", "nvim_spawned_ms", "hw_gpu_ready_ms")

    foreach ($line in $Lines) {
        if ([string]::IsNullOrWhiteSpace($line)) { continue }
        $trimmed = $line.Trim()

        # Try JSON line first
        if ($trimmed.StartsWith("{") -and $trimmed.EndsWith("}")) {
            try {
                $obj = $trimmed | ConvertFrom-Json -ErrorAction Stop
                $matched = $false
                foreach ($key in $keys) {
                    if ($obj.PSObject.Properties[$key] -and $null -ne $obj.$key) {
                        $result[$key] = [double]$obj.$key
                        $matched = $true
                    }
                }
                if ($matched) {
                    $result.raw_lines += $trimmed
                    continue
                }
            } catch {
                # Not valid JSON; fall through to key=value parsing
            }
        }

        # Key=value or key: value parsing
        $lineMatched = $false
        foreach ($key in $keys) {
            if ($trimmed -match "(?:^|\s)$key\s*[:=]\s*([0-9]+(?:\.[0-9]+)?)") {
                $result[$key] = [double]$Matches[1]
                $lineMatched = $true
            }
        }
        if ($lineMatched) {
            $result.raw_lines += $trimmed
        }
    }

    return $result
}

function Format-Argument {
    param([string]$Arg)
    if ($Arg -match '[\s"]') {
        return '"' + ($Arg -replace '"', '\"') + '"'
    }
    return $Arg
}

# Resolve ExePath
$resolvedExe = Resolve-Path -Path $ExePath -ErrorAction SilentlyContinue
if (-not $resolvedExe) {
    throw "Executable not found: $ExePath"
}
$exeFullPath = $resolvedExe.Path

$createdTempTarget = $false
if ([string]::IsNullOrWhiteSpace($TargetFile)) {
    $TargetFile = Join-Path $env:TEMP "vima_bench_target.txt"
    $sampleContent = "vima startup benchmark target line 1`n日本語テスト行 2 ①※`nline 3`n"
    $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
    [System.IO.File]::WriteAllText($TargetFile, $sampleContent, $utf8NoBom)
    $createdTempTarget = $true
} else {
    $resolvedTarget = Resolve-Path -Path $TargetFile -ErrorAction SilentlyContinue
    if (-not $resolvedTarget) {
        throw "TargetFile not found: $TargetFile"
    }
    $TargetFile = $resolvedTarget.Path
}

try {
    $envMeta = Get-EnvironmentMetadata

    Write-Host "=== vima Startup Benchmark (NFR-4) ===" -ForegroundColor Cyan
    Write-Host ("Executable : {0}" -f $exeFullPath)
    Write-Host ("TargetFile : {0}" -f $TargetFile)
    Write-Host ("Runs       : {0} (Clean={1}, QuitAfterMs={2})" -f $Runs, [bool]$Clean, $QuitAfterMs)
    Write-Host ("OS         : {0} (Build {1})" -f $envMeta.os_caption, $envMeta.os_build)
    Write-Host ("CPU        : {0}" -f $envMeta.cpu)
    Write-Host ("Neovim     : {0}" -f $envMeta.neovim_version)
    Write-Host ("WebView2   : {0}" -f $envMeta.webview2_version)
    Write-Host ("System DPI : {0}" -f $envMeta.system_dpi)
    Write-Host ""

    $runResults = New-Object System.Collections.Generic.List[object]

    for ($i = 1; $i -le $Runs; $i++) {
        $wv2Before = @(Get-Process -Name "msedgewebview2" -ErrorAction SilentlyContinue).Count

        $argList = New-Object System.Collections.Generic.List[string]
        $argList.Add("--log-startup-timings")
        $argList.Add("--bench-auto-exit-ms")
        $argList.Add([string]$QuitAfterMs)
        if ($Clean) {
            $argList.Add("--clean")
        }
        $argList.Add($TargetFile)

        $psi = New-Object System.Diagnostics.ProcessStartInfo
        $psi.FileName = $exeFullPath
        $psi.Arguments = (($argList | ForEach-Object { Format-Argument $_ }) -join " ")
        $psi.UseShellExecute = $false
        $psi.RedirectStandardOutput = $true
        $psi.RedirectStandardError = $true
        $psi.CreateNoWindow = $false
        $psi.StandardOutputEncoding = [System.Text.Encoding]::UTF8
        $psi.StandardErrorEncoding = [System.Text.Encoding]::UTF8

        $proc = New-Object System.Diagnostics.Process
        $proc.StartInfo = $psi

        $sw = [System.Diagnostics.Stopwatch]::StartNew()
        [void]$proc.Start()

        $stdoutTask = $proc.StandardOutput.ReadToEndAsync()
        $stderrTask = $proc.StandardError.ReadToEndAsync()

        $timeoutMs = $QuitAfterMs + 10000
        $midWaitMs = [int][Math]::Min(600, [Math]::Floor($QuitAfterMs / 2))
        $exited = $proc.WaitForExit($midWaitMs)
        $wv2Mid = @(Get-Process -Name "msedgewebview2" -ErrorAction SilentlyContinue).Count
        if (-not $exited) {
            $exited = $proc.WaitForExit($timeoutMs - $midWaitMs)
        }
        $sw.Stop()

        $wv2After = @(Get-Process -Name "msedgewebview2" -ErrorAction SilentlyContinue).Count
        $wv2Delta = [Math]::Max($wv2Mid - $wv2Before, $wv2After - $wv2Before)

        if (-not $exited) {
            try { $proc.Kill() } catch {}
            Write-Warning ("Run {0}/{1}: timed out after {2} ms" -f $i, $Runs, $timeoutMs)
        }

        [void][System.Threading.Tasks.Task]::WaitAll(@($stdoutTask, $stderrTask), 2000)
        $stdoutText = if ($stdoutTask.IsCompleted) { $stdoutTask.Result } else { "" }
        $stderrText = if ($stderrTask.IsCompleted) { $stderrTask.Result } else { "" }

        $allLines = @()
        if ($stdoutText) { $allLines += ($stdoutText -split "`r?`n") }
        if ($stderrText) { $allLines += ($stderrText -split "`r?`n") }

        $parsed = Parse-StartupTimings -Lines $allLines

        $runEntry = [ordered]@{
            run            = $i
            exit_code      = if ($exited) { $proc.ExitCode } else { $null }
            timed_out      = (-not $exited)
            wall_exit_ms   = [Math]::Round($sw.Elapsed.TotalMilliseconds, 3)
            hwnd_shown_ms  = $parsed.hwnd_shown_ms
            attach_sent_ms = $parsed.attach_sent_ms
            first_flush_ms = $parsed.first_flush_ms
            idle_presents  = $parsed.idle_presents
            first_present_ms = $parsed.first_present_ms
            gpu_ready_ms   = $parsed.gpu_ready_ms
            nvim_spawned_ms = $parsed.nvim_spawned_ms
            hw_gpu_ready_ms = $parsed.hw_gpu_ready_ms
            webview2_delta = $wv2Delta
        }
        $runResults.Add([pscustomobject]$runEntry)

        $proc.Dispose()

        $hwndStr = if ($null -ne $parsed.hwnd_shown_ms) { "{0:N2}" -f $parsed.hwnd_shown_ms } else { "-" }
        $attachStr = if ($null -ne $parsed.attach_sent_ms) { "{0:N2}" -f $parsed.attach_sent_ms } else { "-" }
        $flushStr = if ($null -ne $parsed.first_flush_ms) { "{0:N2}" -f $parsed.first_flush_ms } else { "-" }
        $presentStr = if ($null -ne $parsed.first_present_ms) { "{0:N2}" -f $parsed.first_present_ms } else { "-" }
        $gpuStr = if ($null -ne $parsed.gpu_ready_ms) { "{0:N2}" -f $parsed.gpu_ready_ms } else { "-" }
        $spawnStr = if ($null -ne $parsed.nvim_spawned_ms) { "{0:N2}" -f $parsed.nvim_spawned_ms } else { "-" }
        $hwGpuStr = if ($null -ne $parsed.hw_gpu_ready_ms) { " | hw_gpu_ready={0:N2} ms" -f $parsed.hw_gpu_ready_ms } else { "" }
        Write-Host ("Run {0,2}/{1}: HWND={2} ms | attach={3} ms | first_flush={4} ms | first_present={7} ms | gpu_ready={8} ms{10} | nvim_spawned={9} ms | wall={5:N1} ms | WV2_delta={6}" -f `
            $i, $Runs, $hwndStr, $attachStr, $flushStr, $runEntry.wall_exit_ms, $wv2Delta, $presentStr, $gpuStr, $spawnStr, $hwGpuStr)
    }

    $hwndValues   = @($runResults | ForEach-Object { $_.hwnd_shown_ms })
    $attachValues = @($runResults | ForEach-Object { $_.attach_sent_ms })
    $flushValues  = @($runResults | ForEach-Object { $_.first_flush_ms })
    $idleValues   = @($runResults | ForEach-Object { $_.idle_presents })
    $presentValues = @($runResults | ForEach-Object { $_.first_present_ms })
    $gpuValues    = @($runResults | ForEach-Object { $_.gpu_ready_ms })
    $spawnValues  = @($runResults | ForEach-Object { $_.nvim_spawned_ms })
    $hwGpuValues  = @($runResults | ForEach-Object { $_.hw_gpu_ready_ms } | Where-Object { $null -ne $_ })
    $wv2Values    = @($runResults | ForEach-Object { [double]$_.webview2_delta })

    $summary = [ordered]@{
        hwnd_shown_ms = [ordered]@{
            median = Get-Median -Values $hwndValues
            p95    = Get-Percentile95 -Values $hwndValues
            target_warm_ms = 30.0
        }
        attach_sent_ms = [ordered]@{
            median = Get-Median -Values $attachValues
            p95    = Get-Percentile95 -Values $attachValues
            target_warm_ms = 30.0
        }
        first_flush_ms = [ordered]@{
            median = Get-Median -Values $flushValues
            p95    = Get-Percentile95 -Values $flushValues
            target_warm_ms = 100.0
            target_cold_ms = 300.0
        }
        idle_presents = [ordered]@{
            median = Get-Median -Values $idleValues
            p95    = Get-Percentile95 -Values $idleValues
            target = 0
        }
        webview2_delta = [ordered]@{
            max    = ($wv2Values | Measure-Object -Maximum).Maximum
            target = 0
        }
        first_present_ms = [ordered]@{
            median = Get-Median -Values $presentValues
            p95    = Get-Percentile95 -Values $presentValues
        }
        gpu_ready_ms = [ordered]@{
            median = Get-Median -Values $gpuValues
            p95    = Get-Percentile95 -Values $gpuValues
        }
        nvim_spawned_ms = [ordered]@{
            median = Get-Median -Values $spawnValues
            p95    = Get-Percentile95 -Values $spawnValues
        }
    }
    # Only when some run promoted WARP to the hardware device.
    if ($hwGpuValues.Count -gt 0) {
        $summary.hw_gpu_ready_ms = [ordered]@{
            median = Get-Median -Values $hwGpuValues
            p95    = Get-Percentile95 -Values $hwGpuValues
            runs   = $hwGpuValues.Count
        }
    }

    Write-Host ""
    Write-Host "=== Summary vs NFR-4 Tentative Targets ===" -ForegroundColor Cyan

    $tableRows = @(
        [pscustomobject]@{
            Metric        = "HWND shown (ms)"
            Median        = if ($null -ne $summary.hwnd_shown_ms.median) { $summary.hwnd_shown_ms.median } else { "N/A" }
            P95           = if ($null -ne $summary.hwnd_shown_ms.p95) { $summary.hwnd_shown_ms.p95 } else { "N/A" }
            NFR4_Target   = "<= 30 ms (warm)"
            Status        = if ($null -eq $summary.hwnd_shown_ms.median) { "NO_DATA" } elseif ($summary.hwnd_shown_ms.median -le 30.0) { "PASS" } else { "FAIL" }
        },
        [pscustomobject]@{
            Metric        = "nvim_ui_attach sent (ms)"
            Median        = if ($null -ne $summary.attach_sent_ms.median) { $summary.attach_sent_ms.median } else { "N/A" }
            P95           = if ($null -ne $summary.attach_sent_ms.p95) { $summary.attach_sent_ms.p95 } else { "N/A" }
            NFR4_Target   = "<= 30 ms (warm)"
            Status        = if ($null -eq $summary.attach_sent_ms.median) { "NO_DATA" } elseif ($summary.attach_sent_ms.median -le 30.0) { "PASS" } else { "FAIL" }
        },
        [pscustomobject]@{
            Metric        = "First flushed render (ms)"
            Median        = if ($null -ne $summary.first_flush_ms.median) { $summary.first_flush_ms.median } else { "N/A" }
            P95           = if ($null -ne $summary.first_flush_ms.p95) { $summary.first_flush_ms.p95 } else { "N/A" }
            NFR4_Target   = "<= 100 ms warm / <= 300 ms cold"
            Status        = if ($null -eq $summary.first_flush_ms.median) { "NO_DATA" } elseif ($summary.first_flush_ms.median -le 100.0) { "PASS (warm)" } elseif ($summary.first_flush_ms.median -le 300.0) { "PASS (cold)" } else { "FAIL" }
        },
        [pscustomobject]@{
            Metric        = "Idle Presents"
            Median        = if ($null -ne $summary.idle_presents.median) { $summary.idle_presents.median } else { "N/A" }
            P95           = if ($null -ne $summary.idle_presents.p95) { $summary.idle_presents.p95 } else { "N/A" }
            NFR4_Target   = "0 (idle)"
            Status        = if ($null -eq $summary.idle_presents.median) { "NO_DATA" } elseif ($summary.idle_presents.median -eq 0) { "PASS" } else { "WARN" }
        },
        [pscustomobject]@{
            Metric        = "WebView2 process delta"
            Median        = $summary.webview2_delta.max
            P95           = $summary.webview2_delta.max
            NFR4_Target   = "0 (unused)"
            Status        = if ($summary.webview2_delta.max -eq 0) { "PASS" } else { "FAIL" }
        },
        [pscustomobject]@{
            Metric        = "First present (ms)"
            Median        = if ($null -ne $summary.first_present_ms.median) { $summary.first_present_ms.median } else { "N/A" }
            P95           = if ($null -ne $summary.first_present_ms.p95) { $summary.first_present_ms.p95 } else { "N/A" }
            NFR4_Target   = "(info)"
            Status        = if ($null -eq $summary.first_present_ms.median) { "NO_DATA" } else { "INFO" }
        },
        [pscustomobject]@{
            Metric        = "GPU ready (ms)"
            Median        = if ($null -ne $summary.gpu_ready_ms.median) { $summary.gpu_ready_ms.median } else { "N/A" }
            P95           = if ($null -ne $summary.gpu_ready_ms.p95) { $summary.gpu_ready_ms.p95 } else { "N/A" }
            NFR4_Target   = "(info)"
            Status        = if ($null -eq $summary.gpu_ready_ms.median) { "NO_DATA" } else { "INFO" }
        },
        [pscustomobject]@{
            Metric        = "nvim spawned (ms)"
            Median        = if ($null -ne $summary.nvim_spawned_ms.median) { $summary.nvim_spawned_ms.median } else { "N/A" }
            P95           = if ($null -ne $summary.nvim_spawned_ms.p95) { $summary.nvim_spawned_ms.p95 } else { "N/A" }
            NFR4_Target   = "(info)"
            Status        = if ($null -eq $summary.nvim_spawned_ms.median) { "NO_DATA" } else { "INFO" }
        }
    )
    if ($summary.Contains("hw_gpu_ready_ms")) {
        $tableRows += [pscustomobject]@{
            Metric        = "HW GPU ready (ms)"
            Median        = $summary.hw_gpu_ready_ms.median
            P95           = $summary.hw_gpu_ready_ms.p95
            NFR4_Target   = "(info, WARP -> HW)"
            Status        = "INFO ({0}/{1} runs)" -f $summary.hw_gpu_ready_ms.runs, $Runs
        }
    }

    $tableRows | Format-Table -AutoSize

    if (-not [string]::IsNullOrWhiteSpace($OutputJson)) {
        $outDir = Split-Path -Path $OutputJson -Parent
        if ($outDir -and -not (Test-Path $outDir)) {
            New-Item -ItemType Directory -Path $outDir -Force | Out-Null
        }
        $payload = [ordered]@{
            environment = $envMeta
            parameters  = [ordered]@{
                exe_path      = $exeFullPath
                target_file   = $TargetFile
                runs          = $Runs
                clean         = [bool]$Clean
                quit_after_ms = $QuitAfterMs
            }
            summary     = $summary
            runs        = $runResults
        }
        $jsonText = $payload | ConvertTo-Json -Depth 6
        $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
        [System.IO.File]::WriteAllText($OutputJson, $jsonText, $utf8NoBom)
        Write-Host ("Saved JSON results to: {0}" -f $OutputJson) -ForegroundColor Green
    }
} finally {
    if ($createdTempTarget -and (Test-Path $TargetFile)) {
        Remove-Item -Path $TargetFile -Force -ErrorAction SilentlyContinue
    }
}

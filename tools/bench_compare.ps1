<#
.SYNOPSIS
    Time vima's first frame and key presses, optionally against a base build.

.DESCRIPTION
    Each run launches vima.exe with --bench-auto-exit-ms and --bench-keys and
    reads its timings line:
      first_present_ms     process start until the first frame with Neovim
                           content
      first_key_shown_ms   `j` pressed at that frame: process start until the
                           cursor move shows
      idle_key_latency_ms  `j` pressed a second later, with Neovim idle: press
                           until the cursor move shows
    Windows delays frames of a window that is not in the foreground, and of
    every window while the displays are off, so key times are only typing
    latency with the window focused and the screen on; the report says how
    often the window lacked focus.
    With -Base the two builds run alternately and the report shows the
    difference. Nothing fails on a slowdown; the report is for a reviewer.

.PARAMETER Scenario
    clean   nvim --clean
    busy    tools/bench/busy-startup.lua: 30 ms of config work that lets the
            event loop poll, and 40 ms after the first frame
    config  your own Neovim config
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Head,
    [string]$Base = "",
    [ValidateRange(1, 1000)][int]$Runs = 15,
    [ValidateSet("clean", "busy", "config")][string[]]$Scenario = @("clean", "busy"),
    [string]$Nvim = "",
    [string]$Markdown = ""
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$metrics = [ordered]@{
    first_present_ms    = "First frame"
    first_key_shown_ms  = "Key pressed at first frame, shown"
    idle_key_latency_ms = "Key when idle"
}
$builds = [ordered]@{}
if ($Base) { $builds.base = (Resolve-Path $Base).Path }
$builds.head = (Resolve-Path $Head).Path

$target = Join-Path ([IO.Path]::GetTempPath()) "vima_bench_compare.txt"
[IO.File]::WriteAllText($target, "line 1`nline 2`n日本語の行 3`nline 4`n", [Text.UTF8Encoding]::new($false))
$busyConfig = Join-Path $PSScriptRoot "bench\busy-startup.lua"

function Invoke-Vima([string]$exe, [string]$scenario) {
    $psi = [Diagnostics.ProcessStartInfo]::new($exe)
    foreach ($arg in @("--bench-auto-exit-ms", "2500", "--bench-keys")) { $psi.ArgumentList.Add($arg) }
    if ($Nvim) { $psi.ArgumentList.Add("--nvim"); $psi.ArgumentList.Add($Nvim) }
    $psi.ArgumentList.Add("--")
    switch ($scenario) {
        "clean" { $psi.ArgumentList.Add("--clean") }
        "busy" { foreach ($arg in @("-u", $busyConfig, "-i", "NONE")) { $psi.ArgumentList.Add($arg) } }
    }
    $psi.ArgumentList.Add($target)
    $psi.UseShellExecute = $false
    $psi.RedirectStandardOutput = $true
    $proc = [Diagnostics.Process]::Start($psi)
    $out = $proc.StandardOutput.ReadToEndAsync()
    if (-not $proc.WaitForExit(20000)) {
        $proc.Kill()
        throw "$exe did not exit"
    }
    $line = $out.Result -split "`r?`n" | Where-Object { $_.StartsWith("{") } | Select-Object -Last 1
    if (-not $line) { throw "$exe printed no timings" }
    return $line | ConvertFrom-Json
}

function Get-Median([double[]]$values) {
    $sorted = @($values | Sort-Object)
    if ($sorted.Count -eq 0) { return $null }
    $mid = [Math]::Floor($sorted.Count / 2)
    if ($sorted.Count % 2) { return $sorted[$mid] }
    return ($sorted[$mid - 1] + $sorted[$mid]) / 2
}

$samples = @{}
foreach ($s in $Scenario) {
    foreach ($b in $builds.Keys) {
        [void](Invoke-Vima $builds[$b] $s) # warm the file cache
        foreach ($m in $metrics.Keys) { $samples["$s|$b|$m"] = [Collections.Generic.List[double]]::new() }
    }
}
$background = 0
$keyRuns = 0
for ($i = 1; $i -le $Runs; $i++) {
    foreach ($s in $Scenario) {
        # Alternate which build goes first so drift hits both alike.
        $order = @($builds.Keys)
        if ($i % 2 -eq 0) { [array]::Reverse($order) }
        foreach ($b in $order) {
            $t = Invoke-Vima $builds[$b] $s
            foreach ($m in $metrics.Keys) {
                if ($t.PSObject.Properties[$m] -and $null -ne $t.$m) { $samples["$s|$b|$m"].Add([double]$t.$m) }
            }
            if ($t.PSObject.Properties["keys_foreground"]) {
                $keyRuns++
                if (-not $t.keys_foreground) { $background++ }
            }
        }
    }
    Write-Host "run $i/$Runs"
}

$lines = [Collections.Generic.List[string]]::new()
$lines.Add("### vima startup and key latency")
$lines.Add("")
if ($Base) {
    $lines.Add("Median of $Runs runs per build, alternating. ⚠ marks a slowdown over 10% and 5 ms; runners are noisy, so rerun before trusting one.")
    $lines.Add("")
    $lines.Add("| Scenario | Metric | Base | Head | Change |")
    $lines.Add("|---|---|---:|---:|---:|")
} else {
    $lines.Add("Median of $Runs runs.")
    $lines.Add("")
    $lines.Add("| Scenario | Metric | Median | Range |")
    $lines.Add("|---|---|---:|---:|")
}
foreach ($s in $Scenario) {
    foreach ($m in $metrics.Keys) {
        $h = $samples["$s|head|$m"]
        $hm = Get-Median $h
        $hs = if ($null -ne $hm) { "{0:N1} ms" -f $hm } else { "n/a" }
        if (-not $Base) {
            $range = if ($h.Count) { "{0:N1}–{1:N1}" -f ($h | Measure-Object -Minimum).Minimum, ($h | Measure-Object -Maximum).Maximum } else { "" }
            $lines.Add("| $s | $($metrics[$m]) | $hs | $range |")
            continue
        }
        $bm = Get-Median $samples["$s|base|$m"]
        $bs = if ($null -ne $bm) { "{0:N1} ms" -f $bm } else { "n/a" }
        $change = ""
        if ($null -ne $bm -and $null -ne $hm -and $bm -gt 0) {
            $d = $hm - $bm
            $change = "{0:+0.0;-0.0} ms ({1:+0;-0}%)" -f $d, (100 * $d / $bm)
            if ($d -gt 5 -and $d / $bm -gt 0.1) { $change = "⚠ $change" }
        }
        $lines.Add("| $s | $($metrics[$m]) | $bs | $hs | $change |")
    }
}
if ($background) {
    $lines.Add("")
    $lines.Add("Keys went to a background window in $background of $keyRuns runs. Windows delays its frames (as it does for every window while the displays are off), so key times run high and compare only between builds.")
}
$report = $lines -join "`n"
Write-Host ""
Write-Host $report
if ($Markdown) { [IO.File]::WriteAllText($Markdown, $report + "`n", [Text.UTF8Encoding]::new($false)) }

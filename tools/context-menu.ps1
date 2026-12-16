[CmdletBinding()]
param([switch]$Remove)

$ErrorActionPreference = 'Stop'
$exe = Join-Path $PSScriptRoot 'bin\vima.exe'
if (!$Remove -and !(Test-Path -LiteralPath $exe -PathType Leaf)) {
    throw "Run this script from the extracted Vima package. Missing: $exe"
}

$modern = $false
if ([Environment]::OSVersion.Version.Build -ge 22000) {
    $package = Get-AppxPackage -Name Hat0uma.Vima.Explorer
    if ($package -and $package.InstallLocation -ne $PSScriptRoot) {
        if (!$Remove) { throw "Remove the previous menu first from $($package.InstallLocation)" }
    } elseif ($Remove) {
        if ($package) { Remove-AppxPackage -Package $package.PackageFullName -PreserveApplicationData }
    } elseif ($package -and $package.Status -eq 'Ok') {
        $modern = $true
    } else {
        try {
            Add-AppxPackage -Register (Join-Path $PSScriptRoot 'AppxManifest.xml')
            $modern = $true
        } catch {
            Write-Warning "Windows 11 menu registration failed. Using the classic menu. $_"
        }
    }
}

# Remove our classic verbs after registering the Windows 11 command.
$entries = @{
    '*'                    = '-- "%1"'
    'Directory'            = '--cwd "%1\."'
    'Directory\Background' = '--cwd "%V\."'
}
$user = [Microsoft.Win32.Registry]::CurrentUser
foreach ($type in $entries.Keys) {
    $path = "Software\Classes\$type\shell\Vima.Open"
    $existing = $user.OpenSubKey($path)
    if ($existing) {
        try {
            $owner = $existing.GetValue('VimaExecutable')
            if (!$owner) { throw "Unrecognized registry key: $path" }
            if (($Remove -or $modern) -and $owner -ne $exe) { continue }
        } finally {
            $existing.Dispose()
        }
    }
    if ($Remove -or $modern) {
        $user.DeleteSubKeyTree($path, $false)
        continue
    }

    $verb = $user.CreateSubKey($path)
    try {
        $verb.SetValue('VimaExecutable', $exe)
        $verb.SetValue('', 'Vima で開く')
        $verb.SetValue('Icon', ('"{0}",0' -f $exe))
        $command = $verb.CreateSubKey('command')
        try {
            $command.SetValue('', ('"{0}" {1}' -f $exe, $entries[$type]))
        } finally {
            $command.Dispose()
        }
    } finally {
        $verb.Dispose()
    }
}

if (!('VimaShell' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class VimaShell {
    [DllImport("shell32.dll")]
    public static extern void SHChangeNotify(int eventId, uint flags, IntPtr item1, IntPtr item2);
}
'@
}
[VimaShell]::SHChangeNotify(0x08000000, 0, [IntPtr]::Zero, [IntPtr]::Zero)

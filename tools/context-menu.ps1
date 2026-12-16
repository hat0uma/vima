[CmdletBinding()]
param([switch]$Remove)

$ErrorActionPreference = 'Stop'
$exe = Join-Path $PSScriptRoot 'bin\vima.exe'
if (!$Remove -and !(Test-Path -LiteralPath $exe -PathType Leaf)) {
    throw "Run this script from the extracted Vima package. Missing: $exe"
}

# Register Explorer verbs for the current user. Keep paths out of cmd.exe.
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
            if ($Remove -and $owner -ne $exe) { continue }
        } finally {
            $existing.Dispose()
        }
    }
    if ($Remove) {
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

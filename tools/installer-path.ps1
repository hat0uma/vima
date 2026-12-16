param([switch]$Remove)

$ErrorActionPreference = 'Stop'
$bin = Join-Path $PSScriptRoot 'bin'
$user = [Microsoft.Win32.Registry]::CurrentUser
$ownerKey = 'Software\hat0uma\Vima'
$owner = $user.OpenSubKey($ownerKey, $true)
$environment = $user.OpenSubKey('Environment', $true)
try {
    $owned = $owner -and $owner.GetValue('AddedPath') -eq $bin
    if ($Remove -and !$owned) { return }

    # Keep literal %VARIABLES% and the existing registry value type.
    $path = $environment.GetValue('Path', $null, 'DoNotExpandEnvironmentNames')
    $kind = if ($null -eq $path) { 'ExpandString' } else { $environment.GetValueKind('Path') }
    $entries = [Collections.Generic.List[string]]::new()
    if ($path) { $entries.AddRange([string[]]($path -split ';')) }

    if ($Remove) {
        $index = $entries.LastIndexOf($bin)
        if ($index -ge 0) {
            $entries.RemoveAt($index)
            $environment.SetValue('Path', ($entries -join ';'), $kind)
        }
        $owner.DeleteValue('AddedPath')
        return
    }

    if ($bin.Contains(';')) { throw "Invalid PATH directory: $bin" }
    foreach ($entry in $entries) {
        $dir = [Environment]::ExpandEnvironmentVariables($entry.Trim().Trim('"'))
        if ($dir.TrimEnd('\') -eq $bin) { return }
    }
    if (!$owner) { $owner = $user.CreateSubKey($ownerKey) }
    $entries.Add($bin)
    $environment.SetValue('Path', ($entries -join ';'), $kind)
    $owner.SetValue('AddedPath', $bin)
} finally {
    if ($owner) { $owner.Dispose() }
    $environment.Dispose()
}

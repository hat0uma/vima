# Build from the ZIP that passed the launch test.
param([string]$Compiler = 'ISCC.exe')
$ErrorActionPreference = 'Stop'
$target = (Resolve-Path "$PSScriptRoot/../target").Path
$version = (Get-Content "$PSScriptRoot/../.release-please-manifest.json" -Raw | ConvertFrom-Json).'.'
if ($version -notmatch '^\d+\.\d+\.\d+$') { throw "Invalid version: $version" }
$payload = Join-Path $target "installer-$([guid]::NewGuid())"
try {
    [IO.Compression.ZipFile]::ExtractToDirectory("$target/vima-win64.zip", $payload)
    & $Compiler /Qp "/O$target" "/DPayload=$payload" "/DVersion=$version" "$PSScriptRoot/installer.iss"
    if ($LASTEXITCODE -ne 0) { throw "Inno Setup exited with $LASTEXITCODE" }
    Get-FileHash "$target/vima-win64-setup.exe"
} finally {
    if (Test-Path -LiteralPath $payload) { Remove-Item -LiteralPath $payload -Recurse -Force }
}

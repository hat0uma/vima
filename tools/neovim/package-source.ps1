# Run after building the pinned Neovim dependencies. Archive only tracked
# upstream files and verified source tarballs, never the runner's build tree.
param(
    [string]$Neovim = 'target/nvim-ci',
    [string]$Downloads = "$Neovim/.deps/build/downloads"
)
$ErrorActionPreference = 'Stop'
$zip = Join-Path (Resolve-Path "$Neovim/..") 'neovim-source.zip'
git -C $Neovim archive --format=zip --prefix=neovim/ --output=$zip HEAD
if ($LASTEXITCODE) { throw 'Cannot archive Neovim' }

$archive = [IO.Compression.ZipFile]::Open($zip, 'Update')
try {
    function Add-SourceFile($path, $name) {
        [void][IO.Compression.ZipFileExtensions]::CreateEntryFromFile($archive, $path, $name, 'Fastest')
    }
    Add-SourceFile "$PSScriptRoot/terminal-width.patch" 'terminal-width.patch'
    Add-SourceFile "$PSScriptRoot/../../THIRD-PARTY.md" 'THIRD-PARTY.md'
    Add-SourceFile "$PSScriptRoot/../../LICENSE" 'LICENSE'
    foreach ($notice in Get-ChildItem "$PSScriptRoot/../../licenses" -File) {
        Add-SourceFile $notice.FullName "licenses/$($notice.Name)"
    }
    $deps = Get-Content "$Neovim/cmake.deps/deps.txt"
    foreach ($lib in 'gettext', 'libiconv', 'unibilium') {
        $hash = ($deps -match "^$($lib)_SHA256\s+" -split '\s+')[1]
        $files = @(Get-ChildItem "$Downloads/$lib" -File | Where-Object { (Get-FileHash $_.FullName).Hash -eq $hash })
        if ($files.Count -ne 1) { throw "Missing or mismatched source archive for $lib" }
        Add-SourceFile $files[0].FullName "downloads/$lib/$($files[0].Name)"
    }
} finally {
    $archive.Dispose()
}

# Run from the workspace root after building Vima and installing Neovim.
param(
    [string]$Vima = 'target/release/vima.exe',
    [string]$Neovim = 'target/nvim-ci/dist',
    [string]$License = 'target/nvim-ci/LICENSE.txt'
)
$ErrorActionPreference = 'Stop'
$work = New-Item -ItemType Directory -Path (Join-Path ($env:RUNNER_TEMP ?? $env:TEMP) "vima package $([guid]::NewGuid())")
try {
    $stage = New-Item -ItemType Directory -Path "$work/stage"
    foreach ($dir in 'bin', 'lib', 'share') {
        Copy-Item "$Neovim/$dir" $stage -Recurse -Exclude '*.pdb'
    }
    Copy-Item $Vima "$stage/bin/vima.exe"
    Copy-Item $License "$stage/Neovim-LICENSE.txt"
    Copy-Item README.md, LICENSE, THIRD-PARTY.md $stage
    Copy-Item licenses, doc $stage -Recurse
    $patches = New-Item -ItemType Directory -Path "$stage/tools/neovim" -Force
    Copy-Item tools/neovim/terminal-width.patch $patches
    Copy-Item tools/context-menu.ps1 $stage
    $source = Join-Path $PSScriptRoot 'explorer'
    Copy-Item "$source/AppxManifest.xml" $stage
    $shell = New-Item -ItemType Directory -Path "$stage/explorer"
    Copy-Item "$source/Vima.ico", "$source/Vima.png" $shell
    Push-Location $work
    try {
        & cl.exe /nologo /std:c++17 /EHsc /utf-8 /W4 /O2 /MT /LD "$source/command.cpp" /link `
            "/DEF:$source/command.def" "/OUT:$shell/VimaExplorer.dll" "/IMPLIB:$work/command.lib" `
            shell32.lib shlwapi.lib ole32.lib uuid.lib runtimeobject.lib
        if ($LASTEXITCODE -ne 0) { throw 'Failed to build the Explorer command' }
    } finally {
        Pop-Location
    }
    $sdk = New-Item -ItemType Directory -Path "$stage/runtime-lua"
    Copy-Item runtime-lua/lua, runtime-lua/plugin $sdk -Recurse

    $zip = "$work/vima-win64.zip"
    [IO.Compression.ZipFile]::CreateFromDirectory($stage.FullName, $zip)
    $root = "$work/unpacked"
    [IO.Compression.ZipFile]::ExtractToDirectory($zip, $root)
    foreach ($file in 'context-menu.ps1', 'bin/vima.exe', 'bin/nvim.exe', 'bin/lua51.dll',
             'LICENSE', 'THIRD-PARTY.md', 'Neovim-LICENSE.txt', 'tools/neovim/terminal-width.patch',
             'licenses/Rust.txt', 'licenses/WebView2.txt', 'licenses/Unicode.txt', 'licenses/Neovim-dependencies.txt',
             'AppxManifest.xml', 'explorer/VimaExplorer.dll', 'explorer/Vima.ico', 'explorer/Vima.png',
             'share/nvim/runtime/doc/help.txt', 'runtime-lua/plugin/vima.lua') {
        if (!(Test-Path -LiteralPath "$root/$file" -PathType Leaf)) { throw "Missing $file" }
    }

    # Keep the checkout and the developer's config out of the launch.
    Set-Content "$work/empty.toml" ''
    $start = [Diagnostics.ProcessStartInfo]::new("$root/bin/vima.exe")
    $start.UseShellExecute = $false
    $start.WorkingDirectory = $work.FullName
    $start.WindowStyle = 'Hidden'
    $start.Environment['VIMA_PACKAGE_CHECK'] = "$work/paths.txt"
    $start.Environment.Remove('VIM') | Out-Null
    $start.Environment.Remove('VIMRUNTIME') | Out-Null
    $probe = @'
lua vim.defer_fn(function()
  local v = require('vima')
  if v.is_attached() and vim.fn.has('term_ignore_cellwidths') == 1 then
    vim.fn.writefile({vim.v.progpath, vim.env.VIMRUNTIME, debug.getinfo(v.is_attached, 'S').source:sub(2)}, vim.env.VIMA_PACKAGE_CHECK)
  end
  vim.cmd('qa!')
end, 1500)
'@
    foreach ($arg in '--config', "$work/empty.toml", '--gpu', 'warp', '--clean', '-c', ($probe -replace '\r?\n', ' ')) {
        $start.ArgumentList.Add($arg)
    }
    $process = [Diagnostics.Process]::Start($start)
    if (!$process.WaitForExit(30000)) {
        $process.Kill($true)
        $process.WaitForExit()
        throw 'Packaged Vima timed out'
    }
    if ($process.ExitCode -ne 0) { throw "Vima exited with $($process.ExitCode)" }
    $paths = Get-Content "$work/paths.txt"
    $expected = 'bin/nvim.exe', 'share/nvim/runtime', 'runtime-lua/lua/vima/init.lua'
    for ($i = 0; $i -lt $expected.Count; $i++) {
        if ([IO.Path]::GetFullPath($paths[$i]) -ne [IO.Path]::GetFullPath("$root/$($expected[$i])")) {
            throw "Expected bundled $($expected[$i]), got $($paths[$i])"
        }
    }
    Copy-Item $zip target/vima-win64.zip -Force
    Get-FileHash target/vima-win64.zip
} finally {
    Remove-Item -LiteralPath $work.FullName -Recurse -Force
}

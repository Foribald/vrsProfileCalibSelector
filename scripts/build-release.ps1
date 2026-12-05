# Release build for publishing: target\dist\release\VrsProfileCalibSelector.exe.
#
# Rust writes source paths into the exe (panic messages). Dependencies and the standard library
# live under the user profile (C:\Users\<name>\.cargo, \.rustup), so a plain build would carry
# the user name. Here the profile folder is written as "~" instead, and the exe is checked.
# The .pdb next to it still holds a few such paths (debugger visualizers added by the linker,
# hidapi's C code): keep it for reading crash stacks, do not publish it.
# A separate target folder keeps these flags from rebuilding the normal target\ every time.
$ErrorActionPreference = 'Stop'
$remap = "--remap-path-prefix=$env:USERPROFILE=~"
$env:RUSTFLAGS = (@($env:RUSTFLAGS, $remap) | Where-Object { $_ }) -join ' '
cargo build --release --target-dir "$PSScriptRoot\..\target\dist" @args
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$exe = Join-Path $PSScriptRoot '..\target\dist\release\VrsProfileCalibSelector.exe'
$text = [Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes($exe))
$userName = Split-Path $env:USERPROFILE -Leaf
if ($text.IndexOf($userName, [StringComparison]::OrdinalIgnoreCase) -ge 0) {
    Write-Error "$exe still contains the user name"
}
"Built $exe (no user name inside)"

$ErrorActionPreference = 'Stop'
Set-Location (Join-Path $PSScriptRoot '..')
$env:PATH = "$env:USERPROFILE\.cargo\bin;" + $env:PATH
cargo build --release --locked --manifest-path src-tauri/Cargo.toml
if ($LASTEXITCODE -ne 0) { throw 'cargo build failed' }
$version = (Select-String -Path src-tauri/Cargo.toml -Pattern '^version = "([^"]+)"').Matches[0].Groups[1].Value
$nsis = (Get-Command makensis.exe -ErrorAction SilentlyContinue).Source
if (-not $nsis) {
    $nsis = @("${env:ProgramFiles(x86)}\NSIS\makensis.exe", "$env:ProgramFiles\NSIS\makensis.exe", "$env:LOCALAPPDATA\tauri\NSIS\makensis.exe") | Where-Object { Test-Path $_ } | Select-Object -First 1
}
if (-not $nsis) { throw 'Install NSIS 3 and add makensis.exe to PATH' }
New-Item -ItemType Directory -Path dist -Force | Out-Null
Copy-Item src-tauri\target\release\syncwave.exe dist\SyncWave_portable.exe -Force
& $nsis /V2 "/DVERSION=$version" scripts\installer.nsi
if ($LASTEXITCODE -ne 0) { throw 'makensis failed' }

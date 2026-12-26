# Bilgisayarda C derleyicisi olmadan derler. Kullanım: dev\derle.ps1 test   (cargo'ya verilecek komut)
$root = Split-Path $PSScriptRoot
if (-not (Test-Path "$PSScriptRoot\bin\dlltool.exe")) {
  New-Item -ItemType Directory -Force "$PSScriptRoot\bin" | Out-Null
  rustc --edition 2024 -O "$PSScriptRoot\dlltool.rs" -o "$PSScriptRoot\bin\dlltool.exe" -C linker=rust-lld -C linker-flavor=ld.lld
}
$env:PATH = "$PSScriptRoot\bin;$env:PATH"
Push-Location $root
try { cargo @args; exit $LASTEXITCODE } finally { Pop-Location }
